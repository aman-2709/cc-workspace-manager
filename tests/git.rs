//! The Git module against real temporary repositories (REQUIREMENTS.md §6, §16).
//!
//! Security acceptance test **3** (`.git/index`, `.git/config` and refs unchanged after every Git
//! operation) and **4** (malicious configurations cannot execute commands: each vector writes a
//! sentinel file that must not appear). Every vector Git can reach with our commands has a
//! **control** run with plain Git that proves the sentinel would appear without the mitigations.
//! Promisor partial clones (a lazy fetch during `status`/`log` reaching `ext::`, `uploadpack` or
//! `core.sshCommand`) are covered with the `HEAD` object removed.
//! Skipped with a notice if `git` is not installed (a failure in CI).
//!
//! **Which Git** (v0.2.2): `CCWM_TEST_GIT=<path to git>` runs the whole file — fixtures, controls
//! and ccwm — against that binary instead of the `git` on `PATH`, e.g. an older upstream build
//! from `scripts/build-old-git.sh` (Git < 2.41.0 runs ccwm's **safe mode**, §6). Expectations
//! follow the status mode of the Git under test: safe mode refuses repository-scoped filters
//! where the hardened mode neutralizes them.

mod common;

use cc_workspace_manager::git::{find_on_path, parse, Git, Info, State, StatusMode};
use common::{snapshot, Promisor, PROMISORS};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Fx {
    _t: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    sentinels: PathBuf,
    /// The Git under test ([`real_git`]), for fixtures and controls as well as for ccwm.
    git_bin: PathBuf,
}

/// The Git under test: `CCWM_TEST_GIT` (which must then be a working `git`), else `git` on `PATH`.
fn real_git() -> Option<PathBuf> {
    if let Some(chosen) = std::env::var_os("CCWM_TEST_GIT") {
        let chosen = PathBuf::from(chosen);
        let version = Command::new(&chosen).arg("--version").output();
        assert!(
            version.as_ref().is_ok_and(|o| o.status.success()),
            "CCWM_TEST_GIT={} is not a working git: {version:?}",
            chosen.display()
        );
        return Some(chosen);
    }
    let git = find_on_path(std::env::var_os("PATH").as_deref());
    if git.is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "git is required in CI for the Git tests"
        );
        eprintln!("NOTICE: git is not installed; skipping Git tests");
    }
    git
}

fn fx() -> Option<Fx> {
    let git_bin = real_git()?;
    let t = common::tempdir();
    let root = fs::canonicalize(t.path()).unwrap();
    let home = root.join("home");
    let sentinels = root.join("sentinels");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&sentinels).unwrap();
    Some(Fx {
        _t: t,
        root,
        home,
        sentinels,
        git_bin,
    })
}

impl Fx {
    /// Plain Git for setting up fixtures and for control runs (no ccwm hardening).
    fn git_cmd(&self, dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new(&self.git_bin)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Synthetic Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
            .env("GIT_COMMITTER_NAME", "Synthetic Author")
            .env("GIT_COMMITTER_EMAIL", "author@example.invalid")
            .env("LC_ALL", "C")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.git_cmd(dir, args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `git init` with `branch` as the unborn branch (`init -b` needs Git 2.28).
    fn init(&self, dir: &Path, branch: &str) {
        self.git(dir, &["init", "-q"]);
        self.git(
            dir,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
        );
    }

    /// A repository with one commit on `main` containing `file.txt`.
    fn repo(&self, rel: &str) -> PathBuf {
        let dir = self.root.join(rel);
        fs::create_dir_all(&dir).unwrap();
        self.init(&dir, "main");
        fs::write(dir.join("file.txt"), "one\n").unwrap();
        self.git(&dir, &["add", "file.txt"]);
        self.git(&dir, &["commit", "-q", "-m", "first commit"]);
        dir
    }

    /// ccwm's Git, probed for `GIT_NO_LAZY_FETCH` as the daemon does at start.
    fn ccwm_git(&self) -> Git {
        Git::detect(Some(self.git_bin.clone()), &self.home, false).with_lazy_fetch_probe(&self.root)
    }

    /// The state ccwm gives a promisor repository with a missing object: degraded after `status`
    /// failed where this Git honors `GIT_NO_LAZY_FETCH`, never inspected where it does not.
    fn promisor_state(g: &Git) -> State {
        if g.honors_no_lazy_fetch() {
            State::PartialClone
        } else {
            State::PartialCloneNoLazyFetch
        }
    }

    /// The status mode of the Git under test (hardened from 2.41.0, safe mode below).
    fn mode(&self) -> StatusMode {
        self.ccwm_git().status_mode()
    }

    /// ccwm in safe mode on top of the Git under test: that Git itself when it is older than
    /// 2.41.0, else a stand-in that reports 2.40.1 and runs it (so the default suite covers the
    /// safe-mode logic too; the `CCWM_TEST_GIT` runs prove it against a real old Git).
    fn safe_mode_git(&self) -> Git {
        if self.mode() == StatusMode::Safe {
            return self.ccwm_git();
        }
        let shim = self.version_shim("2.40.1");
        let g = Git::detect(Some(shim), &self.home, false).with_lazy_fetch_probe(&self.root);
        assert_eq!(g.status_mode(), StatusMode::Safe);
        g
    }

    /// A stand-in `git` that reports `version` and runs the Git under test for everything else.
    fn version_shim(&self, version: &str) -> PathBuf {
        let shim = self.root.join(format!("git-{version}"));
        common::write_executable(
            &shim,
            &format!(
                "#!/bin/sh\ncase \"$*\" in *--version*) echo 'git version {version}'; exit 0;; esac\nexec '{}' \"$@\"\n",
                self.git_bin.display()
            ),
        );
        shim
    }

    /// An executable that records that it ran, then behaves like a pass-through filter.
    fn sentinel_script(&self, name: &str) -> (PathBuf, PathBuf) {
        self.sentinel_script_with(name, "cat\nexit 0")
    }

    /// Like [`Self::sentinel_script`] with a custom body after the `touch`.
    fn sentinel_script_with(&self, name: &str, body: &str) -> (PathBuf, PathBuf) {
        common::sentinel_script(&self.sentinels, name, body)
    }

    /// Make `file.txt` stat-dirty (same content, new mtime) so status must re-hash it, which is
    /// when Git runs clean filters.
    fn stat_dirty(&self, dir: &Path) {
        stat_dirty_file(&dir.join("file.txt"));
    }
}

/// Give `file` a new modification time (same content), so `status` must re-hash it.
fn stat_dirty_file(file: &Path) {
    let t = fs::metadata(file).unwrap().modified().unwrap() + std::time::Duration::from_secs(7);
    fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

fn git_dir_snapshot(dir: &Path) -> Vec<String> {
    snapshot(&dir.join(".git"))
}

// ---- status correctness -----------------------------------------------------------------------

#[test]
fn clean_dirty_staged_untracked_and_commit_details() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    let g = f.ccwm_git();
    let info = g.inspect(&r);
    assert_eq!(info.state, State::Ok);
    assert_eq!(info.branch.as_deref(), Some("main"));
    let wt = info.worktree.clone().unwrap();
    assert_eq!((wt.staged, wt.modified, wt.untracked), (0, 0, 0));
    let head = info.head.unwrap();
    assert_eq!(head.subject, "first commit");
    assert_eq!(head.author, "Synthetic Author");
    assert_eq!(head.hash, f.git(&r, &["rev-parse", "HEAD"]).trim());
    assert!(info.remote_url.is_none());

    fs::write(r.join("file.txt"), "changed\n").unwrap();
    fs::write(r.join("staged.txt"), "s\n").unwrap();
    f.git(&r, &["add", "staged.txt"]);
    fs::write(r.join("new.txt"), "n\n").unwrap();
    let wt = g.inspect(&r).worktree.unwrap();
    assert_eq!((wt.staged, wt.modified, wt.untracked), (1, 1, 1));
    assert_eq!(wt.files.staged, ["staged.txt"]);
    assert_eq!(wt.files.modified, ["file.txt"]);
    assert_eq!(wt.files.untracked, ["new.txt"]);
}

#[test]
fn detached_head_unborn_branch_and_worktrees() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    let g = f.ccwm_git();
    f.git(&r, &["checkout", "-q", "--detach"]);
    let info = g.inspect(&r);
    assert_eq!(info.state, State::Ok);
    assert!(info.detached && info.branch.is_none());
    assert!(info.head.is_some());

    let unborn = f.root.join("unborn");
    fs::create_dir(&unborn).unwrap();
    f.init(&unborn, "trunk");
    let info = g.inspect(&unborn);
    assert_eq!(info.state, State::Ok);
    assert_eq!(info.branch.as_deref(), Some("trunk"));
    assert!(info.head.is_none(), "no commit yet");

    f.git(&r, &["checkout", "-q", "main"]);
    let wt = f.root.join("wt");
    f.git(
        &r,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            wt.to_str().unwrap(),
        ],
    );
    let info = g.inspect(&wt);
    assert_eq!(info.state, State::Ok);
    assert_eq!(info.branch.as_deref(), Some("feature"));
}

