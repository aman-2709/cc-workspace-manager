//! The tracker over the full stack (temp database, real inotify, real Git): reconciliation,
//! live activity, live project registration, missing/revived, moves (paired rename and the
//! fallback matcher across a restart), Git refresh, ignore and the retention purge
//! (REQUIREMENTS.md §4.5, §5, §16 "Lifecycle" / "Monitoring").
//!
//! One inotify instance per stack; tests take a global lock because this host has few instances
//! left. If no instance can be created the tests print a notice and pass, unless
//! `CCWM_REQUIRE_INOTIFY=1`.

mod common;

use cc_workspace_manager::clock::{Clock, FakeClock, SystemClock};
use cc_workspace_manager::db::queries::{self, Tracked};
use cc_workspace_manager::db::reader::Reader;
use cc_workspace_manager::db::writer::Writer;
use cc_workspace_manager::discovery::status::SharedStatus;
use cc_workspace_manager::discovery::walk::ScanOptions;
use cc_workspace_manager::events::Notifier;
use cc_workspace_manager::git::{find_on_path, Git};
use cc_workspace_manager::synth;
use cc_workspace_manager::tracker::{
    Control, SessionSettings as TrackerSessions, Settings as TrackerSettings, Tracker,
};
use cc_workspace_manager::watch::{self, Monitor, Monitoring, SharedMonitor, WatchBackend};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch as tokio_watch};

fn inotify_lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// How a test stack is configured.
#[derive(Clone)]
struct Opts {
    budget: usize,
    /// Walk every root at every reconciliation (the M2 behaviour these tests were written for).
    full_scan: bool,
    /// Claude Code's config directory: enables the session integration.
    claude_dir: Option<PathBuf>,
    /// Ignore rules all projects may keep together (the daemon's limit by default).
    ignore_rules: usize,
    /// `discovery.exclude` patterns.
    exclude: Vec<String>,
    /// The XDG user directories (never project roots).
    user_dirs: Vec<PathBuf>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            budget: 1000,
            full_scan: true,
            claude_dir: None,
            ignore_rules: watch::tree::MAX_GITIGNORE_PATTERNS_TOTAL,
            exclude: vec![],
            user_dirs: vec![],
        }
    }
}

struct Stack {
    tracker: Arc<Tracker>,
    status: SharedStatus,
    reader: Reader,
    writer: Arc<Writer>,
    monitor: SharedMonitor,
    clock: Arc<FakeClock>,
    /// The ignore rules the projects keep, as the tracker and the monitor share them.
    rules: Arc<watch::tree::RuleStore>,
    stop: tokio_watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

const RETENTION: i64 = 3600;

fn git(dir: &Path, home: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.invalid")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.invalid")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

fn has_git() -> bool {
    find_on_path(std::env::var_os("PATH").as_deref()).is_some()
}

fn marker(dir: &Path, text: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("CLAUDE.md"), text).unwrap();
}

/// M2 review L2: notify requests `IN_ONLYDIR` but falls back to a plain watch on `ENOTDIR`; the
/// backend must still refuse anything that is not a directory, and never follow a symlink.
#[tokio::test]
async fn the_inotify_backend_watches_only_real_directories() {
    let _g = inotify_lock().lock().await;
    let t = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(t.path()).unwrap();
    let (raw_tx, mut raw_rx) = mpsc::channel(64);
    let mut backend = match watch::inotify_backend(raw_tx, Arc::new(AtomicBool::new(false))) {
        Ok(w) => w,
        Err(e) => {
            assert!(
                std::env::var("CCWM_REQUIRE_INOTIFY").as_deref() != Ok("1"),
                "no inotify instance: {e}"
            );
            eprintln!("NOTICE: no inotify instance available ({e}); skipping");
            return;
        }
    };
    let dir = root.join("d");
    fs::create_dir(&dir).unwrap();
    let file = root.join("f");
    fs::write(&file, "x").unwrap();
    let link = root.join("l");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert_eq!(backend.watch(&dir), Ok(()));
    assert_eq!(
        backend.watch(&file),
        Err(watch::WatchError::Gone),
        "a regular file is never watched"
    );
    assert_eq!(
        backend.watch(&link),
        Err(watch::WatchError::Gone),
        "a symlink to a directory is never watched"
    );
    assert_eq!(
        backend.watch(&root.join("missing")),
        Err(watch::WatchError::Gone)
    );
    // The refused file really has no watch: writing to it produces no event.
    fs::write(&file, "changed").unwrap();
    fs::write(dir.join("inside"), "y").unwrap();
    let mut paths = Vec::new();
    while let Ok(Some(Ok(ev))) =
        tokio::time::timeout(Duration::from_millis(300), raw_rx.recv()).await
    {
        paths.extend(ev.paths);
    }
    assert!(paths.iter().any(|p| p.starts_with(&dir)), "{paths:?}");
    assert!(!paths.iter().any(|p| p == &file), "{paths:?}");
}

impl Stack {
    /// `None` if no inotify instance could be created (notice printed).
    async fn start(home: &Path, data: &Path, clock: Arc<FakeClock>) -> Option<Self> {
        Self::start_with_budget(home, data, clock, 1000).await
    }

    /// `None` if no inotify instance could be created (notice printed).
    async fn start_with_budget(
        home: &Path,
        data: &Path,
        clock: Arc<FakeClock>,
        budget: usize,
    ) -> Option<Self> {
        Self::start_with(
            home,
            data,
            clock,
            Opts {
                budget,
                ..Opts::default()
            },
        )
        .await
    }

    /// `None` if no inotify instance could be created (notice printed).
    async fn start_with(
        home: &Path,
        data: &Path,
        clock: Arc<FakeClock>,
        opts: Opts,
    ) -> Option<Self> {
        let budget = opts.budget;
        let rules = Arc::new(watch::tree::RuleStore::new(opts.ignore_rules));
        let db = data.join("t.db");
        let writer = Arc::new(Writer::spawn(&db).unwrap());
        let reader = Reader::open(&db, 2).unwrap();
        let (notifier, mut changes) = Notifier::channel();
        tokio::spawn(async move { while changes.recv().await.is_some() {} });
        let monitor_state = SharedMonitor::default();
        let (monitor_tx, monitor_rx) = mpsc::channel(1024);
        let (signals_tx, signals_rx) = mpsc::channel(4096);
        let (raw_tx, raw_rx) = mpsc::channel(watch::EVENT_QUEUE);
        let dropped = Arc::new(AtomicBool::new(false));
        let backend: Box<dyn WatchBackend> =
            match watch::inotify_backend(raw_tx, Arc::clone(&dropped)) {
                Ok(w) => Box::new(w),
                Err(e) => {
                    assert!(
                        std::env::var("CCWM_REQUIRE_INOTIFY").as_deref() != Ok("1"),
                        "no inotify instance: {e}"
                    );
                    eprintln!("NOTICE: no inotify instance available ({e}); skipping");
                    return None;
                }
            };
        let scan = ScanOptions {
            roots: vec![home.to_path_buf()],
            exclude: opts.exclude.clone(),
            max_depth: 10,
            same_file_system: true,
            home: home.to_path_buf(),
            user_dirs: opts.user_dirs.clone(),
            boundaries: vec![data.to_path_buf()],
            fuse_mounts: vec![],
        };
        let status = SharedStatus::default();
        let tracker = Tracker::new(
            Arc::clone(&writer),
            reader.clone(),
            clock.clone(),
            notifier.clone(),
            status.clone(),
            Arc::new(Git::detect(
                find_on_path(std::env::var_os("PATH").as_deref()),
                home,
                false,
            )),
            monitor_tx.clone(),
            monitor_state.clone(),
            TrackerSettings {
                scan,
                uid: nix::unistd::geteuid().as_raw(),
                interval: Duration::from_secs(3600),
                retention_secs: RETENTION,
                events_per_project: 50,
                full_scan: opts.full_scan,
                sessions: opts.claude_dir.map(|d| TrackerSessions {
                    config_dir: d,
                    temp_dirs: vec![],
                    claude: None,
                }),
                rules: Arc::clone(&rules),
            },
        );
        let monitor = Monitor::new(
            Some(backend),
            watch::Settings {
                roots: vec![home.to_path_buf()],
                home: home.to_path_buf(),
                exclude: opts.exclude.clone(),
                boundaries: vec![data.to_path_buf()],
                fuse_mounts: vec![],
                max_depth: 10,
                same_file_system: true,
                budget,
                max_user_watches: None,
                debounce: Duration::from_millis(100),
                events_per_project: 50,
                rules: Arc::clone(&rules),
            },
            clock.clone(),
            signals_tx,
            monitor_tx,
            monitor_state.clone(),
            Some(notifier),
        );
        let (stop, stop_rx) = tokio_watch::channel(false);
        let tasks = vec![
            tokio::spawn(monitor.run(raw_rx, monitor_rx, dropped, stop_rx.clone())),
            tokio::spawn(Arc::clone(&tracker).run_reconciler(stop_rx.clone())),
            tokio::spawn(Arc::clone(&tracker).run_signals(signals_rx, stop_rx)),
        ];
        Some(Self {
            tracker,
            status,
            reader,
            writer,
            monitor: monitor_state,
            clock,
            rules,
            stop,
            tasks,
        })
    }

