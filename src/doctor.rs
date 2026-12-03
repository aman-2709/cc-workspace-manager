//! `ccwm doctor` (REQUIREMENTS.md §13): checks the installation and the running daemon and
//! suggests fixes. It **never applies** one (no `sysctl`, no `chmod`, no `loginctl`).
//!
//! What only the daemon knows (the active Landlock and seccomp protections, its `claude` check,
//! which runs inside its sandbox, its watch budget) comes from `service.status` over the
//! verified Unix socket. Without a running daemon those checks say so instead of guessing; the
//! local checks (permissions, limits, Git, the session directory, the port, systemd, lingering)
//! run either way. Each evaluation is a pure function of what was gathered, so it is unit-tested.
//!
//! **The one exception to "`claude` runs only inside the daemon's sandbox"** (REQUIREMENTS.md §8,
//! §22.8): `--cross-check`, opt-in, runs the user's own `claude agents --json` from this process,
//! with the user's rights ([`crate::claude::agents`]), and compares it with the daemon's
//! `registry.view`. It prints counts and per pid the names of differing fields only.

use crate::client;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::paths::{self, current_home, Dirs, EnvVars, Owner};
use crate::systemd;
use serde_json::Value;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
    /// A suggested fix (never applied by ccwm).
    pub fix: Option<String>,
}

fn check(name: &'static str, level: Level, detail: impl Into<String>) -> Check {
    Check {
        name,
        level,
        detail: detail.into(),
        fix: None,
    }
}

impl Check {
    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

fn s<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or("unknown")
}

fn n(v: &Value, path: &str) -> Option<u64> {
    v.pointer(path).and_then(Value::as_u64)
}

pub fn format(checks: &[Check]) -> String {
    let mut out = String::from("ccwm doctor (suggestions only; nothing is changed)\n");
    for c in checks {
        out.push_str(&format!(
            "  [{:>4}] {}: {}\n",
            c.level.tag(),
            c.name,
            c.detail
        ));
        if let Some(fix) = &c.fix {
            out.push_str(&format!("         fix: {fix}\n"));
        }
    }
    out
}

// ---- evaluations (pure) -------------------------------------------------------------------

/// The daemon, as seen over the Unix socket.
pub fn daemon(ping: &std::result::Result<Value, String>, not_running: bool) -> Check {
    match ping {
        Ok(p) => {
            let mut c = check(
                "daemon",
                Level::Ok,
                format!(
                    "running, version {} (commit {}), verified over the Unix socket",
                    s(p, "/version"),
                    s(p, "/commit")
                ),
            );
            if let Some(w) = crate::cli::commit_mismatch(p.get("commit").and_then(Value::as_str)) {
                c.level = Level::Warn;
                c.detail.push_str(&format!("; {w}"));
            }
            c
        }
        Err(e) if not_running => check("daemon", Level::Warn, format!("not running ({e})"))
            .fix("`ccwm start` (systemd) or `ccwm serve` (foreground)"),
        Err(e) => check("daemon", Level::Fail, e.clone()),
    }
}

/// The hooks line (REQUIREMENTS.md §21.10, §22.10): informational only — hooks are an optional
/// fallback to Claude Code's session registry (`registry_state`), so none received is no
/// failure. No settings file is read.
pub fn hooks(status: Option<&Value>, registry_state: Option<&str>) -> Check {
    let Some(h) = status else {
        return check(
            "hooks",
            Level::Info,
            "the daemon is not running: hook events cannot be checked",
        );
    };
    match h.get("last_event_at").and_then(Value::as_i64) {
        None => check(
            "hooks",
            Level::Info,
            crate::cli::no_hook_events_text(registry_state),
        ),
        Some(_) => check(
            "hooks",
            Level::Info,
            format!(
                "last hook event {}; {} received, {} refused; {} open session(s)",
                crate::cli::when(h, "/last_event_at"),
                n(h, "/received").unwrap_or(0),
                crate::cli::refused_total(h),
                n(h, "/open").unwrap_or(0) + n(h, "/hidden_noninteractive").unwrap_or(0),
            ),
        ),
    }
}

/// Claude Code's session registry (REQUIREMENTS.md §22.10): information only, never a failure.
/// A narrow rule that misses a recreated folder is the "config folder" check's warning.
pub fn registry(status: Option<&Value>) -> Check {
    let detail = match status {
        None => "the daemon is not running: the session registry cannot be checked".into(),
        Some(st) => crate::cli::registry_text(&st["registry"], &Value::Null)
            .unwrap_or_else(|| "this daemon does not report the session registry".into()),
    };
    check("registry", Level::Info, detail)
}

/// Why `--cross-check` compared nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossSkip {
    NoDaemon,
    /// `registry.view` failed (an older daemon, a socket error).
    NoView(String),
    /// The daemon has no Claude Code config directory to read a registry in.
    NoRegistry,
    /// The daemon reads another config directory than the `claude` of this shell would.
    OtherConfigDir,
    NoClaude,
    Claude(crate::claude::agents::Failure),
}

/// What `--cross-check` found (§22.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossFound {
    /// The registry's state in the daemon's last view.
    pub state: Option<String>,
    /// Processes in the daemon's view after `claude agents --json`.
    pub ccwm: usize,
    pub listing: crate::claude::agents::Listing,
    pub result: crate::claude::agents::CrossCheck,
}