#[test]
fn not_git_home_repositories_and_project_subdirectories() {
    let Some(f) = fx() else { return };
    let g = f.ccwm_git();
    let plain = f.root.join("plain");
    fs::create_dir(&plain).unwrap();
    assert_eq!(g.inspect(&plain).state, State::NotGit);

    // A dotfiles repository at $HOME is not the repository of a project below it.
    f.git(&f.home, &["init", "-q"]);
    let below_home = f.home.join("dev/p");
    fs::create_dir_all(&below_home).unwrap();
    assert_eq!(g.inspect(&below_home).state, State::NotGit);

    // A project in a subdirectory of a repository: status is limited to the project.
    let r = f.repo("mono");
    fs::create_dir_all(r.join("app")).unwrap();
    fs::write(r.join("app/a.txt"), "a\n").unwrap();
    fs::write(r.join("outside.txt"), "o\n").unwrap();
    let wt = g.inspect(&r.join("app")).worktree.unwrap();
    assert_eq!(wt.untracked, 1);
    assert_eq!(
        wt.files.untracked,
        ["app/"],
        "untracked directories are collapsed"
    );
}

#[test]
fn upstream_ahead_behind_and_sanitized_remote_of_the_upstream_remote() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    let first = f.git(&r, &["rev-parse", "HEAD"]).trim().to_string();
    fs::write(r.join("file.txt"), "two\n").unwrap();
    f.git(&r, &["commit", "-q", "-am", "second"]);
    f.git(
        &r,
        &[
            "remote",
            "add",
            "origin",
            "https://user:secret@example.invalid/o.git",
        ],
    );
    f.git(
        &r,
        &[
            "remote",
            "add",
            "up",
            "https://ghp_canary123@example.invalid/up.git?x=1",
        ],
    );
    // A remote-tracking ref one commit behind, without any network access.
    f.git(&r, &["update-ref", "refs/remotes/up/main", &first]);
    f.git(&r, &["config", "branch.main.remote", "up"]);
    f.git(&r, &["config", "branch.main.merge", "refs/heads/main"]);
    let info = f.ccwm_git().inspect(&r);
    assert_eq!(info.upstream.as_deref(), Some("up/main"));
    assert_eq!((info.ahead, info.behind), (Some(1), Some(0)));
    assert_eq!(
        info.remote_url.as_deref(),
        Some("https://example.invalid/up.git")
    );
    // Without an upstream, origin is used.
    f.git(&r, &["config", "--unset", "branch.main.remote"]);
    assert_eq!(
        f.ccwm_git().inspect(&r).remote_url.as_deref(),
        Some("https://example.invalid/o.git")
    );
}

/// A stand-in `git` (a shell script) for states we cannot produce for real as one user.
fn fake_git(f: &Fx, name: &str, body: &str) -> PathBuf {
    let p = f.root.join(name);
    common::write_executable(
        &p,
        &format!("#!/bin/sh\ncase \"$*\" in *--version*) echo 'git version 2.43.0'; exit 0;; esac\n{body}\n"),
    );
    p
}

#[test]
fn a_refused_repository_is_reported_never_overridden() {
    let Some(f) = fx() else { return };
    // Git refuses repositories owned by another user (`safe.directory`); only root could create
    // one, so a stand-in reproduces Git's exact message.
    let fake = fake_git(
        &f,
        "git-dubious",
        "echo \"fatal: detected dubious ownership in repository at '$PWD'\" >&2\necho \"To add an exception for this directory, call: git config --global --add safe.directory '$PWD'\" >&2\nexit 128",
    );
    let g = Git::detect(Some(fake), &f.home, false);
    assert_eq!(g.inspect(&f.root).state, State::UnsafeRepository);
}

#[test]
fn a_hanging_git_times_out_and_is_killed() {
    let Some(f) = fx() else { return };
    let fake = fake_git(&f, "git-hang", "exec sleep 60");
    let g = Git::detect(Some(fake), &f.home, false);
    let started = std::time::Instant::now();
    assert_eq!(g.inspect(&f.root).state, State::Timeout);
    let took = started.elapsed();
    assert!(
        took >= cc_workspace_manager::git::TIMEOUT && took < std::time::Duration::from_secs(8),
        "{took:?}"
    );
}

/// §6 (v0.2.2): Git from 2.26.0 to 2.40.x runs status in safe mode; older Git has it disabled
/// unless `git.allow_unhardened_status` opts in. (Stand-ins report the versions.)
#[test]
fn git_older_than_2_41_runs_safe_mode_and_older_than_2_26_is_disabled_unless_allowed() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    fs::write(r.join("new.txt"), "n\n").unwrap();

    let safe = f.safe_mode_git();
    assert!(!safe.summary().hardened_status);
    let info = safe.inspect(&r);
    assert_eq!(info.state, State::Ok, "safe mode runs status here");
    assert_eq!(info.worktree.unwrap().untracked, 1);

    let ancient = f.version_shim("2.25.1");
    let g = Git::detect(Some(ancient.clone()), &f.home, false);
    assert_eq!(g.summary().status_mode, StatusMode::Disabled);
    let info = g.inspect(&r);
    assert_eq!(info.state, State::StatusDisabledOldGit);
    assert_eq!(
        info.branch.as_deref(),
        Some("main"),
        "rev-parse still works"
    );
    assert!(info.worktree.is_none() && info.head.is_some());

    let allowed = Git::detect(Some(ancient), &f.home, true);
    assert!(allowed.summary().unhardened_status_allowed);
    let info = allowed.inspect(&r);
    assert_eq!(info.state, State::Ok);
    assert_eq!(info.worktree.unwrap().untracked, 1);
}

// ---- v0.4.1: submodules (REQUIREMENTS.md §24.3) -----------------------------------------------

impl Fx {
    /// A superproject `name` with the submodule `vendor/lib` (two commits, checked out at the
    /// newer), committed. Returns the superproject and the submodule's work tree.
    fn with_submodule(&self, name: &str) -> (PathBuf, PathBuf) {
        let lib = self.repo(&format!("{name}-lib-src"));
        fs::write(lib.join("file.txt"), "two\n").unwrap();
        self.git(&lib, &["commit", "-q", "-am", "second commit"]);
        let r = self.repo(name);
        // `protocol.file.allow` (2.38.1+) is ignored by older Git, which allows file clones anyway.
        let src = lib.to_str().unwrap();
        self.git(
            &r,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                src,
                "vendor/lib",
            ],
        );
        self.git(&r, &["commit", "-q", "-m", "add vendor/lib"]);
        let sub = r.join("vendor/lib");
        (r, sub)
    }
}

