//! The only module that runs `git` (REQUIREMENTS.md §6).
//!
//! Allowlisted invocations only (`--version`, `rev-parse`, `config --get-regexp` for filter drivers,
//! `status --porcelain=v2`, `log -1` with a fixed format, `config --get`, and in safe mode
//! `ls-files` for the attributes files), each with the hardening flags, an empty environment plus
//! the six §6 variables, no shell, a 5 s timeout that kills the process group, and bounded output.
//! Every `status` nulls every filter driver Git reports in any scope; a driver name that `-c`
//! cannot express safely disables status for that repository (fail closed). With Git 2.41.0 or
//! later `status` also passes `--attr-source=<empty tree>`. Older Git (from 2.26.0) runs in **safe
//! mode** ([`StatusMode::Safe`]): `status` runs only in a repository whose own configuration
//! defines no `filter.*` key and whose attributes files are small regular files. Every transport is blocked in three ways a
//! repository cannot override (`GIT_ALLOW_PROTOCOL=` empty, `-c protocol.<name>.allow=never`,
//! `GIT_NO_LAZY_FETCH=1`), because a promisor partial clone makes `status` and `log` fetch missing
//! objects on their own. These flags are mitigations, **not a sandbox**: the Landlock ruleset the
//! daemon applied is inherited by every Git process.

pub mod parse;
pub mod run;

use parse::{Commit, Files, Version};
use run::{Output, RunError};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const TIMEOUT: Duration = Duration::from_secs(5);
/// Concurrent Git processes (§6).
pub const MAX_CONCURRENT: usize = 4;
const MAX_STDOUT: usize = 8 * 1024 * 1024;
/// Git's built-in empty tree: `--attr-source` reads attributes from it, so worktree
/// `.gitattributes` cannot select a filter driver (and nothing is written to the object store).
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Global options on every invocation (§6). `--no-pager` is extra belt and braces: Git has no
/// terminal here, so it would not page anyway. `protocol.allow=never` alone is not enough: a
/// per-protocol `protocol.<name>.allow` in the repository's config outranks the generic setting,
/// while the per-protocol settings given here with `-c` outrank the repository's.
pub const BASE_ARGS: [&str; 22] = [
    "--no-pager",
    "--no-optional-locks",
    "-c",
    // Empty, not `false`: Git before 2.36 takes `core.fsmonitor` as a hook path and runs a
    // program named `false` (v0.2.2, verified on 2.34.1); empty means "off" in every version.
    "core.fsmonitor=",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "protocol.ssh.allow=never",
    "-c",
    "protocol.file.allow=never",
    "-c",
    "protocol.git.allow=never",
    "-c",
    "protocol.http.allow=never",
    "-c",
    "protocol.https.allow=never",
];

/// The child environment besides `PATH` and `HOME` (§6). `GIT_ALLOW_PROTOCOL` set to the empty
/// list allows no transport at all (remote helpers included) and overrides any configuration;
/// `GIT_NO_LAZY_FETCH=1` stops a promisor partial clone from fetching missing objects (honored
/// by Git 2.45.0 and by distribution builds carrying the CVE-2024-32465 fix, e.g. Ubuntu's
/// 2.43.0-1ubuntu7.1+; older Git ignores it and the transport block above still applies).
pub const ENV: [(&str, &str); 6] = [
    ("LC_ALL", "C"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_ALLOW_PROTOCOL", ""),
    ("GIT_NO_LAZY_FETCH", "1"),
];

/// What we know about Git for one project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Everything that could be read was read.
    Ok,
    NotGit,
    /// No usable `git` executable.
    GitMissing,
    /// Git refused the repository (`safe.directory`, dubious ownership). Never overridden.
    UnsafeRepository,
    /// Worktree status not run: Git is older than safe mode supports (2.26.0) and
    /// `git.allow_unhardened_status` is off.
    StatusDisabledOldGit,
    /// Safe mode (Git older than 2.41.0): the repository's own configuration (`local` or
    /// `worktree` scope, includes from them) has a `filter.*` key, so `status` is not run.
    StatusDisabledLocalFilters,
    /// Safe mode: an attributes file Git would read is 100 MiB or more, or not a regular file.
    StatusDisabledAttributesFile,
    /// Worktree status not run: a filter driver name cannot be neutralized safely.
    StatusDisabledUnsafeConfig,
    /// Worktree status failed in a promisor partial clone: objects it needs are not local, and
    /// ccwm never fetches them.
    PartialClone,
    /// A partial clone on a Git that ignores `GIT_NO_LAZY_FETCH` (v0.2.2): neither `status` nor
    /// `log` is run, because either would start a lazy `git fetch` child (stopped before any
    /// transport, but a program outside the allowlist all the same).
    PartialCloneNoLazyFetch,
    Timeout,
    Error,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotGit => "not_git",
            Self::GitMissing => "git_missing",
            Self::UnsafeRepository => "unsafe_repository",
            Self::StatusDisabledOldGit => "status_disabled_old_git",
            Self::StatusDisabledLocalFilters => "status_disabled_local_filters",
            Self::StatusDisabledAttributesFile => "status_disabled_attributes_file",
            Self::StatusDisabledUnsafeConfig => "status_disabled_unsafe_config",
            Self::PartialClone => "partial_clone",
            Self::PartialCloneNoLazyFetch => "partial_clone_no_lazy_fetch",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Ok,
            Self::NotGit,
            Self::GitMissing,
            Self::UnsafeRepository,
            Self::StatusDisabledOldGit,
            Self::StatusDisabledLocalFilters,
            Self::StatusDisabledAttributesFile,
            Self::StatusDisabledUnsafeConfig,
            Self::PartialClone,
            Self::PartialCloneNoLazyFetch,
            Self::Timeout,
            Self::Error,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }
}

