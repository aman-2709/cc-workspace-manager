//! Command-line interface.

use crate::client;
use crate::daemon::{self, ServeArgs};
use crate::error::{Error, Result};
use crate::paths::{current_home, Dirs, EnvVars, Owner};
use crate::systemd;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::time::Duration;

const NOTICE: &str = "CC Workspace Manager is an independent, unofficial open-source project. \
It is not affiliated with or endorsed by Anthropic.";

/// Write to standard output like `print!`, except when the write fails. Rust ignores `SIGPIPE`
/// and `println!` **panics** on a failed write, so `ccwm status | head` ended with a panic
/// message. Here a closed pipe ends the command quietly with status 0 (the reader stopped
/// reading: not an error of ccwm), any other write error with status 1.
pub fn write_stdout(text: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    if let Err(e) = out.write_fmt(text).and_then(|()| out.flush()) {
        std::process::exit(output_error_status(&e));
    }
}

fn output_error_status(e: &std::io::Error) -> i32 {
    i32::from(e.kind() != std::io::ErrorKind::BrokenPipe)
}

/// Write to standard error like `eprint!`, without panicking when it cannot be written:
/// diagnostics that cannot be delivered are dropped and the command goes on.
pub fn write_stderr(text: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut err = std::io::stderr().lock();
    let _ = err.write_fmt(text).and_then(|()| err.flush());
}

/// `print!` / `println!` / `eprint!` / `eprintln!` through [`write_stdout`] and [`write_stderr`]:
/// every command prints with these, never with the standard macros.
macro_rules! out {
    ($($arg:tt)*) => { $crate::cli::write_stdout(format_args!($($arg)*)) };
}
macro_rules! outln {
    ($($arg:tt)*) => { $crate::cli::write_stdout(format_args!("{}\n", format_args!($($arg)*))) };
}
macro_rules! err {
    ($($arg:tt)*) => { $crate::cli::write_stderr(format_args!($($arg)*)) };
}
macro_rules! errln {
    ($($arg:tt)*) => { $crate::cli::write_stderr(format_args!("{}\n", format_args!($($arg)*))) };
}
pub(crate) use {err, out};