/// Every status mode's (modified count, modified files) for `r`.
fn modified_in(f: &Fx, r: &Path) -> Vec<(StatusMode, u32, Vec<String>)> {
    f.gits()
        .into_iter()
        .map(|g| {
            let info = g.inspect(r);
            assert_eq!(info.state, State::Ok, "{:?}", g.status_mode());
            let wt = info.worktree.unwrap();
            (g.status_mode(), wt.modified, wt.files.modified)
        })
        .collect()
}

#[test]
fn a_submodule_at_another_commit_counts_as_modified() {
    let Some(f) = fx() else { return };
    let (r, sub) = f.with_submodule("r");
    f.git(&sub, &["checkout", "-q", "HEAD~1"]);
    fs::write(sub.join("file.txt"), "edited inside\n").unwrap();
    // ccwm only reads: the superproject, its `.git` (with the submodule's repository under
    // `.git/modules`) and the submodule's work tree stay byte for byte as they were.
    let before = snapshot(&r);
    for (mode, n, files) in modified_in(&f, &r) {
        assert_eq!((n, files), (1, vec!["vendor/lib".to_string()]), "{mode:?}");
    }
    assert_eq!(snapshot(&r), before, "nothing in the repository changed");
}

#[test]
fn a_submodule_with_only_work_tree_changes_stays_clean() {
    let Some(f) = fx() else { return };
    let (r, sub) = f.with_submodule("r");
    fs::write(sub.join("file.txt"), "edited inside\n").unwrap();
    fs::write(sub.join("new.txt"), "untracked inside\n").unwrap();
    for (mode, n, files) in modified_in(&f, &r) {
        assert_eq!((n, files), (0, Vec::<String>::new()), "{mode:?}");
    }
}

#[test]
fn an_uninitialized_submodule_stays_clean() {
    let Some(f) = fx() else { return };
    let (r, _) = f.with_submodule("r");
    f.git(&r, &["submodule", "deinit", "-q", "-f", "vendor/lib"]);
    for (mode, n, files) in modified_in(&f, &r) {
        assert_eq!((n, files), (0, Vec::<String>::new()), "{mode:?}");
    }
}

/// The submodule's own repository selects a clean filter for every file (its `info/attributes`)
/// and defines it (its config). A `git status` inside the submodule — a child that plain
/// `status` starts — would run it; ccwm's status must start none.
#[test]
fn a_submodule_runs_nothing_of_its_own() {
    let Some(f) = fx() else { return };
    let (r, sub) = f.with_submodule("r");
    let (script, sentinel) = f.sentinel_script("submodule-filter");
    f.git(
        &sub,
        &["config", "filter.subevil.clean", script.to_str().unwrap()],
    );
    let sub_git_dir = PathBuf::from(f.git(&sub, &["rev-parse", "--absolute-git-dir"]).trim());
    fs::create_dir_all(sub_git_dir.join("info")).unwrap();
    fs::write(sub_git_dir.join("info/attributes"), "* filter=subevil\n").unwrap();
    f.git(&sub, &["checkout", "-q", "HEAD~1"]);
    f.stat_dirty(&sub);
    // Control: plain status looks inside the submodule and runs its filter.
    f.git(&r, &["status", "--porcelain"]);
    assert!(
        sentinel.exists(),
        "control: plain git status runs the submodule's filter"
    );
    fs::remove_file(&sentinel).unwrap();
    f.stat_dirty(&sub);
    for run in assert_not_executed(&f, &r, &sentinel, "a submodule's filter") {
        assert_eq!(run.info.state, State::Ok, "{:?}", run.mode);
        assert_eq!(run.info.worktree.unwrap().modified, 1, "{:?}", run.mode);
    }
}

// ---- security acceptance test 3 -----------------------------------------------------------------

#[test]
fn acceptance_3_git_metadata_is_unchanged_by_every_operation() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    fs::write(r.join("untracked.txt"), "u\n").unwrap();
    f.git(
        &r,
        &["remote", "add", "origin", "https://example.invalid/x.git"],
    );
    let g = f.ccwm_git();

    // Control: plain `git status` rewrites the index of a stat-dirty file, so the snapshot can
    // see the kind of change we forbid.
    let control = f.repo("control");
    f.stat_dirty(&control);
    let before = git_dir_snapshot(&control);
    f.git(&control, &["status", "--porcelain"]);
    assert_ne!(
        git_dir_snapshot(&control),
        before,
        "control: plain git status should refresh the index"
    );

    f.stat_dirty(&r);
    let before = git_dir_snapshot(&r);
    for _ in 0..3 {
        let info = g.inspect(&r);
        assert_eq!(info.state, State::Ok);
        f.stat_dirty(&r);
    }
    // Detached HEAD and a worktree as well.
    let wt = f.root.join("wt");
    f.git(
        &r,
        &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
    );
    let before_wt = git_dir_snapshot(&r);
    let _ = before; // the worktree add above changed .git by design; compare from here on
    assert_eq!(g.inspect(&wt).state, State::Ok);
    assert_eq!(g.inspect(&r).state, State::Ok);
    assert_eq!(
        git_dir_snapshot(&r),
        before_wt,
        ".git (index, config, refs, objects) changed"
    );
    let index = fs::read(r.join(".git/index")).unwrap();
    let config = fs::read(r.join(".git/config")).unwrap();
    f.stat_dirty(&r);
    g.inspect(&r);
    assert_eq!(fs::read(r.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(r.join(".git/config")).unwrap(), config);
}

// ---- security acceptance test 4 -----------------------------------------------------------------

/// One inspection by ccwm in one status mode.
struct Run {
    mode: StatusMode,
    info: Info,
}

impl Fx {
    /// ccwm on the Git under test in every status mode it can run: its own, and safe mode on top
    /// of it when its own is the hardened one (v0.2.2).
    fn gits(&self) -> Vec<Git> {
        let own = self.ccwm_git();
        if own.status_mode() == StatusMode::Hardened {
            vec![own, self.safe_mode_git()]
        } else {
            vec![own]
        }
    }

    /// Plain Git's global configuration (the fixtures' `HOME`): `git config --global <args>`.
    fn global(&self, args: &[&str]) {
        let mut all = vec!["config", "--global"];
        all.extend_from_slice(args);
        self.git(&self.root, &all);
    }

    /// Forget the global configuration (between the cases of one test).
    fn clear_global(&self) {
        let _ = fs::remove_file(self.home.join(".gitconfig"));
    }
}

/// Run ccwm's inspection in every mode ([`Fx::gits`]); after each, assert the sentinel never
/// appeared and nothing in `.git` changed.
fn assert_not_executed(f: &Fx, dir: &Path, sentinel: &Path, what: &str) -> Vec<Run> {
    f.gits()
        .into_iter()
        .map(|g| {
            let mode = g.status_mode();
            let before = git_dir_snapshot(dir);
            let info = g.inspect(dir);
            assert!(
                !sentinel.exists(),
                "{what} ({mode:?}): the malicious command was executed"
            );
            assert_eq!(
                git_dir_snapshot(dir),
                before,
                "{what} ({mode:?}): .git changed"
            );
            assert_ne!(info.state, State::GitMissing);
            Run { mode, info }
        })
        .collect()
}

/// The state a filter configuration leads to: the repository's own filter keys are neutralized
/// by the hardened mode and refused by safe mode; filters of the user's global configuration are
/// neutralized by both.
fn filter_state(mode: StatusMode, repository_scoped: bool) -> State {
    if repository_scoped && mode == StatusMode::Safe {
        State::StatusDisabledLocalFilters
    } else {
        State::Ok
    }
}