/// Worktree status (counts are exact; file lists are capped, see [`parse::MAX_LISTED_FILES`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkTree {
    pub staged: u32,
    pub modified: u32,
    pub untracked: u32,
    pub files: Files,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub state: State,
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    /// `None` when status was not run (disabled, refused, error).
    pub worktree: Option<WorkTree>,
    pub head: Option<Commit>,
    /// Sanitized (no credentials).
    pub remote_url: Option<String>,
}

impl Info {
    pub fn only(state: State) -> Self {
        Self {
            state,
            branch: None,
            detached: false,
            upstream: None,
            ahead: None,
            behind: None,
            worktree: None,
            head: None,
            remote_url: None,
        }
    }
}

/// The located `git` executable and what it supports. Detected once at startup.
#[derive(Debug, Clone)]
pub struct Git {
    program: Option<PathBuf>,
    version: Option<Version>,
    allow_unhardened: bool,
    home: PathBuf,
    path_env: OsString,
    /// This Git honors `GIT_NO_LAZY_FETCH` ([`Git::with_lazy_fetch_probe`]); `false` until
    /// probed (fail closed: partial clones are then not inspected).
    honors_no_lazy_fetch: bool,
}

/// How worktree `status` runs with this Git (§6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusMode {
    /// Git ≥ 2.41.0: `--attr-source=<empty tree>` and every filter driver nulled.
    Hardened,
    /// 2.26.0 ≤ Git < 2.41.0 (v0.2.2): every filter driver nulled, and `status` runs only in a
    /// repository whose own configuration has no `filter.*` key and whose attributes files are
    /// small regular files; otherwise that repository's status is disabled.
    Safe,
    /// Git < 2.41.0 with `git.allow_unhardened_status`: every driver nulled, nothing refused.
    Unhardened,
    /// Git < 2.26.0 (and no opt-in), or no usable Git: no worktree status.
    Disabled,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GitSummary {
    pub program: Option<String>,
    pub version: Option<String>,
    /// Worktree status runs with `--attr-source` (Git ≥ 2.41.0).
    pub hardened_status: bool,
    /// Worktree status runs although it cannot be hardened (`git.allow_unhardened_status`).
    pub unhardened_status_allowed: bool,
    /// v0.2.2: how worktree status runs.
    pub status_mode: StatusMode,
    /// v0.2.2: this Git honors `GIT_NO_LAZY_FETCH` (probed at start); otherwise partial clones
    /// show "status unavailable" (`partial_clone_no_lazy_fetch`).
    pub honors_no_lazy_fetch: bool,
}

/// The Git versions the hardened status was verified on (reported by `ccwm doctor`).
pub const TESTED_HARDENED: &str = "2.43.0";
/// The Git versions safe mode was verified on (v0.2.2: upstream source builds; the full Git test
/// suite, security acceptance test 4 included, ran against each).
pub const TESTED_SAFE: &str = "2.26.0, 2.34.1 and 2.40.1";

/// Git's own limit for an attributes file (from 2.39.1, the CVE-2022-23521 fix): a file of this
/// size or more is not read. Safe mode does not run `status` when one is that large (§6).
pub const MAX_ATTRIBUTES_FILE: u64 = 100 * 1024 * 1024;

/// The outcome of a `status` attempt that did not fail.
enum StatusOutcome {
    Ran(parse::Status),
    /// Not run for this repository; the state says why.
    Refused(State),
}

/// First executable `git` on `path` (absolute entries only).
pub fn find_on_path(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    crate::paths::find_executable("git", path)
}