#[derive(Debug, Parser)]
#[command(
    name = "ccwm",
    version,
    about = "Discover, track, and resume your Claude Code projects.",
    after_help = NOTICE,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the daemon in the foreground (this is what systemd runs).
    Serve {
        /// TCP port on 127.0.0.1 (default 8765, or [server] port in the config file).
        #[arg(long)]
        port: Option<u16>,
        /// Path to config.toml (default: $XDG_CONFIG_HOME/ccwm/config.toml).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Open the dashboard in your browser, signed in via a single-use link.
    Open {
        /// Print the URL instead of opening a browser.
        #[arg(long)]
        print: bool,
    },
    /// Show the systemd unit's state and the running daemon's state (verified over the Unix socket).
    Status,
    /// Ask the daemon to rescan now and wait until the scan has finished.
    Scan,
    /// Start the ccwm.service user unit (`systemctl --user start`).
    Start,
    /// Stop the ccwm.service user unit (`systemctl --user stop`).
    Stop,
    /// Restart the ccwm.service user unit (`systemctl --user restart`).
    Restart,
    /// Check the installation and the running daemon; suggests fixes, never applies them.
    Doctor {
        /// Also run your own `claude agents --json` once and compare it with the daemon's view of
        /// Claude Code's session registry (pids, session ids, states; prints counts and field
        /// names only). It runs here, with your rights, outside the daemon's sandbox; verified on
        /// 2.1.334: writes nothing under the config directory.
        #[arg(long)]
        cross_check: bool,
    },
    /// Install or remove the systemd user unit.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Browser sign-in management.
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Report a Claude Code hook event to the daemon. Claude Code runs this, with the event's
    /// JSON on stdin, from the settings `ccwm hooks print` prints; it always exits 0 and never
    /// prints on stdout.
    Hook {
        /// The hook event: SessionStart, UserPromptSubmit, Notification, PostToolUse,
        /// PostToolUseFailure, PostToolBatch, Stop, StopFailure or SessionEnd.
        event: Option<std::ffi::OsString>,
        /// Ignored.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        rest: Vec<std::ffi::OsString>,
    },
    /// The Claude Code hooks of the session activity indicator (an optional fallback).
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Print the `hooks` settings to merge into a Claude Code settings file (ccwm never reads
    /// or edits those files).
    Print,
    /// Show the hook events the daemon received since it started, oldest first: time, event,
    /// session id and what the daemon did with each (a debugging aid).
    Events {
        /// Keep printing new events as they arrive (Ctrl-C to stop).
        #[arg(long)]
        follow: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// Write ~/.config/systemd/user/ccwm.service, then `daemon-reload` and `enable --now`.
    Install,
    /// `disable --now` and remove the unit; your data is kept unless --purge is given.
    Uninstall {
        /// Also delete ccwm's configuration, database and state (asks for confirmation).
        /// Project files and Claude Code sessions are never touched.
        #[arg(long)]
        purge: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AuthAction {
    /// Sign out every browser session.
    RevokeAll,
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Serve { port, config } => {
            daemon::init_logging();
            daemon::serve(&ServeArgs { port, config })
        }
        Command::Open { print } => open(print),
        Command::Status => status(),
        Command::Scan => scan(),
        Command::Start => unit_command("start"),
        Command::Stop => unit_command("stop"),
        Command::Restart => unit_command("restart"),
        Command::Doctor { cross_check } => crate::doctor::run(cross_check),
        Command::Service {
            action: ServiceAction::Install,
        } => service_install(),
        Command::Service {
            action: ServiceAction::Uninstall { purge },
        } => service_uninstall(purge),
        Command::Auth {
            action: AuthAction::RevokeAll,
        } => revoke_all(),
        Command::Hook { event, .. } => hook(event.as_deref()),
        Command::Hooks {
            action: HooksAction::Print,
        } => hooks_print(),
        Command::Hooks {
            action: HooksAction::Events { follow },
        } => hooks_events(follow),
    }
}

/// `ccwm hook` ends with status 0 after this long, whatever it waits for (a stdin that never
/// closes, a slow lookup): Claude Code waits for a synchronous hook (§21.3).
pub const HOOK_WATCHDOG: Duration = Duration::from_secs(1);

/// `ccwm hook <Event>` (REQUIREMENTS.md §21.3), dispatched by `main` before argument parsing and
/// run by Claude Code with the event's JSON on stdin. **Exits 0 on every path and never writes
/// to stdout** (Claude Code adds a `SessionStart`/`UserPromptSubmit` hook's stdout to the
/// model's context and reads status 2 as "block"): a failure is one line on stderr, never input
/// content. Only `CLAUDE_PID` of the hook's environment is read, besides the variables every
/// command uses to find the daemon's socket (`HOME`, `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`).
pub fn hook(event: Option<&std::ffi::OsStr>) -> ! {
    std::panic::set_hook(Box::new(|_| {
        errln!("ccwm hook: internal error; the event is dropped");
        std::process::exit(0);
    }));
    let watchdog = std::thread::Builder::new()
        .name("ccwm-hook-watchdog".into())
        .spawn(|| {
            std::thread::sleep(HOOK_WATCHDOG);
            std::process::exit(0);
        });
    match watchdog {
        Ok(_) => {
            if let Some(problem) = hook_problem(event) {
                errln!("ccwm hook: {problem}");
            }
        }
        Err(_) => errln!("ccwm hook: cannot start its watchdog; the event is dropped"),
    }
    std::process::exit(0)
}

/// Read, validate and send the event; `None` when it was accepted or is one the indicator does
/// not use, otherwise the one line `ccwm hook` writes to stderr.
fn hook_problem(event: Option<&std::ffi::OsStr>) -> Option<String> {
    use crate::claude::hook::{Report, Skip};
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Some(
            "Claude Code runs this command with a hook event's JSON on stdin; `ccwm hooks print` prints the settings that make it do so".into(),
        );
    }
    let arg = event.and_then(std::ffi::OsStr::to_str).unwrap_or("");
    let report =
        match Report::from_hook(arg, stdin.lock(), std::env::var_os("CLAUDE_PID").as_deref()) {
            Ok(r) => r,
            Err(Skip::NotUsed) => return None,
            Err(skip) => return Some(skip.to_string()),
        };
    let (socket, uid) = match daemon_socket() {
        Ok(s) => s,
        Err(e) if e.is_not_running() => return Some(client::HookSent::NotRunning.to_string()),
        Err(e) => return Some(e.to_string()),
    };
    match client::send_hook(&socket, uid, &report.to_request_line(), client::HOOK_BUDGET) {
        client::HookSent::Accepted => None,
        other => Some(other.to_string()),
    }
}

/// `ccwm hooks print` (§21.9): the snippet for this binary's canonical path, on stdout only.
fn hooks_print() -> Result<()> {
    use std::io::IsTerminal;
    let exe = std::env::current_exe().map_err(|e| Error::io("cannot find this ccwm binary", &e))?;
    let path = std::fs::canonicalize(&exe)
        .map_err(|e| Error::io(format!("cannot resolve {}", exe.display()), &e))?;
    let snippet = crate::claude::hook::snippet(&path).map_err(Error::new)?;
    let (_, uid) = daemon_dirs()?;
    let installed = current_home(uid)?.join(systemd::BINARY_IN_HOME);
    if let Some(warning) = hooks_path_warning(&path, &installed) {
        errln!("warning: {warning}");
    }
    if std::io::stdout().is_terminal() {
        errln!(
            "Merge this `hooks` object into ~/.claude/settings.json (every project) or a project's .claude/settings.local.json (that project only); ccwm never reads or edits these files."
        );
    }
    out!("{snippet}");
    Ok(())
}

/// What `ccwm hooks print` warns about the path the hooks will call (`exe`, canonical): a binary
/// other than the installed one (`installed`, `~/.local/bin/ccwm`), or an installed one that is a
/// symbolic link — the hooks name its target, and an upgrade that moves the link leaves them
/// calling a path that no longer exists, which the guard then skips silently (v0.2 review I2).
pub fn hooks_path_warning(exe: &std::path::Path, installed: &std::path::Path) -> Option<String> {
    if std::fs::canonicalize(installed).ok().as_deref() != Some(exe) {
        return Some(format!(
            "this ccwm is {}, not {}: the hooks below call it by that path (scripts/install.sh installs ccwm at {})",
            exe.display(),
            installed.display(),
            installed.display()
        ));
    }
    let link = std::fs::symlink_metadata(installed).is_ok_and(|m| m.file_type().is_symlink());
    link.then(|| {
        format!(
            "{} is a symbolic link: the hooks below call its target, {}; when the link moves (an upgrade), run `ccwm hooks print` again and replace them",
            installed.display(),
            exe.display()
        )
    })
}

/// How often `ccwm hooks events --follow` asks the daemon for new events.
const FOLLOW_EVERY: Duration = Duration::from_millis(300);

/// `ccwm hooks events [--follow]`: the debug log of hook events (names, times, session ids).
fn hooks_events(follow: bool) -> Result<()> {
    let (socket, uid, v) = first_call("hooks.events")?;
    out!("{}", format_hook_events_header(&v));
    let (lines, mut last) = hook_event_lines(&v, 0);
    if lines.is_empty() && !follow {
        outln!("No hook events yet: `ccwm hooks print` prints the settings that send them.");
        return Ok(());
    }
    outln!("{}", hook_events_columns());
    for l in lines {
        outln!("{l}");
    }
    if !follow {
        return Ok(());
    }
    let mut started = v.get("started_at").and_then(serde_json::Value::as_i64);
    loop {
        std::thread::sleep(FOLLOW_EVERY);
        let v = match follow_call(&socket, uid) {
            Ok(v) => v,
            // A restart (`ccwm restart`, the service manager): wait for the next daemon, which
            // the start time below then reports (v0.2 review I7).
            Err(e) if e.is_not_running() => {
                errln!(
                    "-- the daemon is not reachable; waiting up to {} s --",
                    STARTUP_WAIT.as_secs()
                );
                retry_while_starting(STARTUP_WAIT, Duration::from_millis(100), || {
                    client::call(&socket, uid, "hooks.events")
                })?
            }
            Err(e) => return Err(e),
        };
        let now_started = v.get("started_at").and_then(serde_json::Value::as_i64);
        if now_started != started {
            outln!("-- the daemon restarted; its log starts over --");
            started = now_started;
            last = 0;
        }
        let (lines, newest) = hook_event_lines(&v, last);
        if newest < last {
            last = 0; // cannot happen without a restart; start over rather than go quiet
            continue;
        }
        last = newest;
        for l in lines {
            outln!("{l}");
        }
    }
}

/// One poll of `--follow`. A daemon that stops while it answers ends the connection without an
/// answer; one more attempt then tells a stopped daemon ("not running") from another failure,
/// whose first error is returned.
fn follow_call(socket: &std::path::Path, uid: u32) -> Result<serde_json::Value> {
    client::call(socket, uid, "hooks.events").or_else(|first| {
        if first.is_not_running() {
            return Err(first);
        }
        std::thread::sleep(Duration::from_millis(100));
        match client::call(socket, uid, "hooks.events") {
            Err(e) if !e.is_not_running() => Err(first),
            other => other,
        }
    })
}

/// The counters above the debug log.
pub fn format_hook_events_header(v: &serde_json::Value) -> String {
    let n = |p: &str| {
        v.pointer(p)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    format!(
        "Hook events since the daemon started ({}): {} received, refused: {}.\nOpen sessions: {} ({} non-interactive). The daemon keeps the last {} events; times are local.\n",
        when(v, "/started_at"),
        n("/received"),
        refused_text(v),
        n("/open"),
        n("/open_noninteractive"),
        n("/kept"),
    )
}

pub fn hook_events_columns() -> String {
    format!(
        "{:>6}  {:<23}  {:<18}  {:<17}  {:<36}  {:<10}  outcome",
        "#", "time", "event", "detail", "session", "CLAUDE_PID"
    )
}

/// The entries after `after` (by sequence number), formatted, and the newest sequence number
/// seen (`after` when there is none).
pub fn hook_event_lines(v: &serde_json::Value, after: u64) -> (Vec<String>, u64) {
    let mut newest = after;
    let mut lines = Vec::new();
    let entries = v
        .get("events")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    for e in &entries {
        let Some(seq) = e.get("seq").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        newest = newest.max(seq);
        if seq <= after {
            continue;
        }
        let text = |k: &str| e.get(k).and_then(serde_json::Value::as_str).unwrap_or("-");
        let time = e
            .get("at_ms")
            .and_then(serde_json::Value::as_i64)
            .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
            .map_or_else(
                || "unknown".to_string(),
                |t| {
                    t.to_zoned_datetime(
                        jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC),
                    )
                    .strftime("%Y-%m-%d %H:%M:%S%.3f")
                    .to_string()
                },
            );
        let pid = match e
            .get("claude_pid_sent")
            .and_then(serde_json::Value::as_bool)
        {
            Some(true) => "sent",
            Some(false) => "absent",
            None => "-",
        };
        let event = e
            .get("event")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("(daemon)");
        lines.push(format!(
            "{seq:>6}  {time:<23}  {event:<18}  {:<17}  {:<36}  {pid:<10}  {}",
            text("detail"),
            text("session_id"),
            text("outcome")
        ));
    }
    (lines, newest)
}

fn daemon_dirs() -> Result<(Dirs, u32)> {
    let uid = nix::unistd::geteuid().as_raw();
    let home = current_home(uid)?;
    Ok((Dirs::resolve(&EnvVars::from_process(), &home), uid))
}

/// The daemon's socket after verifying the runtime directory (no TCP, ever). No NSS lookup
/// unless a group-writable directory needs one (`ccwm hook` runs this at every event).
fn daemon_socket() -> Result<(std::path::PathBuf, u32)> {
    let (dirs, uid) = daemon_dirs()?;
    dirs.verify_runtime_lazily(uid, crate::paths::private_group)?;
    Ok((dirs.socket_path(), uid))
}

/// How long the CLI waits for a daemon that is still starting (it holds the instance lock, but
/// its socket is not accepting yet).
pub const STARTUP_WAIT: Duration = Duration::from_secs(5);

/// The first request of a command. If the daemon is not reachable, the CLI waits (up to
/// [`STARTUP_WAIT`]) only when the instance lock is held, i.e. a daemon is starting; with no
/// lock holder it fails at once. Every other error (wrong owner, impostor, protocol) fails at
/// once too.
fn first_call(op: &str) -> Result<(std::path::PathBuf, u32, serde_json::Value)> {
    let call = || {
        daemon_socket()
            .and_then(|(socket, uid)| client::call(&socket, uid, op).map(|v| (socket, uid, v)))
    };
    match call() {
        Err(e) if e.is_not_running() => {
            let starting = daemon_dirs().is_ok_and(|(d, _)| crate::instance::lock_held(&d));
            if !starting {
                return Err(e);
            }
            errln!(
                "Waiting up to {} s for the ccwm daemon to start…",
                STARTUP_WAIT.as_secs()
            );
            retry_while_starting(STARTUP_WAIT, Duration::from_millis(100), call)
        }
        other => other,
    }
}

/// Run `attempt` until it succeeds, fails with anything but "not running", or `wait` is over
/// (then its last error is returned). Sleeps `step`, doubling up to 500 ms, between attempts.
pub fn retry_while_starting<T>(
    wait: Duration,
    step: Duration,
    mut attempt: impl FnMut() -> Result<T>,
) -> Result<T> {
    let deadline = std::time::Instant::now() + wait;
    let mut delay = step;
    loop {
        match attempt() {
            Err(e) if e.is_not_running() && std::time::Instant::now() + delay <= deadline => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(500));
            }
            other => return other,
        }
    }
}