/// [`assert_not_executed`], then the state of every run as [`filter_state`] predicts; status
/// really ran wherever it says `Ok` (so a neutralized driver was in reach).
fn assert_filter_outcome(f: &Fx, r: &Path, sentinel: &Path, what: &str, repository_scoped: bool) {
    for run in assert_not_executed(f, r, sentinel, what) {
        let want = filter_state(run.mode, repository_scoped);
        assert_eq!(run.info.state, want, "{what} ({:?})", run.mode);
        assert_eq!(
            run.info.worktree.is_some(),
            want == State::Ok,
            "{what} ({:?})",
            run.mode
        );
        assert_eq!(run.info.branch.as_deref(), Some("main"), "{what}");
    }
}

#[test]
fn acceptance_4_core_fsmonitor_is_never_run() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    let (script, sentinel) = f.sentinel_script("fsmonitor");
    f.git(&r, &["config", "core.fsmonitor", script.to_str().unwrap()]);
    // Control.
    f.git(&r, &["status", "--porcelain"]);
    assert!(
        sentinel.exists(),
        "control: plain git status runs core.fsmonitor"
    );
    fs::remove_file(&sentinel).unwrap();
    for run in assert_not_executed(&f, &r, &sentinel, "core.fsmonitor") {
        assert_eq!(run.info.state, State::Ok, "{:?}", run.mode);
    }
}

/// Set up a filter driver `evil` (clean and smudge) that writes `sentinel`, in `scope`.
fn evil_filter(f: &Fx, r: &Path, script: &Path, scope: &str) {
    let s = script.to_str().unwrap();
    for var in ["clean", "smudge"] {
        f.git(r, &["config", scope, &format!("filter.evil.{var}"), s]);
    }
}

/// Every place an attribute can select a driver, with the driver in the repository's own
/// configuration and in the user's global one. The global cases are the ones safe mode runs
/// `status` in (v0.2.2): without `--attr-source`, only nulling the driver stops it.
#[test]
fn acceptance_4_clean_filters_via_gitattributes_and_info_attributes_are_never_run() {
    let Some(f) = fx() else { return };
    for (case, (via, scope)) in [
        ("worktree .gitattributes", "--local"),
        (".git/info/attributes", "--local"),
        ("global attributes file", "--global"),
        ("worktree .gitattributes", "--global"),
        (".git/info/attributes", "--global"),
    ]
    .into_iter()
    .enumerate()
    {
        f.clear_global();
        let what = format!("{scope} filter selected by the {via}");
        let r = f.repo(&format!("r{case}"));
        let (script, sentinel) = f.sentinel_script(&format!("filter{case}"));
        evil_filter(&f, &r, &script, scope);
        match via {
            "worktree .gitattributes" => fs::write(r.join(".gitattributes"), "* filter=evil\n"),
            ".git/info/attributes" => {
                fs::create_dir_all(r.join(".git/info")).unwrap();
                fs::write(r.join(".git/info/attributes"), "* filter=evil\n")
            }
            _ => {
                let attrs = f.home.join("global-attributes");
                f.global(&["core.attributesFile", attrs.to_str().unwrap()]);
                fs::write(&attrs, "* filter=evil\n")
            }
        }
        .unwrap();
        f.stat_dirty(&r);
        f.git(&r, &["status", "--porcelain"]);
        assert!(
            sentinel.exists(),
            "control ({what}): plain git status runs the clean filter"
        );
        fs::remove_file(&sentinel).unwrap();
        f.stat_dirty(&r);
        assert_filter_outcome(&f, &r, &sentinel, &what, scope == "--local");
    }
    f.clear_global();
}

#[test]
fn acceptance_4_long_running_process_filters_are_never_started() {
    let Some(f) = fx() else { return };
    for (case, scope) in ["--local", "--global"].into_iter().enumerate() {
        f.clear_global();
        let r = f.repo(&format!("r{case}"));
        let (script, sentinel) = f.sentinel_script(&format!("process{case}"));
        f.git(
            &r,
            &[
                "config",
                scope,
                "filter.evil.process",
                script.to_str().unwrap(),
            ],
        );
        f.git(&r, &["config", scope, "filter.evil.required", "true"]);
        fs::create_dir_all(r.join(".git/info")).unwrap();
        fs::write(r.join(".git/info/attributes"), "* filter=evil\n").unwrap();
        fs::write(r.join(".gitattributes"), "* filter=evil\n").unwrap();
        f.stat_dirty(&r);
        let _ = f.git_cmd(&r, &["status", "--porcelain"]); // fails (bad protocol) but starts it
        assert!(
            sentinel.exists(),
            "control ({scope}): plain git status starts the process filter"
        );
        fs::remove_file(&sentinel).unwrap();
        f.stat_dirty(&r);
        let what = format!("{scope} filter.<name>.process");
        assert_filter_outcome(&f, &r, &sentinel, &what, scope == "--local");
    }
    f.clear_global();
}

/// `include.path` and `includeIf` pulling in a filter driver (and `core.fsmonitor`), from the
/// repository's own configuration and from the user's global one. An included file has the scope
/// of the file that includes it: safe mode refuses the first and neutralizes the second.
#[test]
fn acceptance_4_includes_and_include_if_pulling_in_vectors_are_neutralized() {
    let Some(f) = fx() else { return };
    for (case, scope) in ["--local", "--global"].into_iter().enumerate() {
        f.clear_global();
        let r = f.repo(&format!("r{case}"));
        let (fsm, fsm_sentinel) = f.sentinel_script(&format!("inc-fsmonitor{case}"));
        let (flt, flt_sentinel) = f.sentinel_script(&format!("inc-filter{case}"));
        let inc = f.root.join(format!("evil{case}.inc"));
        fs::write(
            &inc,
            format!(
                "[core]\n\tfsmonitor = {}\n[filter \"incl\"]\n\tclean = {}\n",
                fsm.display(),
                flt.display()
            ),
        )
        .unwrap();
        let inc2 = f.root.join(format!("evil{case}-cond.inc"));
        fs::write(
            &inc2,
            format!("[filter \"cond\"]\n\tclean = {}\n", flt.display()),
        )
        .unwrap();
        f.git(
            &r,
            &["config", scope, "include.path", inc.to_str().unwrap()],
        );
        f.git(
            &r,
            &[
                "config",
                scope,
                &format!("includeIf.gitdir:{}/.git.path", r.display()),
                inc2.to_str().unwrap(),
            ],
        );
        fs::write(
            r.join(".gitattributes"),
            "*.txt filter=incl\n*.md filter=cond\n",
        )
        .unwrap();
        fs::write(r.join("notes.md"), "n\n").unwrap();
        f.git(&r, &["add", "notes.md"]);
        f.git(&r, &["commit", "-q", "-m", "notes"]);
        // `*.txt`, not `*`: info/attributes outranks .gitattributes, and `*` would keep the
        // includeIf driver from ever being selected.
        fs::create_dir_all(r.join(".git/info")).unwrap();
        fs::write(r.join(".git/info/attributes"), "*.txt filter=incl\n").unwrap();
        let md = r.join("notes.md");
        f.stat_dirty(&r);
        stat_dirty_file(&md);
        f.git(&r, &["status", "--porcelain"]);
        assert!(
            fsm_sentinel.exists() && flt_sentinel.exists(),
            "control ({scope}): includes are honoured by plain git"
        );
        fs::remove_file(&fsm_sentinel).unwrap();
        fs::remove_file(&flt_sentinel).unwrap();
        // The `cond` driver alone (the includeIf file): proves that vector is live by itself.
        stat_dirty_file(&md); // the control's status refreshed the index
        f.git(&r, &["status", "--porcelain", "--", "notes.md"]);
        let _ = fs::remove_file(&fsm_sentinel);
        assert!(
            flt_sentinel.exists(),
            "control ({scope}): the includeIf driver runs on its own"
        );
        fs::remove_file(&flt_sentinel).unwrap();
        f.stat_dirty(&r);
        stat_dirty_file(&md);
        let what = format!("{scope} include.path/includeIf");
        assert_filter_outcome(&f, &r, &fsm_sentinel, &what, scope == "--local");
        assert!(
            !flt_sentinel.exists(),
            "{what}: an included filter executed"
        );
    }
    f.clear_global();
}