impl Git {
    /// Locate `git` (`program`, normally from [`find_on_path`]) and read its version.
    pub fn detect(program: Option<PathBuf>, home: &Path, allow_unhardened: bool) -> Self {
        let mut path_env = OsString::new();
        if let Some(dir) = program.as_deref().and_then(Path::parent) {
            path_env.push(dir);
            path_env.push(":");
        }
        path_env.push("/usr/bin:/bin");
        let mut git = Self {
            program,
            version: None,
            allow_unhardened,
            home: home.to_path_buf(),
            path_env,
            honors_no_lazy_fetch: false,
        };
        git.version = git
            .run(Path::new("/"), &["--version"])
            .ok()
            .filter(Output::success)
            .and_then(|o| parse::parse_version(&String::from_utf8_lossy(&o.stdout)));
        if git.version.is_none() {
            git.program = None; // not a working git
        }
        git
    }

    pub fn available(&self) -> bool {
        self.program.is_some()
    }

    pub fn hardened(&self) -> bool {
        self.status_mode() == StatusMode::Hardened
    }

    pub fn status_mode(&self) -> StatusMode {
        match self.version {
            _ if !self.available() => StatusMode::Disabled,
            Some(v) if v >= parse::MIN_HARDENED => StatusMode::Hardened,
            _ if self.allow_unhardened => StatusMode::Unhardened,
            Some(v) if v >= parse::MIN_SAFE_MODE => StatusMode::Safe,
            _ => StatusMode::Disabled,
        }
    }

    pub fn summary(&self) -> GitSummary {
        let status_mode = self.status_mode();
        GitSummary {
            program: self.program.as_ref().map(|p| p.display().to_string()),
            version: self.version.map(|Version(a, b, c)| format!("{a}.{b}.{c}")),
            hardened_status: status_mode == StatusMode::Hardened,
            unhardened_status_allowed: status_mode == StatusMode::Unhardened,
            status_mode,
            honors_no_lazy_fetch: self.honors_no_lazy_fetch,
        }
    }

    pub fn honors_no_lazy_fetch(&self) -> bool {
        self.honors_no_lazy_fetch
    }

    /// Decide once, offline, whether this Git honors `GIT_NO_LAZY_FETCH` (v0.2.2): upstream from
    /// 2.45.0 and the May 2024 maintenance releases (2.39.4, 2.40.2, 2.41.1, 2.42.2, 2.43.4,
    /// 2.44.1), and distribution builds with the CVE-2024-32465 fix, which keep their old version
    /// number — so it is probed, not read from the version. In a new private directory below
    /// `scratch` (the daemon's runtime directory, writable inside its sandbox) a hand-written
    /// promisor repository whose `HEAD` commit is missing is read with `git log -1`, the same
    /// allowlisted command ccwm runs, twice under `GIT_TRACE`: without the variable (the control:
    /// Git must try to fetch, or the probe proves nothing) and with it (Git must not try). `PATH`
    /// and `GIT_EXEC_PATH` name an empty directory, so an attempted fetch child is never even
    /// executed, and `GIT_ALLOW_PROTOCOL=` stops an in-process one (Git before 2.29). Anything
    /// unexpected is "does not honor" (fail closed). The directory is removed afterwards.
    #[must_use]
    pub fn with_lazy_fetch_probe(mut self, scratch: &Path) -> Self {
        self.honors_no_lazy_fetch = self.program.is_some() && self.probe_no_lazy_fetch(scratch);
        self
    }

    fn probe_no_lazy_fetch(&self, scratch: &Path) -> bool {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let Some(program) = &self.program else {
            return false;
        };
        let dir = scratch.join(format!(
            "git-probe-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let result = write_probe_repository(&dir).ok().map(|()| {
            let attempted = |no_lazy_fetch: bool| {
                let trace = dir.join(if no_lazy_fetch { "trace-env" } else { "trace" });
                let mut cmd = crate::sandbox::child_command(program);
                cmd.env_clear()
                    .env("PATH", dir.join("empty"))
                    .env("GIT_EXEC_PATH", dir.join("empty"))
                    .env("HOME", &dir)
                    .env("GIT_TRACE", &trace)
                    .envs(ENV.into_iter().filter(|(k, _)| *k != "GIT_NO_LAZY_FETCH"))
                    .current_dir(dir.join("repo"))
                    .args(BASE_ARGS)
                    .args([
                        "log",
                        "-1",
                        "--no-show-signature",
                        "--no-notes",
                        "--format=%H",
                    ]);
                if no_lazy_fetch {
                    cmd.env("GIT_NO_LAZY_FETCH", "1");
                }
                let out = run::run(cmd, TIMEOUT, 64 * 1024).ok()?;
                let trace = std::fs::read_to_string(&trace).unwrap_or_default();
                Some(lazy_fetch_attempted(&trace, &out.stderr_text()))
            };
            honors_from(attempted(false), attempted(true))
        });
        let _ = std::fs::remove_dir_all(&dir);
        result.unwrap_or(false)
    }