fn status() -> Result<()> {
    outln!(
        "{}",
        systemd::status_line(&systemd::Systemctl::find(systemd::path_var().as_deref()))
    );
    let (socket, uid, st) = first_call("service.status")?;
    out!("{}", format_status(&st));
    if let Ok(d) = client::call(&socket, uid, "discovery.status") {
        out!("{}", format_sessions(&d));
        out!("{}", format_unreadable(&d));
    }
    if let Some(warning) = commit_mismatch(st.get("commit").and_then(|v| v.as_str())) {
        errln!("warning: {warning}");
    }
    Ok(())
}

/// A warning when the daemon was built from a different commit than this CLI.
pub fn commit_mismatch(daemon: Option<&str>) -> Option<String> {
    let ours = crate::service::COMMIT;
    match daemon {
        Some(theirs) if theirs == ours && ours != "unknown" => None,
        Some(theirs) => Some(format!(
            "the running daemon was built from commit {theirs}, this ccwm from {ours}; restart the daemon to run the same build"
        )),
        None => Some(format!(
            "the running daemon does not report its build commit (this ccwm is {ours}); restart it"
        )),
    }
}

fn s<'a>(v: &'a serde_json::Value, path: &str) -> std::borrow::Cow<'a, str> {
    match v.pointer(path) {
        Some(serde_json::Value::String(x)) => x.as_str().into(),
        Some(serde_json::Value::Null) | None => "unknown".into(),
        Some(other) => other.to_string().into(),
    }
}

/// A Unix time from the status as local date and time ("unknown" when absent).
pub(crate) fn when(v: &serde_json::Value, path: &str) -> String {
    v.pointer(path)
        .and_then(serde_json::Value::as_i64)
        .and_then(|t| jiff::Timestamp::from_second(t).ok())
        .map_or_else(
            || "unknown".to_string(),
            |t| {
                t.to_zoned_datetime(
                    jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC),
                )
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
            },
        )
}

/// How worktree Git status runs, from the service status's `git` (v0.2.2 `status_mode`; an older
/// daemon reports only `hardened_status`).
fn git_status_mode(git: &serde_json::Value) -> &'static str {
    use serde_json::Value;
    match (
        git.get("status_mode").and_then(Value::as_str),
        git.get("hardened_status").and_then(Value::as_bool),
    ) {
        (Some("hardened"), _) | (None, Some(true)) => "hardened",
        (Some("safe"), _) => "safe mode",
        (Some("unhardened"), _) => "UNHARDENED",
        (Some("disabled"), _) => "disabled",
        (None, Some(false)) => "not hardened",
        _ => "unknown",
    }
}

/// Human-readable summary of `service.status` (systemd state arrives with `ccwm start`, M4).
pub fn format_status(v: &serde_json::Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "ccwm daemon {} (commit {}) running, port {}, up {}s\n",
        s(v, "/version"),
        s(v, "/commit"),
        s(v, "/port"),
        s(v, "/uptime_s")
    ));
    out.push_str(&format!(
        "  discovery: {}, last scan {}, next scan {}\n",
        s(v, "/discovery/phase"),
        when(v, "/discovery/last_success_at"),
        when(v, "/discovery/next_scan_at")
    ));
    out.push_str(&format!(
        "  monitoring: {}, {} watches (budget {}), projects: {} watched, {} partly watched, {} polled{}\n",
        s(v, "/monitoring/watcher"),
        s(v, "/monitoring/watches"),
        s(v, "/monitoring/budget"),
        s(v, "/monitoring/watched_projects"),
        s(v, "/monitoring/partial_projects"),
        s(v, "/monitoring/polled_projects"),
        if v.pointer("/monitoring/degraded") == Some(&serde_json::Value::Bool(true)) {
            " (DEGRADED)"
        } else {
            ""
        }
    ));
    if let Some(advice) = v.pointer("/monitoring/advice").and_then(|a| a.as_array()) {
        for a in advice.iter().filter_map(|a| a.as_str()) {
            out.push_str(&format!("    ! {a}\n"));
        }
    }
    out.push_str(&ignore_rules_limited(string_list(
        &v["monitoring"],
        "ignore_rules_limited",
    )));
    out.push_str(&format!(
        "  git: {} {} (status: {})\n",
        s(v, "/git/program"),
        s(v, "/git/version"),
        git_status_mode(&v["git"])
    ));
    out.push_str(&format!(
        "  claude: {} {} (resume supported: {})\n",
        s(v, "/claude/state"),
        s(v, "/claude/version"),
        s(v, "/claude/resume_supported")
    ));
    out.push_str(&format_open_sessions(&v["hooks"]));
    out.push_str(&format_registry(
        &v["registry"],
        &v["sandbox"]["config_dir"],
    ));
    out.push_str(&format_hooks(&v["hooks"], v["registry"]["state"].as_str()));
    out.push_str(&format!(
        "  sandbox: {} (abi {}, filesystem {}, network {}, seccomp {})\n",
        s(v, "/sandbox/status"),
        s(v, "/sandbox/abi"),
        sandbox_claim(&v["sandbox"], "filesystem"),
        s(v, "/sandbox/network"),
        s(v, "/sandbox/seccomp")
    ));
    out.push_str(&format_config_dir(&v["sandbox"]["config_dir"]));
    let unverified = string_list(&v["sandbox"], "unverified");
    if !unverified.is_empty() {
        out.push_str(&format!(
            "    ! unverified (a probe failed for an unexpected reason; neither enforced nor withdrawn): {}\n",
            unverified.join(", ")
        ));
    }
    out
}

/// A count of a status object (`0` when absent).
fn count(v: &serde_json::Value, key: &str) -> u64 {
    v.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0)
}

/// The open Claude Code processes of `ccwm status` (§21.10, §22.10), whatever told the daemon
/// about them (the registry, hooks or both): the shown ones by state, the hidden
/// non-interactive ones, the ones without a project by reason, and the ones a limit kept out.
/// Nothing from a daemon that does not report it.
pub fn format_open_sessions(h: &serde_json::Value) -> String {
    if !h.is_object() {
        return String::new();
    }
    let n = |k: &str| count(h, k);
    let states: Vec<String> = [
        ("needs_approval", "needs approval"),
        ("needs_input", "needs your answer"),
        ("working", "working"),
        ("working_background", "working on a background task"),
        ("waiting", "waiting"),
        ("unknown", "unknown"),
    ]
    .into_iter()
    .filter(|(k, _)| n(k) > 0)
    .map(|(k, words)| format!("{} {words}", n(k)))
    .collect();
    let mut parts = Vec::new();
    if !states.is_empty() {
        parts.push(states.join(", "));
    }
    if n("hidden_noninteractive") > 0 {
        parts.push(format!(
            "{} non-interactive hidden",
            n("hidden_noninteractive")
        ));
    }
    let unassigned: Vec<String> = h
        .get("unassigned")
        .and_then(serde_json::Value::as_object)
        .map(|o| {
            o.iter()
                .map(|(k, v)| format!("{} {}", v.as_u64().unwrap_or(0), k.replace('_', " ")))
                .collect()
        })
        .unwrap_or_default();
    if !unassigned.is_empty() {
        parts.push(format!("not in a project: {}", unassigned.join(", ")));
    }
    if n("limit_interactive") + n("limit_noninteractive") > 0 {
        parts.push(format!(
            "not tracked (limit): {} interactive, {} non-interactive",
            n("limit_interactive"),
            n("limit_noninteractive")
        ));
    }
    if n("open") == 0 && parts.is_empty() {
        return "  open sessions: none\n".into();
    }
    let detail = if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join("; "))
    };
    format!("  open sessions: {}{detail}\n", n("open"))
}

/// The rule of `sandbox.config_dir` (§22.9): `covered`, `narrow` or `broad`; `None` while
/// filesystem access is not confined (or from an older daemon).
fn config_dir_rule(c: &serde_json::Value) -> Option<&str> {
    c.get("rule").and_then(serde_json::Value::as_str)
}

/// The registry is unreadable because the narrow read rule covers only the `sessions/` folder
/// that existed when ccwm started, and it was created again (§22.9, A4): a restart fixes it.
pub fn registry_needs_restart(
    registry: &serde_json::Value,
    config_dir: &serde_json::Value,
) -> bool {
    registry.get("state").and_then(serde_json::Value::as_str) == Some("unreadable")
        && config_dir_rule(config_dir) == Some("narrow")
}

/// Text shared by `ccwm status` and `ccwm doctor` for [`registry_needs_restart`].
pub const REGISTRY_RESTART: &str = "unreadable — restart ccwm: Claude Code's sessions folder was created again after ccwm started, and the sandbox's narrow read rule covers only the folder that existed then";