/// `diff.external`, textconv and the pager are reached only by commands ccwm never runs (`diff`,
/// a terminal); the controls prove the vectors are live. (`core.sshCommand` is reached by
/// `status` through a promisor lazy fetch: see the partial-clone tests below.)
#[test]
fn acceptance_4_diff_external_textconv_and_pager_are_not_reached() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    let (ext, ext_s) = f.sentinel_script("diff-external");
    let (tc, tc_s) = f.sentinel_script("textconv");
    let (pager, pager_s) = f.sentinel_script("pager");
    f.git(&r, &["config", "diff.external", ext.to_str().unwrap()]);
    f.git(&r, &["config", "diff.tc.textconv", tc.to_str().unwrap()]);
    f.git(&r, &["config", "core.pager", pager.to_str().unwrap()]);
    f.git(&r, &["config", "pager.status", "true"]);
    fs::write(r.join(".gitattributes"), "* diff=tc\n").unwrap();
    fs::write(r.join("file.txt"), "changed\n").unwrap();

    let _ = f.git_cmd(&r, &["diff"]);
    assert!(ext_s.exists(), "control: git diff runs diff.external");
    let _ = f.git_cmd(&r, &["diff", "--no-ext-diff"]);
    assert!(
        tc_s.exists(),
        "control: git diff --textconv runs the textconv driver"
    );
    for s in [&ext_s, &tc_s] {
        fs::remove_file(s).unwrap();
    }
    for (s, what) in [
        (&ext_s, "diff.external"),
        (&tc_s, "textconv"),
        (&pager_s, "core.pager / pager.status"),
    ] {
        for run in assert_not_executed(&f, &r, s, what) {
            assert_eq!(run.info.state, State::Ok, "{what} ({:?})", run.mode);
            assert_eq!(run.info.worktree.unwrap().modified, 1, "{what}");
        }
    }
}

impl Fx {
    /// A promisor partial clone whose `HEAD` commit object was removed, so `status` and `log -1`
    /// need an object only the promisor remote has. Returns the repository and the sentinel.
    fn promisor_repo(&self, vector: Promisor) -> (PathBuf, PathBuf) {
        let name = format!("{vector:?}").to_lowercase();
        let r = self.repo(&format!("promisor-{name}"));
        // A helper that records it ran and fails at once (Git must not wait for it).
        let (script, sentinel) = self.sentinel_script_with(&format!("promisor-{name}"), "exit 1");
        common::make_promisor(&r, vector, &script, &|args| self.git(&r, args));
        (r, sentinel)
    }

    /// Plain Git (no ccwm hardening) plus the given environment and options: `status`, then the
    /// `log -1` ccwm runs. Used for controls and to check each defense on its own.
    fn status_and_log_with(&self, dir: &Path, env: &[(&str, &str)], opts: &[&str]) {
        for args in [
            &["status", "--porcelain=v2", "--branch", "-z", "--", "."][..],
            &[
                "log",
                "-1",
                "--no-show-signature",
                "--no-notes",
                "--format=%H",
            ][..],
        ] {
            let mut c = Command::new(&self.git_bin);
            c.env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &self.home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("LC_ALL", "C")
                .envs(env.iter().copied())
                .current_dir(dir)
                .args(opts)
                .args(args)
                .stdin(std::process::Stdio::null());
            let _ = c.output().unwrap(); // fails either way: the object is missing
        }
    }
}

impl Fx {
    /// Whether the Git under test ignores `GIT_NO_LAZY_FETCH`, by behaviour, not by message (Git
    /// 2.45.0 and later honor it silently; the May 2024 backports warn): on a real promisor
    /// repository whose `ext::` transport is allowed, plain `git log -1` must run the transport
    /// helper (the control, proving the fetch is live), and with `GIT_NO_LAZY_FETCH=1` it runs it
    /// again exactly when the variable is ignored. Builds a promisor repository of its own.
    fn ignores_no_lazy_fetch_probe(&self) -> bool {
        let (r, sentinel) = self.promisor_repo(Promisor::Ext);
        let log = |extra: &[(&str, &str)]| {
            Command::new(&self.git_bin)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &self.home)
                .env("LC_ALL", "C")
                .envs(extra.iter().copied())
                .current_dir(&r)
                .args(["log", "-1"])
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
        };
        log(&[]);
        assert!(
            sentinel.exists(),
            "control: plain git log runs the promisor transport"
        );
        fs::remove_file(&sentinel).unwrap();
        log(&[("GIT_NO_LAZY_FETCH", "1")]);
        sentinel.exists()
    }
}

/// v0.2.2: ccwm's offline probe (a hand-written promisor repository, `GIT_TRACE`, an empty
/// `PATH`) agrees with plain Git on a real promisor repository — whether its transport helper
/// runs with `GIT_NO_LAZY_FETCH=1` — about whether the Git under test honors the variable. (The
/// first version of this cross-check read the "lazy fetching disabled" warning and failed in CI:
/// Git 2.45.0 and later honor the variable without it.)
#[test]
fn the_lazy_fetch_probe_agrees_with_a_real_promisor_repository() {
    let Some(f) = fx() else { return };
    let g = f.ccwm_git();
    let ignores = f.ignores_no_lazy_fetch_probe();
    assert_eq!(
        g.honors_no_lazy_fetch(),
        !ignores,
        "{}",
        f.git_bin.display()
    );
    assert_eq!(g.summary().honors_no_lazy_fetch, !ignores);
    // The probe leaves nothing behind in its scratch directory.
    assert!(
        !fs::read_dir(&f.root).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("git-probe-")),
        "probe directory left behind"
    );
    eprintln!(
        "NOTICE: {} honors GIT_NO_LAZY_FETCH: {}",
        f.git_bin.display(),
        !ignores
    );
}

/// Security acceptance test 4, promisor vector: with the `HEAD` object missing, plain `status`
/// (a command ccwm runs) lazily fetches through the repository's transport and executes the
/// helper; ccwm's `status`/`log` (and safe mode's `ls-files`) never do, and report the degraded
/// `partial_clone` state.
#[test]
fn acceptance_4_promisor_lazy_fetch_never_runs_a_transport() {
    let Some(f) = fx() else { return };
    for vector in PROMISORS {
        let (r, sentinel) = f.promisor_repo(vector);
        f.status_and_log_with(&r, &[], &[]);
        assert!(
            sentinel.exists(),
            "control ({vector:?}): plain git status/log runs the promisor transport"
        );
        fs::remove_file(&sentinel).unwrap();
        for _ in 0..2 {
            for Run { mode, info } in
                assert_not_executed(&f, &r, &sentinel, &format!("promisor {vector:?}"))
            {
                let want = Fx::promisor_state(&f.ccwm_git());
                assert_eq!(info.state, want, "{vector:?} ({mode:?})");
                assert!(info.worktree.is_none() && info.head.is_none(), "{vector:?}");
                assert_eq!(info.branch.as_deref(), Some("main"), "{vector:?}");
                assert!(
                    info.remote_url.is_some(),
                    "{vector:?}: the remote is still read"
                );
            }
        }
    }
}