    /// The exact command line for `args` in `dir`: base flags, then `args`; empty environment plus
    /// the §6 variables; built with [`crate::sandbox::child_command`] like every daemon child.
    pub fn command(&self, dir: &Path, args: &[&str]) -> Option<std::process::Command> {
        let program = self.program.as_ref()?;
        let mut cmd = crate::sandbox::child_command(program);
        cmd.env_clear()
            .env("PATH", &self.path_env)
            .env("HOME", &self.home)
            .envs(ENV)
            .current_dir(dir)
            .args(BASE_ARGS)
            .args(args);
        Some(cmd)
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Result<Output, RunError> {
        let cmd = self
            .command(dir, args)
            .ok_or_else(|| RunError::Spawn(std::io::Error::other("git is not available")))?;
        run::run(cmd, TIMEOUT, MAX_STDOUT)
    }

    /// Inspect the repository containing `dir` (blocking; at most five Git processes).
    pub fn inspect(&self, dir: &Path) -> Info {
        if !self.available() {
            return Info::only(State::GitMissing);
        }
        match self.inspect_inner(dir) {
            Ok(info) => info,
            Err(state) => Info::only(state),
        }
    }

    fn inspect_inner(&self, dir: &Path) -> Result<Info, State> {
        // 1. Is this a work tree, and which?
        let top = self.checked(dir, &["rev-parse", "--show-toplevel"])?;
        let top = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim_end_matches('\n'));
        // A repository at the home directory (dotfiles) is not this project's repository.
        if top == self.home && dir != self.home {
            return Err(State::NotGit);
        }
        let mut info = Info::only(State::Ok);

        // 2. A partial clone on a Git that ignores `GIT_NO_LAZY_FETCH`: `status` and `log` would
        // start a lazy `git fetch` child, so neither runs (in every status mode). Only what reads
        // no object is left: the branch (a ref) and the remote URL (config).
        let lazy_fetch_risk = !self.honors_no_lazy_fetch && self.partial_clone_config(dir)?;
        let mode = self.status_mode();
        if lazy_fetch_risk {
            info.state = State::PartialCloneNoLazyFetch;
            info.branch = self.branch_without_status(dir);
        } else if mode == StatusMode::Disabled {
            info.state = State::StatusDisabledOldGit;
            info.branch = self.branch_without_status(dir);
        } else {
            match self.status(dir, mode) {
                Ok(StatusOutcome::Ran(st)) => {
                    info.branch = st.branch;
                    info.detached = st.detached;
                    info.upstream = st.upstream;
                    info.ahead = st.ahead;
                    info.behind = st.behind;
                    info.worktree = Some(WorkTree {
                        staged: st.staged,
                        modified: st.modified,
                        untracked: st.untracked,
                        files: st.files,
                    });
                }
                Ok(StatusOutcome::Refused(state)) => {
                    info.state = state;
                    info.branch = self.branch_without_status(dir);
                }
                // Objects status needs are missing and ccwm never fetches them: degrade, keep
                // what can still be read (branch, latest commit if present, remote).
                Err(State::Error) if self.is_partial_clone(dir) => {
                    info.state = State::PartialClone;
                    info.branch = self.branch_without_status(dir);
                }
                Err(state) => return Err(state),
            }
        }

        // 3. Latest commit (none on an unborn branch). Signatures are never verified: that would
        // run `gpg.program`, which repository config can choose.
        info.head = (!lazy_fetch_risk)
            .then(|| {
                self.run(
                    dir,
                    &[
                        "log",
                        "-1",
                        "--no-show-signature",
                        "--no-notes",
                        "--format=%H%x00%s%x00%an%x00%at",
                    ],
                )
            })
            .and_then(Result::ok)
            .filter(Output::success)
            .and_then(|o| parse::parse_log(&o.stdout));

        // 4. Remote URL of the upstream remote (else origin), sanitized.
        let remote = info
            .branch
            .as_deref()
            .filter(|_| info.upstream.is_some())
            .and_then(|b| self.config_get(dir, &format!("branch.{b}.remote")))
            .filter(|r| r != ".")
            .unwrap_or_else(|| "origin".to_string());
        info.remote_url = self
            .config_get(dir, &format!("remote.{remote}.url"))
            .map(|u| parse::sanitize_remote_url(&u));
        Ok(info)
    }