    async fn stop(self) {
        // The daemon's order: the stop first, then `cancel` (which wakes the reconciler).
        let _ = self.stop.send(true);
        self.tracker.cancel();
        for t in self.tasks {
            let _ = t.await;
        }
        let _ = self.writer.shutdown().await;
    }

    async fn tracked(&self) -> Vec<Tracked> {
        self.reader.with(queries::tracked_projects).await.unwrap()
    }

    async fn by_path(&self, p: &Path) -> Option<Tracked> {
        let p = p.to_str().unwrap().to_string();
        self.tracked().await.into_iter().find(|t| t.path == p)
    }

    async fn row(&self, id: &str) -> queries::ProjectRow {
        let id = id.to_string();
        self.reader
            .with(move |c| queries::get_project(c, &id))
            .await
            .unwrap()
            .unwrap()
    }

    /// Poll `cond` until it holds (or fail after `secs`).
    async fn wait<F, Fut>(&self, what: &str, secs: u64, mut cond: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        while !cond().await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for: {what}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_registered(&self, p: &Path) -> Tracked {
        self.wait(&format!("{} registered", p.display()), 15, || async {
            self.by_path(p).await.is_some_and(|t| !t.missing)
        })
        .await;
        self.by_path(p).await.unwrap()
    }

    async fn wait_watched(&self, id: &str) {
        self.wait("project watched", 15, || async {
            self.monitor
                .of(id)
                .is_some_and(|m| m.0 == Monitoring::Watched)
        })
        .await;
    }
}

struct Env {
    _t: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
}

fn env() -> Env {
    let t = common::tempdir();
    let root = fs::canonicalize(t.path()).unwrap();
    let home = root.join("home");
    let data = root.join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data).unwrap();
    Env { _t: t, home, data }
}

fn now_clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::new(SystemClock.now()))
}

/// v0.2.2 (§4.5): projects registered before a user directory or an exclusion applied to them are
/// removed from ccwm at the first scan after the start that brings the rule; a project inside a
/// user directory, and every other, stays.
#[tokio::test]
async fn projects_that_can_no_longer_be_roots_are_dropped_at_the_next_start() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let downloads = e.home.join("Downloads");
    marker(&downloads, "# saved from a browser");
    let inside = e.home.join("Downloads/foo");
    marker(&inside, "# foo");
    fs::create_dir(inside.join(".git")).unwrap();
    let vendored = e.home.join("dev/vendor/lib");
    marker(&vendored, "# vendored");
    let app = e.home.join("dev/app");
    marker(&app, "# app");
    // An older ccwm (no user directories, no pattern) registered all four.
    let Some(s) = Stack::start(&e.home, &e.data, now_clock()).await else {
        return;
    };
    for p in [&downloads, &inside, &vendored, &app] {
        s.wait_registered(p).await;
    }
    let kept = [
        s.by_path(&inside).await.unwrap().id,
        s.by_path(&app).await.unwrap().id,
    ];
    s.stop().await;

    let opts = Opts {
        user_dirs: vec![downloads.clone()],
        exclude: vec!["vendor/".into()],
        ..Opts::default()
    };
    let Some(s) = Stack::start_with(&e.home, &e.data, now_clock(), opts).await else {
        return;
    };
    s.wait_scans(1).await;
    assert!(
        s.by_path(&downloads).await.is_none(),
        "the user directory itself"
    );
    assert!(
        s.by_path(&vendored).await.is_none(),
        "below a new exclusion"
    );
    assert_eq!(
        s.by_path(&inside).await.map(|t| t.id),
        Some(kept[0].clone())
    );
    assert_eq!(s.by_path(&app).await.map(|t| t.id), Some(kept[1].clone()));
    // Nothing on disk was touched.
    assert!(downloads.join("CLAUDE.md").is_file() && vendored.join("CLAUDE.md").is_file());
    // A later scan does not bring them back.
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    assert_eq!(s.tracked().await.len(), 2, "{:?}", s.tracked().await);
    s.stop().await;
}

