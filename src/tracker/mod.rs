//! Keeps the project list and its activity, Git, session and monitoring state current
//! (REQUIREMENTS.md §4.5, §5, §6, §7): the reconciliation loop, the handling of the monitor's
//! [`Signal`]s, the Git refresh queue and the session ingest ([`sessions`]). The only component
//! that combines discovery, the tree walk, Git, sessions and the watch engine; the transports
//! reach it only through [`Control`] messages from the service.

mod sessions;

use crate::clock::Clock;
use crate::db::queries::{self, Tracked};
use crate::db::reader::Reader;
use crate::db::writer::{Activity, ActivityKind, ProjectUpsert, Source, Upserted, Writer};
use crate::discovery::exclusions::Exclusions;
use crate::discovery::status::SharedStatus;
use crate::discovery::walk::{scan_scope, scan_subtree, Candidate, ScanOptions, Scope, Subtree};
use crate::error::Result;
use crate::events::Notifier;
use crate::git::Git;
use crate::watch::tree::{self, Tree, TreeOptions};
use crate::watch::{Cmd, SharedMonitor, Signal, WatchProject};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch, Notify, Semaphore};

/// Requests from the service layer (HTTP and Unix-socket transports).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Coalesced reconciliation (`POST /refresh`, `ccwm scan`).
    Refresh,
    Ignored(String),
    Unignored(String),
    /// v0.2: an open session of the activity indicator opened or moved: resolve its project.
    ResolveSessions,
}

#[derive(Clone)]
pub struct Settings {
    pub scan: ScanOptions,
    /// The daemon's user: only a `.git` it owns makes a Git work tree (as for Git itself).
    pub uid: u32,
    /// Initial values of the settings that can change while running ([`Live`]).
    pub interval: Duration,
    pub retention_secs: i64,
    pub events_per_project: u32,
    /// Walk every root at every reconciliation ("Scan entire home"); otherwise only the first
    /// reconciliation ever walks everything, later ones only the development roots (§4.5).
    pub full_scan: bool,
    /// The session integration; `None` disables it (tests of the M2 machinery).
    pub sessions: Option<SessionSettings>,
    /// The ignore rules the projects keep (the limit across projects, reuse between walks); the
    /// monitor's settings hold the same one.
    pub rules: Arc<tree::RuleStore>,
}

#[derive(Clone)]
pub struct SessionSettings {
    /// Claude Code's config directory (canonical); sessions are under `projects/`.
    pub config_dir: PathBuf,
    /// Temporary directories (see [`crate::discovery::resolve::temp_dirs`]).
    pub temp_dirs: Vec<PathBuf>,
    /// The `claude` CLI check, refreshed at each reconciliation.
    pub claude: Option<Arc<crate::claude::cli::Verifier>>,
}

/// Settings `PUT /settings` changes without a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Live {
    pub interval: Duration,
    pub retention_secs: i64,
    pub full_scan: bool,
}

/// Development roots are walked this many levels deep (configured roots and home: one level).
pub const DEV_ROOT_DEPTH: usize = 3;
/// `meta` key: the first full marker scan has completed.
const FULL_SCAN_DONE: &str = "full_scan_done_at";

/// Longest wait between failed reconciliations (exponential back-off from `interval`).
const MAX_BACKOFF: Duration = Duration::from_secs(3600);

pub struct Tracker {
    writer: Arc<Writer>,
    reader: Reader,
    clock: Arc<dyn Clock>,
    notifier: Notifier,
    status: SharedStatus,
    monitor: mpsc::Sender<Cmd>,
    monitor_state: SharedMonitor,
    pub git: Arc<GitQueue>,
    settings: Settings,
    refresh: Notify,
    /// `(a reconciliation is running, reconciliations finished)`, changed together.
    progress: Mutex<(bool, u64)>,
    rescan_all: AtomicBool,
    cancel: Arc<AtomicBool>,
    live: Mutex<Live>,
    /// Session ingests never overlap (reconciliation and live session events).
    session_lock: tokio::sync::Mutex<()>,
    /// v0.2: the activity indicator, set once by the daemon ([`Self::set_presence`]).
    presence: std::sync::OnceLock<Arc<crate::presence::Presence>>,
    /// v0.3: a change of Claude Code's session registry was signalled ([`Self::run_registry`]).
    /// One stored permit: changes during a read make exactly one more read.
    registry_wake: Notify,
}