/// Defense in depth: each of the three transport blocks stops every promisor vector on its own
/// (the per-protocol `-c` denies, the empty `GIT_ALLOW_PROTOCOL`, and `GIT_NO_LAZY_FETCH`, the
/// last only where this Git honors it).
#[test]
fn each_transport_block_alone_stops_the_promisor_vectors() {
    let Some(f) = fx() else { return };
    let protocol_denies: Vec<&str> = cc_workspace_manager::git::BASE_ARGS
        .windows(2)
        .filter(|w| w[0] == "-c" && w[1].starts_with("protocol."))
        .flat_map(|w| [w[0], w[1]])
        .collect();
    let honors_no_lazy_fetch = {
        let Some(probe) = fx() else { return };
        !probe.ignores_no_lazy_fetch_probe()
    };
    if !honors_no_lazy_fetch {
        eprintln!("NOTICE: this Git ignores GIT_NO_LAZY_FETCH; checking the other two blocks only");
    }
    /// One defense: its name, the environment it adds and the options it adds.
    struct Layer<'a> {
        what: &'a str,
        env: Vec<(&'a str, &'a str)>,
        opts: Vec<&'a str>,
    }
    let mut layers = vec![
        Layer {
            what: "-c protocol.<name>.allow=never",
            env: vec![],
            opts: protocol_denies,
        },
        Layer {
            what: "GIT_ALLOW_PROTOCOL=",
            env: vec![("GIT_ALLOW_PROTOCOL", "")],
            opts: vec![],
        },
    ];
    if honors_no_lazy_fetch {
        layers.push(Layer {
            what: "GIT_NO_LAZY_FETCH=1",
            env: vec![("GIT_NO_LAZY_FETCH", "1")],
            opts: vec![],
        });
    }
    for vector in PROMISORS {
        let (r, sentinel) = f.promisor_repo(vector);
        for l in &layers {
            f.status_and_log_with(&r, &l.env, &l.opts);
            assert!(
                !sentinel.exists(),
                "{} alone did not stop {vector:?}",
                l.what
            );
        }
    }
}

#[test]
fn acceptance_4_signature_verification_program_is_never_run() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    let (gpg, sentinel) = f.sentinel_script("gpg");
    // A commit carrying a (fake) signature header, written without any gpg.
    let tree = f.git(&r, &["rev-parse", "HEAD^{tree}"]);
    let parent = f.git(&r, &["rev-parse", "HEAD"]);
    let body = format!(
        "tree {}\nparent {}\nauthor A <a@example.invalid> 1700000000 +0000\ncommitter A <a@example.invalid> 1700000000 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n -----END PGP SIGNATURE-----\n\nsigned commit\n",
        tree.trim(),
        parent.trim()
    );
    let obj = r.join("commit.obj");
    fs::write(&obj, body).unwrap();
    let id = f.git(
        &r,
        &["hash-object", "-t", "commit", "-w", obj.to_str().unwrap()],
    );
    fs::remove_file(&obj).unwrap();
    f.git(&r, &["update-ref", "refs/heads/main", id.trim()]);
    f.git(&r, &["config", "log.showSignature", "true"]);
    f.git(&r, &["config", "gpg.program", gpg.to_str().unwrap()]);
    let _ = f.git_cmd(&r, &["log", "-1", "--format=%s"]);
    assert!(
        sentinel.exists(),
        "control: git log runs gpg.program with log.showSignature"
    );
    fs::remove_file(&sentinel).unwrap();
    for run in assert_not_executed(&f, &r, &sentinel, "log.showSignature + gpg.program") {
        assert_eq!(run.info.head.unwrap().subject, "signed commit");
    }
}

/// A driver name `-c` cannot carry exactly disables status in every mode — unless safe mode
/// already refused the repository for having a filter of its own.
#[test]
fn acceptance_4_a_filter_name_that_cannot_be_neutralized_disables_status() {
    let Some(f) = fx() else { return };
    for (case, scope) in ["--local", "--global"].into_iter().enumerate() {
        f.clear_global();
        let r = f.repo(&format!("r{case}"));
        let (script, sentinel) = f.sentinel_script(&format!("eqname{case}"));
        // `-c filter.x=y.clean=` would set the key `filter.x`, leaving this driver active.
        f.git(
            &r,
            &[
                "config",
                scope,
                "filter.x=y.clean",
                script.to_str().unwrap(),
            ],
        );
        fs::create_dir_all(r.join(".git/info")).unwrap();
        fs::write(r.join(".git/info/attributes"), "* filter=x=y\n").unwrap();
        f.stat_dirty(&r);
        f.git(&r, &["status", "--porcelain"]);
        assert!(
            sentinel.exists(),
            "control ({scope}): plain git status runs it"
        );
        fs::remove_file(&sentinel).unwrap();
        f.stat_dirty(&r);
        let what = format!("{scope} filter name containing '='");
        for Run { mode, info } in assert_not_executed(&f, &r, &sentinel, &what) {
            let want = if scope == "--local" && mode == StatusMode::Safe {
                State::StatusDisabledLocalFilters
            } else {
                State::StatusDisabledUnsafeConfig
            };
            assert_eq!(info.state, want, "{what} ({mode:?})");
            assert!(info.worktree.is_none());
            assert_eq!(info.branch.as_deref(), Some("main"));
        }
    }
    f.clear_global();
}

// ---- v0.1.0 review H1: arbitrary bytes in filter-driver names ------------------------------------

/// A small deterministic generator (xorshift64*): the fuzz-style tests need arbitrary bytes that
/// are the same on every run, not a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A driver name of 1 to 8 pieces: printable ASCII, a multi-byte character, or any byte a
    /// config file can hold in a subsection name (everything but NUL and newline).
    fn driver_name(&mut self) -> Vec<u8> {
        let mut name = Vec::new();
        for _ in 0..=self.below(8) {
            match self.below(4) {
                0 | 1 => name.push(0x21 + self.below(0x5e) as u8),
                2 => {
                    let chars = ['\u{e9}', '\u{65e5}', '\u{fffd}', '\u{1f600}', '\u{85}'];
                    let c = chars[self.below(chars.len() as u64) as usize];
                    name.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                _ => {
                    let b = 1 + self.below(255) as u8;
                    name.push(if b == b'\n' { 0xff } else { b });
                }
            }
        }
        name
    }
}

/// What §6 allows as a `-c filter.<name>.<var>=` override: the name exactly, or nothing.
fn exactly_representable(name: &[u8]) -> bool {
    std::str::from_utf8(name)
        .is_ok_and(|n| !n.is_empty() && !n.contains('=') && !n.chars().any(char::is_control))
}

/// The parser on raw `git config -z` output: a list is returned only when every name survives the
/// round trip unchanged; one name that does not refuses the whole list.
#[test]
fn filter_driver_names_are_exact_or_refused_for_arbitrary_bytes() {
    let mut rng = Rng(0x00c0_ffee_5eed_0001);
    let (mut exact, mut refused) = (0, 0);
    for _ in 0..20_000 {
        let name = rng.driver_name();
        let var = ["clean", "smudge", "process"][rng.below(3) as usize];
        let mut raw = b"filter.lfs.clean\ngit-lfs clean\0filter.".to_vec();
        raw.extend_from_slice(&name);
        raw.extend_from_slice(format!(".{var}\nprogram\0").as_bytes());
        match parse::filter_driver_names(&raw) {
            Some(names) => {
                assert!(exactly_representable(&name), "accepted {name:?}");
                let bytes: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
                assert_eq!(bytes, [b"lfs".as_slice(), name.as_slice()]);
                exact += 1;
            }
            None => {
                assert!(!exactly_representable(&name), "refused {name:?}");
                refused += 1;
            }
        }
    }
    assert!(
        exact > 1_000 && refused > 1_000,
        "{exact} exact, {refused} refused"
    );
}

/// One driver `name` in the config file `config` (whose other content is `base`), selected by
/// `.git/info/attributes` of `r` (which `--attr-source` does not neutralize).
fn install_named_filter(r: &Path, config: &Path, base: &[u8], name: &[u8], script: &Path) {
    let file = config;
    let mut config = base.to_vec();
    config.extend_from_slice(b"[filter \"");
    for b in name {
        if matches!(b, b'"' | b'\\') {
            config.push(b'\\');
        }
        config.push(*b);
    }
    config.extend_from_slice(format!("\"]\n\tclean = {}\n", script.display()).as_bytes());
    fs::write(file, config).unwrap();
    let mut attributes = b"* filter=".to_vec();
    attributes.extend_from_slice(name);
    attributes.push(b'\n');
    fs::write(r.join(".git/info/attributes"), attributes).unwrap();
}