#[tokio::test]
async fn live_activity_new_projects_missing_revived_and_renames() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let alpha = e.home.join("dev/alpha");
    marker(&alpha, "# alpha");
    fs::write(alpha.join("old.txt"), "o").unwrap();
    let beta = e.home.join("dev/beta");
    marker(&beta, "# beta");
    let Some(s) = Stack::start(&e.home, &e.data, now_clock()).await else {
        return;
    };
    let a = s.wait_registered(&alpha).await;
    let b = s.wait_registered(&beta).await;
    s.wait_watched(&a.id).await;
    s.wait_watched(&b.id).await;
    let row = s.row(&a.id).await;
    assert_eq!(
        row.activity_kind.as_deref(),
        Some("inferred"),
        "initial timestamp from the walk"
    );

    // Editing a file is observed live and recorded with its relative path.
    s.clock.advance(100);
    fs::create_dir_all(alpha.join("src")).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await; // the new directory gets its watch
    fs::write(alpha.join("src/main.rs"), "fn main() {}").unwrap();
    s.wait("observed activity on the new file", 10, || async {
        let r = s.row(&a.id).await;
        r.activity_kind.as_deref() == Some("observed")
            && r.activity_path.as_deref() == Some("src/main.rs")
    })
    .await;
    let top = s.tracked().await;
    assert_eq!(
        top[0].id, a.id,
        "the edited project is the most recently active"
    );

    // A new CLAUDE.md in a watched area registers a project without a rescan.
    let gamma = e.home.join("dev/gamma");
    fs::create_dir(&gamma).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    fs::write(gamma.join("CLAUDE.md"), "# gamma").unwrap();
    let g = s.wait_registered(&gamma).await;

    // Deleting a project makes it missing; recreating it revives the same id.
    fs::remove_dir_all(&beta).unwrap();
    s.wait("beta missing", 10, || async {
        s.by_path(&beta).await.is_some_and(|t| t.missing)
    })
    .await;
    marker(&beta, "# beta again");
    // Unwatched now (the old watch died with the directory): the parent watch sees it return.
    let b2 = s.wait_registered(&beta).await;
    assert_eq!(b2.id, b.id, "revived, same id");

    // A paired rename keeps the id and updates the path.
    let gamma2 = e.home.join("dev/gamma-renamed");
    s.wait_watched(&g.id).await;
    fs::rename(&gamma, &gamma2).unwrap();
    let moved = s.wait_registered(&gamma2).await;
    assert_eq!(moved.id, g.id, "a renamed project keeps its id");
    assert!(s.by_path(&gamma).await.is_none());

    // A nested project with its own Git root appears live; activity inside it is its own.
    let inner = alpha.join("packages/inner");
    fs::create_dir_all(&inner).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    fs::create_dir(inner.join(".git")).unwrap();
    fs::write(inner.join("CLAUDE.md"), "# inner").unwrap();
    let i = s.wait_registered(&inner).await;
    s.wait_watched(&i.id).await;
    // The marker was created while `inner` was still part of alpha (correctly alpha's activity);
    // let that debounced event land before taking the baseline.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let alpha_before = s.row(&a.id).await.activity_path;
    s.clock.advance(100);
    fs::write(inner.join("lib.rs"), "x").unwrap();
    s.wait("inner activity", 10, || async {
        s.row(&i.id).await.activity_path.as_deref() == Some("lib.rs")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        s.row(&a.id).await.activity_path,
        alpha_before,
        "never attributed to the parent"
    );
    s.stop().await;
}

/// A partly watched project: reconciliation walks only its unwatched subtrees, finds a change
/// there by mtime (inferred), and keeps the watched part live.
#[tokio::test]
async fn reconciliation_polls_the_unwatched_subtrees_of_a_partly_watched_project() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let p = e.home.join("dev/p");
    marker(&p, "# p");
    fs::create_dir_all(p.join("top")).unwrap();
    fs::create_dir_all(p.join("deep/x/y")).unwrap();
    // Budget: the root, its parent `dev`, and the top level (`top`, `deep`); `deep/x` is not.
    let Some(s) = Stack::start_with_budget(&e.home, &e.data, now_clock(), 4).await else {
        return;
    };
    let t = s.wait_registered(&p).await;
    s.wait("partly watched", 15, || async {
        s.monitor
            .of(&t.id)
            .is_some_and(|m| m.0 == Monitoring::Partial)
    })
    .await;
    let target = s.monitor.poll_target(&t.id).unwrap();
    assert_eq!(target.subtrees, [p.join("deep/x")]);

    // The watched part is live.
    s.clock.advance(100);
    fs::write(p.join("top/live.txt"), "l").unwrap();
    s.wait("observed activity in the watched part", 10, || async {
        let r = s.row(&t.id).await;
        r.activity_kind.as_deref() == Some("observed")
            && r.activity_path.as_deref() == Some("top/live.txt")
    })
    .await;

    // A change in the unwatched subtree is found by the next reconciliation (mtime, inferred).
    s.clock.advance(1000);
    let hidden = p.join("deep/x/y/new.txt");
    fs::write(&hidden, "n").unwrap();
    let at = s.clock.now() - 5;
    fs::File::options()
        .write(true)
        .open(&hidden)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(at.try_into().unwrap()))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_ne!(
        s.row(&t.id).await.activity_path.as_deref(),
        Some("deep/x/y/new.txt"),
        "not seen live: no watch there"
    );
    s.tracker.request_refresh();
    s.wait("the polled subtree's change", 15, || async {
        let r = s.row(&t.id).await;
        r.activity_path.as_deref() == Some("deep/x/y/new.txt")
            && r.activity_kind.as_deref() == Some("inferred")
            && r.activity_at == Some(at)
    })
    .await;
    assert_eq!(
        s.monitor.of(&t.id).unwrap().0,
        Monitoring::Partial,
        "still no room for the subtree"
    );
    s.stop().await;
}

#[tokio::test]
async fn git_status_follows_edits_and_ignore_stops_monitoring() {
    if !has_git() {
        eprintln!("NOTICE: git not installed; skipping");
        return;
    }
    let _g = inotify_lock().lock().await;
    let e = env();
    let r = e.home.join("repo");
    marker(&r, "# repo");
    git(&r, &e.home, &["init", "-q", "-b", "main"]);
    git(&r, &e.home, &["add", "CLAUDE.md"]);
    git(&r, &e.home, &["commit", "-q", "-m", "init"]);
    let Some(s) = Stack::start(&e.home, &e.data, now_clock()).await else {
        return;
    };
    let p = s.wait_registered(&r).await;
    s.wait("git cache", 15, || async {
        s.row(&p.id)
            .await
            .git
            .is_some_and(|g| g.state == "ok" && g.modified == Some(0))
    })
    .await;
    s.wait_watched(&p.id).await;
    fs::write(r.join("CLAUDE.md"), "# changed").unwrap();
    s.wait("modified after edit", 15, || async {
        s.row(&p.id)
            .await
            .git
            .is_some_and(|g| g.modified == Some(1))
    })
    .await;
    git(&r, &e.home, &["commit", "-q", "-am", "second"]);
    s.wait("clean after commit", 15, || async {
        s.row(&p.id)
            .await
            .git
            .is_some_and(|g| g.modified == Some(0) && g.head_subject.as_deref() == Some("second"))
    })
    .await;

    // Ignoring a project stops monitoring it; un-ignoring brings it back.
    s.writer.set_ignored(&p.path, true, 1).await.unwrap();
    s.tracker
        .on_control(Control::Ignored(p.id.clone()))
        .await
        .unwrap();
    s.wait("unwatched", 5, || async { s.monitor.of(&p.id).is_none() })
        .await;
    s.writer.set_ignored(&p.path, false, 2).await.unwrap();
    s.tracker
        .on_control(Control::Unignored(p.id.clone()))
        .await
        .unwrap();
    s.wait_watched(&p.id).await;
    s.stop().await;
}