/// How much of Claude Code's config directory the daemon may read (§22.9), in words shared by
/// `ccwm status` and `ccwm doctor`; `None` while filesystem access is not confined.
pub fn config_dir_text(c: &serde_json::Value) -> Option<String> {
    Some(match config_dir_rule(c)? {
        "covered" => match c.get("root").and_then(serde_json::Value::as_str) {
            Some(root) => format!("covered by the discovery root {root} (readable in full)"),
            None => "covered by a discovery root (readable in full)".into(),
        },
        "narrow" => "narrow (only its projects and sessions folders, as they were at start)".into(),
        "broad" => {
            "broad (all of it: its projects or sessions folder did not exist at start)".into()
        }
        _ => return None,
    })
}

/// The config directory's line of `ccwm status`; nothing while filesystem access is not
/// confined (the sandbox line says so).
pub fn format_config_dir(c: &serde_json::Value) -> String {
    config_dir_text(c).map_or_else(String::new, |t| format!("  claude config folder: {t}\n"))
}

/// Claude Code's session registry in `ccwm status` (§22.10): its state and what the last read
/// found, counts only; `config_dir` is the sandbox's `config_dir` (an unreadable registry under
/// a narrow rule asks for a restart). Nothing from a daemon that does not report it.
pub fn format_registry(r: &serde_json::Value, config_dir: &serde_json::Value) -> String {
    registry_text(r, config_dir).map_or_else(String::new, |t| format!("  registry: {t}\n"))
}

/// The registry's state in words, shared by `ccwm status` and `ccwm doctor`; `None` from a
/// daemon that does not report it.
pub fn registry_text(r: &serde_json::Value, config_dir: &serde_json::Value) -> Option<String> {
    if !r.is_object() {
        return None;
    }
    let n = |k: &str| count(r, k);
    let read = when(r, "/last_read_at");
    if registry_needs_restart(r, config_dir) {
        return Some(format!("{REGISTRY_RESTART} (tried {read})"));
    }
    Some(match r.get("state").and_then(serde_json::Value::as_str) {
        None => "not read yet".into(),
        Some("absent") => format!(
            "absent (no sessions folder in Claude Code's config directory: hooks and session files only; looked {read})"
        ),
        Some("unreadable") => format!(
            "UNREADABLE (Claude Code's sessions folder cannot be read: hooks and session files only; tried {read})"
        ),
        Some(state) => {
            let mut parts = vec![format!("{} accepted", n("accepted"))];
            let rejected: Vec<String> = r
                .get("rejected")
                .and_then(serde_json::Value::as_object)
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| format!("{} {k}", v.as_u64().unwrap_or(0)))
                        .collect()
                })
                .unwrap_or_default();
            if !rejected.is_empty() {
                parts.push(format!("refused: {}", rejected.join(", ")));
            }
            for (key, words) in [
                ("unknown_values", "with a value this ccwm does not know"),
                ("fallback_start_checks", "checked by the start-time fallback"),
                ("other_entries", "other entries (never opened)"),
            ] {
                if n(key) > 0 {
                    parts.push(format!("{} {words}", n(key)));
                }
            }
            format!(
                "{state}, {} file(s): {}; read {read}",
                n("files"),
                parts.join(", ")
            )
        }
    })
}

/// What `ccwm status` and `ccwm doctor` say when no hook event arrived (§21.10, §22.10): hooks
/// are an optional fallback. With the registry recognized live states come from it; absent or
/// unreadable, hooks are the only source left; from a daemon that does not report the registry,
/// only that they are optional.
pub fn no_hook_events_text(registry_state: Option<&str>) -> String {
    match registry_state {
        Some("recognized") => {
            "none received (optional; live state comes from Claude Code's session registry)".into()
        }
        Some(state @ ("absent" | "unreadable")) => format!(
            "none received (optional: `ccwm hooks print`; Claude Code's session registry is {state}, so hooks are the only source of live state)"
        ),
        _ => "none received (optional: `ccwm hooks print`)".into(),
    }
}

/// The hook line of `ccwm status` (§21.10): the fallback when the registry says nothing about a
/// process. Nothing from a daemon that does not report it.
pub fn format_hooks(h: &serde_json::Value, registry_state: Option<&str>) -> String {
    if !h.is_object() {
        return String::new();
    }
    if h.get("last_event_at")
        .and_then(serde_json::Value::as_i64)
        .is_none()
        && count(h, "received") == 0
    {
        return format!(
            "  hooks (fallback): {}\n",
            no_hook_events_text(registry_state)
        );
    }
    format!(
        "  hooks (fallback): last event {}; {} received, {} stale, {} from session files, refused: {}\n",
        when(h, "/last_event_at"),
        count(h, "received"),
        count(h, "stale"),
        count(h, "session_file_facts"),
        refused_text(h),
    )
}

/// The refused hook events of a status or `hooks.events` object (`refused`), by reason.
fn refused_counts(v: &serde_json::Value) -> Vec<(&'static str, u64)> {
    crate::presence::store::Refusal::ALL
        .iter()
        .map(|r| {
            let k = v
                .pointer(&format!("/refused/{}", r.as_str()))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            (r.as_str(), k)
        })
        .collect()
}

/// "2 malformed, 1 client_gone", or "none".
fn refused_text(v: &serde_json::Value) -> String {
    let parts: Vec<String> = refused_counts(v)
        .into_iter()
        .filter(|(_, k)| *k > 0)
        .map(|(name, k)| format!("{k} {name}"))
        .collect();
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(", ")
    }
}

/// Every refused hook event, whatever the reason (`ccwm doctor`).
pub fn refused_total(v: &serde_json::Value) -> u64 {
    refused_counts(v).iter().map(|(_, k)| k).sum()
}

/// The strings of the array `key` of a status object (empty when absent).
pub fn string_list<'a>(v: &'a serde_json::Value, key: &str) -> Vec<&'a str> {
    v.get(key)
        .and_then(serde_json::Value::as_array)
        .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default()
}

/// How many names [`ignore_rules_limited`] shows.
const LIMITED_SHOWN: usize = 8;

/// The projects the limit on ignore rules across projects holds back (v0.1.1 review M2): their
/// file events are judged without some of their rules, their scans with all of them.
fn ignore_rules_limited(names: Vec<&str>) -> String {
    if names.is_empty() {
        return String::new();
    }
    let more = names.len().saturating_sub(LIMITED_SHOWN);
    let shown = names[..names.len() - more].join(", ");
    let rest = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!(
        "    ! ignore rules limited: {} project(s) ({shown}{rest}) lack some of their ignore rules because all projects together have more than the limit; changes to the files those rules ignore count as activity in them, but their scans still use all of their rules\n",
        names.len()
    )
}

/// A yes/no protection of the sandbox report (`filesystem`, `signal`, …) for display: `true`,
/// `false`, or `unverified` when its probe failed for an unexpected reason (it is then listed in
/// `unverified`, and the report claims and withdraws nothing about it).
pub fn sandbox_claim(report: &serde_json::Value, kind: &str) -> String {
    if string_list(report, "unverified").contains(&kind) {
        return crate::sandbox::UNVERIFIED.to_string();
    }
    report
        .get(kind)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        .to_string()
}

/// How long `ccwm scan` waits for the scan to finish.
/// `n folder` / `n folders`.
pub fn folders(n: u64) -> String {
    format!("{n} folder{}", if n == 1 { "" } else { "s" })
}