    /// Run and classify failures (no repository, refused repository, timeout, other errors).
    fn checked(&self, dir: &Path, args: &[&str]) -> Result<Output, State> {
        match self.run(dir, args) {
            Ok(o) if o.success() => Ok(o),
            Ok(o) => Err(classify_failure(&o.stderr_text())),
            Err(RunError::Timeout) => Err(State::Timeout),
            Err(_) => Err(State::Error),
        }
    }

    /// A promisor partial clone: `extensions.partialClone`, any `remote.<name>.promisor` or any
    /// `remote.<name>.partialCloneFilter`, in any scope, includes resolved (reading config never
    /// executes anything). A failed read is an error, never "not a partial clone".
    fn partial_clone_config(&self, dir: &Path) -> Result<bool, State> {
        self.config_regexp(
            dir,
            false,
            r"^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$",
        )
        .map(|raw| parse::any_promisor(&raw))
    }

    fn is_partial_clone(&self, dir: &Path) -> bool {
        self.partial_clone_config(dir).unwrap_or(false)
    }

    /// `git config -z [--show-scope] --get-regexp <regexp>` (reading config never executes
    /// anything; includes and `includeIf` are resolved). No matching key is an empty output.
    fn config_regexp(&self, dir: &Path, scoped: bool, regexp: &str) -> Result<Vec<u8>, State> {
        let mut args = vec!["config", "-z"];
        if scoped {
            args.push("--show-scope");
        }
        args.extend(["--get-regexp", regexp]);
        match self.run(dir, &args) {
            Ok(o) if o.success() => Ok(o.stdout),
            Ok(o) if o.code == Some(1) => Ok(Vec::new()), // no matching keys
            Ok(o) => Err(classify_failure(&o.stderr_text())),
            Err(RunError::Timeout) => Err(State::Timeout),
            Err(_) => Err(State::Error),
        }
    }

    /// Worktree status in `mode` (not [`StatusMode::Disabled`]), or the reason it was not run.
    fn status(&self, dir: &Path, mode: StatusMode) -> Result<StatusOutcome, State> {
        let drivers = if mode == StatusMode::Safe {
            // One read decides both: no repository filter key, and the drivers to null.
            let raw = self.config_regexp(dir, true, r"^filter\.")?;
            let scoped = parse::scoped_filter_config(&raw).ok_or(State::Error)?;
            if scoped.repository_scoped {
                return Ok(StatusOutcome::Refused(State::StatusDisabledLocalFilters));
            }
            let Some(drivers) = scoped.drivers else {
                return Ok(StatusOutcome::Refused(State::StatusDisabledUnsafeConfig));
            };
            if !self.attributes_files_fit(dir)? {
                return Ok(StatusOutcome::Refused(State::StatusDisabledAttributesFile));
            }
            drivers
        } else {
            let raw = self.config_regexp(dir, false, r"^filter\..*\.(clean|smudge|process)$")?;
            match parse::filter_driver_names(&raw) {
                Some(drivers) => drivers,
                None => return Ok(StatusOutcome::Refused(State::StatusDisabledUnsafeConfig)),
            }
        };
        let args = status_args(&drivers, mode == StatusMode::Hardened);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.checked(dir, &refs)?;
        parse::parse_status(&out.stdout)
            .map(StatusOutcome::Ran)
            .ok_or(State::Error)
    }

    /// Safe mode's guard against the known trigger of CVE-2022-23521 (integer overflows in Git's
    /// attributes parser, fixed in 2.39.1 and backports that keep the old version number): every
    /// attributes file `status` can read in this repository — `info/attributes` in the common Git
    /// directory, the top-level `.gitattributes` and every **tracked** `.gitattributes` (listed
    /// from the index by `ls-files`, which parses no attributes) — is absent, or a regular file
    /// below [`MAX_ATTRIBUTES_FILE`]. Anything else, an unreadable path included, is `false`
    /// (fail closed). Untracked nested `.gitattributes` files are not checked (SECURITY.md).
    fn attributes_files_fit(&self, dir: &Path) -> Result<bool, State> {
        use std::os::unix::ffi::OsStrExt;
        // Paths as bytes: a lossy decode could name another (absent) file and pass the check.
        let out = self.checked(dir, &["rev-parse", "--show-cdup", "--git-common-dir"])?;
        let text = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
        let lines: Vec<&[u8]> = text.split(|b| *b == b'\n').collect();
        let [cdup, common] = lines[..] else {
            return Ok(false); // a path with a newline in it: cannot be told apart, refuse
        };
        let top = dir.join(std::ffi::OsStr::from_bytes(cdup));
        let mut files = vec![
            dir.join(std::ffi::OsStr::from_bytes(common))
                .join("info/attributes"),
            top.join(".gitattributes"),
        ];
        let tracked = self.checked(
            dir,
            &[
                "ls-files",
                "-z",
                "--full-name",
                "--",
                ":(top,glob)**/.gitattributes",
            ],
        )?;
        files.extend(
            tracked
                .stdout
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| top.join(std::ffi::OsStr::from_bytes(p))),
        );
        Ok(files.iter().all(|f| attributes_file_fits(f)))
    }

    fn branch_without_status(&self, dir: &Path) -> Option<String> {
        self.run(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .filter(Output::success)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|b| !b.is_empty() && b != "HEAD")
            .map(|b| parse::clean(&b, 255))
    }

    fn config_get(&self, dir: &Path, key: &str) -> Option<String> {
        if key.chars().any(char::is_control) {
            return None;
        }
        self.run(dir, &["config", "--get", key])
            .ok()
            .filter(Output::success)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string())
            .filter(|v| !v.is_empty())
    }
}