/// The limit on ignore rules across projects, through the real tracker and monitor: the rules
/// go to the most recently active projects, whatever their names and whichever was walked first.
/// Three projects of four rules each, room for eight. The project that sorts first (`a-oldest`)
/// is the least recently active one: it is the one without rules, on the first start (when
/// nothing is known about activity before the walk) and again after a restart. When it becomes
/// the most recently active project, the rules move to it at the next scan and the project
/// that is then least recent gives its rules up.
#[tokio::test]
async fn the_limit_on_ignore_rules_goes_to_the_most_recently_active_projects() {
    let _g = inotify_lock().lock().await;
    let e = env();
    const RULES: &str = "one.tmp\ntwo.tmp\nthree.tmp\nfour.tmp\n";
    let now = SystemClock.now();
    // (name, how long ago its files changed): the alphabetical order is the reverse of recency.
    let ages = [
        ("a-oldest", 3_000),
        ("b-middle", 2_000),
        ("c-newest", 1_000),
    ];
    let roots: Vec<PathBuf> = ages.iter().map(|(name, _)| e.home.join(name)).collect();
    for ((_, age), r) in ages.iter().zip(&roots) {
        marker(r, "# project");
        fs::create_dir(r.join(".git")).unwrap(); // a work tree: `.gitignore` applies
        fs::write(r.join(".gitignore"), RULES).unwrap();
        let at = std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(now - age).unwrap());
        for file in ["CLAUDE.md", ".gitignore"] {
            let f = fs::File::options().write(true).open(r.join(file)).unwrap();
            f.set_modified(at).unwrap();
        }
    }
    let (oldest, middle, newest) = (&roots[0], &roots[1], &roots[2]);
    let opts = || Opts {
        ignore_rules: 8,
        ..Opts::default()
    };
    let kept = |s: &Stack| -> Vec<usize> { roots.iter().map(|r| s.rules.kept(r)).collect() };

    let Some(s) = Stack::start_with(&e.home, &e.data, now_clock(), opts()).await else {
        return;
    };
    s.wait_scans(1).await;
    for r in &roots {
        let p = s.wait_registered(r).await;
        s.wait_watched(&p.id).await;
    }
    s.wait(
        "the rules to be with the two most recent projects",
        15,
        || async { kept(&s) == [0, 4, 4] },
    )
    .await;
    assert_eq!(s.rules.total(), 8);
    s.wait("the skipped file to be reported", 15, || async {
        s.monitor.snapshot().ignore_files_skipped == 1
    })
    .await;
    let advice = s.monitor.snapshot().advice.join(" ");
    assert!(
        advice.contains("1 .gitignore or .git/info/exclude file(s) were skipped")
            && advice.contains("the most recently active projects keep theirs"),
        "{advice}"
    );
    // The rules apply where they are kept and not where they were given up: a new file that
    // they name is activity only in the project without rules. There it is activity like any
    // other: the watcher judges events with the rules a project keeps, and this one keeps none
    // (only scans use all of a project's rules, see below).
    let oldest_id = s.by_path(oldest).await.unwrap().id;
    let before = s.row(&oldest_id).await;
    assert_eq!(
        before.activity_kind.as_deref(),
        Some("inferred"),
        "{before:?}"
    );
    assert!(before.activity_at.unwrap() <= now - 2_990, "{before:?}");
    for r in &roots {
        fs::write(r.join("one.tmp"), "x").unwrap();
    }
    s.wait("activity in the project without rules", 15, || async {
        let row = s.row(&oldest_id).await;
        row.activity_path.as_deref() == Some("one.tmp")
    })
    .await;
    let after = s.row(&oldest_id).await;
    assert_eq!(
        after.activity_kind.as_deref(),
        Some("observed"),
        "{after:?}"
    );
    assert!(after.activity_at > before.activity_at, "{after:?}");
    for r in [middle, newest] {
        let row = s.row(&s.by_path(r).await.unwrap().id).await;
        assert_ne!(row.activity_path.as_deref(), Some("one.tmp"), "{r:?}");
    }
    // That write made `a-oldest` the most recently active project. At the next scan the rules
    // follow: it gets its four, and `b-middle`, now the least recent, gives its four up.
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    s.wait("the rules to follow the activity", 15, || async {
        kept(&s) == [4, 0, 4]
    })
    .await;
    assert_eq!(s.rules.total(), 8);
    s.wait("one skipped file again", 15, || async {
        s.monitor.snapshot().ignore_files_skipped == 1
    })
    .await;
    // Giving its rules up did not make `b-middle` look active: the walk that dropped them saw
    // `one.tmp` as an ordinary file, but the time a walk records comes from all of the
    // project's rules (a second walk, compiled for it alone), and they ignore `one.tmp`.
    // (Otherwise `b-middle` would now be as recent as `a-oldest` and take the rules back from
    // `c-newest`: the restart below would find other shares.)
    let row = s.row(&s.by_path(middle).await.unwrap().id).await;
    assert_ne!(row.activity_path.as_deref(), Some("one.tmp"), "{row:?}");
    assert!(row.activity_at.unwrap() <= now - 1_990, "{row:?}");
    s.stop().await;

    // A restart on the same data: the same projects have the rules (the activity is in the
    // database, so this time it is known before anything is walked).
    let Some(s) = Stack::start_with(&e.home, &e.data, now_clock(), opts()).await else {
        return;
    };
    s.wait_scans(1).await;
    s.wait("the same shares after a restart", 15, || async {
        kept(&s) == [4, 0, 4]
    })
    .await;

    // `b-middle` is now the project without its rules, with a known time. In that one state:
    // - a scan does not take an ignored file for activity. The scan of this start walked it
    //   within the limit, without its rules, where `one.tmp` (written above, when its rules
    //   still hid it) is its newest file, far newer than what is recorded; the time it records
    //   comes from all of its rules: the recorded time and file are as they were.
    let middle_id = s.by_path(middle).await.unwrap().id;
    s.wait_watched(&middle_id).await;
    let frozen = s.row(&middle_id).await;
    assert_ne!(
        frozen.activity_path.as_deref(),
        Some("one.tmp"),
        "{frozen:?}"
    );
    assert!(frozen.activity_at.unwrap() <= now - 1_990, "{frozen:?}");
    // - a change the watcher observes does: it is recorded as in any other project.
    fs::write(
        middle.join("notes.txt"),
        "written while the project has no rules",
    )
    .unwrap();
    s.wait(
        "the observed change in the project without rules",
        15,
        || async {
            let row = s.row(&middle_id).await;
            row.activity_path.as_deref() == Some("notes.txt")
        },
    )
    .await;
    let observed = s.row(&middle_id).await;
    assert_eq!(
        observed.activity_kind.as_deref(),
        Some("observed"),
        "{observed:?}"
    );
    assert!(observed.activity_at.unwrap() >= now, "{observed:?}");
    // And that real activity is what brings its rules back, at the next scan: `c-newest`, by
    // now the least recently active project, is the one without.
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    s.wait("the rules to come back with real activity", 15, || async {
        kept(&s) == [4, 4, 0]
    })
    .await;
    s.stop().await;
}

/// Projects for the tests of the limit on ignore rules: each a work tree with a `CLAUDE.md`
/// and a `.gitignore` of four rules, its files last changed `age` seconds before `now`.
const FOUR_RULES: &str = "one.tmp\ntwo.tmp\nthree.tmp\nfour.tmp\n";

fn projects_with_rules(home: &Path, now: i64, ages: &[(&str, i64)]) -> Vec<PathBuf> {
    ages.iter()
        .map(|(name, age)| {
            let r = home.join(name);
            marker(&r, "# project");
            fs::create_dir(r.join(".git")).unwrap();
            fs::write(r.join(".gitignore"), FOUR_RULES).unwrap();
            for file in ["CLAUDE.md", ".gitignore"] {
                set_mtime(&r.join(file), now - age);
            }
            r
        })
        .collect()
}

fn set_mtime(path: &Path, at: i64) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap()))
        .unwrap();
}