/// The session index and the marker scan's scope (from `discovery.status`). Sessions that
/// belong to no project are broken down by reason and by the folders most of them were started
/// in (e.g. `831 excluded (~/.claude-mem/observer-sessions)`).
pub fn format_sessions(d: &serde_json::Value) -> String {
    let n = |v: &serde_json::Value| v.as_u64().unwrap_or(0);
    let mut reasons: Vec<(&str, u64)> = d
        .pointer("/sessions/unassigned")
        .and_then(|u| u.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.as_str(), n(v))).collect())
        .unwrap_or_default();
    reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let folders: Vec<(&str, Option<&str>, u64)> = d
        .pointer("/sessions/unassigned_folders")
        .and_then(|f| f.as_array())
        .map(|a| {
            a.iter()
                .map(|f| {
                    (
                        f.get("reason").and_then(|r| r.as_str()).unwrap_or(""),
                        f.get("folder").and_then(|r| r.as_str()),
                        f.get("sessions").map_or(0, n),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let total: u64 = reasons.iter().map(|r| r.1).sum();
    let duplicates = d.pointer("/sessions/duplicate_ids").map_or(0, n);
    let cut = d.pointer("/sessions/listing_cut") == Some(&serde_json::Value::Bool(true));
    let mut out = format!(
        "  sessions: {} ({} files, {} indexed{}{})\n",
        s(d, "/sessions/state"),
        s(d, "/sessions/files"),
        s(d, "/sessions/indexed"),
        if total == 0 {
            String::new()
        } else {
            format!("; {total} not in a project")
        },
        if duplicates == 0 {
            String::new()
        } else {
            format!("; {duplicates} duplicate session files skipped")
        }
    );
    if cut {
        out.push_str(&format!(
            "    ! more than {} session files: the rest is not indexed, and sessions in the folders the limit cut off stay in the index after their file is deleted\n",
            crate::claude::locate::MAX_FILES
        ));
    }
    for (reason, count) in reasons {
        let label = reason.replace('_', " ");
        let mut listed = 0;
        for (_, folder, k) in folders.iter().filter(|f| f.0 == reason) {
            listed += k;
            match folder {
                Some(f) => out.push_str(&format!("    {k} {label} ({f})\n")),
                None => out.push_str(&format!("    {k} {label} (no folder recorded)\n")),
            }
        }
        match count.saturating_sub(listed) {
            0 => {}
            rest if listed == 0 => out.push_str(&format!("    {rest} {label}\n")),
            rest => out.push_str(&format!("    {rest} {label} (other folders)\n")),
        }
    }
    let dev_roots: Vec<&str> = d
        .get("dev_roots")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    out.push_str(&match s(d, "/scope").as_ref() {
        "dev_roots" if dev_roots.is_empty() => {
            "  marker scan: development roots (none yet)\n".to_string()
        }
        "dev_roots" => format!(
            "  marker scan: development roots {}\n",
            dev_roots.join(", ")
        ),
        "full" => "  marker scan: every root\n".to_string(),
        _ => String::new(),
    });
    out
}

/// The folders the last scan could not read (from `discovery.status`), or nothing.
pub fn format_unreadable(d: &serde_json::Value) -> String {
    let count: u64 = ["permission", "vanished", "changed", "other"]
        .iter()
        .filter_map(|k| {
            d.pointer(&format!("/skipped/{k}"))
                .and_then(serde_json::Value::as_u64)
        })
        .sum();
    if count == 0 {
        return String::new();
    }
    let mut out = format!("  {} could not be read in the last scan:\n", folders(count));
    let listed = d
        .get("unreadable")
        .and_then(|u| u.as_array())
        .cloned()
        .unwrap_or_default();
    for u in &listed {
        out.push_str(&format!("    {} ({})\n", s(u, "/path"), s(u, "/reason")));
    }
    let shown = u64::try_from(listed.len()).unwrap_or(u64::MAX);
    if count > shown {
        out.push_str(&format!("    … and {} more\n", count - shown));
    }
    out
}

const SCAN_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

fn scan() -> Result<()> {
    let (socket, uid, accepted) = first_call("scan.refresh")?;
    let target = accepted
        .get("done_at_scans_finished")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| Error::new("the daemon's response was incomplete"))?;
    outln!("Scan requested.");
    let deadline = std::time::Instant::now() + SCAN_WAIT;
    let mut last_line = String::new();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let st = client::call(&socket, uid, "discovery.status")?;
        let phase = st.get("phase").and_then(|v| v.as_str()).unwrap_or("");
        let finished = st.get("scans_finished").and_then(serde_json::Value::as_u64);
        let line = format!(
            "{phase}: {} folders checked, {} projects found",
            s(&st, "/dirs_visited"),
            s(&st, "/projects_found")
        );
        if line != last_line {
            outln!("{line}");
            last_line = line;
        }
        if finished.is_some_and(|n| n >= target) {
            outln!("Scan finished.");
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(Error::new(
                "the scan did not finish within 10 minutes (it keeps running in the daemon)",
            ));
        }
    }
}

/// How long `ccwm start|restart|service install` wait for the daemon to answer on its socket.
const SERVICE_START_WAIT: Duration = Duration::from_secs(10);
/// How long `ccwm stop` waits for the daemon to release its lock (the unit's TimeoutStopSec).
const SERVICE_STOP_WAIT: Duration = Duration::from_secs(10);

/// Wait until a daemon answers `ping` over the Unix socket (verified peer), or give up.
fn wait_until_running(wait: Duration) -> Result<serde_json::Value> {
    retry_while_starting(wait, Duration::from_millis(100), || {
        daemon_socket().and_then(|(socket, uid)| client::call(&socket, uid, "ping"))
    })
}

/// Wait until nobody holds the instance lock (the daemon exited), or give up.
fn wait_until_stopped(dirs: &Dirs, wait: Duration) -> bool {
    let deadline = std::time::Instant::now() + wait;
    while crate::instance::lock_held(dirs) {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn report_running(verb: &str) -> Result<()> {
    match wait_until_running(SERVICE_START_WAIT) {
        Ok(ping) => {
            outln!(
                "ccwm {} ({verb}). Open the dashboard with `ccwm open`.",
                s(&ping, "/version")
            );
            Ok(())
        }
        Err(e) => Err(Error::new(format!(
            "ccwm.service did not answer within {} s ({e}). See `systemctl --user status ccwm` and `journalctl --user -u ccwm`",
            SERVICE_START_WAIT.as_secs()
        ))),
    }
}

/// `ccwm start|stop|restart`: `systemctl --user <verb> ccwm.service`, then wait for the result.
fn unit_command(verb: &str) -> Result<()> {
    let systemctl = systemd::Systemctl::find(systemd::path_var().as_deref())?;
    systemctl.require_installed()?;
    systemctl.run(&[verb, systemd::UNIT_NAME])?;
    if verb == "stop" {
        let (dirs, _) = daemon_dirs()?;
        if wait_until_stopped(&dirs, SERVICE_STOP_WAIT) {
            outln!("ccwm stopped.");
            return Ok(());
        }
        return Err(Error::new(
            "ccwm.service stopped, but a ccwm daemon still holds the instance lock: one runs outside systemd (`ccwm serve`); stop it there",
        ));
    }
    report_running(if verb == "start" {
        "started"
    } else {
        "restarted"
    })
}

fn service_install() -> Result<()> {
    let (_, uid) = daemon_dirs()?;
    let home = current_home(uid)?;
    let env = EnvVars::from_process();
    let binary = home.join(systemd::BINARY_IN_HOME);
    let executable = std::fs::metadata(&binary).is_ok_and(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    });
    if !executable {
        let this = std::env::current_exe()
            .map_or_else(|_| "ccwm".to_string(), |p| p.display().to_string());
        return Err(Error::new(format!(
            "the unit runs {}, which does not exist. Install the binary first (scripts/install.sh does both), e.g. `install -D -m 0755 {this} {}`",
            binary.display(),
            binary.display()
        )));
    }
    let systemctl = systemd::Systemctl::find(systemd::path_var().as_deref())?;
    let unit_dir = systemd::unit_dir(&env, &home);
    let written = systemd::write_unit(&unit_dir, &Owner::current(uid))?;
    let unit = unit_dir.join(systemd::UNIT_NAME);
    match written {
        systemd::UnitWrite::Created => outln!("Installed {}", unit.display()),
        systemd::UnitWrite::Updated => outln!("Updated {}", unit.display()),
        systemd::UnitWrite::Unchanged => outln!("{} is up to date", unit.display()),
    }
    systemctl.run(&["daemon-reload"])?;
    let was_active = systemctl.states().is_ok_and(|(a, _)| a == "active");
    systemctl.run(&["enable", "--now", systemd::UNIT_NAME])?;
    if was_active && written != systemd::UnitWrite::Unchanged {
        outln!("The service was already running: `ccwm restart` applies the new unit.");
    }
    report_running("running")?;
    let user = systemd::user_name(uid);
    let linger = systemd::linger_enabled(user.as_deref());
    if let Some(hint) = systemd::linger_hint(linger, user.as_deref()) {
        outln!("{hint}");
    }
    Ok(())
}

fn service_uninstall(purge: bool) -> Result<()> {
    let (dirs, uid) = daemon_dirs()?;
    let home = current_home(uid)?;
    let env = EnvVars::from_process();
    let unit = systemd::unit_dir(&env, &home).join(systemd::UNIT_NAME);
    let systemctl = systemd::Systemctl::find(systemd::path_var().as_deref())?;
    if systemctl.installed()? {
        systemctl.run(&["disable", "--now", systemd::UNIT_NAME])?;
    }
    match std::fs::remove_file(&unit) {
        Ok(()) => outln!("Removed {}", unit.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            outln!("{} is not installed", unit.display());
        }
        Err(e) => return Err(Error::io(format!("cannot remove {}", unit.display()), &e)),
    }
    systemctl.run(&["daemon-reload"])?;
    if systemctl.installed()? {
        outln!(
            "note: the user manager still knows ccwm.service from another location (not installed by ccwm); left alone"
        );
    }
    // The folders that exist (the state folder only where an older version or the runtime
    // fallback created it).
    let present: Vec<String> = dirs
        .all()
        .iter()
        .filter(|d| std::fs::symlink_metadata(d).is_ok())
        .map(|d| d.display().to_string())
        .collect();
    if !purge {
        let kept = dirs
            .all()
            .iter()
            .filter(|d| **d != dirs.runtime.as_path())
            .filter(|d| std::fs::symlink_metadata(d).is_ok())
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>();
        if !kept.is_empty() {
            outln!(
                "Your ccwm data is kept ({}). `ccwm service uninstall --purge` deletes it.",
                kept.join(", ")
            );
        }
        return Ok(());
    }
    if !wait_until_stopped(&dirs, SERVICE_STOP_WAIT) {
        return Err(Error::new(
            "a ccwm daemon is still running (outside systemd?); stop it before purging its data",
        ));
    }
    if present.is_empty() {
        outln!("No ccwm data found: nothing to delete.");
        return Ok(());
    }
    let list: Vec<String> = present.iter().map(|d| format!("  {d}")).collect();
    let prompt = format!(
        "This deletes ccwm's data (configuration, database, runtime files):\n{}\nYour projects and Claude Code sessions are not touched.",
        list.join("\n")
    );
    if !systemd::confirm(&prompt, &mut std::io::stdin().lock()) {
        return Err(Error::new(
            "not confirmed: none of your ccwm data was deleted (the service itself is uninstalled; `ccwm service install` brings it back)",
        ));
    }
    for d in systemd::purge_dirs(&dirs, uid)? {
        outln!("Deleted {}", d.display());
    }
    Ok(())
}

fn revoke_all() -> Result<()> {
    let (_, _, r) = first_call("auth.revoke_all")?;
    let n = r
        .get("revoked")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    outln!(
        "Signed out {n} browser session{}. Run `ccwm open` to sign in again.",
        if n == 1 { "" } else { "s" }
    );
    Ok(())
}

fn open(print_only: bool) -> Result<()> {
    let (_, _, issued) = first_call("auth.bootstrap")?;
    let token = issued.get("bootstrap_token").and_then(|v| v.as_str());
    let port = issued
        .get("port")
        .and_then(|v| v.as_u64())
        .and_then(|p| u16::try_from(p).ok());
    let (Some(token), Some(port)) = (token, port) else {
        return Err(Error::new("the daemon's response was incomplete"));
    };
    let url = format!("http://127.0.0.1:{port}/#bt={token}");
    let has_display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    if print_only || !has_display {
        outln!("{url}");
        return Ok(());
    }
    // The single-use link stays out of the terminal when a browser could be launched.
    match std::process::Command::new("xdg-open")
        .arg(&url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(_) => {
            outln!(
                "Opening the dashboard in your browser (the sign-in link is single-use and expires in {} seconds).",
                crate::auth::bootstrap::BOOTSTRAP_TTL_SECS
            );
            Ok(())
        }
        Err(_) => {
            outln!("{url}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_print_warns_about_another_binary_and_a_symlinked_install() {
        let t = crate::paths::private_tempdir();
        let bin = t.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let real = t.path().join("ccwm-0.2.0");
        std::fs::write(&real, "").unwrap();
        let real = std::fs::canonicalize(&real).unwrap();
        let installed = bin.join("ccwm");
        // Nothing installed: another binary.
        let w = hooks_path_warning(&real, &installed).unwrap();
        assert!(w.contains("not ") && w.contains("install.sh"), "{w}");
        // The installed file itself (a copy, as scripts/install.sh makes it): no warning.
        std::fs::write(&installed, "").unwrap();
        let copy = std::fs::canonicalize(&installed).unwrap();
        assert_eq!(hooks_path_warning(&copy, &installed), None);
        // A symlink to a versioned file: the hooks name the target.
        std::fs::remove_file(&installed).unwrap();
        std::os::unix::fs::symlink(&real, &installed).unwrap();
        let w = hooks_path_warning(&real, &installed).unwrap();
        assert!(
            w.contains("symbolic link") && w.contains(real.to_str().unwrap()),
            "{w}"
        );
        // A symlink to something else: the first warning.
        let w = hooks_path_warning(&copy, &installed).unwrap();
        assert!(w.contains("install.sh"), "{w}");
    }
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_carries_the_unofficial_notice() {
        let help = Cli::command().render_help().to_string();
        assert!(
            help.contains("independent, unofficial")
                && help.contains("not affiliated with or endorsed by Anthropic")
        );
    }

    /// A5 (the maintainer, 2026-12-02): the cross-check's help states what was verified.
    #[test]
    fn the_cross_check_help_says_what_was_verified() {
        let mut cmd = Cli::command();
        let help = cmd
            .find_subcommand_mut("doctor")
            .unwrap()
            .render_long_help()
            .to_string();
        let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("outside the daemon's sandbox; verified on 2.1.334: writes nothing under the config directory"),
            "{help}"
        );
        assert!(!flat.contains("not been verified"), "{help}");
    }

    #[test]
    fn parses_serve_and_open() {
        let c = Cli::try_parse_from(["ccwm", "serve", "--port", "9000", "--config", "/x/c.toml"])
            .unwrap();
        assert!(matches!(
            c.command,
            Command::Serve {
                port: Some(9000),
                config: Some(_)
            }
        ));
        let c = Cli::try_parse_from(["ccwm", "open", "--print"]).unwrap();
        assert!(matches!(c.command, Command::Open { print: true }));
        assert!(matches!(
            Cli::try_parse_from(["ccwm", "status"]).unwrap().command,
            Command::Status
        ));
        assert!(matches!(
            Cli::try_parse_from(["ccwm", "scan"]).unwrap().command,
            Command::Scan
        ));
        assert!(Cli::try_parse_from(["ccwm", "serve", "--port", "99999"]).is_err());
        assert!(Cli::try_parse_from(["ccwm", "bogus"]).is_err());
    }

    #[test]
    fn parses_the_hook_commands() {
        assert!(matches!(
            Cli::try_parse_from(["ccwm", "hooks", "print"])
                .unwrap()
                .command,
            Command::Hooks {
                action: HooksAction::Print
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["ccwm", "hooks", "events", "--follow"])
                .unwrap()
                .command,
            Command::Hooks {
                action: HooksAction::Events { follow: true }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["ccwm", "hooks", "events"])
                .unwrap()
                .command,
            Command::Hooks {
                action: HooksAction::Events { follow: false }
            }
        ));
        // `main` dispatches `hook` before clap; clap accepts it too (for `--help`), with
        // anything after the event.
        let c = Cli::try_parse_from(["ccwm", "hook", "Stop", "--x", "y"]).unwrap();
        assert!(matches!(c.command, Command::Hook { event: Some(ref e), .. } if e == "Stop"));
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("hook ") && help.contains("hooks "), "{help}");
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn commit_mismatch_warns_unless_both_builds_are_known_and_equal() {
        let ours = crate::service::COMMIT;
        if ours != "unknown" {
            assert_eq!(commit_mismatch(Some(ours)), None);
        }
        let w = commit_mismatch(Some("0000000000aa")).unwrap();
        assert!(w.contains("0000000000aa") && w.contains(ours) && w.contains("restart"));
        assert!(commit_mismatch(None).unwrap().contains("does not report"));
        assert!(commit_mismatch(Some("unknown")).is_some() || ours == "unknown");
    }

    #[test]
    fn a_closed_output_pipe_is_not_an_error_other_write_failures_are() {
        use std::io::{Error, ErrorKind};
        assert_eq!(output_error_status(&Error::from(ErrorKind::BrokenPipe)), 0);
        assert_eq!(
            output_error_status(&Error::from_raw_os_error(32)),
            0,
            "EPIPE"
        );
        assert_eq!(output_error_status(&Error::from(ErrorKind::StorageFull)), 1);
    }

    /// v0.2.2: the Git line names the status mode (a daemon before 0.2.2 reports only whether
    /// status is hardened).
    #[test]
    fn status_text_names_the_git_status_mode() {
        let line = |git: serde_json::Value| {
            format_status(&serde_json::json!({ "git": git }))
                .lines()
                .find(|l| l.trim_start().starts_with("git:"))
                .unwrap()
                .to_string()
        };
        for (mode, want) in [
            ("hardened", "(status: hardened)"),
            ("safe", "(status: safe mode)"),
            ("unhardened", "(status: UNHARDENED)"),
            ("disabled", "(status: disabled)"),
        ] {
            let l = line(
                serde_json::json!({"program": "/usr/bin/git", "version": "2.34.1", "status_mode": mode}),
            );
            assert!(l.ends_with(want), "{mode}: {l}");
        }
        let old_daemon = line(serde_json::json!({"version": "2.43.0", "hardened_status": true}));
        assert!(old_daemon.ends_with("(status: hardened)"), "{old_daemon}");
        let old_daemon = line(serde_json::json!({"version": "2.34.1", "hardened_status": false}));
        assert!(
            old_daemon.ends_with("(status: not hardened)"),
            "{old_daemon}"
        );
        assert!(line(serde_json::json!(null)).ends_with("(status: unknown)"));
    }

    #[test]
    fn status_text_shows_the_key_facts_and_unknowns_as_unknown() {
        let v = serde_json::json!({
            "version": "0.1.0", "commit": "abc", "port": 8765, "uptime_s": 5,
            "discovery": {"phase": "idle", "last_success_at": null, "next_scan_at": 10},
            "monitoring": {"watcher": "inotify", "watches": 3, "budget": 8192, "watched_projects": 2,
                           "partial_projects": 4, "polled_projects": 1, "degraded": true, "advice": ["raise it"]},
            "git": {"program": "/usr/bin/git", "version": "2.43.0", "hardened_status": true},
            "sandbox": {"status": "fully_enforced", "abi": 8, "filesystem": true, "network": "tcp_only", "seccomp": "socket_denied"}
        });
        let t = format_status(&v);
        for want in [
            "commit abc",
            "port 8765",
            "last scan unknown",
            "(DEGRADED)",
            "2 watched, 4 partly watched, 1 polled",
            "! raise it",
            "2.43.0",
            "filesystem true, network tcp_only, seccomp socket_denied)",
        ] {
            assert!(t.contains(want), "{want} in {t}");
        }
        assert!(!t.contains("unverified"), "{t}");
    }

    /// v0.1.1 review M2: the projects that the limit on ignore rules across projects holds back
    /// are named (a long list is shortened); none, no line.
    #[test]
    fn status_text_names_the_projects_whose_ignore_rules_are_limited() {
        let status = |names: Vec<String>| {
            format_status(&serde_json::json!({
                "monitoring": {"ignore_rules_limited": names}
            }))
        };
        let t = status(vec!["alpha".into(), "beta".into()]);
        assert!(
            t.contains("! ignore rules limited: 2 project(s) (alpha, beta) lack some of their ignore rules"),
            "{t}"
        );
        assert!(
            t.contains("their scans still use all of their rules"),
            "{t}"
        );
        let many: Vec<String> = (0..11).map(|i| format!("p{i:02}")).collect();
        let t = status(many);
        assert!(
            t.contains("11 project(s) (p00, p01, p02, p03, p04, p05, p06, p07 and 3 more)"),
            "{t}"
        );
        assert!(!status(Vec::new()).contains("ignore rules limited"));
        assert!(!format_status(&serde_json::json!({})).contains("ignore rules limited"));
    }

    /// v0.1.1 review I2: a session listing cut off at the file limit shows in `ccwm status`.
    #[test]
    fn status_text_says_when_the_session_listing_was_cut_off() {
        let cut = format_sessions(&serde_json::json!({
            "sessions": {"state": "ok", "files": 100_000, "indexed": 100_000, "listing_cut": true}
        }));
        assert!(
            cut.contains("! more than 100000 session files: the rest is not indexed"),
            "{cut}"
        );
        let whole = format_sessions(&serde_json::json!({
            "sessions": {"state": "ok", "files": 9, "indexed": 9, "listing_cut": false}
        }));
        assert!(!whole.contains("session files:"), "{whole}");
    }

    /// A protection whose probe failed for an unexpected reason is shown as unverified, not as
    /// `false` (withdrawn) and not as enforced.
    #[test]
    fn status_text_names_unverified_protections() {
        let v = serde_json::json!({
            "sandbox": {"status": "fully_enforced", "abi": 8, "filesystem": false,
                        "network": "unverified", "seccomp": "unverified",
                        "unverified": ["filesystem", "tcp", "udp", "unix_socket_connect_by_path"]}
        });
        let t = format_status(&v);
        assert!(
            t.contains("filesystem unverified, network unverified, seccomp unverified)\n"),
            "{t}"
        );
        assert!(
            t.contains("! unverified (a probe failed for an unexpected reason; neither enforced nor withdrawn): filesystem, tcp, udp, unix_socket_connect_by_path\n"),
            "{t}"
        );
        let report = &v["sandbox"];
        assert_eq!(sandbox_claim(report, "filesystem"), "unverified");
        assert_eq!(
            sandbox_claim(report, "signal"),
            "false",
            "absent: not claimed"
        );
        assert!(string_list(report, "notes").is_empty());
    }

    #[test]
    fn hook_events_are_listed_with_counters_and_only_new_ones_when_following() {
        let v = serde_json::json!({
            "started_at": 0, "received": 5, "open": 2, "open_noninteractive": 1, "kept": 256,
            "refused": {"malformed": 0, "no_claude_ancestor": 2, "pid_mismatch": 1, "limit": 0},
            "events": [
                {"seq": 7, "at_ms": 1_000, "event": "SessionStart", "detail": "startup",
                 "session_id": "0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f", "claude_pid_sent": true, "outcome": "opened"},
                {"seq": 8, "at_ms": 2_500, "event": null, "detail": null,
                 "session_id": "0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f", "claude_pid_sent": null, "outcome": "closed: process gone"},
                {"seq": 9, "at_ms": 3_000, "event": "Stop", "detail": null, "session_id": null,
                 "claude_pid_sent": false, "outcome": "refused: malformed"}
            ]
        });
        let head = format_hook_events_header(&v);
        assert!(
            head.contains(": 5 received, refused: 2 no_claude_ancestor, 1 pid_mismatch.\n"),
            "{head}"
        );
        assert!(
            head.contains(
                "Open sessions: 2 (1 non-interactive). The daemon keeps the last 256 events"
            ),
            "{head}"
        );
        let none = format_hook_events_header(&serde_json::json!({"refused": {}}));
        assert!(none.contains("refused: none."), "{none}");
        let (lines, newest) = hook_event_lines(&v, 0);
        assert_eq!(newest, 9);
        assert_eq!(lines.len(), 3);
        assert!(
            lines[0].starts_with("     7  ") && lines[0].contains("SessionStart        startup"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].ends_with("0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f  sent        opened"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains(".000  "), "milliseconds: {}", lines[0]);
        assert!(
            lines[1].contains("(daemon)") && lines[1].ends_with("-           closed: process gone"),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains(".500  "), "{}", lines[1]);
        assert!(
            lines[2].contains("Stop") && lines[2].ends_with("absent      refused: malformed"),
            "{}",
            lines[2]
        );
        // Following: only what is newer.
        let (lines, newest) = hook_event_lines(&v, 8);
        assert_eq!((lines.len(), newest), (1, 9));
        let (lines, newest) = hook_event_lines(&v, 9);
        assert!(lines.is_empty() && newest == 9);
        assert_eq!(hook_event_lines(&serde_json::json!({}), 4), (Vec::new(), 4));
        // The column header lines up with the rows.
        let cols = hook_events_columns();
        assert_eq!(cols.find("event"), lines_col(&v, "SessionStart"));
    }

    fn lines_col(v: &serde_json::Value, what: &str) -> Option<usize> {
        hook_event_lines(v, 0).0[0].find(what)
    }

    #[test]
    fn sessions_and_scan_scope_are_summarized() {
        let d = serde_json::json!({
            "scope": "dev_roots", "dev_roots": ["~/dev", "~/work"],
            "sessions": {"state": "ok", "files": 9, "indexed": 9,
                         "unassigned": {"home": 1, "outside_roots": 2}}
        });
        let text = format_sessions(&d);
        assert!(
            text.contains("sessions: ok (9 files, 9 indexed; 3 not in a project)\n")
                && text.contains("    2 outside roots\n    1 home\n"),
            "{text}"
        );
        assert!(text.contains("development roots ~/dev, ~/work"), "{text}");
        let full = format_sessions(
            &serde_json::json!({"scope": "full", "sessions": {"state": "missing", "files": 0, "indexed": 0, "unassigned": {}}}),
        );
        assert!(
            full.contains("sessions: missing (0 files, 0 indexed)") && full.contains("every root"),
            "{full}"
        );
    }

    #[test]
    fn unassigned_sessions_are_broken_down_by_reason_and_folder() {
        let d = serde_json::json!({
            "scope": "full",
            "sessions": {"state": "ok", "files": 900, "indexed": 899, "duplicate_ids": 1,
                         "unassigned": {"excluded": 840, "home": 2, "container": 3},
                         "unassigned_folders": [
                             {"reason": "excluded", "folder": "~/.claude-mem/observer-sessions", "sessions": 831},
                             {"reason": "container", "folder": "~/dev", "sessions": 3},
                             {"reason": "home", "folder": "~", "sessions": 2},
                             {"reason": "excluded", "folder": "~/.config/x", "sessions": 4}
                         ]}
        });
        let text = format_sessions(&d);
        assert_eq!(
            text,
            "  sessions: ok (900 files, 899 indexed; 845 not in a project; 1 duplicate session files skipped)\n\
             \x20   831 excluded (~/.claude-mem/observer-sessions)\n\
             \x20   4 excluded (~/.config/x)\n\
             \x20   5 excluded (other folders)\n\
             \x20   3 container (~/dev)\n\
             \x20   2 home (~)\n\
             \x20 marker scan: every root\n"
        );
    }

    #[test]
    fn unreadable_folders_are_listed_with_correct_plurals() {
        assert_eq!(folders(1), "1 folder");
        assert_eq!(folders(0), "0 folders");
        assert_eq!(folders(2), "2 folders");
        let none = serde_json::json!({"skipped": {"permission": 0}, "unreadable": []});
        assert_eq!(format_unreadable(&none), "");
        let one = serde_json::json!({"skipped": {"permission": 1, "excluded": 9},
            "unreadable": [{"path": "~/locked", "reason": "permission"}]});
        assert_eq!(
            format_unreadable(&one),
            "  1 folder could not be read in the last scan:\n    ~/locked (permission)\n"
        );
        let many = serde_json::json!({"skipped": {"permission": 2, "vanished": 1, "changed": 1, "other": 1},
            "unreadable": [{"path": "~/a", "reason": "permission"}, {"path": "/srv/b", "reason": "vanished"}]});
        let t = format_unreadable(&many);
        assert!(t.starts_with("  5 folders could not be read"), "{t}");
        assert!(
            t.contains("    /srv/b (vanished)\n") && t.ends_with("    … and 3 more\n"),
            "{t}"
        );
    }

    #[test]
    fn the_first_call_waits_only_for_a_daemon_that_is_not_running_yet() {
        let step = Duration::from_millis(1);
        let mut n = 0;
        let r = retry_while_starting(Duration::from_secs(5), step, || {
            n += 1;
            if n < 4 {
                Err(Error::not_running("starting"))
            } else {
                Ok(n)
            }
        });
        assert_eq!(r.unwrap(), 4, "succeeds once the daemon answers");

        let started = std::time::Instant::now();
        let mut n = 0;
        let r: Result<()> = retry_while_starting(Duration::from_millis(50), step, || {
            n += 1;
            Err(Error::not_running("never"))
        });
        assert!(r.unwrap_err().is_not_running());
        assert!(
            n > 1 && started.elapsed() < Duration::from_secs(2),
            "gives up after the wait"
        );

        let mut n = 0;
        let r: Result<()> = retry_while_starting(Duration::from_secs(5), step, || {
            n += 1;
            Err(Error::new(
                "refusing to talk to the process on the ccwm socket",
            ))
        });
        assert!(
            r.is_err() && n == 1,
            "other errors (e.g. an impostor) fail at once"
        );
    }

    #[test]
    fn open_sessions_list_only_the_states_present_and_the_limits() {
        assert_eq!(
            format_open_sessions(&serde_json::Value::Null),
            "",
            "an older daemon"
        );
        assert_eq!(
            format_open_sessions(&serde_json::json!({"open": 0})),
            "  open sessions: none\n"
        );
        assert_eq!(
            format_open_sessions(&serde_json::json!({
                "open": 4, "needs_approval": 1, "needs_input": 1, "working_background": 1, "unknown": 1,
                "hidden_noninteractive": 2, "unassigned": {"not_registered": 1},
                "limit_interactive": 0, "limit_noninteractive": 3
            })),
            "  open sessions: 4 (1 needs approval, 1 needs your answer, 1 working on a background task, 1 unknown; 2 non-interactive hidden; not in a project: 1 not registered; not tracked (limit): 0 interactive, 3 non-interactive)\n"
        );
        assert_eq!(
            format_open_sessions(&serde_json::json!({"open": 0, "hidden_noninteractive": 1})),
            "  open sessions: 0 (1 non-interactive hidden)\n"
        );
    }

    #[test]
    fn the_registry_line_says_what_the_last_read_found() {
        assert_eq!(
            format_registry(&serde_json::Value::Null, &serde_json::Value::Null),
            "",
            "an older daemon"
        );
        assert_eq!(
            format_registry(
                &serde_json::json!({"state": null}),
                &serde_json::Value::Null
            ),
            "  registry: not read yet\n"
        );
        let absent = format_registry(
            &serde_json::json!({"state": "absent", "last_read_at": 0}),
            &serde_json::Value::Null,
        );
        assert!(
            absent.starts_with("  registry: absent (no sessions folder"),
            "{absent}"
        );
        let unreadable = format_registry(
            &serde_json::json!({"state": "unreadable"}),
            &serde_json::Value::Null,
        );
        assert!(
            unreadable.starts_with("  registry: UNREADABLE"),
            "{unreadable}"
        );
        assert!(unreadable.contains("tried unknown"), "{unreadable}");
        let text = format_registry(
            &serde_json::json!({
                "state": "recognized", "files": 5, "accepted": 2, "rejected": {"gone": 1, "reused": 2},
                "unknown_values": 1, "fallback_start_checks": 1, "other_entries": 3, "last_read_at": null
            }),
            &serde_json::Value::Null,
        );
        assert_eq!(
            text,
            "  registry: recognized, 5 file(s): 2 accepted, refused: 1 gone, 2 reused, 1 with a value this ccwm does not know, 1 checked by the start-time fallback, 3 other entries (never opened); read unknown\n"
        );
        let plain = format_registry(
            &serde_json::json!({
                "state": "recognized", "files": 1, "accepted": 1, "rejected": {}
            }),
            &serde_json::Value::Null,
        );
        assert_eq!(
            plain,
            "  registry: recognized, 1 file(s): 1 accepted; read unknown\n"
        );
    }

    #[test]
    fn an_unreadable_registry_under_the_narrow_rule_asks_for_a_restart() {
        let unreadable = serde_json::json!({"state": "unreadable", "last_read_at": null});
        let narrow = serde_json::json!({"rule": "narrow"});
        assert!(registry_needs_restart(&unreadable, &narrow));
        assert_eq!(
            format_registry(&unreadable, &narrow),
            format!("  registry: {REGISTRY_RESTART} (tried unknown)\n")
        );
        // Only under the narrow rule: covered and broad rules read whatever is there.
        for other in [
            serde_json::json!({"rule": "broad"}),
            serde_json::json!({"rule": "covered", "root": "/h"}),
            serde_json::Value::Null,
        ] {
            assert!(!registry_needs_restart(&unreadable, &other), "{other}");
            assert!(format_registry(&unreadable, &other).starts_with("  registry: UNREADABLE"));
        }
        // Only when unreadable.
        for state in ["absent", "recognized"] {
            let r = serde_json::json!({"state": state});
            assert!(!registry_needs_restart(&r, &narrow), "{state}");
        }
    }

    #[test]
    fn the_config_folder_line_names_the_rule() {
        assert_eq!(
            format_config_dir(&serde_json::Value::Null),
            "",
            "not confined"
        );
        assert_eq!(
            format_config_dir(&serde_json::json!({"rule": "later"})),
            "",
            "unknown rule"
        );
        assert_eq!(
            format_config_dir(&serde_json::json!({"rule": "covered", "root": "/home/u"})),
            "  claude config folder: covered by the discovery root /home/u (readable in full)\n"
        );
        assert_eq!(
            format_config_dir(&serde_json::json!({"rule": "covered"})),
            "  claude config folder: covered by a discovery root (readable in full)\n",
            "privacy mode hides the root"
        );
        assert_eq!(
            format_config_dir(&serde_json::json!({"rule": "narrow"})),
            "  claude config folder: narrow (only its projects and sessions folders, as they were at start)\n"
        );
        assert_eq!(
            format_config_dir(&serde_json::json!({"rule": "broad"})),
            "  claude config folder: broad (all of it: its projects or sessions folder did not exist at start)\n"
        );
    }

    #[test]
    fn the_hook_line_is_the_fallback() {
        assert_eq!(
            format_hooks(&serde_json::Value::Null, Some("recognized")),
            "",
            "an older daemon"
        );
        let none = serde_json::json!({"received": 0, "open": 3, "refused": {}});
        assert_eq!(
            format_hooks(&none, Some("recognized")),
            "  hooks (fallback): none received (optional; live state comes from Claude Code's session registry)\n",
            "open processes known from the registry alone"
        );
        for state in ["absent", "unreadable"] {
            assert_eq!(
                format_hooks(&none, Some(state)),
                format!("  hooks (fallback): none received (optional: `ccwm hooks print`; Claude Code's session registry is {state}, so hooks are the only source of live state)\n"),
            );
        }
        for state in [None, Some("bogus")] {
            assert_eq!(
                format_hooks(&none, state),
                "  hooks (fallback): none received (optional: `ccwm hooks print`)\n",
                "a daemon without the registry, or a state this CLI does not know"
            );
        }
        let text = format_hooks(
            &serde_json::json!({
                "received": 2, "stale": 0, "session_file_facts": 1, "last_event_at": null,
                "refused": {"malformed": 1}
            }),
            Some("recognized"),
        );
        assert_eq!(
            text,
            "  hooks (fallback): last event unknown; 2 received, 0 stale, 1 from session files, refused: 1 malformed\n"
        );
    }
}