impl Tracker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        writer: Arc<Writer>,
        reader: Reader,
        clock: Arc<dyn Clock>,
        notifier: Notifier,
        status: SharedStatus,
        git: Arc<Git>,
        monitor: mpsc::Sender<Cmd>,
        monitor_state: SharedMonitor,
        settings: Settings,
    ) -> Arc<Self> {
        let queue = Arc::new(GitQueue {
            git,
            slots: Arc::new(Semaphore::new(crate::git::MAX_CONCURRENT)),
            state: Mutex::new(HashMap::new()),
            writer: Arc::clone(&writer),
            reader: reader.clone(),
            clock: Arc::clone(&clock),
            notifier: notifier.clone(),
        });
        let live = Live {
            interval: settings.interval,
            retention_secs: settings.retention_secs,
            full_scan: settings.full_scan,
        };
        Arc::new(Self {
            writer,
            reader,
            clock,
            notifier,
            status,
            monitor,
            monitor_state,
            git: queue,
            settings,
            refresh: Notify::new(),
            progress: Mutex::new((false, 0)),
            rescan_all: AtomicBool::new(false),
            cancel: Arc::new(AtomicBool::new(false)),
            live: Mutex::new(live),
            session_lock: tokio::sync::Mutex::new(()),
            presence: std::sync::OnceLock::new(),
            registry_wake: Notify::new(),
        })
    }

    /// The activity indicator whose open sessions the tracker resolves to projects and to which
    /// it hands the ends of a turn read from session files (REQUIREMENTS.md §21.2a, §21.6).
    pub fn set_presence(&self, presence: Arc<crate::presence::Presence>) {
        let _ = self.presence.set(presence);
    }

    /// Resolve every open session's first cwd to a registered project with the rules of §4.4
    /// (the code session ingest uses), or say why there is none (O14). Hook events never
    /// register a project: a root that is not registered yet waits for its session file.
    pub(crate) async fn resolve_open_sessions(self: &Arc<Self>) -> Result<()> {
        let (Some(presence), Some(cfg)) = (self.presence.get(), self.settings.sessions.clone())
        else {
            return Ok(());
        };
        // The sequence number is taken before the projects are read: a resolution that started
        // later (and so read the projects later) wins over this one (v0.2 review L8).
        let (seq, wanted) = presence.cwds();
        if wanted.is_empty() {
            return Ok(());
        }
        let tracked = self.tracked().await?;
        let ctx = self.resolve_context(&cfg, &tracked);
        let by_path: HashMap<String, String> = tracked
            .into_iter()
            .filter(|t| !t.missing)
            .map(|t| (t.path, t.id))
            .collect();
        let results: Vec<(
            crate::presence::proc::Identity,
            std::result::Result<String, &'static str>,
        )> = tokio::task::spawn_blocking(move || {
            wanted
                .into_iter()
                .map(|(key, cwd)| {
                    let r: std::result::Result<String, &'static str> = match ctx.resolve(Some(&cwd))
                    {
                        Ok(root) => root
                            .to_str()
                            .and_then(|r| by_path.get(r).cloned())
                            .ok_or(crate::presence::store::NOT_REGISTERED),
                        Err(u) => Err(u.as_str()),
                    };
                    (key, r)
                })
                .collect()
        })
        .await
        .map_err(|e| crate::error::Error::new(format!("session resolution failed: {e}")))?;
        presence.assign(seq, results);
        Ok(())
    }

    // ---- the session registry (v0.3, REQUIREMENTS.md §22.7) ----------------------------------

    /// Ask the monitor to watch Claude Code's session registry. The daemon calls it before the
    /// monitor runs, so the watch comes first in the budget; [`Self::run_registry`] asks again
    /// while the directory exists without a watch.
    pub async fn watch_registry(&self) {
        if let Some(cfg) = &self.settings.sessions {
            let dir = cfg.config_dir.join(crate::claude::registry::DIR);
            let _ = self.monitor.send(Cmd::WatchRegistry(dir)).await;
        }
    }

    /// Read the registry when the monitor signals a change ([`Signal::Registry`]), and every
    /// [`SWEEP_INTERVAL`](crate::presence::SWEEP_INTERVAL) together with the presence sweep (the
    /// only intake without a watch; one timer for both), until `stop`. A task of its own: a read
    /// never waits behind a walk in the signal queue.
    pub async fn run_registry(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(crate::presence::SWEEP_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let sweep = tokio::select! {
                biased;
                () = crate::events::until_stopped(&mut stop) => break,
                () = self.registry_wake.notified() => false,
                _ = tick.tick() => true,
            };
            if let Err(e) = self.read_registry(sweep).await {
                tracing::warn!(error = %e, "reading Claude Code's session registry failed");
            }
        }
    }

    /// One read of the registry on a blocking thread (with `sweep`, after the presence sweep);
    /// new processes get their projects, and a directory that exists without a watch (it
    /// appeared after the start, was created again, or a limit refused it) is asked for one.
    async fn read_registry(self: &Arc<Self>, sweep: bool) -> Result<()> {
        let Some(presence) = self.presence.get() else {
            return Ok(());
        };
        let p = Arc::clone(presence);
        let resolve = tokio::task::spawn_blocking(move || {
            if sweep {
                p.sweep_and_read_registry()
            } else {
                p.refresh_registry()
            }
        })
        .await
        .map_err(|e| crate::error::Error::new(format!("registry read failed: {e}")))?;
        if resolve {
            self.resolve_open_sessions().await?;
        }
        if presence.registry_status().state == Some("recognized")
            && !self.monitor_state.registry_watched()
        {
            self.watch_registry().await;
        }
        Ok(())
    }

    pub fn live(&self) -> Live {
        self.live.lock().map(|l| *l).unwrap_or(Live {
            interval: self.settings.interval,
            retention_secs: self.settings.retention_secs,
            full_scan: self.settings.full_scan,
        })
    }

    /// Apply changed live settings; a new interval takes effect after the current wait.
    pub fn set_live(&self, live: Live) {
        if let Ok(mut l) = self.live.lock() {
            *l = live;
        }
        self.refresh.notify_one();
    }

    /// Ask for a reconciliation soon; requests during a scan coalesce into one more scan.
    /// Returns the value of `scans_finished` at which the requested scan has finished.
    pub fn request_refresh(&self) -> u64 {
        let target = self
            .progress
            .lock()
            .map(|p| p.1 + if p.0 { 2 } else { 1 })
            .unwrap_or(u64::MAX);
        self.refresh.notify_one();
        target
    }

    fn set_reconciling(&self, running: bool) {
        if let Ok(mut p) = self.progress.lock() {
            p.0 = running;
            if !running {
                p.1 += 1;
                let n = p.1;
                self.status.update(|s| s.scans_finished = n);
            }
        }
    }

    /// Stop a running scan (shutdown). Send the stop to [`run_reconciler`](Self::run_reconciler)
    /// **before** this: it wakes the reconciler, which otherwise starts another reconciliation.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.refresh.notify_one();
    }

    // ---- reconciliation loop ----------------------------------------------------------------

    /// Reconcile at startup, then every `interval` or on request, never overlapping; back off on
    /// errors.
    pub async fn run_reconciler(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        let mut first = true;
        let mut delay = self.live().interval;
        loop {
            if *stop.borrow() {
                break;
            }
            self.set_reconciling(true);
            let outcome = self.reconcile(first).await;
            self.set_reconciling(false);
            match outcome {
                Ok(()) => {
                    first = false;
                    delay = self.live().interval;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "reconciliation failed; backing off");
                    delay = (delay * 2).min(MAX_BACKOFF);
                }
            }
            let next = self.clock.now() + i64::try_from(delay.as_secs()).unwrap_or(i64::MAX);
            self.status.update(|s| s.next_scan_at = Some(next));
            self.notifier.status();
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = self.refresh.notified() => {}
                () = crate::events::until_stopped(&mut stop) => break,
            }
        }
    }

    async fn reconcile(self: &Arc<Self>, first: bool) -> Result<()> {
        let rescan_all = self.rescan_all.swap(false, Ordering::Relaxed);
        self.check_claude().await;
        // Before anything resolves against the registered projects (sessions, nested markers).
        self.drop_disallowed().await?;
        // Sessions first (the primary source): they also decide the development roots.
        let mut rows = self.ingest_sessions(None).await?;
        let full = self.live().full_scan || !self.full_scan_done().await?;
        let (summary, scanned) = self.scan_markers(full).await?;
        if summary.cancelled {
            return Ok(());
        }
        if full {
            let _ = self
                .writer
                .set_meta(FULL_SCAN_DONE, &self.clock.now().to_string())
                .await;
        }
        rows.extend(scanned);
        let now = self.clock.now();
        let tracked = self.tracked().await?;

        // Missing: a present project whose directory is gone, unless its root is unavailable (an
        // unmounted disk must not make all its projects missing). Projects persist otherwise,
        // even when their marker or their session files are deleted (§4.5).
        let failed: Vec<PathBuf> = self
            .status
            .snapshot()
            .roots
            .iter()
            .filter(|r| r.state != "ok")
            .map(|r| std::fs::canonicalize(&r.path).unwrap_or_else(|_| PathBuf::from(&r.path)))
            .collect();
        let unavailable = |t: &Tracked| failed.iter().any(|f| Path::new(&t.path).starts_with(f));
        let lost: Vec<String> = tracked
            .iter()
            .filter(|t| !t.missing && !is_dir(&t.path) && !unavailable(t))
            .map(|t| t.id.clone())
            .collect();
        for id in self.writer.mark_missing(lost, now).await? {
            self.unwatch(&id).await;
            self.notifier.project(&id);
        }
        // Revived: a missing project whose directory is back.
        let back: Vec<String> = tracked
            .iter()
            .filter(|t| t.missing && is_dir(&t.path))
            .map(|t| t.id.clone())
            .collect();
        for id in self.writer.revive(back, now).await? {
            self.notifier.project(&id);
            rows.push(Upserted {
                id,
                canonical_path: String::new(),
                inserted: false,
                revived: true,
            });
        }

        // New and revived projects: walk, Git, move matching, watches.
        let mut seen = HashSet::new();
        let fresh: Vec<&Upserted> = rows
            .iter()
            .filter(|r| (r.inserted || r.revived) && seen.insert(r.id.clone()))
            .collect();
        if first {
            self.plan_all(&fresh).await?;
        } else {
            for row in fresh {
                self.enroll(&row.id, row.inserted).await?;
            }
            self.refresh_polled(rescan_all).await?;
        }
        self.forget_departed().await?;
        self.rebalance_rules().await?;

        let retention = now - self.live().retention_secs;
        for id in self.writer.purge_missing(retention).await? {
            self.notifier.removed(&id);
        }
        if self
            .writer
            .set_meta("last_scan_ok_at", &now.to_string())
            .await
            .is_ok()
        {
            self.status.update(|s| s.last_success_at = Some(now));
        }
        if rescan_all {
            let _ = self.monitor.send(Cmd::OverflowRecovered).await;
        }
        // Projects came, went or moved: the open sessions' projects are resolved again.
        self.resolve_open_sessions().await?;
        tracing::info!(
            dirs = summary.dirs_visited,
            projects = summary.projects_found,
            full,
            "reconciliation finished"
        );
        Ok(())
    }

    /// v0.2.2 (§4.5): a registered project whose folder can no longer be a project root — a user
    /// directory itself (`~/Downloads`), or in or below a folder the exclusions now prune (a
    /// pattern added since it was found) — is removed from ccwm's database, present or missing,
    /// like Forget: nothing on disk is touched, its sessions are resolved again (and stay
    /// unassigned for that reason). Logged once per project (it is gone afterwards), by name and
    /// reason, never by path.
    async fn drop_disallowed(&self) -> Result<()> {
        let s = &self.settings.scan;
        let home = std::fs::canonicalize(&s.home).unwrap_or_else(|_| s.home.clone());
        let roots = self.root_exclusions();
        let doomed: Vec<(Tracked, crate::discovery::resolve::Unassigned)> = self
            .tracked()
            .await?
            .into_iter()
            .filter_map(|t| {
                crate::discovery::resolve::no_longer_a_root(
                    Path::new(&t.path),
                    &home,
                    &s.user_dirs,
                    &roots,
                )
                .map(|why| (t, why))
            })
            .collect();
        if doomed.is_empty() {
            return Ok(());
        }
        let dropped = self
            .writer
            .drop_projects(doomed.iter().map(|(t, _)| t.id.clone()).collect())
            .await?;
        for (t, why) in doomed.iter().filter(|(t, _)| dropped.contains(&t.id)) {
            let name = Path::new(&t.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            tracing::info!(
                project = %name,
                reason = why.as_str(),
                "a project whose folder can no longer be a project root was removed from ccwm"
            );
            self.unwatch(&t.id).await;
            self.notifier.removed(&t.id);
        }
        Ok(())
    }

    async fn full_scan_done(&self) -> Result<bool> {
        Ok(self
            .reader
            .with(|c| queries::get_meta(c, FULL_SCAN_DONE))
            .await?
            .is_some())
    }

    /// Present projects that can be the outer project of the nested rule in a marker scan:
    /// those with a Git work tree or a `CLAUDE.md` at their root. A session-only project (e.g.
    /// `~/dev` from an older ccwm) never makes the markers below it nested (M3 review, M4).
    /// Metadata only (`lstat` of two names per project).
    fn nesting_projects(tracked: &[Tracked]) -> Vec<&Tracked> {
        tracked
            .iter()
            .filter(|t| !t.missing && crate::discovery::resolve::is_anchored(Path::new(&t.path)))
            .collect()
    }

    fn known_paths(tracked: &[Tracked]) -> HashSet<String> {
        Self::nesting_projects(tracked)
            .into_iter()
            .map(|t| t.path.clone())
            .collect()
    }

    /// A nesting project strictly contains `dir`.
    fn inside_project(tracked: &[Tracked], dir: &Path) -> bool {
        Self::nesting_projects(tracked)
            .iter()
            .any(|t| dir.starts_with(&t.path) && dir != Path::new(&t.path))
    }

    /// Canonical configured roots with their exclusion rules.
    fn root_exclusions(&self) -> Vec<(PathBuf, Exclusions)> {
        let s = &self.settings.scan;
        s.roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .filter_map(|r| {
                Exclusions::new(&r, &s.home, &s.exclude, &s.boundaries, &s.fuse_mounts)
                    .ok()
                    .map(|e| (r, e))
            })
            .collect()
    }

    /// The development roots (§4.5): parents of session-discovered projects inside a configured
    /// root, walked [`DEV_ROOT_DEPTH`] levels deep (a configured root or home: one level).
    async fn dev_roots(&self, tracked: &[Tracked]) -> Result<Vec<Subtree>> {
        let parents = self.reader.with(queries::session_project_parents).await?;
        let roots = self.root_exclusions();
        let home = std::fs::canonicalize(&self.settings.scan.home)
            .unwrap_or_else(|_| self.settings.scan.home.clone());
        let mut out = Vec::new();
        for p in parents {
            let Ok(start) = std::fs::canonicalize(&p) else {
                continue;
            };
            let Some((root, ex)) = roots
                .iter()
                .filter(|(r, _)| start.starts_with(r))
                .max_by_key(|(r, _)| r.as_os_str().len())
            else {
                continue;
            };
            if ex.is_under_boundary(&start) {
                continue;
            }
            let inside_project = Self::inside_project(tracked, &start);
            let max_rel_depth = Some(if start == *root || start == home {
                1
            } else {
                DEV_ROOT_DEPTH
            });
            out.push(Subtree {
                root: root.clone(),
                start,
                inside_project,
                max_rel_depth,
            });
        }
        out.dedup_by(|a, b| a.start == b.start);
        Ok(out)
    }

    /// The marker scan: every root (`full`) or the development roots.
    async fn scan_markers(
        self: &Arc<Self>,
        full: bool,
    ) -> Result<(crate::discovery::walk::ScanSummary, Vec<Upserted>)> {
        let tracked = self.tracked().await?;
        let known = Self::known_paths(&tracked);
        let dev = if full {
            Vec::new()
        } else {
            self.dev_roots(&tracked).await?
        };
        let home = self.settings.scan.home.clone();
        self.status.update(|s| {
            s.scope = if full { "full" } else { "dev_roots" };
            s.dev_roots = dev
                .iter()
                .map(|d| crate::view::display_path(&d.start.to_string_lossy(), &home))
                .collect();
        });
        let me = Arc::clone(self);
        let res = tokio::task::spawn_blocking(move || {
            let mut rows = Vec::new();
            let scope = if full {
                Scope::Full
            } else {
                Scope::DevRoots(&dev)
            };
            let summary = scan_scope(
                &me.settings.scan,
                &known,
                scope,
                &me.cancel,
                &me.status,
                &mut |batch| me.store_candidates_blocking(batch, &mut rows),
            );
            me.notifier.status();
            (summary, rows)
        })
        .await
        .map_err(|e| crate::error::Error::new(format!("scan task failed: {e}")))?;
        Ok(res)
    }

    async fn check_claude(&self) {
        let Some(v) = self
            .settings
            .sessions
            .as_ref()
            .and_then(|s| s.claude.clone())
        else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || v.refresh()).await;
    }

    fn store_candidates_blocking(&self, batch: Vec<Candidate>, rows: &mut Vec<Upserted>) -> bool {
        let upserts = batch.into_iter().map(upsert_of).collect();
        match self
            .writer
            .upsert_projects_blocking(upserts, self.clock.now())
        {
            Ok(summary) => {
                for r in &summary.rows {
                    if r.inserted || r.revived {
                        self.notifier.project(&r.id); // progressive publication (§4.5)
                    }
                }
                self.notifier.status();
                rows.extend(summary.rows);
                true
            }
            Err(_) => false,
        }
    }

    async fn tracked(&self) -> Result<Vec<Tracked>> {
        self.reader.with(queries::tracked_projects).await
    }

    /// First reconciliation: walk every present project, record inferred activity, then hand the
    /// monitor one plan ordered by recency (roots first), then refresh Git for everything.
    async fn plan_all(self: &Arc<Self>, fresh: &[&Upserted]) -> Result<()> {
        let tracked = self.tracked().await?;
        let live: Vec<&Tracked> = tracked
            .iter()
            .filter(|t| !t.missing && !t.ignored)
            .collect();
        let jobs: Vec<(String, PathBuf)> = live
            .iter()
            .map(|t| (t.id.clone(), PathBuf::from(&t.path)))
            .collect();
        let trees = self.walk_many(jobs, &tracked).await;
        let mut plan = Vec::new();
        for (id, tree) in trees {
            self.record_inferred(&id, tree.newest.as_ref()).await;
            plan.push(WatchProject { id, tree });
        }
        plan.sort_by_key(|p| std::cmp::Reverse(p.tree.newest.as_ref().map(|n| n.0)));
        let _ = self.monitor.send(Cmd::Plan(plan)).await;
        let inserted: HashSet<&str> = fresh
            .iter()
            .filter(|r| r.inserted)
            .map(|r| r.id.as_str())
            .collect();
        let any_missing = tracked.iter().any(|t| t.missing);
        for t in live {
            if any_missing && inserted.contains(t.id.as_str()) {
                // A new project might be a moved missing one: needs its Git state first.
                self.enroll(&t.id, true).await?;
            } else {
                self.git.request(&t.id);
            }
        }
        Ok(())
    }

    /// Polled projects (and, after an overflow, every project) are walked for newer file times,
    /// their Git state refreshed, and their watches retried. A partly watched project is walked
    /// only in its unwatched subtrees (its watched part is live), then those are retried.
    async fn refresh_polled(self: &Arc<Self>, all: bool) -> Result<()> {
        use crate::watch::{Monitoring, PollReason};
        let tracked = self.tracked().await?;
        let mut whole: Vec<(String, PathBuf)> = Vec::new();
        let mut partial: Vec<(String, PathBuf, crate::watch::PollTarget)> = Vec::new();
        for t in tracked.iter().filter(|t| !t.missing && !t.ignored) {
            let job = (t.id.clone(), PathBuf::from(&t.path));
            // A partly watched project that lacks ignore rules is walked whole: a subtree walk
            // has only the rules the project holds, and its newest file must come from all of
            // them (`WalkContext::walk`).
            let limited = self.settings.rules.lacks_rules(&job.1);
            match (all, self.monitor_state.of(&t.id)) {
                (false, Some((Monitoring::Watched, _))) => {}
                (false, Some((Monitoring::Partial, reason)))
                    if reason != Some(PollReason::Truncated) && !limited =>
                {
                    if let Some(target) = self.monitor_state.poll_target(&t.id) {
                        partial.push((job.0, job.1, target));
                    } else {
                        whole.push(job);
                    }
                }
                _ => whole.push(job),
            }
        }
        if !whole.is_empty() {
            let trees = self.walk_many(whole, &tracked).await;
            let mut plan = Vec::new();
            for (id, tree) in trees {
                self.record_inferred(&id, tree.newest.as_ref()).await;
                self.git.request(&id);
                plan.push(WatchProject { id, tree });
            }
            if all {
                let _ = self.monitor.send(Cmd::Plan(plan)).await;
            } else {
                for p in plan {
                    let _ = self.monitor.send(Cmd::Add(p)).await;
                }
            }
        }
        if !partial.is_empty() {
            for polled in self.walk_subtrees(partial, &tracked).await {
                if polled.rules_out_of_date {
                    // An ignore file in an unwatched subtree is new or changed: the subtree
                    // walks had no rules for it, so their newest file proves nothing. The
                    // project is walked whole instead (within the limit across projects), and
                    // that walk's time, rules and watches replace the old ones.
                    self.enroll(&polled.id, false).await?;
                    continue;
                }
                self.record_inferred(&polled.id, polled.newest.as_ref())
                    .await;
                self.git.request(&polled.id);
                let (id, roots, dirs) = (polled.id, polled.roots, polled.dirs);
                let _ = self.monitor.send(Cmd::Retry { id, roots, dirs }).await;
            }
        }
        Ok(())
    }

    /// Walk the unwatched subtrees of partly watched projects (blocking thread): per project
    /// the newest file found, the subtree roots, and their directories shallow first (`.git` is
    /// retried as a watch, never walked).
    async fn walk_subtrees(
        &self,
        jobs: Vec<(String, PathBuf, crate::watch::PollTarget)>,
        tracked: &[Tracked],
    ) -> Vec<PolledSubtrees> {
        let ctx = self.walk_context(tracked);
        let now = self.clock.now();
        tokio::task::spawn_blocking(move || {
            jobs.into_iter()
                .map(|(id, root, target)| {
                    let mut newest: Option<(i64, String)> = None;
                    let mut dirs = Vec::new();
                    let mut rules_out_of_date = false;
                    for sub in &target.subtrees {
                        if *sub == root.join(".git") {
                            dirs.push(sub.clone());
                            continue;
                        }
                        let Some(t) = ctx.walk_from(&root, sub, &target.ignore, now) else {
                            continue; // vanished: forgotten by the retry
                        };
                        rules_out_of_date |= t.rules_out_of_date(&target.ignore);
                        if t.newest
                            .as_ref()
                            .is_some_and(|n| newest.as_ref().is_none_or(|m| n.0 > m.0))
                        {
                            newest = t.newest;
                        }
                        dirs.extend(t.dirs);
                    }
                    dirs.sort_by_key(|d| d.components().count());
                    PolledSubtrees {
                        id,
                        newest,
                        roots: target.subtrees,
                        dirs,
                        rules_out_of_date,
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// Walk several project trees, one after another, on a blocking thread.
    async fn walk_many(
        &self,
        jobs: Vec<(String, PathBuf)>,
        tracked: &[Tracked],
    ) -> Vec<(String, Tree)> {
        let ctx = self.walk_context(tracked);
        let now = self.clock.now();
        tokio::task::spawn_blocking(move || {
            jobs.into_iter()
                .filter_map(|(id, path)| {
                    ctx.walk(&path, now, tree::MAX_GITIGNORE_PATTERNS)
                        .map(|t| (id, t))
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// The monitored projects of `tracked` by root, with their last activity (their place in the
    /// order in which the limit on ignore rules is shared).
    fn monitored_recency(tracked: &[Tracked]) -> HashMap<PathBuf, Option<i64>> {
        tracked
            .iter()
            .filter(|t| !t.missing && !t.ignored)
            .map(|t| (PathBuf::from(&t.path), t.activity_at))
            .collect()
    }

    /// Projects that are no longer monitored (missing, ignored, moved away, forgotten) keep no
    /// ignore rules: the store forgets them and their share of the limit is free again. Called
    /// where projects leave — the end of a reconciliation, ignore and un-ignore, a vanished or
    /// moved project — with a list read here, after the store's mark, so a project that another
    /// task enrolls meanwhile is never dropped (v0.1.1 review L2: a list read before a walk
    /// dropped projects enrolled during it, and their rules went on in use, uncounted).
    async fn forget_departed(&self) -> Result<()> {
        let rules = &self.settings.rules;
        let since = rules.mark();
        let monitored = Self::monitored_recency(&self.tracked().await?);
        rules.retain(since, |root| monitored.contains_key(root));
        Ok(())
    }

    fn walk_context(&self, tracked: &[Tracked]) -> WalkContext {
        let s = &self.settings.scan;
        WalkContext {
            rules: Arc::clone(&self.settings.rules),
            recency: Self::monitored_recency(tracked),
            roots: self.root_exclusions(),
            others: tracked
                .iter()
                .filter(|t| !t.missing)
                .map(|t| PathBuf::from(&t.path))
                .collect(),
            home: s.home.clone(),
            uid: self.settings.uid,
            max_depth: s.max_depth,
            same_file_system: s.same_file_system,
        }
    }

    /// Give the ignore rules to the most recently active projects when they do not fit all (the
    /// limit across projects): walk again the projects whose rules are not what the order of
    /// recency gives them ([`tree::RuleStore::rebalance`]), those that give rules up before
    /// those that take. Nothing to do while every project has the rules it wants, which is the
    /// normal state. Called after every walk and at every reconciliation, so the rules follow
    /// the projects' activity at the latest at the next scan.
    async fn rebalance_rules(self: &Arc<Self>) -> Result<()> {
        let rules = &self.settings.rules;
        if !rules.contended() {
            return Ok(());
        }
        let tracked = self.tracked().await?;
        for (root, at) in &Self::monitored_recency(&tracked) {
            rules.set_recency(root, *at);
        }
        let ids: HashMap<&Path, &str> = tracked
            .iter()
            .map(|t| (Path::new(&t.path), t.id.as_str()))
            .collect();
        for (root, allowance) in rules.rebalance() {
            let Some(id) = ids.get(root.as_path()) else {
                continue;
            };
            let ctx = self.walk_context(&tracked);
            let now = self.clock.now();
            let walked = tokio::task::spawn_blocking(move || ctx.walk(&root, now, allowance)).await;
            if let Ok(Some(tree)) = walked {
                self.record_inferred(id, tree.newest.as_ref()).await;
                let id = (*id).to_string();
                let _ = self.monitor.send(Cmd::Add(WatchProject { id, tree })).await;
            }
        }
        Ok(())
    }

    /// Record the newest file a walk found as the inferred activity of project `id`.
    ///
    /// Every walk that comes here judged its files with all of the project's rules: a full walk
    /// of a project that lacks rules takes its newest file from a walk with its own
    /// (`WalkContext::walk`), a partly watched project that lacks rules is walked whole, and a
    /// subtree walk that met an ignore file the project does not hold is not recorded (the
    /// project is walked whole). Otherwise a project that gave its rules up would look active
    /// through the files they hid, move up in the very order that decides who gets the rules,
    /// and take them back. What the watcher observes ([`Signal::Activity`]) does not come
    /// through here.
    async fn record_inferred(&self, id: &str, newest: Option<&(i64, String)>) {
        let Some((at, path)) = newest else {
            return;
        };
        let activity = Activity {
            at: *at,
            kind: ActivityKind::Inferred,
            path: Some(path.clone()),
        };
        if let Ok(true) = self
            .writer
            .record_activity(id, activity, Vec::new(), self.settings.events_per_project)
            .await
        {
            self.notifier.project(id);
        }
    }

    /// Bring one project into monitoring: walk, inferred activity, Git, move matching (for a new
    /// project), watches.
    async fn enroll(self: &Arc<Self>, id: &str, inserted: bool) -> Result<()> {
        let Some(row) = self
            .reader
            .with({
                let id = id.to_string();
                move |c| queries::get_project(c, &id)
            })
            .await?
        else {
            return Ok(());
        };
        if row.ignored || row.missing_since.is_some() {
            return Ok(());
        }
        let tracked = self.tracked().await?;
        let path = PathBuf::from(&row.path);
        let Some((_, tree)) = self
            .walk_many(vec![(id.to_string(), path.clone())], &tracked)
            .await
            .pop()
        else {
            return Ok(());
        };
        let info = self.git.inspect_now(&path).await;
        let mut id = id.to_string();
        if inserted && tracked.iter().any(|t| t.missing) {
            if let Some(old) = self.match_move(&id, &info).await? {
                let name = path
                    .file_name()
                    .map_or_else(|| row.path.clone(), |n| n.to_string_lossy().into_owned());
                self.writer
                    .move_project(&old, &row.path, &name, self.clock.now())
                    .await?;
                tracing::info!("a missing project was found at a new path (same content)");
                self.notifier.removed(&id);
                id = old;
            }
        }
        self.writer.store_git(&id, info, self.clock.now()).await?;
        self.record_inferred(&id, tree.newest.as_ref()).await;
        self.notifier.project(&id);
        let ignored = self
            .reader
            .with({
                let id = id.clone();
                move |c| queries::get_project(c, &id)
            })
            .await?
            .is_some_and(|r| r.ignored);
        if !ignored {
            let _ = self.monitor.send(Cmd::Add(WatchProject { id, tree })).await;
        }
        Ok(())
    }

    /// The unique missing project that `new_id` is a moved copy of, if any (§4.5 fallback).
    async fn match_move(&self, new_id: &str, info: &crate::git::Info) -> Result<Option<String>> {
        let (new_id, head, remote) = (
            new_id.to_string(),
            info.head.as_ref().map(|h| h.hash.clone()),
            info.remote_url.clone(),
        );
        let found = self
            .reader
            .with(move |c| queries::move_sources(c, &new_id, head.as_deref(), remote.as_deref()))
            .await?;
        Ok(match found.as_slice() {
            [one] => Some(one.clone()),
            _ => None, // none, or ambiguous: never guess
        })
    }

    async fn unwatch(&self, id: &str) {
        let _ = self.monitor.send(Cmd::Remove(id.to_string())).await;
    }

    // ---- signals and controls ---------------------------------------------------------------

    /// Handle the monitor's signals in order until `stop`.
    pub async fn run_signals(
        self: Arc<Self>,
        mut signals: mpsc::Receiver<Signal>,
        mut stop: watch::Receiver<bool>,
    ) {
        loop {
            tokio::select! {
                () = crate::events::until_stopped(&mut stop) => break,
                s = signals.recv() => {
                    let Some(s) = s else { break };
                    if let Err(e) = self.on_signal(s).await {
                        tracing::warn!(error = %e, "handling a filesystem change failed");
                    }
                }
            }
        }
    }

    pub async fn on_control(self: &Arc<Self>, c: Control) -> Result<()> {
        match c {
            Control::Refresh => {
                self.request_refresh();
            }
            Control::Ignored(id) => self.unwatch(&id).await,
            Control::Unignored(id) => self.enroll(&id, false).await?,
            Control::ResolveSessions => return self.resolve_open_sessions().await,
        }
        // A project left or joined: the rules may have to go to other projects.
        self.forget_departed().await?;
        self.rebalance_rules().await
    }

    pub async fn on_signal(self: &Arc<Self>, s: Signal) -> Result<()> {
        // Signals after which projects were walked, came or went: the ignore rules may then
        // have to go to other projects. (Plain activity only changes the order; that is taken
        // up after the next such signal, at the latest at the next scan.)
        let rebalance = !matches!(
            s,
            Signal::Activity { .. } | Signal::Git { .. } | Signal::Rescan | Signal::Registry
        );
        let departed = matches!(s, Signal::Vanished { .. } | Signal::Moved { .. });
        match s {
            Signal::Activity {
                id,
                at,
                path,
                events,
                git,
            } => {
                let activity = Activity {
                    at,
                    kind: ActivityKind::Observed,
                    path,
                };
                if self
                    .writer
                    .record_activity(&id, activity, events, self.settings.events_per_project)
                    .await?
                {
                    self.notifier.project(&id);
                }
                if git {
                    self.git.request(&id);
                }
            }
            Signal::Git { id } => self.git.request(&id),
            Signal::Rewalk { id } => self.enroll(&id, false).await?,
            Signal::Discover(dir) => self.discover(&dir).await?,
            Signal::Vanished { id } => {
                for id in self.writer.mark_missing(vec![id], self.clock.now()).await? {
                    self.notifier.project(&id);
                }
            }
            Signal::Moved { from, to } => self.moved(&from, &to).await?,
            Signal::Rescan => {
                self.rescan_all.store(true, Ordering::Relaxed);
                self.request_refresh();
            }
            Signal::Registry => self.registry_wake.notify_one(),
            Signal::Sessions(dirs) => {
                for row in self.ingest_sessions(Some(dirs)).await? {
                    if row.inserted || row.revived {
                        tracing::info!("new project registered from a session");
                        self.enroll(&row.id, row.inserted).await?;
                    }
                }
            }
        }
        if departed {
            self.forget_departed().await?;
        }
        if rebalance {
            self.rebalance_rules().await?;
            // Projects were added, walked or moved: an open session may name one now.
            self.resolve_open_sessions().await?;
        }
        Ok(())
    }

    /// Re-discover one directory with the scan rules; register and enroll what it yields.
    async fn discover(self: &Arc<Self>, dir: &Path) -> Result<()> {
        let candidates = self.scan_dir(dir).await?;
        if candidates.is_empty() {
            return Ok(());
        }
        let upserts = candidates.into_iter().map(upsert_of).collect();
        let summary = self
            .writer
            .upsert_projects(upserts, self.clock.now())
            .await?;
        for row in summary.rows.iter().filter(|r| r.inserted || r.revived) {
            tracing::info!("new project registered from a filesystem event");
            self.notifier.project(&row.id);
            self.enroll(&row.id, row.inserted).await?;
        }
        self.notifier.status();
        Ok(())
    }

    /// Candidates a full scan would register at or below `dir`.
    async fn scan_dir(&self, dir: &Path) -> Result<Vec<Candidate>> {
        let s = &self.settings.scan;
        let Some(root) = s
            .roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .filter(|r| dir.starts_with(r))
            .max_by_key(|r| r.as_os_str().len())
        else {
            return Ok(Vec::new());
        };
        let tracked = self.tracked().await?;
        let inside_project = Self::inside_project(&tracked, dir);
        let sub = Subtree {
            root,
            start: dir.to_path_buf(),
            inside_project,
            max_rel_depth: None,
        };
        let opts = s.clone();
        let cancel = Arc::clone(&self.cancel);
        let known = Self::known_paths(&tracked);
        Ok(tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            scan_subtree(&opts, &sub, &known, &cancel, &mut |b| {
                out.extend(b);
                true
            });
            out
        })
        .await
        .unwrap_or_default())
    }

    /// A paired rename moved `from` to `to`: every project at or below `from` keeps its id if the
    /// new location still qualifies, else it becomes missing.
    async fn moved(self: &Arc<Self>, from: &Path, to: &Path) -> Result<()> {
        let tracked = self.tracked().await?;
        let still: HashSet<String> = self
            .scan_dir(to)
            .await?
            .into_iter()
            .map(|c| c.canonical_path)
            .collect();
        for t in tracked.iter().filter(|t| !t.missing) {
            let Ok(rel) = Path::new(&t.path).strip_prefix(from) else {
                continue;
            };
            // `join("")` would append a trailing slash: the root itself moves to `to` exactly.
            let new_path = if rel.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rel)
            };
            let Some(new) = new_path.to_str().filter(|p| still.contains(*p)) else {
                for id in self
                    .writer
                    .mark_missing(vec![t.id.clone()], self.clock.now())
                    .await?
                {
                    self.notifier.project(&id);
                }
                continue;
            };
            let name = new_path
                .file_name()
                .map_or_else(|| new.to_string(), |n| n.to_string_lossy().into_owned());
            if let Some(dup) = self
                .writer
                .move_project(&t.id, new, &name, self.clock.now())
                .await?
            {
                self.unwatch(&dup).await;
                self.notifier.removed(&dup);
            }
            tracing::info!("a project directory was renamed; its id is kept");
            self.notifier.project(&t.id);
            self.enroll(&t.id, false).await?;
        }
        Ok(())
    }
}

fn is_dir(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn upsert_of(c: Candidate) -> ProjectUpsert {
    ProjectUpsert {
        canonical_path: c.canonical_path,
        name: c.name,
        source: Source::Marker,
        marker_hash: c.marker_hash,
    }
}

/// What the walks of a partly watched project's unwatched subtrees found.
struct PolledSubtrees {
    id: String,
    /// The newest file in them.
    newest: Option<(i64, String)>,
    /// The subtree roots, and their directories shallow first (to watch again).
    roots: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    /// One of them met an ignore file the project's rules do not hold as it is now.
    rules_out_of_date: bool,
}

/// Everything a tree walk needs, owned so it can move to a blocking thread.
#[derive(Clone)]
struct WalkContext {
    rules: Arc<tree::RuleStore>,
    /// Last activity of every monitored project, by root.
    recency: HashMap<PathBuf, Option<i64>>,
    roots: Vec<(PathBuf, Exclusions)>,
    others: HashSet<PathBuf>,
    home: PathBuf,
    /// The user whose `.git` directories count as work trees (the daemon's).
    uid: u32,
    max_depth: usize,
    same_file_system: bool,
}

impl WalkContext {
    /// A full walk of project `root`, which may keep at most `at_most` ignore rules
    /// ([`tree::MAX_GITIGNORE_PATTERNS`] unless the rules are being rebalanced). It replaces
    /// the project's rules: the store says what it may keep and which rules it can reuse, and
    /// is told the result.
    ///
    /// When the allowance left rules out (the project lacks rules because of the limit across
    /// projects), the walk cannot tell the files those rules ignore from meaningful ones. Its
    /// newest file is then taken from a second walk with the project's own limits, whose rules
    /// are compiled for that walk alone and dropped when it ends, one such walk at a time
    /// ([`tree::RuleStore::outside_the_limit`]; v0.1.1 review M2). So every time a walk
    /// records is one the project's rules allow: a project without its rules still shows its
    /// real activity (polled projects have no other source), and giving rules up never makes a
    /// project look active.
    fn walk(&self, root: &Path, now: i64, at_most: usize) -> Option<Tree> {
        let recency = self.recency.get(root).copied().flatten();
        let mut begun = false;
        let mut previous = None;
        let walked = self.walk_with(root, root, &tree::GitIgnore::default(), now, || {
            begun = true;
            let grant = self.rules.begin(root, recency, at_most);
            previous.clone_from(&grant.reuse);
            grant
        });
        if begun {
            self.rules.settle(root, walked.as_ref().ok());
        }
        let mut tree = walked.ok()?;
        if tree.left_rules_out() {
            // What it may reuse: the rules it keeps now, and those of its previous walk (a
            // project that just gave rules up compiles nothing again).
            let reuse = previous.map_or_else(
                || tree.ignore.as_ref().clone(),
                |p| tree.ignore.with_fallback(&p),
            );
            let own = || tree::Grant {
                max_patterns: tree::MAX_GITIGNORE_PATTERNS,
                reuse: Some(Arc::new(reuse)),
            };
            let (ctx, root) = (self.clone(), root.to_path_buf());
            tree.newest = self
                .rules
                .outside_the_limit(move || {
                    // Its rules are dropped here, on the thread that compiled them.
                    ctx.walk_with(&root, &root, &tree::GitIgnore::default(), now, own)
                        .ok()
                        .and_then(|t| t.newest)
                })
                .flatten();
        }
        Some(tree)
    }

    /// The part of project `root` at and below `start`, with the project's known rules `base`
    /// (see [`tree::walk_from`]). It keeps nothing, and holds no more rules than `base`: it
    /// takes over those of unchanged files and compiles nothing beyond them. A file it would
    /// have to compile shows in [`Tree::rules_out_of_date`].
    fn walk_from(
        &self,
        root: &Path,
        start: &Path,
        base: &tree::GitIgnore,
        now: i64,
    ) -> Option<Tree> {
        self.walk_with(root, start, base, now, || tree::Grant {
            max_patterns: base.patterns(),
            reuse: None,
        })
        .ok()
    }

    /// `grant` is asked only when the walk is going to happen (a full walk reserves there).
    /// `Err(())`: no walk (no discovery root holds `root`; `grant` was not asked), or the walk
    /// itself failed after `grant`.
    fn walk_with(
        &self,
        root: &Path,
        start: &Path,
        base: &tree::GitIgnore,
        now: i64,
        grant: impl FnOnce() -> tree::Grant,
    ) -> std::result::Result<Tree, ()> {
        let Some((discovery_root, ex)) = self
            .roots
            .iter()
            .filter(|(r, _)| root.starts_with(r))
            .max_by_key(|(r, _)| r.as_os_str().len())
        else {
            return Err(());
        };
        let mut others = self.others.clone();
        others.remove(root);
        let repo = tree::git_worktree_root(root, discovery_root, &self.home, self.uid);
        let grant = grant();
        let opts = TreeOptions {
            exclusions: ex,
            other_projects: &others,
            max_depth: self.max_depth,
            same_file_system: self.same_file_system,
            git_aware: repo.is_some(),
            repo_root: repo.as_deref(),
            now,
            max_entries: tree::MAX_ENTRIES,
            max_patterns: grant.max_patterns,
            reuse: grant.reuse.as_deref(),
        };
        tree::walk_from(root, start, base, &opts).map_err(|_| ())
    }
}

/// Git refreshes: at most [`crate::git::MAX_CONCURRENT`] processes at a time, one refresh per
/// project at a time; a request during a refresh schedules exactly one more.
pub struct GitQueue {
    git: Arc<Git>,
    slots: Arc<Semaphore>,
    /// Project id -> "refresh again when done".
    state: Mutex<HashMap<String, bool>>,
    writer: Arc<Writer>,
    reader: Reader,
    clock: Arc<dyn Clock>,
    notifier: Notifier,
}

impl GitQueue {
    pub fn summary(&self) -> crate::git::GitSummary {
        self.git.summary()
    }

    pub fn in_flight(&self) -> usize {
        self.state.lock().map(|s| s.len()).unwrap_or(0)
    }

    /// Inspect `path` now (bounded by the concurrency limit).
    pub async fn inspect_now(&self, path: &Path) -> crate::git::Info {
        let Ok(_permit) = self.slots.acquire().await else {
            return crate::git::Info::only(crate::git::State::Error);
        };
        let (git, path) = (Arc::clone(&self.git), path.to_path_buf());
        tokio::task::spawn_blocking(move || git.inspect(&path))
            .await
            .unwrap_or_else(|_| crate::git::Info::only(crate::git::State::Error))
    }

    pub fn request(self: &Arc<Self>, id: &str) {
        {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            if let Some(again) = st.get_mut(id) {
                *again = true;
                return;
            }
            st.insert(id.to_string(), false);
        }
        let (me, id) = (Arc::clone(self), id.to_string());
        tokio::spawn(async move {
            loop {
                me.refresh_once(&id).await;
                let Ok(mut st) = me.state.lock() else {
                    return;
                };
                match st.get_mut(&id) {
                    Some(again) if *again => *again = false,
                    _ => {
                        st.remove(&id);
                        return;
                    }
                }
            }
        });
    }

    async fn refresh_once(&self, id: &str) {
        let path = {
            let id = id.to_string();
            self.reader
                .with(move |c| queries::project_path(c, &id))
                .await
        };
        let Ok(Some(path)) = path else { return };
        let info = self.inspect_now(Path::new(&path)).await;
        if self
            .writer
            .store_git(id, info, self.clock.now())
            .await
            .is_ok()
        {
            self.notifier.project(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Project `p` below a discovery root `home`, in a Git work tree of its own.
    struct Fx {
        _t: tempfile::TempDir,
        home: PathBuf,
        p: PathBuf,
    }

    fn fx() -> Fx {
        let t = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(t.path()).unwrap().join("home");
        let p = home.join("p");
        fs::create_dir_all(p.join(".git")).unwrap();
        Fx { _t: t, home, p }
    }

    fn context(home: &Path, rules: &Arc<tree::RuleStore>) -> WalkContext {
        WalkContext {
            rules: Arc::clone(rules),
            recency: HashMap::new(),
            roots: vec![(
                home.to_path_buf(),
                Exclusions::new(home, home, &[], &[], &[]).unwrap(),
            )],
            others: HashSet::new(),
            home: home.to_path_buf(),
            uid: nix::unistd::geteuid().as_raw(),
            max_depth: 10,
            same_file_system: true,
        }
    }

    fn write_at(path: &Path, text: &str, mtime: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(mtime))
            .unwrap();
    }

    /// v0.1.1 review M1, the reconciler's side: the walks of a partly watched project's
    /// unwatched subtrees hold the rules the project holds and no more. An ignore file that
    /// appeared there is left out (not compiled) and shows that the project's rules are out of
    /// date; the store keeps what it had.
    #[test]
    fn walks_of_unwatched_subtrees_hold_no_more_rules_than_the_project() {
        let f = fx();
        write_at(&f.p.join(".gitignore"), "*.log\n", 100);
        fs::create_dir_all(f.p.join("deep/er")).unwrap();
        let rules = Arc::new(tree::RuleStore::default());
        let ctx = context(&f.home, &rules);
        let full = ctx
            .walk(&f.p, i64::MAX, tree::MAX_GITIGNORE_PATTERNS)
            .unwrap();
        assert_eq!((full.ignore.patterns(), rules.total()), (1, 1));

        write_at(&f.p.join("deep/.gitignore"), "*.o\n", 100);
        let sub = ctx
            .walk_from(&f.p, &f.p.join("deep"), &full.ignore, i64::MAX)
            .unwrap();
        assert_eq!(sub.ignore.patterns(), 1, "deep/.gitignore was not compiled");
        assert!(!sub.ignore.is_ignored(&f.p.join("deep/er/x.o"), false));
        assert!(sub.rules_out_of_date(&full.ignore));
        assert_eq!(rules.total(), 1, "a subtree walk keeps nothing");
        // Control: the same subtree with nothing new is up to date.
        fs::remove_file(f.p.join("deep/.gitignore")).unwrap();
        let sub = ctx
            .walk_from(&f.p, &f.p.join("deep"), &full.ignore, i64::MAX)
            .unwrap();
        assert!(!sub.rules_out_of_date(&full.ignore));
    }

    /// v0.1.1 review M2, at the walk: a project that the limit across projects leaves without
    /// its rules gets its newest file from a second walk with all of them, compiled for that
    /// walk alone. The store does not keep them. Control: the walk within the limit alone
    /// takes a file those rules ignore as the newest.
    #[test]
    fn a_project_that_lacks_rules_takes_its_newest_file_from_all_of_them() {
        let f = fx();
        write_at(&f.p.join(".gitignore"), "*.tmp\n", 100);
        write_at(&f.p.join("real.txt"), "r", 500);
        write_at(&f.p.join("noise.tmp"), "n", 900);
        let rules = Arc::new(tree::RuleStore::new(0)); // no room for any rule
        let ctx = context(&f.home, &rules);
        let tree = ctx
            .walk(&f.p, i64::MAX, tree::MAX_GITIGNORE_PATTERNS)
            .unwrap();
        assert!(tree.left_rules_out());
        assert_eq!(tree.ignore.patterns(), 0, "it keeps none");
        assert_eq!(tree.newest, Some((500, "real.txt".to_string())));
        assert_eq!(rules.total(), 0);
        assert!(rules.lacks_rules(&f.p));

        let within = ctx
            .walk_with(&f.p, &f.p, &tree::GitIgnore::default(), i64::MAX, || {
                tree::Grant {
                    max_patterns: 0,
                    reuse: None,
                }
            })
            .unwrap();
        assert_eq!(within.newest, Some((900, "noise.tmp".to_string())));

        // A project that has all its rules needs no second walk: the same result, one walk.
        let roomy = Arc::new(tree::RuleStore::default());
        let tree = context(&f.home, &roomy)
            .walk(&f.p, i64::MAX, tree::MAX_GITIGNORE_PATTERNS)
            .unwrap();
        assert!(!tree.left_rules_out());
        assert_eq!(tree.newest, Some((500, "real.txt".to_string())));
    }
}