/// The `status` invocation: no-op overrides for every filter driver, then `--attr-source`
/// (when supported), then the subcommand. Paths are limited to the project (`-- .`).
pub fn status_args(drivers: &[String], hardened: bool) -> Vec<String> {
    let mut args = Vec::new();
    for name in drivers {
        for var in ["clean", "smudge", "process"] {
            args.push("-c".to_string());
            args.push(format!("filter.{name}.{var}="));
        }
        args.push("-c".to_string());
        args.push(format!("filter.{name}.required=false"));
    }
    if hardened {
        args.push(format!("--attr-source={EMPTY_TREE}"));
    }
    args.extend(
        [
            "status",
            "--porcelain=v2",
            "--branch",
            // A submodule at another commit than the one recorded counts as modified; nothing
            // inside it is looked at, so Git starts no process there (`untracked` and `none` run
            // `git status` in the submodule, with its own configuration). §24.3.
            "--ignore-submodules=dirty",
            "-z",
            "--",
            ".",
        ]
        .map(String::from),
    );
    args
}

/// The probe's repository ([`Git::with_lazy_fetch_probe`]), written by hand (no Git command
/// that writes): `HEAD` on a branch whose commit object does not exist, a promisor remote that
/// cannot be reached, and an empty directory for `PATH` and `GIT_EXEC_PATH`. `dir` must not exist.
fn write_probe_repository(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)?;
    for sub in ["empty", "repo/.git/objects", "repo/.git/refs/heads"] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join(sub))?;
    }
    let git = dir.join("repo/.git");
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(
        git.join("refs/heads/main"),
        "1111111111111111111111111111111111111111\n",
    )?;
    std::fs::write(
        git.join("config"),
        "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tpartialClone = origin\n\
         [remote \"origin\"]\n\turl = file:///nonexistent/ccwm-lazy-fetch-probe\n\tpromisor = true\n",
    )
}

/// Did one probe run try to fetch the missing object? A fetch child shows in `GIT_TRACE` as a
/// `run_command:` line naming `fetch` (Git 2.29 and later); an in-process fetch (earlier Git)
/// shows as the transport `GIT_ALLOW_PROTOCOL=` refused.
fn lazy_fetch_attempted(trace: &str, stderr: &str) -> bool {
    trace
        .lines()
        .any(|l| l.contains("run_command:") && l.split_whitespace().any(|w| w == "fetch"))
        || stderr
            .lines()
            .any(|l| l.contains("transport '") && l.contains("not allowed"))
}

/// The probe's verdict: the control run (no `GIT_NO_LAZY_FETCH`) tried to fetch, and the run with
/// the variable did not. A control that did not try, or a run that failed, proves nothing:
/// "does not honor" (fail closed).
fn honors_from(control: Option<bool>, with_variable: Option<bool>) -> bool {
    control == Some(true) && with_variable == Some(false)
}