/// v0.1.1 review M2: a project without watches that lacks its ignore rules (the limit across
/// projects gives them to a more recent project) is scanned with all of them, compiled for that
/// scan alone. Its real activity is seen — scans are a polled project's only source — and a
/// file its rules ignore is not taken for activity. The rules are not kept, and `ccwm status`
/// names the project. Then that real activity makes it the most recent project, and the rules
/// move to it. (Before: the scan of such a project never moved its time, so it never got its
/// rules back; with them simply dropped instead, `one.tmp` would have been its latest file.)
#[tokio::test]
async fn a_polled_project_that_lacks_ignore_rules_is_scanned_with_them_and_shows_real_activity() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let clock = now_clock();
    let now = clock.now();
    let roots = projects_with_rules(&e.home, now, &[("a-older", 3_000), ("b-newer", 1_000)]);
    let (older, newer) = (&roots[0], &roots[1]);
    let opts = Opts {
        budget: 1, // one watch: the root of the most recent project; `a-older` is polled
        ignore_rules: 4,
        ..Opts::default()
    };
    let Some(s) = Stack::start_with(&e.home, &e.data, clock, opts).await else {
        return;
    };
    s.wait_scans(1).await;
    let older_id = s.wait_registered(older).await.id;
    s.wait(
        "the rules to be with the more recent project",
        15,
        || async { (s.rules.kept(older), s.rules.kept(newer)) == (0, 4) },
    )
    .await;
    s.wait("a-older polled and named as limited", 15, || async {
        let m = s.monitor.snapshot();
        s.monitor.of(&older_id).map(|m| m.0) == Some(Monitoring::Polled)
            && m.ignore_rules_limited == ["a-older"]
    })
    .await;
    let before = s.row(&older_id).await;
    assert!(before.activity_at.unwrap() <= now - 2_990, "{before:?}");

    // A file its rules ignore, newer than anything else; and a real change, older than that.
    let ignored = older.join("one.tmp");
    fs::write(&ignored, "ignored").unwrap();
    set_mtime(&ignored, s.clock.now() - 5);
    let real = older.join("notes.txt");
    fs::write(&real, "real").unwrap();
    set_mtime(&real, s.clock.now() - 10);
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    let row = s.row(&older_id).await;
    assert_eq!(
        (row.activity_path.as_deref(), row.activity_kind.as_deref()),
        (Some("notes.txt"), Some("inferred")),
        "{row:?}"
    );
    assert_eq!(row.activity_at, Some(s.clock.now() - 10), "{row:?}");

    // That activity makes it the more recent project: the rules follow it.
    s.wait("the rules to follow the real activity", 15, || async {
        (s.rules.kept(older), s.rules.kept(newer)) == (4, 0)
    })
    .await;
    assert_eq!(
        s.rules.total(),
        4,
        "the rules of the scan alone were not kept"
    );
    s.wait("b-newer named as limited now", 15, || async {
        s.monitor.snapshot().ignore_rules_limited == ["b-newer"]
    })
    .await;
    s.stop().await;
}

/// v0.1.1 review M2, a partly watched project that lacks its ignore rules: its unwatched
/// subtrees are not walked on their own (a subtree walk has only the rules the project keeps,
/// here none), the project is walked whole, with all of its rules for its time. A file they
/// ignore in an unwatched subtree is not activity; a real change there is.
#[tokio::test]
async fn a_partly_watched_project_that_lacks_ignore_rules_is_walked_whole() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let clock = now_clock();
    let roots = projects_with_rules(
        &e.home,
        clock.now(),
        &[("a-older", 3_000), ("b-newer", 1_000)],
    );
    let older = &roots[0];
    fs::create_dir_all(older.join("deep/er")).unwrap();
    let opts = Opts {
        budget: 3, // both roots and their parent; nothing below them
        ignore_rules: 4,
        ..Opts::default()
    };
    let Some(s) = Stack::start_with(&e.home, &e.data, clock, opts).await else {
        return;
    };
    s.wait_scans(1).await;
    let id = s.wait_registered(older).await.id;
    s.wait("a-older partly watched, without its rules", 15, || async {
        s.monitor.of(&id).map(|m| m.0) == Some(Monitoring::Partial) && s.rules.lacks_rules(older)
    })
    .await;
    let ignored = older.join("deep/er/one.tmp");
    fs::write(&ignored, "ignored").unwrap();
    set_mtime(&ignored, s.clock.now() - 5);
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    let row = s.row(&id).await;
    assert_ne!(
        row.activity_path.as_deref(),
        Some("deep/er/one.tmp"),
        "a file its rules ignore: {row:?}"
    );
    let real = older.join("deep/er/notes.txt");
    fs::write(&real, "real").unwrap();
    set_mtime(&real, s.clock.now() - 10);
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    let row = s.row(&id).await;
    assert_eq!(
        (row.activity_path.as_deref(), row.activity_at),
        (Some("deep/er/notes.txt"), Some(s.clock.now() - 10)),
        "{row:?}"
    );
    s.stop().await;
}

/// v0.1.1 review M1, the reconciler's side: an ignore file that appears in an unwatched subtree
/// of a partly watched project. The scan's subtree walk compiles nothing; the project's rules
/// are out of date, so the project is walked whole, which reads the new file. A file it ignores
/// is not taken for the project's latest change (the subtree walk alone, without the file's
/// rules, would have taken it).
#[tokio::test]
async fn a_new_ignore_file_in_an_unwatched_subtree_has_the_project_walked_whole() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let clock = now_clock();
    let p = e.home.join("dev/p");
    marker(&p, "# p");
    set_mtime(&p.join("CLAUDE.md"), clock.now() - 100);
    fs::create_dir(p.join(".git")).unwrap();
    fs::create_dir_all(p.join("top")).unwrap();
    fs::create_dir_all(p.join("deep/x/y")).unwrap();
    // Budget: the root, its parent `dev`, `.git` and the top level (`top`, `deep`).
    let Some(s) = Stack::start_with_budget(&e.home, &e.data, clock, 5).await else {
        return;
    };
    let t = s.wait_registered(&p).await;
    s.wait("partly watched", 15, || async {
        s.monitor
            .poll_target(&t.id)
            .is_some_and(|target| target.subtrees == [p.join("deep/x")])
    })
    .await;
    assert_eq!(s.rules.kept(&p), 0);

    fs::write(p.join("deep/x/.gitignore"), "secret.txt\n").unwrap();
    set_mtime(&p.join("deep/x/.gitignore"), s.clock.now() - 50);
    let secret = p.join("deep/x/y/secret.txt");
    fs::write(&secret, "s").unwrap();
    set_mtime(&secret, s.clock.now() - 5);
    let scans = s.status.snapshot().scans_finished;
    s.tracker.request_refresh();
    s.wait_scans(scans + 1).await;
    s.wait(
        "the project walked whole with the new rules",
        15,
        || async { s.rules.kept(&p) == 1 },
    )
    .await;
    let row = s.row(&t.id).await;
    assert_eq!(
        row.activity_path.as_deref(),
        Some("deep/x/.gitignore"),
        "the newest file its rules do not ignore: {row:?}"
    );
    s.stop().await;
}