fn pids(v: &[u32]) -> String {
    v.iter()
        .map(|p| format!("pid {p}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `ccwm doctor --cross-check`: counts and, per pid, the names of the fields that differ —
/// never a cwd, a name or a session id. A difference is a warning, never a failure.
pub fn cross_check(outcome: &std::result::Result<CrossFound, CrossSkip>) -> Check {
    const NAME: &str = "cross-check";
    let f = match outcome {
        Ok(f) => f,
        Err(CrossSkip::NoDaemon) => {
            return check(NAME, Level::Info, "the daemon is not running: nothing to compare with")
        }
        Err(CrossSkip::NoView(e)) => {
            return check(NAME, Level::Warn, format!("the daemon's registry view is unavailable: {e}"))
                .fix("a daemon older than this ccwm: `ccwm restart`")
        }
        Err(CrossSkip::NoRegistry) => {
            return check(NAME, Level::Info, "the daemon reads no Claude Code config directory: nothing to compare")
        }
        Err(CrossSkip::OtherConfigDir) => {
            return check(
                NAME,
                Level::Warn,
                "the daemon reads another Claude Code config directory than `claude` in this shell would: not compared",
            )
            .fix("compare CLAUDE_CONFIG_DIR here with the service's (`systemctl --user show-environment`)")
        }
        Err(CrossSkip::NoClaude) => {
            return check(NAME, Level::Warn, "no `claude` on this shell's PATH: `claude agents --json` was not run")
        }
        Err(CrossSkip::Claude(e)) => {
            return check(NAME, Level::Warn, format!("`claude agents --json` gave nothing to compare: {e}"))
        }
    };
    let r = &f.result;
    let mut parts = vec![format!(
        "`claude agents --json` lists {} session(s), ccwm's registry view {}: {} agree",
        f.listing.sessions.len(),
        f.ccwm,
        r.agree
    )];
    if f.state.as_deref() != Some("recognized") {
        parts.insert(
            0,
            format!("registry {}", f.state.as_deref().unwrap_or("not read")),
        );
    }
    if !r.differ.is_empty() {
        let each: Vec<String> = r
            .differ
            .iter()
            .map(|(pid, fields)| format!("pid {pid} ({})", fields.join(", ")))
            .collect();
        parts.push(format!("differ: {}", each.join(", ")));
    }
    for (list, words) in [
        (&r.only_in_claude, "only in claude agents"),
        (&r.only_in_ccwm, "only in ccwm"),
        (&r.changed_during, "changed during the check (not compared)"),
        (
            &f.listing.duplicates,
            "listed twice by claude agents (not compared)",
        ),
    ] {
        if !list.is_empty() {
            parts.push(format!("{words}: {}", pids(list)));
        }
    }
    if f.listing.without_pid > 0 {
        parts.push(format!(
            "{} without a pid (background jobs, not compared)",
            f.listing.without_pid
        ));
    }
    if f.listing.malformed > 0 {
        parts.push(format!(
            "{} malformed entr(ies) skipped",
            f.listing.malformed
        ));
    }
    let disagree =
        !r.differ.is_empty() || !r.only_in_claude.is_empty() || !r.only_in_ccwm.is_empty();
    let level = if disagree { Level::Warn } else { Level::Ok };
    check(NAME, level, parts.join("; "))
}

/// Gather `--cross-check` (§22.8): the daemon's registry view (a fresh read), the user's own
/// `claude agents --json` (this process, outside the daemon's sandbox), the view again.
/// `config_dir` is the Claude Code config directory `claude` here would use.
fn gather_cross_check(
    call: &dyn Fn(&str) -> Result<Value>,
    daemon_running: bool,
    config_dir: &Path,
) -> std::result::Result<CrossFound, CrossSkip> {
    use crate::claude::agents;
    use crate::claude::registry::Observed;
    if !daemon_running {
        return Err(CrossSkip::NoDaemon);
    }
    let view = || -> std::result::Result<(Value, Vec<Observed>), CrossSkip> {
        let v = call("registry.view").map_err(|e| CrossSkip::NoView(e.to_string()))?;
        let entries = serde_json::from_value(v["entries"].clone())
            .map_err(|_| CrossSkip::NoView("unrecognised answer".into()))?;
        Ok((v, entries))
    };
    let (first, before) = view()?;
    let Some(daemon_dir) = first["config_dir"].as_str() else {
        return Err(CrossSkip::NoRegistry);
    };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canon(Path::new(daemon_dir)) != canon(config_dir) {
        return Err(CrossSkip::OtherConfigDir);
    }
    let path = std::env::var_os("PATH");
    let program = paths::find_executable("claude", path.as_deref()).ok_or(CrossSkip::NoClaude)?;
    let listing = agents::list(&program).map_err(CrossSkip::Claude)?;
    let (last, after) = view()?;
    Ok(CrossFound {
        state: last["status"]["state"].as_str().map(str::to_string),
        ccwm: after.len(),
        result: agents::compare(&before, &listing, &after),
        listing,
    })
}

/// How much of Claude Code's config directory the daemon may read (REQUIREMENTS.md §22.9), and
/// a registry made unreadable by a narrow rule (A4: a warning, the fix is a restart). `status`
/// is the daemon's `/service/status`; the root is shown as the status gives it.
pub fn config_dir(status: Option<&Value>) -> Check {
    let Some(st) = status else {
        return check(
            "config folder",
            Level::Info,
            "the daemon is not running: its read rule for Claude Code's config folder cannot be checked",
        );
    };
    let (c, registry) = (&st["sandbox"]["config_dir"], &st["registry"]);
    if crate::cli::registry_needs_restart(registry, c) {
        return check(
            "config folder",
            Level::Warn,
            format!("the session registry is {}", crate::cli::REGISTRY_RESTART),
        )
        .fix("`ccwm restart`");
    }
    let detail = crate::cli::config_dir_text(c).unwrap_or_else(|| {
        "not confined: the daemon may read all of it (see the sandbox line)".into()
    });
    check("config folder", Level::Info, detail)
}

/// The TCP port: the daemon's, or (no daemon) whether the configured one is free.
pub fn port(status: Option<&Value>, configured: u16, free: Option<bool>) -> Check {
    if let Some(st) = status {
        return check(
            "port",
            Level::Ok,
            format!(
                "the daemon listens on 127.0.0.1:{} (TCP peer check: {})",
                n(st, "/port").unwrap_or(0),
                s(st, "/peer_lookup")
            ),
        );
    }
    match free {
        Some(true) => check("port", Level::Ok, format!("127.0.0.1:{configured} is free")),
        Some(false) => check(
            "port",
            Level::Fail,
            format!(
                "127.0.0.1:{configured} is used by another process: ccwm would exit with code {} (it never picks another port)",
                crate::error::EXIT_PORT_IN_USE
            ),
        )
        .fix(format!("find it with `ss -ltnp 'sport = :{configured}'`, or choose another port: [server] port in config.toml or `ccwm serve --port N`")),
        None => check("port", Level::Info, format!("could not test 127.0.0.1:{configured}")),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Inotify {
    pub max_user_watches: Option<u64>,
    pub max_user_instances: Option<u64>,
    /// Instances and watches held by all of this user's processes.
    pub instances_used: Option<u64>,
    pub watches_used: Option<u64>,
}

pub const SYSCTL_FIX: &str = "raise the limits (needs an administrator), e.g. `echo fs.inotify.max_user_watches=524288 | sudo tee /etc/sysctl.d/90-inotify.conf && sudo sysctl --system` (and max_user_instances likewise); ccwm never changes them";

pub fn inotify(i: &Inotify, monitoring: Option<&Value>) -> Check {
    let show = |v: Option<u64>| v.map_or_else(|| "unknown".to_string(), |x| x.to_string());
    let mut detail = format!(
        "max_user_watches {}, max_user_instances {}; this user's processes hold {} instances and {} watches",
        show(i.max_user_watches),
        show(i.max_user_instances),
        show(i.instances_used),
        show(i.watches_used)
    );
    let mut level = Level::Ok;
    let mut fix = None;
    if let Some(m) = monitoring {
        detail.push_str(&format!(
            "; ccwm: {} watches of a budget of {}, {} watched / {} partly watched / {} polled projects",
            n(m, "/watches").unwrap_or(0),
            n(m, "/budget").unwrap_or(0),
            n(m, "/watched_projects").unwrap_or(0),
            n(m, "/partial_projects").unwrap_or(0),
            n(m, "/polled_projects").unwrap_or(0),
        ));
        if m.get("watcher").and_then(Value::as_str) != Some("inotify") {
            level = Level::Fail;
            detail.push_str("; the daemon has NO inotify instance (every project is polled)");
            fix = Some(SYSCTL_FIX.to_string());
        } else if m.get("degraded") == Some(&Value::Bool(true)) {
            level = Level::Warn;
            let advice: Vec<&str> = m
                .get("advice")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            detail.push_str("; monitoring is DEGRADED");
            if !advice.is_empty() {
                detail.push_str(&format!(" ({})", advice.join("; ")));
            }
            fix = Some(SYSCTL_FIX.to_string());
        }
    } else if let (Some(max), Some(used)) = (i.max_user_instances, i.instances_used) {
        if used >= max {
            level = Level::Fail;
            detail.push_str("; no inotify instance is left: ccwm would poll every project");
            fix = Some(SYSCTL_FIX.to_string());
        }
    }
    Check {
        name: "inotify",
        level,
        detail,
        fix,
    }
}

pub fn git(local: &crate::git::GitSummary, daemon: Option<&Value>) -> Check {
    use crate::git::StatusMode;
    let Some(version) = &local.version else {
        return check(
            "git",
            Level::Warn,
            "git not found on PATH: Git status is not shown (everything else works)",
        )
        .fix("install git (2.41.0 or later)");
    };
    let program = local.program.as_deref().unwrap_or("git");
    let mut c = match local.status_mode {
        StatusMode::Hardened => check(
            "git",
            Level::Ok,
            format!(
                "{program} {version}: hardened worktree status available (tested on {})",
                crate::git::TESTED_HARDENED
            ),
        ),
        StatusMode::Safe => check(
            "git",
            Level::Warn,
            format!(
                "{program} {version}: safe mode (Git older than 2.41.0 cannot be fully hardened): \
                 worktree status runs only in repositories that define no filter drivers of their \
                 own and whose attributes files are regular files under 100 MiB, and shows as \
                 unavailable elsewhere; ccwm cannot defend against bugs in an unpatched Git, so keep \
                 your distribution's Git updated (safe mode tested on {})",
                crate::git::TESTED_SAFE
            ),
        )
        .fix("upgrade git to 2.41.0 or later for hardened status in every repository"),
        StatusMode::Unhardened => check(
            "git",
            Level::Warn,
            format!("git {version} is older than 2.41.0: worktree status runs UNHARDENED (git.allow_unhardened_status = true)"),
        )
        .fix("upgrade git to 2.41.0 or later and remove git.allow_unhardened_status"),
        StatusMode::Disabled => check(
            "git",
            Level::Warn,
            format!("git {version} is older than 2.26.0: worktree status is disabled (it cannot be hardened)"),
        )
        .fix("upgrade git to 2.41.0 or later"),
    };
    // The daemon's own probe decides when it runs (its Git is the one that matters).
    let honors = daemon
        .and_then(|d| d.get("honors_no_lazy_fetch"))
        .and_then(Value::as_bool)
        .unwrap_or(local.honors_no_lazy_fetch);
    if !honors {
        c.detail.push_str(
            "; partial clones: status unavailable on this Git (it ignores GIT_NO_LAZY_FETCH)",
        );
        if c.level == Level::Ok {
            c.level = Level::Warn;
            c.fix = Some(
                "upgrade git to 2.45.0 or later, or to a build with the CVE-2024-32465 fix".into(),
            );
        }
    }
    if let Some(d) = daemon {
        if d.get("version").and_then(Value::as_str) != Some(version.as_str()) {
            c.detail.push_str(&format!(
                "; the daemon uses {} {}",
                s(d, "/program"),
                s(d, "/version")
            ));
        }
    }
    c
}

/// `claude`: the daemon's sandboxed check; locally only located (never run outside the sandbox).
pub fn claude(daemon: Option<&Value>, local: Option<&Path>) -> Check {
    let local_s = local.map(|p| p.display().to_string());
    let Some(d) = daemon else {
        return check(
            "claude",
            Level::Info,
            match &local_s {
                Some(p) => format!("found at {p}; the daemon verifies `--resume` support inside its sandbox when it runs"),
                None => "not on this shell's PATH; resume commands are still shown, with a warning".into(),
            },
        );
    };
    let state = s(d, "/state");
    match state {
        "verified" => check(
            "claude",
            Level::Ok,
            format!("{} {}, `--resume` supported (checked by the daemon, in its sandbox)", s(d, "/program"), s(d, "/version")),
        ),
        "not_found" => {
            let c = check(
                "claude",
                Level::Warn,
                "the daemon cannot find `claude` on its PATH: resume commands carry a warning",
            );
            match local_s {
                Some(p) => c.fix(format!(
                    "your shell finds {p}: add its directory to the service's PATH with `systemctl --user edit ccwm` ([Service] Environment=PATH=…), then `ccwm restart`"
                )),
                None => c.fix("install Claude Code, then `ccwm restart`"),
            }
        }
        "no_resume" => check("claude", Level::Warn, format!("{} {} does not list `--resume`", s(d, "/program"), s(d, "/version")))
            .fix("update Claude Code"),
        other => check(
            "claude",
            Level::Warn,
            format!("{} could not be checked ({other})", s(d, "/program")),
        )
        .fix("a `claude` outside your home and the system paths cannot be executed inside the sandbox; see docs/troubleshooting.md"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionDir {
    Readable { projects: Option<usize> },
    Missing,
    Unreadable(String),
}

pub fn sessions(dir: &Path, found: &SessionDir, discovery: Option<&Value>) -> Check {
    let mut c = match found {
        SessionDir::Readable {
            projects: Some(k),
        } => check(
            "sessions",
            Level::Ok,
            format!("{} is readable ({k} project folders)", dir.display()),
        ),
        SessionDir::Readable { projects: None } => check(
            "sessions",
            Level::Warn,
            format!("{} has no projects/ folder yet (no Claude Code sessions)", dir.display()),
        ),
        SessionDir::Missing => check(
            "sessions",
            Level::Warn,
            format!("{} does not exist: only CLAUDE.md markers discover projects", dir.display()),
        )
        .fix("set [sessions] dir in config.toml (or CLAUDE_CONFIG_DIR) if Claude Code keeps its data elsewhere"),
        SessionDir::Unreadable(e) => check(
            "sessions",
            Level::Fail,
            format!("{} cannot be read: {e}", dir.display()),
        ),
    };
    if let Some(d) = discovery {
        c.detail.push_str(&format!(
            "; daemon: {} ({} files, {} indexed)",
            s(d, "/sessions/state"),
            n(d, "/sessions/files").unwrap_or(0),
            n(d, "/sessions/indexed").unwrap_or(0)
        ));
    }
    c
}

/// One of ccwm's directories (or files): must be ours and private.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    /// `None`: does not exist (yet).
    pub uid_mode: Option<(u32, u32)>,
    pub dir: bool,
    /// `Owner::verify_trusted` on the path and its ancestors.
    pub trusted: std::result::Result<(), String>,
}

pub fn permissions(entries: &[Entry], uid: u32) -> Check {
    let mut problems = Vec::new();
    let mut fixes = Vec::new();
    for e in entries {
        if let Err(msg) = &e.trusted {
            problems.push(msg.clone());
            continue;
        }
        let Some((owner, mode)) = e.uid_mode else {
            continue;
        };
        let want = if e.dir { 0o700 } else { 0o600 };
        if owner != uid {
            problems.push(format!("{} is owned by uid {owner}", e.path.display()));
        } else if mode & 0o077 != 0 {
            problems.push(format!(
                "{} has mode {:o} (want {want:o})",
                e.path.display(),
                mode & 0o7777
            ));
            fixes.push(format!("chmod {want:o} {}", e.path.display()));
        }
    }
    if problems.is_empty() {
        return check(
            "permissions",
            Level::Ok,
            "ccwm's directories are 0700 and its files 0600, owned by you, with trusted ancestors",
        );
    }
    let c = check("permissions", Level::Fail, problems.join("; "));
    if fixes.is_empty() {
        c
    } else {
        c.fix(fixes.join(" && "))
    }
}

/// Landlock, seccomp and the daemon's own probes (from its report), or what the kernel offers.
pub fn sandbox(report: Option<&Value>, lsm: Option<&str>) -> Check {
    let Some(r) = report else {
        let listed = lsm.is_some_and(|l| l.split(',').any(|m| m.trim() == "landlock"));
        return if listed {
            check(
                "sandbox",
                Level::Info,
                "Landlock is enabled in this kernel; the active protections (ABI, filesystem, TCP, seccomp) are reported once the daemon runs",
            )
        } else {
            check(
                "sandbox",
                Level::Warn,
                "Landlock is not listed in /sys/kernel/security/lsm: ccwm would run without filesystem and TCP confinement",
            )
            .fix("use a kernel with Landlock enabled (Linux 6.7+ for TCP rules; add `landlock` to the lsm= boot parameter); see docs/troubleshooting.md")
        };
    };
    let abi = n(r, "/abi").map_or_else(|| "none".to_string(), |a| a.to_string());
    let claim = |kind| crate::cli::sandbox_claim(r, kind);
    let unverified = crate::cli::string_list(r, "unverified");
    let detail = format!(
        "Landlock {} (ABI {abi}; filesystem {}, network {}, abstract sockets {}, signals {}); seccomp {}; daemon probes: write {}, connect {}, socket {}/{}; unconfined: [{}]; unverified: [{}]",
        s(r, "/status"),
        claim("filesystem"),
        s(r, "/network"),
        claim("abstract_unix_socket"),
        claim("signal"),
        s(r, "/seccomp"),
        s(r, "/daemon_probes/write"),
        s(r, "/daemon_probes/connect"),
        s(r, "/daemon_probes/socket_worker"),
        s(r, "/daemon_probes/socket_blocking"),
        crate::cli::string_list(r, "unconfined").join(", "),
        unverified.join(", ")
    );
    if !unverified.is_empty() {
        return check("sandbox", Level::Warn, detail).fix(
            "a probe failed for an unexpected reason, so these protections are neither confirmed nor disproved; the reason is in the daemon's log and in `GET /api/v1/service/status` (sandbox.notes); see docs/troubleshooting.md",
        );
    }
    let full = s(r, "/status") == "fully_enforced"
        && s(r, "/network") == "tcp_only"
        && s(r, "/seccomp") == "socket_denied";
    if full {
        check("sandbox", Level::Ok, detail)
    } else {
        check("sandbox", Level::Warn, detail)
            .fix("see the notes in `GET /api/v1/service/status` (sandbox.notes) and docs/troubleshooting.md")
    }
}

pub fn linger(enabled: Option<bool>, user: Option<&str>) -> Check {
    match enabled {
        Some(true) => check("lingering", Level::Ok, "enabled: the user service starts at boot"),
        Some(false) => check(
            "lingering",
            Level::Info,
            "disabled: the user service starts when you log in and stops at your last logout",
        )
        .fix(format!(
            "to start at boot: `loginctl enable-linger {}` (may need administrator authorization; ccwm never runs it)",
            user.unwrap_or("$USER")
        )),
        None => check("lingering", Level::Info, "unknown (user name not found)"),
    }
}

// ---- gathering (side effects: reads, one `git --version`, one bind test) -------------------

/// Instances and watches held by this user's processes (`/proc/<pid>/fd` → `anon_inode:inotify`,
/// watches counted in `/proc/<pid>/fdinfo/<fd>`).
pub fn inotify_usage(uid: u32) -> (u64, u64) {
    let (mut instances, mut watches) = (0, 0);
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return (0, 0);
    };
    for p in procs.flatten() {
        let name = p.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if p.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if std::fs::read_link(fd.path()).is_ok_and(|t| t.as_os_str() == "anon_inode:inotify") {
                instances += 1;
                if let Ok(info) =
                    std::fs::read_to_string(p.path().join("fdinfo").join(fd.file_name()))
                {
                    watches += info
                        .lines()
                        .filter(|l| l.starts_with("inotify wd:"))
                        .count() as u64;
                }
            }
        }
    }
    (instances, watches)
}

fn read_u64(path: &str) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn entry(path: &Path, owner: &Owner) -> Entry {
    let md = std::fs::symlink_metadata(path).ok();
    Entry {
        path: path.to_path_buf(),
        uid_mode: md.as_ref().map(|m| (m.uid(), m.mode())),
        dir: md.as_ref().is_none_or(std::fs::Metadata::is_dir),
        trusted: owner.verify_trusted(path).map_err(|e| e.to_string()),
    }
}

fn session_dir_state(dir: &Path) -> SessionDir {
    match std::fs::read_dir(dir) {
        Ok(_) => SessionDir::Readable {
            projects: std::fs::read_dir(dir.join("projects"))
                .ok()
                .map(|d| d.flatten().filter(|e| e.path().is_dir()).count()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SessionDir::Missing,
        Err(e) => SessionDir::Unreadable(e.to_string()),
    }
}

/// Gather everything and evaluate it.
pub fn checks(cross: bool) -> Result<Vec<Check>> {
    let uid = nix::unistd::geteuid().as_raw();
    let home = current_home(uid)?;
    let env = EnvVars::from_process();
    let dirs = Dirs::resolve(&env, &home);
    let owner = Owner::current(uid);
    let mut out = Vec::new();

    let call = |op: &str| {
        dirs.verify_runtime(&owner)
            .and_then(|()| client::call(&dirs.socket_path(), uid, op))
    };
    let ping = call("ping");
    let not_running = ping.as_ref().err().is_some_and(Error::is_not_running);
    out.push(daemon(
        &ping.as_ref().map(Value::clone).map_err(ToString::to_string),
        not_running,
    ));
    let status = ping.is_ok().then(|| call("service.status").ok()).flatten();
    let discovery = ping
        .is_ok()
        .then(|| call("discovery.status").ok())
        .flatten();

    let systemctl = systemd::Systemctl::find(systemd::path_var().as_deref());
    let line = systemd::status_line(&systemctl);
    let unit_ok = line.contains(" active ");
    out.push(check(
        "systemd",
        if unit_ok { Level::Ok } else { Level::Info },
        line.trim_start_matches("systemd: ").to_string(),
    ));
    let user = systemd::user_name(uid);
    out.push(linger(
        systemd::linger_enabled(user.as_deref()),
        user.as_deref(),
    ));

    let config = Config::load(&dirs.config_file(), &owner);
    let configured = config.as_ref().map_or(8765, |c| c.server.port);
    let free =
        status.is_none().then(
            || match std::net::TcpListener::bind(("127.0.0.1", configured)) {
                Ok(_) => Some(true),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Some(false),
                Err(_) => None,
            },
        );
    out.push(port(status.as_ref(), configured, free.flatten()));
    if let Err(e) = &config {
        out.push(check("config", Level::Fail, e.to_string()));
    }

    let (instances, watches) = inotify_usage(uid);
    out.push(inotify(
        &Inotify {
            max_user_watches: read_u64("/proc/sys/fs/inotify/max_user_watches"),
            max_user_instances: read_u64("/proc/sys/fs/inotify/max_user_instances"),
            instances_used: Some(instances),
            watches_used: Some(watches),
        },
        status.as_ref().and_then(|s| s.get("monitoring")),
    ));

    let allow_unhardened = config.as_ref().is_ok_and(|c| c.git.allow_unhardened_status);
    let local_git = crate::git::Git::detect(
        crate::git::find_on_path(systemd::path_var().as_deref()),
        &home,
        allow_unhardened,
    )
    // Offline, in a private directory it creates below the temporary directory and removes.
    .with_lazy_fetch_probe(&std::env::temp_dir())
    .summary();
    out.push(git(&local_git, status.as_ref().and_then(|s| s.get("git"))));
    out.push(claude(
        status
            .as_ref()
            .and_then(|s| s.get("claude"))
            .filter(|c| !c.is_null()),
        paths::find_executable("claude", systemd::path_var().as_deref()).as_deref(),
    ));

    let session_dir = config
        .as_ref()
        .ok()
        .and_then(|c| c.sessions.dir.clone())
        .unwrap_or_else(|| paths::session_dir(&env, &home));
    out.push(sessions(
        &session_dir,
        &session_dir_state(&session_dir),
        discovery.as_ref(),
    ));
    out.push(registry(status.as_ref()));
    out.push(hooks(
        status.as_ref().and_then(|s| s.get("hooks")),
        status
            .as_ref()
            .and_then(|s| s.pointer("/registry/state"))
            .and_then(Value::as_str),
    ));
    out.push(config_dir(status.as_ref()));
    if cross {
        // `claude` uses its environment's config directory, never ccwm's `sessions.dir`.
        out.push(cross_check(&gather_cross_check(
            &call,
            status.is_some(),
            &paths::session_dir(&env, &home),
        )));
    }

    let mut entries: Vec<Entry> = dirs.all().iter().map(|d| entry(d, &owner)).collect();
    for f in [
        dirs.db_path(),
        dirs.data.join(format!("{}-wal", paths::DB_NAME)),
        dirs.data.join(format!("{}-shm", paths::DB_NAME)),
        dirs.config_file(),
    ] {
        entries.push(entry(&f, &owner));
    }
    out.push(permissions(&entries, uid));

    let lsm = std::fs::read_to_string("/sys/kernel/security/lsm").ok();
    out.push(sandbox(
        status.as_ref().and_then(|s| s.get("sandbox")),
        lsm.as_deref(),
    ));
    Ok(out)
}

/// `cross`: also run `--cross-check` (§22.8).
pub fn run(cross: bool) -> Result<()> {
    let checks = checks(cross)?;
    crate::cli::out!("{}", format(&checks));
    let failed = checks.iter().filter(|c| c.level == Level::Fail).count();
    if failed > 0 {
        return Err(Error::new(format!(
            "{failed} check{} failed",
            if failed == 1 { "" } else { "s" }
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_daemon_check_separates_not_running_from_impostors() {
        let ok = daemon(
            &Ok(json!({"version": "0.1.0", "commit": crate::service::COMMIT})),
            false,
        );
        assert_eq!(
            ok.level,
            if crate::service::COMMIT == "unknown" {
                Level::Warn
            } else {
                Level::Ok
            }
        );
        let down = daemon(&Err("no runtime directory".into()), true);
        assert_eq!(down.level, Level::Warn);
        assert!(down.fix.unwrap().contains("ccwm start"));
        let impostor = daemon(
            &Err("refusing to talk to the process on the ccwm socket".into()),
            false,
        );
        assert_eq!(impostor.level, Level::Fail);
        let old = daemon(
            &Ok(json!({"version": "0.1.0", "commit": "000000000000"})),
            false,
        );
        assert_eq!(old.level, Level::Warn);
        assert!(old.detail.contains("restart"));
    }

    #[test]
    fn the_config_folder_check_names_the_rule_and_asks_for_a_restart_when_narrow_misses() {
        let none = config_dir(None);
        assert_eq!(none.level, Level::Info);
        assert!(none.detail.contains("not running"), "{}", none.detail);
        let status = |rule: Value, state: &str| json!({"sandbox": {"config_dir": rule}, "registry": {"state": state}});
        let narrow = config_dir(Some(&status(json!({"rule": "narrow"}), "recognized")));
        assert_eq!(narrow.level, Level::Info);
        assert!(
            narrow.detail.starts_with("narrow (only its projects"),
            "{}",
            narrow.detail
        );
        let covered = config_dir(Some(&status(
            json!({"rule": "covered", "root": "/home/u"}),
            "unreadable",
        )));
        assert_eq!(
            covered.level,
            Level::Info,
            "unreadable, but not for want of a rule"
        );
        assert!(covered.detail.contains("/home/u"), "{}", covered.detail);
        let open = config_dir(Some(&status(Value::Null, "absent")));
        assert_eq!(open.level, Level::Info);
        assert!(open.detail.starts_with("not confined"), "{}", open.detail);
        let missed = config_dir(Some(&status(json!({"rule": "narrow"}), "unreadable")));
        assert_eq!(missed.level, Level::Warn);
        assert!(missed.detail.contains("restart ccwm"), "{}", missed.detail);
        assert_eq!(missed.fix.as_deref(), Some("`ccwm restart`"));
    }

    #[test]
    fn the_registry_line_is_information_only() {
        assert_eq!(registry(None).level, Level::Info);
        assert!(registry(None).detail.contains("not running"));
        let old = registry(Some(&json!({})));
        assert_eq!(
            (old.level, old.detail.as_str()),
            (
                Level::Info,
                "this daemon does not report the session registry"
            )
        );
        for (state, starts) in [
            ("recognized", "recognized, 2 file(s): 2 accepted"),
            ("absent", "absent (no sessions folder"),
            (
                "unreadable",
                "UNREADABLE (Claude Code's sessions folder cannot be read",
            ),
        ] {
            let c = registry(Some(&json!({
                "registry": {"state": state, "files": 2, "accepted": 2, "rejected": {}},
                "sandbox": {"config_dir": {"rule": "narrow"}},
            })));
            assert_eq!(
                c.level,
                Level::Info,
                "{state}: never a failure, never a warning"
            );
            assert!(c.detail.starts_with(starts), "{state}: {}", c.detail);
            assert!(
                !c.detail.contains("restart"),
                "the config folder check says that: {}",
                c.detail
            );
        }
    }

    fn found(
        state: &str,
        ccwm: usize,
        sessions: usize,
        result: crate::claude::agents::CrossCheck,
    ) -> CrossFound {
        let observed = |pid| crate::claude::registry::Observed {
            pid,
            session_id: "0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f".into(),
            status: None,
            waiting_for: None,
        };
        CrossFound {
            state: Some(state.into()),
            ccwm,
            listing: crate::claude::agents::Listing {
                sessions: (1..=u32::try_from(sessions).unwrap())
                    .map(observed)
                    .collect(),
                ..Default::default()
            },
            result,
        }
    }

    #[test]
    fn the_cross_check_prints_counts_and_field_names_only() {
        use crate::claude::agents::{CrossCheck, Failure, Listing};
        let agree = cross_check(&Ok(found(
            "recognized",
            2,
            2,
            CrossCheck {
                agree: 2,
                ..Default::default()
            },
        )));
        assert_eq!(agree.level, Level::Ok);
        assert_eq!(
            agree.detail,
            "`claude agents --json` lists 2 session(s), ccwm's registry view 2: 2 agree"
        );

        let mut f = found(
            "recognized",
            3,
            3,
            CrossCheck {
                agree: 1,
                differ: vec![(42, vec!["status", "waitingFor"])],
                only_in_claude: vec![5],
                only_in_ccwm: vec![4, 7],
                changed_during: vec![6],
            },
        );
        f.listing = Listing {
            duplicates: vec![9],
            without_pid: 2,
            malformed: 1,
            ..f.listing
        };
        let c = cross_check(&Ok(f));
        assert_eq!(
            c.level,
            Level::Warn,
            "a difference is a warning, never a failure"
        );
        assert_eq!(
            c.detail,
            "`claude agents --json` lists 3 session(s), ccwm's registry view 3: 1 agree; differ: pid 42 (status, waitingFor); only in claude agents: pid 5; only in ccwm: pid 4, pid 7; changed during the check (not compared): pid 6; listed twice by claude agents (not compared): pid 9; 2 without a pid (background jobs, not compared); 1 malformed entr(ies) skipped"
        );
        assert!(!c.detail.contains("0b7c1f6e"), "never a session id");

        // Only what changed during the check: no disagreement.
        let moving = cross_check(&Ok(found(
            "recognized",
            1,
            1,
            CrossCheck {
                changed_during: vec![3],
                ..Default::default()
            },
        )));
        assert_eq!(moving.level, Level::Ok);
        let absent = cross_check(&Ok(found(
            "absent",
            0,
            1,
            CrossCheck {
                only_in_claude: vec![1],
                ..Default::default()
            },
        )));
        assert!(
            absent.detail.starts_with("registry absent; "),
            "{}",
            absent.detail
        );
        assert_eq!(absent.level, Level::Warn);

        for (skip, level, part) in [
            (CrossSkip::NoDaemon, Level::Info, "not running"),
            (
                CrossSkip::NoView("unknown or malformed request".into()),
                Level::Warn,
                "registry view is unavailable",
            ),
            (
                CrossSkip::NoRegistry,
                Level::Info,
                "no Claude Code config directory",
            ),
            (
                CrossSkip::OtherConfigDir,
                Level::Warn,
                "another Claude Code config directory",
            ),
            (
                CrossSkip::NoClaude,
                Level::Warn,
                "no `claude` on this shell's PATH",
            ),
            (
                CrossSkip::Claude(Failure::TimedOut),
                Level::Warn,
                "within 10 s",
            ),
        ] {
            let c = cross_check(&Err(skip.clone()));
            assert_eq!(c.level, level, "{skip:?}");
            assert!(c.detail.contains(part), "{skip:?}: {}", c.detail);
            assert_ne!(c.level, Level::Fail);
        }
    }

    #[test]
    fn a_used_port_fails_with_the_dedicated_exit_code() {
        let used = port(None, 8765, Some(false));
        assert_eq!(used.level, Level::Fail);
        assert!(used.detail.contains("code 10") && used.fix.is_some());
        assert_eq!(port(None, 8765, Some(true)).level, Level::Ok);
        let running = port(
            Some(&json!({"port": 9000, "peer_lookup": "sock_diag"})),
            8765,
            None,
        );
        assert!(running.detail.contains("127.0.0.1:9000") && running.detail.contains("sock_diag"));
    }

    #[test]
    fn inotify_degradation_and_exhaustion_suggest_the_sysctl_but_never_run_it() {
        let limits = Inotify {
            max_user_watches: Some(65536),
            max_user_instances: Some(128),
            instances_used: Some(109),
            watches_used: Some(4000),
        };
        let fine = inotify(
            &limits,
            Some(&json!({"watcher": "inotify", "watches": 40, "budget": 16384, "degraded": false})),
        );
        assert_eq!(fine.level, Level::Ok);
        assert!(
            fine.detail.contains("max_user_watches 65536") && fine.detail.contains("109 instances")
        );
        let degraded = inotify(
            &limits,
            Some(
                &json!({"watcher": "inotify", "degraded": true, "advice": ["raise max_user_watches"]}),
            ),
        );
        assert_eq!(degraded.level, Level::Warn);
        assert!(degraded.detail.contains("raise max_user_watches"));
        assert!(degraded.fix.as_deref().unwrap().contains("sysctl"));
        let none = inotify(&limits, Some(&json!({"watcher": "none"})));
        assert_eq!(none.level, Level::Fail);
        let full = Inotify {
            instances_used: Some(128),
            ..limits
        };
        assert_eq!(inotify(&full, None).level, Level::Fail);
        assert_eq!(inotify(&limits, None).level, Level::Ok);
    }

    #[test]
    fn git_versions_and_the_hardening_gate() {
        use crate::git::{GitSummary, StatusMode};
        let g = |version: Option<&str>, status_mode| GitSummary {
            program: Some("/usr/bin/git".into()),
            version: version.map(str::to_string),
            hardened_status: status_mode == StatusMode::Hardened,
            unhardened_status_allowed: status_mode == StatusMode::Unhardened,
            status_mode,
            honors_no_lazy_fetch: true,
        };
        let ok = git(&g(Some("2.43.0"), StatusMode::Hardened), None);
        assert!(ok.level == Level::Ok && ok.detail.contains("hardened"));
        let safe = git(&g(Some("2.34.1"), StatusMode::Safe), None);
        assert_eq!(safe.level, Level::Warn);
        for want in [
            "2.34.1",
            "safe mode",
            "keep your distribution's Git updated",
        ] {
            assert!(safe.detail.contains(want), "{want}: {}", safe.detail);
        }
        let old = git(&g(Some("2.25.1"), StatusMode::Disabled), None);
        assert!(old.level == Level::Warn && old.detail.contains("disabled"));
        let risky = git(&g(Some("2.39.0"), StatusMode::Unhardened), None);
        assert!(risky.detail.contains("UNHARDENED"));
        assert_eq!(git(&g(None, StatusMode::Disabled), None).level, Level::Warn);
        let differs = git(
            &g(Some("2.43.0"), StatusMode::Hardened),
            Some(&json!({"program": "/opt/git", "version": "2.45.0"})),
        );
        assert!(differs.detail.contains("/opt/git 2.45.0"));
        assert!(!ok.detail.contains("partial clones"));

        // v0.2.2: a Git that ignores GIT_NO_LAZY_FETCH says so, in every mode; hardened Git is
        // then a warning too. The daemon's probe wins over the local one.
        let ignoring = |version, mode| GitSummary {
            honors_no_lazy_fetch: false,
            ..g(Some(version), mode)
        };
        let line = "partial clones: status unavailable on this Git";
        let hardened = git(&ignoring("2.44.0", StatusMode::Hardened), None);
        assert!(
            hardened.level == Level::Warn && hardened.detail.contains(line),
            "{}",
            hardened.detail
        );
        assert!(hardened.fix.unwrap().contains("CVE-2024-32465"));
        let safe = git(&ignoring("2.34.1", StatusMode::Safe), None);
        assert!(safe.detail.contains("safe mode") && safe.detail.contains(line));
        let daemon_honors = git(
            &ignoring("2.43.0", StatusMode::Hardened),
            Some(&json!({"version": "2.43.0", "honors_no_lazy_fetch": true})),
        );
        assert!(daemon_honors.level == Level::Ok && !daemon_honors.detail.contains(line));
        let daemon_ignores = git(
            &g(Some("2.43.0"), StatusMode::Hardened),
            Some(&json!({"version": "2.43.0", "honors_no_lazy_fetch": false})),
        );
        assert!(daemon_ignores.detail.contains(line));
    }

    #[test]
    fn claude_is_judged_by_the_daemons_sandboxed_check_and_only_located_here() {
        let here = Path::new("/home/u/.local/bin/claude");
        let info = claude(None, Some(here));
        assert_eq!(info.level, Level::Info);
        assert!(info.detail.contains("inside its sandbox"));
        let ok = claude(
            Some(&json!({"state": "verified", "program": "/x/claude", "version": "2.1"})),
            None,
        );
        assert_eq!(ok.level, Level::Ok);
        let path = claude(Some(&json!({"state": "not_found"})), Some(here));
        assert_eq!(path.level, Level::Warn);
        assert!(path.fix.unwrap().contains("systemctl --user edit ccwm"));
        assert_eq!(
            claude(Some(&json!({"state": "failed", "program": "/opt/c"})), None).level,
            Level::Warn
        );
    }

    #[test]
    fn session_directory_states() {
        let d = Path::new("/h/.claude");
        assert_eq!(
            sessions(d, &SessionDir::Readable { projects: Some(3) }, None).level,
            Level::Ok
        );
        assert_eq!(
            sessions(d, &SessionDir::Readable { projects: None }, None).level,
            Level::Warn
        );
        assert_eq!(sessions(d, &SessionDir::Missing, None).level, Level::Warn);
        assert_eq!(
            sessions(d, &SessionDir::Unreadable("EACCES".into()), None).level,
            Level::Fail
        );
        let with = sessions(
            d,
            &SessionDir::Readable { projects: Some(1) },
            Some(&json!({"sessions": {"state": "ok", "files": 7, "indexed": 7}})),
        );
        assert!(with.detail.contains("7 files, 7 indexed"));
    }

    #[test]
    fn permissions_need_private_modes_owned_by_us() {
        let ok = |p: &str, dir, mode| Entry {
            path: PathBuf::from(p),
            uid_mode: Some((1000, mode)),
            dir,
            trusted: Ok(()),
        };
        let fine = [ok("/d", true, 0o40700), ok("/d/ccwm.db", false, 0o100600)];
        assert_eq!(permissions(&fine, 1000).level, Level::Ok);
        let loose = [ok("/d", true, 0o40750)];
        let c = permissions(&loose, 1000);
        assert_eq!(c.level, Level::Fail);
        assert_eq!(c.fix.as_deref(), Some("chmod 700 /d"));
        let foreign = [Entry {
            uid_mode: Some((0, 0o40700)),
            ..ok("/d", true, 0)
        }];
        assert!(permissions(&foreign, 1000)
            .detail
            .contains("owned by uid 0"));
        let untrusted = [Entry {
            trusted: Err("/x has mode 777".into()),
            ..ok("/x", true, 0)
        }];
        assert!(permissions(&untrusted, 1000).detail.contains("mode 777"));
        let absent = [Entry {
            uid_mode: None,
            ..ok("/later", true, 0)
        }];
        assert_eq!(
            permissions(&absent, 1000).level,
            Level::Ok,
            "created privately on start"
        );
    }

    #[test]
    fn the_sandbox_check_reports_what_the_daemon_verified() {
        let full = json!({"status": "fully_enforced", "abi": 8, "filesystem": true, "network": "tcp_only",
                          "abstract_unix_socket": true, "signal": true, "seccomp": "socket_denied",
                          "daemon_probes": {"write": "eacces", "connect": "eacces", "socket_worker": "eperm", "socket_blocking": "eperm"},
                          "unconfined": []});
        let c = sandbox(Some(&full), None);
        assert_eq!(c.level, Level::Ok, "{}", c.detail);
        assert!(c.detail.contains("ABI 8") && c.detail.contains("seccomp socket_denied"));
        let mut partial = full.clone();
        partial["seccomp"] = json!("not_applied");
        assert_eq!(sandbox(Some(&partial), None).level, Level::Warn);
        // A probe that failed for an unexpected reason: shown as unverified, with its own advice,
        // never as enforced and never as withdrawn.
        let mut odd = full.clone();
        odd["filesystem"] = json!(false);
        odd["unverified"] = json!(["filesystem"]);
        odd["daemon_probes"]["write"] = json!("error:Unsupported");
        let c = sandbox(Some(&odd), None);
        assert_eq!(c.level, Level::Warn);
        assert!(
            c.detail.contains("filesystem unverified, network tcp_only")
                && c.detail.contains("write error:Unsupported")
                && c.detail
                    .contains("unconfined: []; unverified: [filesystem]"),
            "{}",
            c.detail
        );
        assert!(c.fix.unwrap().contains("neither confirmed nor disproved"));
        assert_eq!(
            sandbox(None, Some("lockdown,capability,landlock,yama,apparmor")).level,
            Level::Info
        );
        assert_eq!(
            sandbox(None, Some("capability,apparmor")).level,
            Level::Warn
        );
        assert_eq!(sandbox(None, None).level, Level::Warn);
    }

    #[test]
    fn lingering_is_suggested_never_enabled() {
        assert_eq!(linger(Some(true), Some("u")).level, Level::Ok);
        let off = linger(Some(false), Some("alice"));
        assert!(off.fix.unwrap().contains("loginctl enable-linger alice"));
    }

    #[test]
    fn output_lists_every_check_with_its_fix() {
        let text = format(&[
            check("a", Level::Ok, "fine"),
            check("b", Level::Fail, "broken").fix("do x"),
        ]);
        assert!(
            text.contains("[  ok] a: fine\n")
                && text.contains("[FAIL] b: broken\n         fix: do x\n"),
            "{text}"
        );
        assert!(text.starts_with("ccwm doctor (suggestions only; nothing is changed)"));
    }
}