/// Security acceptance test 4, fuzz-style (v0.1.0 review H1): a clean filter under a driver name
/// of arbitrary bytes never runs. A name `-c` carries exactly is neutralized (`Ok`); any other
/// name disables worktree status (`status_disabled_unsafe_config`), never an approximated
/// override. Every name has a **control** run with plain `git status`; the counters prove both
/// outcomes were exercised with a vector that is live without the mitigation. Each name is tried
/// in the repository's own configuration and in the user's global one (v0.2.2: safe mode refuses
/// the first outright and applies the exact-or-refuse rule to the second).
#[test]
fn acceptance_4_filter_driver_names_of_arbitrary_bytes_never_run() {
    let Some(f) = fx() else { return };
    let r = f.repo("r");
    fs::create_dir_all(r.join(".git/info")).unwrap();
    let base = fs::read(r.join(".git/config")).unwrap();
    let (script, sentinel) = f.sentinel_script("fuzzname");

    let mut names: Vec<Vec<u8>> = [
        b"evil".as_slice(),
        b"ev\xffil",               // the review's demonstration: invalid UTF-8
        b"caf\xe9",                // the review's demonstration: Latin-1
        "caf\u{e9}".as_bytes(),    // the same word in UTF-8: representable
        "ev\u{fffd}il".as_bytes(), // what a lossy decode of `ev\xffil` would have named
        b"x=y",
        b"a\x1bb",
        b"a\x7fb",
        b"\xc3",
        b"\xf0\x9f\x98",
        b"with\"quote",
        b"back\\slash",
        b"a.b.clean",
        b"-c",
        b"'$(touch x)'",
    ]
    .iter()
    .map(|n| n.to_vec())
    .collect();
    let mut rng = Rng(0x00c0_ffee_5eed_0002);
    names.extend((0..150).map(|_| rng.driver_name()));

    // Live controls per outcome: [neutralized, refused as not UTF-8, refused for another reason].
    let mut live = [0usize; 3];
    let global = f.home.join(".gitconfig");
    for (scope, name) in ["local", "global"]
        .into_iter()
        .flat_map(|scope| names.iter().map(move |n| (scope, n)))
    {
        let what = format!(
            "{scope} filter driver named {:?}",
            String::from_utf8_lossy(name)
        );
        if scope == "local" {
            install_named_filter(&r, &r.join(".git/config"), &base, name, &script);
        } else {
            fs::write(r.join(".git/config"), &base).unwrap();
            install_named_filter(&r, &global, b"", name, &script);
        }

        // Control: does plain Git run this driver? (Not for every name: an attribute value ends
        // at white space, so such a name cannot be selected.)
        f.stat_dirty(&r);
        let control = f.git_cmd(&r, &["status", "--porcelain"]);
        assert!(control.status.success(), "control for the {what} failed");
        let is_live = sentinel.exists();
        let _ = fs::remove_file(&sentinel);

        f.stat_dirty(&r);
        let representable = exactly_representable(name);
        for Run { mode, info } in assert_not_executed(&f, &r, &sentinel, &what) {
            let want = if scope == "local" && mode == StatusMode::Safe {
                State::StatusDisabledLocalFilters
            } else if representable {
                State::Ok
            } else {
                State::StatusDisabledUnsafeConfig
            };
            assert_eq!(info.state, want, "{what} ({mode:?})");
            assert_eq!(info.worktree.is_some(), want == State::Ok, "{what}");
            assert_eq!(info.branch.as_deref(), Some("main"), "{what}");
        }
        let class = if representable {
            0
        } else if std::str::from_utf8(name).is_err() {
            1
        } else {
            2
        };
        live[class] += usize::from(is_live);
    }
    f.clear_global();
    assert!(
        live.iter().all(|n| *n >= 5),
        "too few live controls (neutralized, not UTF-8, otherwise refused): {live:?}"
    );
}

// ---- v0.2.2: safe mode (Git 2.26.0 to 2.40.x) --------------------------------------------------

/// Safe mode refuses a repository for **any** `filter.*` key of its own — local or worktree scope,
/// a file included from either, a key that names no command — and runs status when the only
/// filter keys are the user's global ones.
#[test]
fn safe_mode_refuses_every_repository_scoped_filter_key_and_runs_otherwise() {
    let Some(f) = fx() else { return };
    let g = f.safe_mode_git();
    let inc = f.root.join("plain.inc");
    fs::write(&inc, "[filter \"x\"]\n\trequired = false\n").unwrap();
    type Setup<'a> = &'a dyn Fn(&Fx, &Path);
    let cases: [(&str, Setup); 6] = [
        ("a local key that names no command", &|f, r| {
            f.git(r, &["config", "filter.x.required", "true"]);
        }),
        ("a local key without a value", &|_, r| {
            let mut c = fs::read(r.join(".git/config")).unwrap();
            c.extend_from_slice(b"[filter \"x\"]\n\tclean\n");
            fs::write(r.join(".git/config"), c).unwrap();
        }),
        ("a local driver with a harmless name", &|f, r| {
            f.git(r, &["config", "filter.lfs.clean", "git-lfs clean -- %f"]);
        }),
        ("a worktree-scope key", &|f, r| {
            f.git(r, &["config", "extensions.worktreeConfig", "true"]);
            f.git(r, &["config", "--worktree", "filter.x.smudge", "cat"]);
        }),
        ("a local include.path", &|f, r| {
            f.git(r, &["config", "include.path", inc.to_str().unwrap()]);
        }),
        ("a local includeIf", &|f, r| {
            f.git(
                r,
                &[
                    "config",
                    &format!("includeIf.gitdir:{}/.git.path", r.display()),
                    inc.to_str().unwrap(),
                ],
            );
        }),
    ];
    for (i, (what, setup)) in cases.into_iter().enumerate() {
        let r = f.repo(&format!("r{i}"));
        assert_eq!(g.inspect(&r).state, State::Ok, "{what}: before");
        setup(&f, &r);
        let info = g.inspect(&r);
        assert_eq!(info.state, State::StatusDisabledLocalFilters, "{what}");
        assert!(info.worktree.is_none(), "{what}");
        assert_eq!(info.branch.as_deref(), Some("main"), "{what}");
        assert!(
            info.head.is_some(),
            "{what}: the latest commit is still read"
        );
    }
    // The user's global filters (git-lfs installs them there) are neutralized, not refused.
    f.global(&["filter.lfs.clean", "git-lfs clean -- %f"]);
    f.global(&["filter.lfs.required", "true"]);
    f.global(&["include.path", inc.to_str().unwrap()]);
    let r = f.repo("global-only");
    let info = g.inspect(&r);
    assert_eq!(info.state, State::Ok);
    assert!(info.worktree.is_some());
    f.clear_global();
}