/// v0.1.1 review L2: a project that leaves monitoring frees its share of the limit on ignore
/// rules for the next project in the order — ignored, and missing after its directory was
/// deleted — and takes it back when it returns as the more recent one. (Without the store
/// forgetting such projects, `a-older` never got the rules: the share stayed counted for a
/// project nobody monitored.)
#[tokio::test]
async fn a_project_that_leaves_frees_its_share_of_the_ignore_rules() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let clock = now_clock();
    let roots = projects_with_rules(
        &e.home,
        clock.now(),
        &[("a-older", 3_000), ("b-newer", 1_000)],
    );
    let (older, newer) = (&roots[0], &roots[1]);
    let opts = Opts {
        ignore_rules: 4,
        ..Opts::default()
    };
    let Some(s) = Stack::start_with(&e.home, &e.data, clock, opts).await else {
        return;
    };
    s.wait_scans(1).await;
    let b = s.wait_registered(newer).await;
    let kept = |s: &Stack| (s.rules.kept(older), s.rules.kept(newer));
    s.wait("the rules to be with b-newer", 15, || async {
        kept(&s) == (0, 4)
    })
    .await;

    s.writer.set_ignored(&b.path, true, 1).await.unwrap();
    s.tracker
        .on_control(Control::Ignored(b.id.clone()))
        .await
        .unwrap();
    s.wait("an ignored project to free its share", 15, || async {
        kept(&s) == (4, 0)
    })
    .await;
    s.writer.set_ignored(&b.path, false, 2).await.unwrap();
    s.tracker
        .on_control(Control::Unignored(b.id.clone()))
        .await
        .unwrap();
    s.wait("the more recent project to take it back", 15, || async {
        kept(&s) == (0, 4)
    })
    .await;
    s.wait_watched(&b.id).await;

    fs::remove_dir_all(newer).unwrap();
    s.wait("b-newer missing", 15, || async {
        s.by_path(newer).await.is_some_and(|t| t.missing)
    })
    .await;
    s.wait("a missing project to free its share", 15, || async {
        kept(&s) == (4, 0)
    })
    .await;
    assert_eq!(s.rules.total(), 4);
    s.stop().await;
}

/// v0.1.1 review M1, end to end: a directory with its own `.gitignore` moved into a watched
/// project. The walk of the new directory compiles nothing; the project is walked again, and
/// that walk reads the new file within the limit across projects. From then on its rules
/// apply to the events in the new directory. (Before, they applied only after the project's
/// next full walk, whenever that came.)
#[tokio::test]
async fn ignore_files_in_a_directory_moved_into_a_project_apply_after_a_rewalk() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let p = e.home.join("dev/p");
    marker(&p, "# p");
    fs::create_dir(p.join(".git")).unwrap();
    let staging = e.home.join(".staging/vendor");
    fs::create_dir_all(staging.join("src")).unwrap();
    fs::write(staging.join(".gitignore"), "*.o\n").unwrap();
    fs::write(staging.join("src/lib.c"), "c").unwrap();
    let Some(s) = Stack::start(&e.home, &e.data, now_clock()).await else {
        return;
    };
    let t = s.wait_registered(&p).await;
    s.wait_watched(&t.id).await;
    assert_eq!(s.rules.kept(&p), 0);

    fs::rename(&staging, p.join("vendor")).unwrap();
    s.wait(
        "the project walked again with the new rules",
        15,
        || async { s.rules.kept(&p) == 1 },
    )
    .await;
    s.wait("the new directory watched", 15, || async {
        s.monitor
            .of(&t.id)
            .is_some_and(|m| m.0 == Monitoring::Watched)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await; // the move's own activity lands
    s.clock.advance(100);
    fs::write(p.join("vendor/src/lib.o"), "object").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let row = s.row(&t.id).await;
    assert_ne!(
        row.activity_path.as_deref(),
        Some("vendor/src/lib.o"),
        "a file the new rules ignore is not activity: {row:?}"
    );
    // Control: a file they do not ignore, in the same directory, is.
    fs::write(p.join("vendor/src/lib.h"), "header").unwrap();
    s.wait("activity in the new directory", 10, || async {
        s.row(&t.id).await.activity_path.as_deref() == Some("vendor/src/lib.h")
    })
    .await;
    s.stop().await;
}

#[tokio::test]
async fn moves_while_stopped_are_recognised_and_missing_projects_are_purged() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let plain = e.home.join("a/plain");
    marker(&plain, "# unique plain content");
    let gone = e.home.join("a/gone");
    marker(&gone, "# will disappear");
    let with_git = e.home.join("a/repo");
    if has_git() {
        marker(&with_git, "# repo");
        git(&with_git, &e.home, &["init", "-q", "-b", "main"]);
        git(&with_git, &e.home, &["add", "."]);
        git(&with_git, &e.home, &["commit", "-q", "-m", "x"]);
        git(
            &with_git,
            &e.home,
            &[
                "remote",
                "add",
                "origin",
                "https://u:secret@example.invalid/r.git",
            ],
        );
    }
    let clock = now_clock();
    let Some(s) = Stack::start(&e.home, &e.data, clock.clone()).await else {
        return;
    };
    let p = s.wait_registered(&plain).await;
    let g = s.wait_registered(&gone).await;
    let repo = if has_git() {
        let t = s.wait_registered(&with_git).await;
        s.wait("git cached", 15, || async {
            s.row(&t.id).await.git.is_some()
        })
        .await;
        assert_eq!(
            s.row(&t.id).await.git.unwrap().remote_url.as_deref(),
            Some("https://example.invalid/r.git"),
            "stored without credentials"
        );
        Some(t)
    } else {
        None
    };
    s.stop().await;

    // While ccwm is not running: move two projects, delete one.
    let plain2 = e.home.join("b/plain-moved");
    fs::create_dir_all(e.home.join("b")).unwrap();
    fs::rename(&plain, &plain2).unwrap();
    let repo2 = e.home.join("b/repo-moved");
    if has_git() {
        fs::rename(&with_git, &repo2).unwrap();
    }
    fs::remove_dir_all(&gone).unwrap();

    let Some(s) = Stack::start(&e.home, &e.data, clock.clone()).await else {
        return;
    };
    // The new path is registered first, then merged into the missing project's id.
    s.wait("plain move recognised", 15, || async {
        s.by_path(&plain2).await.is_some_and(|t| t.id == p.id)
    })
    .await;
    if let Some(t) = repo {
        s.wait("repository move recognised", 15, || async {
            s.by_path(&repo2).await.is_some_and(|x| x.id == t.id)
        })
        .await;
    }
    s.wait("one row per project", 5, || async {
        s.tracked().await.len() == if has_git() { 3 } else { 2 }
    })
    .await;
    s.wait("gone is missing", 10, || async {
        s.by_path(&gone).await.is_some_and(|t| t.missing)
    })
    .await;
    assert!(
        s.by_path(&plain).await.is_none(),
        "no stale row at the old path"
    );

    // After the retention period the missing project is purged at the next reconciliation.
    s.clock.advance(RETENTION + 1);
    s.tracker.request_refresh();
    s.wait("purged", 15, || async {
        !s.tracked().await.iter().any(|t| t.id == g.id)
    })
    .await;
    s.stop().await;
}

// ---- M3: sessions as the primary discovery source -------------------------------------------

impl Stack {
    async fn sessions(&self) -> Vec<queries::SessionState> {
        self.reader.with(queries::session_states).await.unwrap()
    }

    async fn session(&self, id: &str) -> Option<queries::SessionState> {
        self.sessions().await.into_iter().find(|s| s.id == id)
    }

    async fn wait_scans(&self, n: u64) {
        self.wait(&format!("{n} reconciliations"), 20, || async {
            self.status.snapshot().scans_finished >= n
        })
        .await;
    }
}

fn session_line(id: &str, ts: &str, cwd: &Path, text: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type": "user", "sessionId": id, "timestamp": ts, "cwd": cwd,
                           "promptSource": "typed", "message": {"role": "user", "content": text}})
    )
}