/// An attributes file safe mode lets Git read: absent (or below a path component that is not a
/// directory), or a regular file below [`MAX_ATTRIBUTES_FILE`]. A symbolic link, a directory, a
/// FIFO and a path that cannot be examined are refused.
pub fn attributes_file_fits(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) => m.file_type().is_file() && m.len() < MAX_ATTRIBUTES_FILE,
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// Map Git's stderr on failure to a state. Only these phrases are inspected (with `LC_ALL=C`).
pub fn classify_failure(stderr: &str) -> State {
    if stderr.contains("not a git repository") {
        State::NotGit
    } else if stderr.contains("dubious ownership") || stderr.contains("safe.directory") {
        State::UnsafeRepository
    } else {
        State::Error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_strings_roundtrip() {
        for s in [
            State::Ok,
            State::NotGit,
            State::GitMissing,
            State::UnsafeRepository,
            State::StatusDisabledOldGit,
            State::StatusDisabledLocalFilters,
            State::StatusDisabledAttributesFile,
            State::StatusDisabledUnsafeConfig,
            State::PartialClone,
            State::PartialCloneNoLazyFetch,
            State::Timeout,
            State::Error,
        ] {
            assert_eq!(State::parse(s.as_str()), Some(s));
            assert_eq!(
                serde_json::to_value(s).unwrap(),
                serde_json::Value::String(s.as_str().into())
            );
        }
        assert_eq!(State::parse("bogus"), None);
    }

    #[test]
    fn failures_are_classified_from_known_messages_only() {
        assert_eq!(
            classify_failure(
                "fatal: not a git repository (or any of the parent directories): .git"
            ),
            State::NotGit
        );
        assert_eq!(
            classify_failure("fatal: detected dubious ownership in repository at '/x'\nTo add an exception … safe.directory"),
            State::UnsafeRepository
        );
        assert_eq!(classify_failure("fatal: something else"), State::Error);
    }

    #[test]
    fn status_arguments_null_every_driver_and_use_the_empty_tree() {
        let args = status_args(&["lfs".into(), "a.b".into()], true);
        let joined = args.join(" ");
        for want in [
            "-c filter.lfs.clean=",
            "-c filter.lfs.smudge=",
            "-c filter.lfs.process=",
            "-c filter.lfs.required=false",
            "-c filter.a.b.clean=",
            "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904 status --porcelain=v2 --branch --ignore-submodules=dirty -z -- .",
        ] {
            assert!(joined.contains(want), "{want} missing in {joined}");
        }
        assert!(!status_args(&[], false).join(" ").contains("attr-source"));
    }

    #[test]
    fn command_uses_an_empty_environment_and_the_base_flags() {
        let git = Git {
            program: Some(PathBuf::from("/usr/bin/git")),
            version: Some(Version(2, 43, 0)),
            allow_unhardened: false,
            home: PathBuf::from("/home/u"),
            path_env: "/usr/bin:/bin".into(),
            honors_no_lazy_fetch: true,
        };
        let cmd = git.command(Path::new("/p"), &["status"]).unwrap();
        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .filter(|(_, v)| v.is_some())
            .collect();
        let mut names: Vec<&str> = envs.iter().map(|(k, _)| k.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "GIT_ALLOW_PROTOCOL",
                "GIT_CONFIG_NOSYSTEM",
                "GIT_NO_LAZY_FETCH",
                "GIT_OPTIONAL_LOCKS",
                "GIT_TERMINAL_PROMPT",
                "HOME",
                "LC_ALL",
                "PATH"
            ]
        );
        let value = |name: &str| {
            envs.iter()
                .find(|(k, _)| k == name)
                .and_then(|(_, v)| v.clone())
        };
        assert_eq!(
            value("GIT_ALLOW_PROTOCOL").as_deref(),
            Some(""),
            "no transport allowed"
        );
        assert_eq!(value("GIT_NO_LAZY_FETCH").as_deref(), Some("1"));
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..BASE_ARGS.len()], BASE_ARGS);
        assert_eq!(args.last().map(String::as_str), Some("status"));
        for proto in ["ext", "ssh", "file", "git", "http", "https"] {
            let want = format!("protocol.{proto}.allow=never");
            assert!(
                args.windows(2).any(|w| w[0] == "-c" && w[1] == want),
                "{want} missing"
            );
        }
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/p")));
    }

    /// §6 (v0.2.2): which status mode each Git version gets, with and without the opt-in.
    #[test]
    fn status_modes_by_version_and_opt_in() {
        let git = |version: Version, allow_unhardened: bool| Git {
            program: Some(PathBuf::from("/usr/bin/git")),
            version: Some(version),
            allow_unhardened,
            home: PathBuf::from("/home/u"),
            path_env: "/usr/bin:/bin".into(),
            honors_no_lazy_fetch: true,
        };
        for (version, plain, opted_in) in [
            (
                Version(2, 43, 0),
                StatusMode::Hardened,
                StatusMode::Hardened,
            ),
            (
                Version(2, 41, 0),
                StatusMode::Hardened,
                StatusMode::Hardened,
            ),
            (Version(2, 40, 1), StatusMode::Safe, StatusMode::Unhardened),
            (Version(2, 34, 1), StatusMode::Safe, StatusMode::Unhardened),
            (Version(2, 26, 0), StatusMode::Safe, StatusMode::Unhardened),
            (
                Version(2, 25, 1),
                StatusMode::Disabled,
                StatusMode::Unhardened,
            ),
        ] {
            assert_eq!(git(version, false).status_mode(), plain, "{version:?}");
            assert_eq!(git(version, true).status_mode(), opted_in, "{version:?}");
            let s = git(version, false).summary();
            assert_eq!(s.status_mode, plain);
            assert_eq!(s.hardened_status, plain == StatusMode::Hardened);
            assert!(!s.unhardened_status_allowed);
            assert_eq!(
                git(version, true).summary().unhardened_status_allowed,
                opted_in == StatusMode::Unhardened
            );
        }
        let missing = Git::detect(None, Path::new("/home/u"), true);
        assert_eq!(missing.status_mode(), StatusMode::Disabled);
        assert_eq!(
            serde_json::to_value(StatusMode::Safe).unwrap(),
            serde_json::json!("safe")
        );
    }

    /// Safe mode's size guard on one file: absent or a small regular file passes; 100 MiB (Git's
    /// own limit), a symbolic link, a directory or a FIFO does not.
    #[test]
    fn an_attributes_file_fits_only_as_a_small_regular_file() {
        let t = tempfile::tempdir().unwrap();
        let p = |name: &str| t.path().join(name);
        assert!(attributes_file_fits(&p("absent")));
        std::fs::write(p("file"), "x\n").unwrap();
        assert!(attributes_file_fits(&p("file")));
        assert!(
            attributes_file_fits(&p("file/below-a-file")),
            "below a file: Git reads nothing there"
        );
        let big = std::fs::File::create(p("big")).unwrap();
        big.set_len(MAX_ATTRIBUTES_FILE - 1).unwrap(); // sparse
        assert!(attributes_file_fits(&p("big")));
        big.set_len(MAX_ATTRIBUTES_FILE).unwrap();
        assert!(!attributes_file_fits(&p("big")));
        std::os::unix::fs::symlink(p("file"), p("link")).unwrap();
        assert!(!attributes_file_fits(&p("link")));
        std::fs::create_dir(p("dir")).unwrap();
        assert!(!attributes_file_fits(&p("dir")));
        let fifo = std::process::Command::new("mkfifo")
            .arg(p("fifo"))
            .status()
            .unwrap();
        assert!(fifo.success());
        assert!(!attributes_file_fits(&p("fifo")));
    }

    /// The probe's reading of one run: a fetch child in the trace, or an in-process fetch refused
    /// at the transport; nothing else counts as an attempt.
    #[test]
    fn a_lazy_fetch_attempt_is_read_from_the_trace_or_the_refused_transport() {
        let child = "12:00:00.000000 run-command.c:659 trace: run_command: git -c fetch.negotiationAlgorithm=noop fetch origin --no-tags --stdin\n";
        assert!(lazy_fetch_attempted(child, ""));
        assert!(lazy_fetch_attempted(
            "",
            "fatal: transport 'file' not allowed\n"
        ));
        for (trace, stderr) in [
            ("", ""),
            ("trace: built-in: git log -1\n", "fatal: bad object HEAD\n"),
            (
                "",
                "warning: lazy fetching disabled; some objects may not be available\n",
            ),
            ("trace: run_command: git prefetch-thing\n", ""),
            ("trace: exec: git-fetch\n", ""),
        ] {
            assert!(!lazy_fetch_attempted(trace, stderr), "{trace:?} {stderr:?}");
        }
    }

    /// Only a control that tried to fetch and a run with the variable that did not prove that Git
    /// honors `GIT_NO_LAZY_FETCH`; everything else fails closed.
    #[test]
    fn honoring_needs_a_live_control_and_no_attempt_with_the_variable() {
        assert!(honors_from(Some(true), Some(false)));
        for (control, with_variable) in [
            (Some(true), Some(true)),
            (Some(false), Some(false)),
            (None, Some(false)),
            (Some(true), None),
            (None, None),
        ] {
            assert!(
                !honors_from(control, with_variable),
                "{control:?} {with_variable:?}"
            );
        }
    }

    /// Unprobed (or no Git): partial clones are treated as unsafe.
    #[test]
    fn an_unprobed_git_does_not_claim_to_honor_no_lazy_fetch() {
        let git = Git::detect(None, Path::new("/home/u"), false);
        assert!(!git.honors_no_lazy_fetch() && !git.summary().honors_no_lazy_fetch);
        let probed = git.with_lazy_fetch_probe(Path::new("/nonexistent"));
        assert!(!probed.honors_no_lazy_fetch());
    }

    #[test]
    fn a_missing_git_is_reported_not_spawned() {
        let git = Git::detect(None, Path::new("/home/u"), false);
        assert!(!git.available());
        assert_eq!(git.inspect(Path::new("/")).state, State::GitMissing);
        let git = Git::detect(
            Some(PathBuf::from("/nonexistent/git")),
            Path::new("/home/u"),
            false,
        );
        assert!(!git.available() && git.summary().program.is_none());
    }
}