/// Safe mode's guard against the known CVE-2022-23521 trigger: an attributes file Git would read
/// that is 100 MiB or more (sparse here), or is not a regular file, disables status for that
/// repository — the top-level `.gitattributes` (tracked or not), a tracked nested one,
/// `info/attributes` (of the common Git directory, also for a linked worktree). The hardened mode
/// does not need it.
#[test]
fn safe_mode_refuses_attributes_files_that_are_too_large_or_not_regular() {
    let Some(f) = fx() else { return };
    let g = f.safe_mode_git();
    let big = |p: &Path| {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let file = fs::File::create(p).unwrap();
        file.set_len(cc_workspace_manager::git::MAX_ATTRIBUTES_FILE)
            .unwrap();
    };
    type Setup<'a> = &'a dyn Fn(&Fx, &Path) -> PathBuf;
    let cases: [(&str, Setup); 7] = [
        ("an untracked top-level .gitattributes", &|_, r| {
            big(&r.join(".gitattributes"));
            r.to_path_buf()
        }),
        (
            "a tracked nested .gitattributes, seen from another folder",
            &|f, r| {
                fs::create_dir_all(r.join("sub/deep")).unwrap();
                fs::create_dir_all(r.join("app")).unwrap();
                fs::write(r.join("sub/deep/.gitattributes"), "*.txt text\n").unwrap();
                f.git(r, &["add", "sub/deep/.gitattributes"]);
                f.git(r, &["commit", "-q", "-m", "attributes"]);
                big(&r.join("sub/deep/.gitattributes"));
                r.join("app")
            },
        ),
        ("info/attributes", &|_, r| {
            big(&r.join(".git/info/attributes"));
            r.to_path_buf()
        }),
        (
            "info/attributes of the common directory, from a linked worktree",
            &|f, r| {
                let wt = f
                    .root
                    .join(format!("{}-wt", r.file_name().unwrap().to_string_lossy()));
                f.git(
                    r,
                    &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
                );
                big(&r.join(".git/info/attributes"));
                wt
            },
        ),
        ("a symbolic link", &|_, r| {
            fs::write(r.join("attrs"), "*.txt text\n").unwrap();
            std::os::unix::fs::symlink("attrs", r.join(".gitattributes")).unwrap();
            r.to_path_buf()
        }),
        ("a FIFO (Git would block reading it)", &|_, r| {
            let made = Command::new("mkfifo")
                .arg(r.join(".gitattributes"))
                .status()
                .unwrap();
            assert!(made.success());
            r.to_path_buf()
        }),
        ("a directory", &|_, r| {
            fs::create_dir(r.join(".gitattributes")).unwrap();
            r.to_path_buf()
        }),
    ];
    for (i, (what, setup)) in cases.into_iter().enumerate() {
        let r = f.repo(&format!("r{i}"));
        fs::create_dir_all(r.join(".git/info")).unwrap();
        fs::write(r.join(".git/info/attributes"), "*.md text\n").unwrap();
        fs::write(r.join(".gitattributes"), "*.txt text\n").unwrap();
        let dir = r.clone();
        assert_eq!(
            g.inspect(&dir).state,
            State::Ok,
            "{what}: small regular files"
        );
        fs::remove_file(r.join(".gitattributes")).unwrap();
        let dir = setup(&f, &r);
        f.stat_dirty(&r);
        let started = std::time::Instant::now();
        let info = g.inspect(&dir);
        assert_eq!(info.state, State::StatusDisabledAttributesFile, "{what}");
        assert!(info.worktree.is_none(), "{what}");
        assert!(
            info.head.is_some(),
            "{what}: the latest commit is still read"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "{what}: refused before Git read anything"
        );
        if f.mode() == StatusMode::Hardened && !what.starts_with("info") {
            // `--attr-source` keeps worktree attributes files out of reach.
            assert_eq!(f.ccwm_git().inspect(&dir).state, State::Ok, "{what}");
        }
    }
}

/// Test 5 for safe mode (`strace`): every program ccwm's inspection starts — through filters,
/// includes, fsmonitor, the promisor transports — is the Git under test itself. (Before v0.2.2,
/// `-c core.fsmonitor=false` made Git older than 2.36 run a program named `false`.)
#[test]
fn safe_mode_starts_no_program_but_git() {
    let Some(f) = fx() else { return };
    if Command::new("strace").arg("-V").output().is_err() {
        common::skipped_coverage("strace is not installed: safe mode's exec trace not checked");
        return;
    }
    let real = fs::canonicalize(&f.git_bin).unwrap();
    // Absolute: the lazy-fetch probe runs Git with an empty `PATH`.
    let strace =
        cc_workspace_manager::paths::find_executable("strace", std::env::var_os("PATH").as_deref())
            .expect("strace on PATH");
    let traces = f.root.join("traces");
    fs::create_dir(&traces).unwrap();
    // A `git` that traces the Git under test (and everything it starts) into one file per call.
    let traced = f.root.join("git-traced");
    let version = if f.mode() == StatusMode::Safe {
        String::new()
    } else {
        "case \"$*\" in *--version*) echo 'git version 2.40.1'; exit 0;; esac\n".to_string()
    };
    common::write_executable(
        &traced,
        &format!(
            "#!/bin/sh\n{version}exec '{}' -f -qq -s 256 -e trace=execve -o '{}/trace.'$$ '{}' \"$@\"\n",
            strace.display(),
            traces.display(),
            real.display()
        ),
    );
    // The probe runs (traced) like every other call.
    let g = Git::detect(Some(traced), &f.home, false).with_lazy_fetch_probe(&f.root);
    assert_eq!(g.status_mode(), StatusMode::Safe);
    assert_eq!(
        g.honors_no_lazy_fetch(),
        fx().is_some_and(|other| !other.ignores_no_lazy_fetch_probe()),
        "the probe through the tracing wrapper agrees with a real promisor repository"
    );

    let mut repos = Vec::new();
    // Every vector of test 4 that safe mode lets status run with, and the refused ones.
    let (script, sentinel) = f.sentinel_script("traced");
    let s = script.to_str().unwrap();
    let r = f.repo("fsmonitor");
    f.git(&r, &["config", "core.fsmonitor", s]);
    repos.push((r, State::Ok));
    let r = f.repo("global-filter");
    f.global(&["filter.evil.clean", s]);
    f.global(&["filter.evil.process", s]);
    fs::write(r.join(".gitattributes"), "* filter=evil\n").unwrap();
    f.stat_dirty(&r);
    repos.push((r, State::Ok));
    let r = f.repo("local-filter");
    f.git(&r, &["config", "filter.evil2.clean", s]);
    repos.push((r, State::StatusDisabledLocalFilters));
    for vector in PROMISORS {
        repos.push((f.promisor_repo(vector).0, Fx::promisor_state(&g)));
    }
    for (r, want) in &repos {
        let info = g.inspect(r);
        assert_eq!(info.state, *want, "{}", r.display());
    }
    f.clear_global();
    assert!(!sentinel.exists(), "a vector executed");

    // No exception for any Git: a lazy `fetch` child is a violation like any other program (on
    // a Git that ignores `GIT_NO_LAZY_FETCH`, ccwm runs neither `status` nor `log` in a partial
    // clone), and a failed `execve` counts too (test 5 counts it).
    let identity = |p: &Path| {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
    };
    let mut execs = 0;
    for entry in fs::read_dir(&traces).unwrap() {
        let trace = fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in trace.lines().filter(|l| l.contains("execve(")) {
            execs += 1;
            // execve("<program>", ["argv0", "arg", ...], ...): the quoted strings in order.
            let quoted: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
            let program = Path::new(quoted.first().copied().unwrap_or_default());
            assert!(
                identity(program).is_some() && identity(program) == identity(&real),
                "safe mode started something other than the Git under test: {line}"
            );
            assert_eq!(
                program.file_name().and_then(|n| n.to_str()),
                Some("git"),
                "a Git helper program, not git itself: {line}"
            );
            let mut args = quoted.iter().skip(2);
            let sub = loop {
                match args.next().copied() {
                    Some("-c") => {
                        args.next();
                    }
                    Some("--version") => break "--version",
                    Some(a) if a.starts_with('-') => {}
                    other => break other.unwrap_or_default(),
                }
            };
            assert!(
                [
                    "--version",
                    "rev-parse",
                    "status",
                    "log",
                    "config",
                    "ls-files"
                ]
                .contains(&sub),
                "a Git subcommand outside the allowlist: {line}"
            );
        }
    }
    eprintln!(
        "NOTICE: {} honors GIT_NO_LAZY_FETCH: {}; {execs} execs traced, all the Git under test running an allowlisted subcommand",
        f.git_bin.display(),
        g.honors_no_lazy_fetch()
    );
    assert!(execs >= 20, "only {execs} execs traced");
}