/// The synthetic corpus: projects from session cwds (also one without `CLAUDE.md`), the first
/// cwd resolved upward, home and vanished cwds unassigned, subagent files ignored; then live:
/// a new session in a new directory registers its project, an append updates the aggregates, a
/// deleted session file leaves the index while its project stays. No prompt text is stored.
#[tokio::test]
async fn sessions_register_projects_live_and_follow_appends_and_deletions() {
    let _g = inotify_lock().lock().await;
    let t = common::tempdir();
    let env = synth::generate(&t.path().join("e"), 0).unwrap();
    let home = fs::canonicalize(&env.home).unwrap();
    let claude = fs::canonicalize(&env.claude_dir).unwrap();
    let data = t.path().join("data");
    fs::create_dir(&data).unwrap();
    let Some(s) = Stack::start_with(
        &home,
        &data,
        now_clock(),
        Opts {
            full_scan: false,
            claude_dir: Some(claude.clone()),
            ..Opts::default()
        },
    )
    .await
    else {
        return;
    };
    s.wait_scans(1).await;
    let so = s.wait_registered(&home.join("dev/session-only")).await;
    assert_eq!(
        s.row(&so.id).await.sources,
        ["session"],
        "found from its session only"
    );
    assert_eq!(s.row(&so.id).await.sessions.count, 1);
    let alpha = s.by_path(&home.join("dev/alpha")).await.unwrap();
    let a = s.row(&alpha.id).await;
    assert_eq!(a.sources, ["marker", "session"]);
    assert_eq!(a.sessions.count, 2);
    assert_eq!(
        a.sessions.latest_title.as_deref(),
        Some("Alpha tests, continued"),
        "the most recent session's title"
    );
    let inner = s
        .by_path(&home.join("dev/beta/packages/inner"))
        .await
        .unwrap();
    assert_eq!(
        s.row(&inner.id).await.sessions.count,
        1,
        "cwd …/inner/src resolved upward"
    );
    assert!(
        s.by_path(&home.join("dev/beta/packages/inner/src"))
            .await
            .is_none()
            && s.by_path(&home.join("dev/session-only/src"))
                .await
                .is_none()
            && s.by_path(&home).await.is_none(),
        "neither the cwd itself nor home is registered"
    );

    let all = s.sessions().await;
    assert_eq!(
        all.len(),
        7,
        "top-level files only (the subagent transcript is skipped)"
    );
    let a1 = s
        .session("11111111-2222-4333-8444-555555555555")
        .await
        .unwrap();
    assert_eq!(
        a1.aggregate.continued_in.as_deref(),
        Some("22222222-3333-4444-8555-666666666666")
    );
    assert_eq!(
        a1.aggregate.title.as_deref(),
        Some("Alpha config parser and tests")
    );
    assert_eq!(
        a1.aggregate.started_at,
        Some(1_795_165_199),
        "minimum, not the first line"
    );
    let a2 = s
        .session("22222222-3333-4444-8555-666666666666")
        .await
        .unwrap();
    assert_eq!(
        a2.aggregate.derived_from,
        ["11111111-2222-4333-8444-555555555555"]
    );
    assert_eq!(
        a2.aggregate.first_cwd.as_deref(),
        home.join("dev/alpha").to_str()
    );
    assert_eq!(
        a2.aggregate.last_cwd.as_deref(),
        home.join("dev/alpha/src").to_str()
    );
    let edge = s
        .session("66666666-7777-4888-8999-aaaaaaaaaaaa")
        .await
        .unwrap();
    let c = edge.aggregate.counts;
    assert_eq!((c.malformed, c.unknown, c.foreign), (1, 2, 1));
    assert!(!edge.aggregate.is_sidechain);
    let st = s.status.snapshot().sessions;
    assert_eq!(st.state, "ok");
    assert_eq!((st.files, st.indexed), (7, 7));
    assert_eq!(st.unassigned.get("home"), Some(&1));
    assert_eq!(st.unassigned.get("nonexistent"), Some(&1));
    assert!(
        st.skipped_entries >= 3,
        "subagent dir, memory, aliases: {st:?}"
    );

    // Live: a new session in a new project directory.
    let live = home.join("dev/live-proj");
    fs::create_dir_all(live.join(".git")).unwrap();
    let new_id = "abcdef01-2345-4678-89ab-cdef01234567";
    let new_dir = claude.join("projects/-synthetic-dev-live-proj");
    fs::create_dir(&new_dir).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let file = new_dir.join(format!("{new_id}.jsonl"));
    fs::write(
        &file,
        session_line(
            new_id,
            "2026-11-24T10:00:00.000Z",
            &live,
            "SYNTHETIC-LIVE-PROMPT",
        ),
    )
    .unwrap();
    let lp = s.wait_registered(&live).await;
    assert_eq!(s.row(&lp.id).await.sources, ["session"]);

    // Live: an append is parsed from the checkpoint.
    let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
    use std::io::Write;
    f.write_all(
        session_line(
            new_id,
            "2026-11-24T12:00:00.000Z",
            &live,
            "SYNTHETIC-LIVE-2",
        )
        .as_bytes(),
    )
    .unwrap();
    s.wait("append parsed", 10, || async {
        s.session(new_id)
            .await
            .is_some_and(|x| x.aggregate.last_activity_at == Some(1_795_521_600))
    })
    .await;
    let cp = s.session(new_id).await.unwrap().checkpoint;
    assert_eq!(cp.offset, fs::metadata(&file).unwrap().len());

    // A deleted session file leaves the index; its project stays.
    fs::remove_file(claude.join(
        "projects/-synthetic-dev-session-only-src/33333333-4444-4555-8666-777777777777.jsonl",
    ))
    .unwrap();
    s.wait("session forgotten", 10, || async {
        s.session("33333333-4444-4555-8666-777777777777")
            .await
            .is_none()
    })
    .await;
    let kept = s.by_path(&home.join("dev/session-only")).await.unwrap();
    assert!(
        !kept.missing,
        "projects persist after their sessions are gone"
    );
    assert_eq!(s.row(&kept.id).await.sessions.count, 0);

    // Not one byte of prompt text, tool output or account data in the database.
    s.writer.flush().await.unwrap();
    let mut db = Vec::new();
    for suffix in ["t.db", "t.db-wal"] {
        db.extend(fs::read(data.join(suffix)).unwrap_or_default());
    }
    for canary in [
        "SYNTHETIC first prompt",
        "SYNTHETIC last prompt in alpha",
        "SYNTHETIC-LIVE-PROMPT",
        "SYNTHETIC tool output",
        "SYNTHETIC queued text",
        "SYNTHETIC-CANARY-API-BLOB",
        "SYNTHETIC-CANARY-ACCOUNT",
        "SYNTHETIC assistant reply",
        "SYNTHETIC attachment body",
        "SYNTHETIC wire input",
    ] {
        assert!(
            !db.windows(canary.len()).any(|w| w == canary.as_bytes()),
            "{canary} stored"
        );
    }
    s.stop().await;
}

/// After the first launch's full marker scan, later reconciliations walk only the development
/// roots (parents of session-discovered projects); "scan entire home" restores full scans.
/// Projects persist when their marker is deleted.
#[tokio::test]
async fn after_the_first_full_scan_only_development_roots_are_walked() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let claude = e.home.join(".claude");
    let app = e.home.join("dev/app");
    fs::create_dir_all(app.join(".git")).unwrap();
    let enc = claude.join("projects/-dev-app");
    fs::create_dir_all(&enc).unwrap();
    let sid = "0a0a0a0a-1b1b-4c2c-8d3d-4e4e4e4e4e4e";
    fs::write(
        enc.join(format!("{sid}.jsonl")),
        session_line(sid, "2026-11-24T09:00:00.000Z", &app, "x"),
    )
    .unwrap();
    let old = e.home.join("far/old");
    marker(&old, "# old");
    let opts = |full| Opts {
        full_scan: full,
        claude_dir: Some(claude.clone()),
        ..Opts::default()
    };
    let clock = now_clock();
    let Some(s) = Stack::start_with(&e.home, &e.data, clock.clone(), opts(false)).await else {
        return;
    };
    s.wait_scans(1).await;
    s.wait_registered(&app).await;
    s.wait_registered(&old).await;
    assert_eq!(
        s.status.snapshot().scope,
        "full",
        "the first launch walks everything"
    );
    s.stop().await;

    // While stopped: one marker project next to the session project, one far away.
    let sibling = e.home.join("dev/sibling");
    marker(&sibling, "# sibling");
    let far = e.home.join("far/new");
    marker(&far, "# new");
    fs::remove_file(old.join("CLAUDE.md")).unwrap();

    let Some(s) = Stack::start_with(&e.home, &e.data, clock.clone(), opts(false)).await else {
        return;
    };
    s.wait_scans(1).await;
    let st = s.status.snapshot();
    assert_eq!(st.scope, "dev_roots");
    assert_eq!(st.dev_roots, ["~/dev"]);
    s.wait_registered(&sibling).await;
    assert!(
        s.by_path(&far).await.is_none(),
        "outside the development roots"
    );
    let o = s.by_path(&old).await.unwrap();
    assert!(!o.missing, "a project persists when its marker is deleted");
    s.stop().await;

    let Some(s) = Stack::start_with(&e.home, &e.data, clock, opts(true)).await else {
        return;
    };
    s.wait_scans(1).await;
    assert_eq!(s.status.snapshot().scope, "full");
    s.wait_registered(&far).await;
    s.stop().await;
}

/// M3.1 through the real ingest: a session in a container folder (`~/dev`, no Git, no marker)
/// registers nothing, before and after the projects below it are known (M3 review M4); a session
/// in a nested marker folder without Git (`monorepo/services/api`) belongs to the monorepo on the
/// first launch already; a session in an excluded folder is read only up to its first cwd; and a
/// session file copied into a second directory is indexed once (M3 review L4).
#[tokio::test]
async fn containers_nested_markers_excluded_folders_and_duplicates_in_the_ingest() {
    let _g = inotify_lock().lock().await;
    let e = env();
    let h = &e.home;
    let claude = h.join(".claude");
    marker(&h.join("dev/app-a"), "# a");
    marker(&h.join("dev/app-b"), "# b");
    let mono = h.join("dev/monorepo");
    fs::create_dir_all(mono.join(".git")).unwrap();
    marker(&mono, "# mono");
    marker(&mono.join("services/api"), "# api");
    let observer = h.join(".tool/observer-sessions");
    fs::create_dir_all(&observer).unwrap();
    let session = |dir: &str, id: &str, cwd: &Path, extra: usize| {
        let enc = claude.join("projects").join(dir);
        fs::create_dir_all(&enc).unwrap();
        let mut body = session_line(id, "2026-11-24T09:00:00.000Z", cwd, "x");
        for i in 0..extra {
            body.push_str(&session_line(
                id,
                &format!("2026-11-24T10:{:02}:00.000Z", i % 60),
                cwd,
                "SYNTHETIC-NEVER-READ",
            ));
        }
        fs::write(enc.join(format!("{id}.jsonl")), body).unwrap();
        enc.join(format!("{id}.jsonl"))
    };
    let dev_sid = "d0d0d0d0-0000-4000-8000-000000000001";
    let api_sid = "d0d0d0d0-0000-4000-8000-000000000002";
    let obs_sid = "d0d0d0d0-0000-4000-8000-000000000003";
    session("-dev", dev_sid, &h.join("dev"), 0);
    session(
        "-dev-monorepo-services-api",
        api_sid,
        &mono.join("services/api"),
        0,
    );
    let obs_file = session("-tool-observer", obs_sid, &observer, 50);
    // The same file copied into a second directory (and an upper-case copy: not a session).
    let copy = claude.join("projects/-dev-monorepo-copy");
    fs::create_dir_all(&copy).unwrap();
    fs::copy(
        claude.join(format!(
            "projects/-dev-monorepo-services-api/{api_sid}.jsonl"
        )),
        copy.join(format!("{api_sid}.jsonl")),
    )
    .unwrap();
    fs::copy(
        copy.join(format!("{api_sid}.jsonl")),
        copy.join(format!("{}.jsonl", api_sid.to_uppercase())),
    )
    .unwrap();
    let opts = Opts {
        full_scan: false,
        claude_dir: Some(claude.clone()),
        ..Opts::default()
    };
    let clock = now_clock();
    let Some(s) = Stack::start_with(h, &e.data, clock.clone(), opts.clone()).await else {
        return;
    };
    s.wait_scans(1).await;
    // Umbrella first: the markers below ~/dev were only on disk when the session was resolved.
    s.wait_registered(&h.join("dev/app-a")).await;
    s.wait_registered(&h.join("dev/app-b")).await;
    assert!(
        s.by_path(&h.join("dev")).await.is_none(),
        "~/dev is no project"
    );
    let dev = s.session(dev_sid).await.unwrap();
    assert_eq!(
        (dev.project_id.as_deref(), dev.unassigned.as_deref()),
        (None, Some("container"))
    );
    // The nested marker folder belongs to the monorepo.
    let m = s.wait_registered(&mono).await;
    assert!(s.by_path(&mono.join("services/api")).await.is_none());
    assert_eq!(
        s.session(api_sid).await.unwrap().project_id,
        Some(m.id.clone())
    );
    // Excluded: read up to its first cwd only.
    let obs = s.session(obs_sid).await.unwrap();
    assert_eq!(obs.unassigned.as_deref(), Some("excluded"));
    assert!(obs.checkpoint.partial);
    assert_eq!(obs.aggregate.counts.lines, 1, "nothing after the first cwd");
    assert!(obs.checkpoint.offset < fs::metadata(&obs_file).unwrap().len());
    // One file per id; the upper-case copy is not a session at all.
    let st = s.status.snapshot().sessions;
    assert_eq!(st.duplicate_ids, 1, "{st:?}");
    assert_eq!(st.indexed, 3);
    assert_eq!(st.unassigned.get("container"), Some(&1));
    assert_eq!(st.unassigned.get("excluded"), Some(&1));
    assert!(
        st.unassigned_folders
            .iter()
            .any(|f| f.reason == "container" && f.folder.as_deref() == Some("~/dev")),
        "{st:?}"
    );
    s.stop().await;

    // Projects first: they are registered now; the ~/dev session is resolved again.
    let Some(s) = Stack::start_with(h, &e.data, clock, opts).await else {
        return;
    };
    s.wait_scans(1).await;
    assert!(s.by_path(&h.join("dev")).await.is_none());
    assert_eq!(
        s.session(dev_sid).await.unwrap().unassigned.as_deref(),
        Some("container")
    );
    let obs = s.session(obs_sid).await.unwrap();
    assert_eq!(obs.aggregate.counts.lines, 1, "still not read further");
    s.stop().await;
}
