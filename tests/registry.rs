//! v0.3 at process level (REQUIREMENTS.md §22.4–§22.7, §22.12 "Process level"): the real `ccwm`
//! binary in a synthetic environment reads Claude Code's session registry
//! (`<config dir>/sessions/<pid>.json`), written here by the test for **fake** Claude Code
//! processes (`bash` with `argv[0]` = `claude`, [`StepClaude`]; never the real `claude`, never
//! real files). The files start from the synthetic fixtures, so every skipped field carries a
//! canary that must reach no log and no answer.

mod common;

use cc_workspace_manager::synth::{self, SynthEnv};
use common::claude::{proc_start, StepClaude};
use common::daemon::Daemon;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What the registry says is in front of the user within this long (§22.7: 100 ms of quiet,
/// then a read and a publication).
const LIVE_WITHIN: Duration = Duration::from_secs(1);
const SID: &str = "5e55a0b1-2c3d-4e5f-8a9b-0c1d2e3f4a5b";
const SID2: &str = "6e55a0b1-2c3d-4e5f-8a9b-0c1d2e3f4a5b";
const SID3: &str = "7e55a0b1-2c3d-4e5f-8a9b-0c1d2e3f4a5b";
/// Text of the skipped fields of the registry fixtures.
const CANARIES: [&str; 6] = [
    "SYNTHETIC-BRIDGE-CANARY",
    "SYNTHETIC-FEATURE-CANARY",
    "SYNTHETIC-JOB-CANARY",
    "SYNTHETIC-NAME-CANARY",
    "SYNTHETIC-PIDDOMAIN-CANARY",
    "SYNTHETIC-SOCKET-CANARY",
];

/// The registry of a synthetic environment, written as Claude Code writes it: a new file
/// renamed over the old one.
struct Registry {
    dir: PathBuf,
}

/// A registry file's content: the step 0 fixture of `status`, made to name `pid`.
struct File<'a> {
    pid: u32,
    sid: &'a str,
    cwd: &'a Path,
    status: &'a str,
    waiting_for: Option<&'a str>,
    /// `procStart` as Claude Code writes it (a decimal string); `None` leaves the process's own.
    proc_start: Option<String>,
}

impl Registry {
    fn of(env: &SynthEnv) -> Self {
        Self {
            dir: env.claude_dir.join("sessions"),
        }
    }

    fn create(&self) {
        std::fs::create_dir_all(&self.dir).unwrap();
    }

    fn write(&self, f: &File<'_>) {
        let fixture = match (f.status, f.waiting_for) {
            ("waiting", Some("permission prompt")) => "interactive-waiting-permission.json",
            ("waiting", _) => "interactive-waiting-input.json",
            ("busy", _) => "interactive-busy.json",
            ("shell", _) => "interactive-shell.json",
            _ => "interactive-idle.json",
        };
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/registry/2.1.332")
                .join(fixture),
        )
        .unwrap();
        let mut v: Value = serde_json::from_str(&text).unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        v["pid"] = f.pid.into();
        v["sessionId"] = f.sid.into();
        v["cwd"] = f.cwd.to_str().unwrap().into();
        v["startedAt"] = now.into();
        v["procStart"] = f
            .proc_start
            .clone()
            .unwrap_or_else(|| proc_start(f.pid).to_string())
            .into();
        v["status"] = f.status.into();
        match f.waiting_for {
            Some(w) => v["waitingFor"] = w.into(),
            None => {
                v.as_object_mut().unwrap().remove("waitingFor");
            }
        }
        let tmp = self.dir.join(format!("{}.json.tmp", f.pid));
        std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        std::fs::rename(&tmp, self.dir.join(format!("{}.json", f.pid))).unwrap();
    }

    fn remove(&self, pid: u32) {
        std::fs::remove_file(self.dir.join(format!("{pid}.json"))).unwrap();
    }
}

fn file<'a>(pid: u32, sid: &'a str, cwd: &'a Path, status: &'a str) -> File<'a> {
    File {
        pid,
        sid,
        cwd,
        status,
        waiting_for: None,
        proc_start: None,
    }
}

fn live(d: &Daemon, token: &str, name: &str) -> Value {
    let page = d.get_json(token, "/api/v1/projects?limit=200");
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("{name} in {page}"))["live"]
        .clone()
}

fn state(d: &Daemon, token: &str, name: &str) -> Option<String> {
    live(d, token, name)["state"].as_str().map(str::to_string)
}

/// Wait until `name` shows `want` (state, provenance) over the API, at most `within`.
fn wait_live(d: &Daemon, token: &str, name: &str, want: Option<(&str, &str)>, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let v = live(d, token, name);
        let got = v["state"].as_str().map(|s| {
            (
                s.to_string(),
                v["provenance"].as_str().unwrap_or("").to_string(),
            )
        });
        if got.as_ref().map(|(s, p)| (s.as_str(), p.as_str())) == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{name}: live {v}, want {want:?} within {within:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The daemon's read rule for Claude Code's config directory (§22.9).
fn config_rule(d: &Daemon, token: &str) -> String {
    d.get_json(token, "/api/v1/service/status")["sandbox"]["config_dir"]["rule"]
        .as_str()
        .unwrap_or_else(|| panic!("no config_dir rule"))
        .to_string()
}

/// Remove the registry directory, see the session fall back to its process, create the
/// directory again and see it read and watched again.
fn recreate_and_see_it(d: &Daemon, token: &str, reg: &Registry, claude: &StepClaude, cwd: &Path) {
    std::fs::remove_dir_all(&reg.dir).unwrap();
    wait_live(d, token, "alpha", Some(("unknown", "process")), LIVE_WITHIN);
    reg.create();
    reg.write(&file(claude.pid(), SID, cwd, "busy"));
    wait_live(
        d,
        token,
        "alpha",
        Some(("working", "reported")),
        Duration::from_secs(8),
    );
    common::daemon::wait_until("the new directory's watch", 8, || {
        d.get_json(token, "/api/v1/service/status")["monitoring"]["registry_watch"] == true
    });
    reg.write(&file(claude.pid(), SID, cwd, "idle"));
    wait_live(
        d,
        token,
        "alpha",
        Some(("waiting", "reported")),
        LIVE_WITHIN,
    );
}

/// A daemon over a fresh synthetic environment, signed in, its first scan done.
fn start(t: &tempfile::TempDir, registry_first: bool) -> (SynthEnv, Registry, Daemon, String) {
    let env = synth::generate(&t.path().join("e"), 0).unwrap();
    let reg = Registry::of(&env);
    if registry_first {
        reg.create();
    }
    let d = Daemon::start(&env, &[]);
    let token = d.login(&env);
    d.wait_scan_done(&token);
    (env, reg, d, token)
}

fn assert_no_canary(what: &str, text: &str) {
    for c in CANARIES {
        assert!(!text.contains(c), "{c} in {what}");
    }
}

/// No hooks at all: the registry alone puts every state in front of the user, over the API and
/// the WebSocket, within a second of the write; a process killed with its file left behind
/// disappears, and its file never brings it back.
#[test]
fn the_registry_alone_shows_every_state_live_and_a_crash_leaves_nothing_behind() {
    let t = common::tempdir();
    let (env, reg, d, token) = start(&t, true);
    let alpha = env.home.join("dev/alpha");
    let page = d.get_json(&token, "/api/v1/projects?limit=200");
    let alpha_id = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "alpha")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        d.get_json(&token, "/api/v1/service/status")["monitoring"]["registry_watch"],
        true,
        "the registry is watched"
    );
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", d.port).parse().unwrap();
    let mut ws = common::WsClient::connect(addr, d.port, Some(&d.origin())).unwrap();
    ws.send_text(&format!(r#"{{"type":"auth","token":"{token}"}}"#));
    assert_eq!(ws.recv_json(Duration::from_secs(5))["type"], "ready");

    let claude = StepClaude::start(&env, "c1", &[]); // runs no hook
    let pid = claude.pid();
    let steps: [(&str, Option<&str>, &str); 6] = [
        ("idle", None, "waiting"),
        ("busy", None, "working"),
        ("waiting", Some("permission prompt"), "needs_approval"),
        ("busy", None, "working"),
        ("waiting", Some("input needed"), "needs_input"),
        ("shell", None, "working_background"),
    ];
    for (status, waiting_for, want) in steps {
        let written = Instant::now();
        reg.write(&File {
            waiting_for,
            ..file(pid, SID, &alpha, status)
        });
        // Pushed over the WebSocket…
        loop {
            let left = LIVE_WITHIN.saturating_sub(written.elapsed());
            assert!(
                !left.is_zero(),
                "{status}: no live update to {want} within 1 s"
            );
            if let Some(common::Frame::Text(text)) = ws.recv(left) {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "project"
                    && v["project"]["id"] == alpha_id.as_str()
                    && v["project"]["live"]["state"] == want
                {
                    assert_eq!(v["project"]["live"]["provenance"], "reported", "{v}");
                    assert_no_canary("a WebSocket message", &text);
                    break;
                }
            }
        }
        // …and in the API.
        wait_live(&d, &token, "alpha", Some((want, "reported")), LIVE_WITHIN);
        // "Waiting for me" holds both urgent states (§22.6).
        let waiting_for_me = d.get_json(&token, "/api/v1/stats")["live"]["waiting_for_me"].clone();
        let urgent = matches!(want, "waiting" | "needs_approval" | "needs_input");
        assert_eq!(waiting_for_me, u64::from(urgent), "{want}");
    }
    let page = d.get_json(&token, "/api/v1/projects?limit=200&live=waiting");
    assert_eq!(
        page["items"].as_array().unwrap().len(),
        0,
        "background work"
    );
    let stats = d.get_json(&token, "/api/v1/stats");
    assert_eq!(stats["live"]["open"], 1, "{stats}");

    // A crash: the process is gone, its file stays (Claude Code removes it at its next start).
    let started = proc_start(pid).to_string();
    drop(claude);
    wait_live(&d, &token, "alpha", None, Duration::from_secs(8));
    assert!(reg.dir.join(format!("{pid}.json")).exists());
    // Another read (a change in the registry, then a sweep) does not bring it back.
    reg.write(&File {
        proc_start: Some(started),
        ..file(pid, SID, &alpha, "busy")
    });
    std::thread::sleep(Duration::from_millis(5500));
    assert_eq!(state(&d, &token, "alpha"), None);

    let status = d.get_json(&token, "/api/v1/service/status").to_string();
    assert_no_canary("/service/status", &status);
    let (code, log) = d.stop();
    assert_eq!(code, Some(0), "{log}");
    assert_no_canary("the daemon's log", &log);
    assert!(!log.contains(SID), "session ids are not logged:\n{log}");
}

/// A registry directory that appears after the start is found by the 5 s read and watched from
/// then on; a restart shows what the registry says at once, never "Session open". Under the broad
/// read rule a recreated directory is read again; under the narrow one (§22.9) it is reported
/// "unreadable — restart ccwm", and the restart reads it.
#[test]
fn a_registry_created_later_is_found_and_watched_and_a_restart_shows_its_states_at_once() {
    let t = common::tempdir();
    let (env, reg, d, token) = start(&t, false);
    let alpha = env.home.join("dev/alpha");
    assert_eq!(
        d.get_json(&token, "/api/v1/service/status")["monitoring"]["registry_watch"],
        false
    );
    let claude = StepClaude::start(&env, "c1", &[]);
    reg.create();
    reg.write(&file(claude.pid(), SID, &alpha, "busy"));
    // The sweep's read (every 5 s) finds it, and asks for the watch.
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("working", "reported")),
        Duration::from_secs(8),
    );
    common::daemon::wait_until("the registry's watch", 8, || {
        d.get_json(&token, "/api/v1/service/status")["monitoring"]["registry_watch"] == true
    });
    // From now on a change is live.
    reg.write(&file(claude.pid(), SID, &alpha, "idle"));
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("waiting", "reported")),
        LIVE_WITHIN,
    );

    // The directory removed and created again (Claude Code's own cleanup): watched again. This
    // daemon started without `sessions/`, so it may read the whole config directory (the broad
    // rule, §22.9) and the new directory with it.
    assert_eq!(config_rule(&d, &token), "broad");
    recreate_and_see_it(&d, &token, &reg, &claude, &alpha);

    // A restart: the registry is read before the API serves.
    assert_eq!(d.stop().0, Some(0));
    let d = Daemon::start(&env, &[]);
    let token = d.login(&env);
    let v = live(&d, &token, "alpha");
    assert_eq!(
        (v["state"].as_str(), v["provenance"].as_str()),
        (Some("waiting"), Some("reported")),
        "{v}"
    );
    // `projects/` and `sessions/` exist now: the narrow rule reads only those two, as they were
    // at start. One created again cannot be read (A4); ccwm says so and asks for a restart.
    assert_eq!(config_rule(&d, &token), "narrow");
    std::fs::remove_dir_all(&reg.dir).unwrap();
    reg.create();
    reg.write(&file(claude.pid(), SID, &alpha, "busy"));
    common::daemon::wait_until("the registry unreadable", 8, || {
        d.get_json(&token, "/api/v1/service/status")["registry"]["state"] == "unreadable"
    });
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("unknown", "process")),
        LIVE_WITHIN,
    );
    let out = common::daemon::command(&env)
        .arg("status")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains(&format!(
            "  registry: {} (tried ",
            cc_workspace_manager::cli::REGISTRY_RESTART
        )),
        "{text}"
    );
    assert!(
        text.contains("  claude config folder: narrow (only its projects and sessions folders"),
        "{text}"
    );
    let out = common::daemon::command(&env)
        .arg("doctor")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("config folder") && text.contains("restart ccwm"),
        "{text}"
    );
    // With the registry unreadable, hooks are the only source left, still optional.
    assert!(
        text.contains("  [info] hooks: none received (optional: `ccwm hooks print`; Claude Code's session registry is unreadable, so hooks are the only source of live state)\n"),
        "{text}"
    );
    // The restart it asks for: the new directory is read.
    assert_eq!(d.stop().0, Some(0));
    let d = Daemon::start(&env, &[]);
    let token = d.login(&env);
    let v = live(&d, &token, "alpha");
    assert_eq!(
        (v["state"].as_str(), v["provenance"].as_str()),
        (Some("working"), Some("reported")),
        "{v}"
    );
    assert_eq!(config_rule(&d, &token), "narrow");
    drop(claude);
    assert_eq!(d.stop().0, Some(0));
}

/// A file must name its own, still running Claude Code process: a reused pid (another start
/// time), a process that is not Claude Code, and a process that is gone show nothing, while a
/// valid file in the same read does.
#[test]
fn a_reused_or_foreign_pid_shows_nothing() {
    let t = common::tempdir();
    let (env, reg, d, token) = start(&t, true);
    let (alpha, beta, gamma) = (
        env.home.join("dev/alpha"),
        env.home.join("dev/beta"),
        env.home.join("dev/gamma"),
    );
    let reused = StepClaude::start(&env, "reused", &[]);
    let valid = StepClaude::start(&env, "valid", &[]);
    let mut not_claude = std::process::Command::new("/bin/sleep")
        .arg("600")
        .spawn()
        .unwrap();
    let gone = {
        let mut c = std::process::Command::new("/bin/true").spawn().unwrap();
        c.wait().unwrap();
        c.id()
    };
    reg.write(&File {
        proc_start: Some((proc_start(reused.pid()) + 1).to_string()),
        ..file(reused.pid(), SID, &alpha, "busy")
    });
    reg.write(&File {
        proc_start: Some(proc_start(not_claude.id()).to_string()),
        ..file(not_claude.id(), SID2, &beta, "busy")
    });
    reg.write(&File {
        proc_start: Some("1".into()),
        ..file(gone, SID3, &beta, "busy")
    });
    reg.write(&file(valid.pid(), SID3, &gamma, "busy"));
    std::fs::write(reg.dir.join(".marker"), "").unwrap(); // never opened, counted
    wait_live(
        &d,
        &token,
        "gamma",
        Some(("working", "reported")),
        LIVE_WITHIN,
    );
    std::thread::sleep(Duration::from_millis(5500)); // and through a 5 s read
    assert_eq!(state(&d, &token, "alpha"), None, "a reused pid");
    assert_eq!(state(&d, &token, "beta"), None, "not Claude Code, or gone");
    let stats = d.get_json(&token, "/api/v1/stats");
    assert_eq!(stats["live"]["open"], 1, "{stats}");
    // `/service/status` says what the last read found: counts only (§22.10).
    let r = d.get_json(&token, "/api/v1/service/status")["registry"].clone();
    assert_eq!(r["state"], "recognized", "{r}");
    assert_eq!(
        (r["files"].as_u64(), r["accepted"].as_u64()),
        (Some(4), Some(1)),
        "{r}"
    );
    assert_eq!(
        r["rejected"],
        serde_json::json!({"gone": 1, "not_claude": 1, "reused": 1}),
        "{r}"
    );
    assert_eq!(r["other_entries"], 1, "{r}");
    assert_eq!(r["fallback_start_checks"], 0, "{r}");
    assert!(r["last_read_at"].is_i64(), "{r}");
    for (k, v) in r.as_object().unwrap() {
        assert!(
            !v.is_string() || k == "state",
            "{k}: a registry status carries no text but its state"
        );
    }
    // And so does `ccwm status`.
    let out = common::daemon::command(&env)
        .arg("status")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("  open sessions: 1 (1 working)\n"), "{text}");
    assert!(
        text.contains("  registry: recognized, 4 file(s): 1 accepted, refused: 1 gone, 1 not_claude, 1 reused, 1 other entries (never opened); read "),
        "{text}"
    );
    assert!(
        text.contains("  hooks (fallback): none received (optional; live state comes from Claude Code's session registry)\n"),
        "{text}"
    );
    let _ = not_claude.kill();
    let _ = not_claude.wait();
    drop((reused, valid));
    assert_eq!(d.stop().0, Some(0));
}

/// The registry and hooks together (§22.5): a valid registry state is never overridden by a
/// hook event; when the file goes while the process runs, the hook state applies.
#[test]
fn the_registry_wins_over_hooks_and_hooks_take_over_when_its_file_goes() {
    let t = common::tempdir();
    let (env, reg, d, token) = start(&t, true);
    let alpha = env.home.join("dev/alpha");
    let mut claude = StepClaude::start(&env, "c1", &[]);
    let hook = |file: &str| {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/hooks/2.1.332")
                .join(file),
        )
        .unwrap()
        .replace("0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f", SID)
        .replace("/home/synthetic/dev/alpha", alpha.to_str().unwrap())
    };
    claude.step("UserPromptSubmit", &hook("UserPromptSubmit.json"));
    wait_live(&d, &token, "alpha", Some(("working", "hook")), LIVE_WITHIN);
    reg.write(&file(claude.pid(), SID, &alpha, "idle"));
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("waiting", "reported")),
        LIVE_WITHIN,
    );
    // A hook says "needs approval": the registry's level stands.
    claude.step("Notification", &hook("Notification-permission_prompt.json"));
    std::thread::sleep(Duration::from_millis(500));
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("waiting", "reported")),
        LIVE_WITHIN,
    );
    // The file goes while the process runs: what the hooks said applies.
    reg.remove(claude.pid());
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("needs_approval", "hook")),
        LIVE_WITHIN,
    );
    drop(claude);
    wait_live(&d, &token, "alpha", None, Duration::from_secs(8));
    assert_eq!(d.stop().0, Some(0));
}

/// A stand-in `claude` for `ccwm doctor --cross-check`, first on the CLI's `PATH` (never the real
/// one): it records its arguments and prints `<dir>/agents.json`.
struct FakeAgents {
    dir: PathBuf,
}

impl FakeAgents {
    fn new(env: &SynthEnv) -> Self {
        let dir = env.root.join("agents-bin");
        std::fs::create_dir_all(&dir).unwrap();
        common::write_executable(
            &dir.join("claude"),
            &format!(
                "#!/bin/sh\nprintf '%s ' \"$@\" >> '{0}/calls'\necho >> '{0}/calls'\ncat '{0}/agents.json'\n",
                dir.display()
            ),
        );
        Self { dir }
    }

    fn lists(&self, json: &str) {
        std::fs::write(self.dir.join("agents.json"), json).unwrap();
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
    }

    /// `ccwm doctor [--cross-check]` with this `claude` first on `PATH`; the cross-check line.
    fn doctor(
        &self,
        env: &SynthEnv,
        cross: bool,
        extra_env: &[(&str, &Path)],
    ) -> (String, Option<String>) {
        let mut c = common::daemon::command(env);
        c.env("PATH", format!("{}:/usr/bin:/bin", self.dir.display()))
            .arg("doctor");
        if cross {
            c.arg("--cross-check");
        }
        for (k, v) in extra_env {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let line = text
            .lines()
            .find(|l| l.contains("] cross-check: "))
            .map(str::to_string);
        (text, line)
    }
}

/// `claude agents --json` lists the processes of a running Claude Code; its fields beyond pid,
/// session id and state (cwd, name, …) carry canaries that must not be printed.
fn agents_entry(pid: u32, sid: &str, status: &str, waiting_for: Option<&str>) -> String {
    let wf = waiting_for.map_or(String::new(), |w| format!(r#","waitingFor":"{w}""#));
    format!(
        r#"{{"pid":{pid},"cwd":"/SYNTHETIC-CWD-CANARY","kind":"interactive","startedAt":1,"sessionId":"{sid}","name":"SYNTHETIC-NAME-CANARY","status":"{status}"{wf}}}"#
    )
}

/// REQUIREMENTS.md §22.8: `ccwm doctor --cross-check` runs the user's own `claude agents --json`
/// (here a stand-in, from the CLI, never the daemon) and compares it with the daemon's registry
/// view: counts and, per pid, the names of the fields that differ — never a cwd, a name or a
/// session id. Without the flag, `claude agents` never runs; with another config directory in
/// the shell than the daemon's, nothing is compared.
#[test]
fn the_cross_check_compares_claude_agents_with_the_registry_and_prints_no_content() {
    let t = common::tempdir();
    let (env, reg, d, token) = start(&t, true);
    let (alpha, beta) = (env.home.join("dev/alpha"), env.home.join("dev/beta"));
    let a = StepClaude::start(&env, "a", &[]);
    let b = StepClaude::start(&env, "b", &[]);
    reg.write(&file(a.pid(), SID, &alpha, "busy"));
    reg.write(&File {
        waiting_for: Some("permission prompt"),
        ..file(b.pid(), SID2, &beta, "waiting")
    });
    wait_live(
        &d,
        &token,
        "beta",
        Some(("needs_approval", "reported")),
        LIVE_WITHIN,
    );
    let fake = FakeAgents::new(&env);
    let background = r#"{"id":"SYNTHETIC-JOB-CANARY","cwd":"/SYNTHETIC-CWD-CANARY","kind":"background","state":"done"}"#;

    // The doctor's registry line, and no cross-check without the flag (`claude` is not run).
    let (text, line) = fake.doctor(&env, false, &[]);
    assert!(line.is_none(), "{text}");
    assert!(
        text.contains("  [info] registry: recognized, 2 file(s): 2 accepted; read "),
        "{text}"
    );
    assert!(
        text.contains("  [info] hooks: none received (optional; live state comes from Claude Code's session registry)\n"),
        "{text}"
    );
    assert!(!text.contains("opt-in"), "{text}");
    assert_eq!(
        fake.calls(),
        "",
        "claude agents runs only with --cross-check"
    );

    // Agreement.
    fake.lists(&format!(
        "[{},{},{background}]",
        agents_entry(a.pid(), SID, "busy", None),
        agents_entry(b.pid(), SID2, "waiting", Some("permission prompt")),
    ));
    let (text, line) = fake.doctor(&env, true, &[]);
    assert_eq!(
        line.as_deref(),
        Some("  [  ok] cross-check: `claude agents --json` lists 2 session(s), ccwm's registry view 2: 2 agree; 1 without a pid (background jobs, not compared)"),
        "{text}"
    );
    assert_eq!(
        fake.calls(),
        "agents --json \n",
        "run once, with exactly these arguments"
    );

    // Disagreement: another state, another session, a process ccwm does not know.
    fake.lists(&format!(
        "[{},{},{}]",
        agents_entry(a.pid(), SID3, "idle", None),
        agents_entry(b.pid(), SID2, "waiting", Some("input needed")),
        agents_entry(4_000_000, SID, "busy", None),
    ));
    let (text, line) = fake.doctor(&env, true, &[]);
    // The differing pids in the order the doctor prints them (by pid).
    let mut differ = [(a.pid(), "sessionId, status"), (b.pid(), "waitingFor")];
    differ.sort_unstable();
    let differ: Vec<String> = differ
        .iter()
        .map(|(pid, fields)| format!("pid {pid} ({fields})"))
        .collect();
    assert_eq!(
        line.as_deref(),
        Some(
            format!(
                "  [warn] cross-check: `claude agents --json` lists 3 session(s), ccwm's registry view 2: 0 agree; differ: {}; only in claude agents: pid 4000000",
                differ.join(", ")
            )
            .as_str()
        ),
        "{text}"
    );
    for leak in [
        SID,
        SID2,
        SID3,
        "SYNTHETIC-CWD-CANARY",
        alpha.to_str().unwrap(),
    ]
    .iter()
    .chain(CANARIES.iter())
    {
        assert!(
            !text.contains(leak),
            "{leak} in the doctor's output:\n{text}"
        );
    }

    // A shell whose `claude` uses another config directory than the daemon: not compared, and
    // `claude agents` not run.
    let calls = fake.calls();
    let other = env.root.join("other-claude");
    std::fs::create_dir_all(&other).unwrap();
    let (text, line) = fake.doctor(&env, true, &[("CLAUDE_CONFIG_DIR", &other)]);
    assert!(
        line.as_deref().is_some_and(|l| l.starts_with(
            "  [warn] cross-check: the daemon reads another Claude Code config directory"
        )),
        "{text}"
    );
    assert_eq!(fake.calls(), calls, "not run");

    // A `claude` that fails: said, never a failure of the doctor.
    std::fs::write(
        fake.dir.join("agents.json"),
        "SYNTHETIC-NAME-CANARY is not json",
    )
    .unwrap();
    let (text, line) = fake.doctor(&env, true, &[]);
    assert_eq!(
        line.as_deref(),
        Some("  [warn] cross-check: `claude agents --json` gave nothing to compare: its output is not JSON"),
        "{text}"
    );
    assert!(!text.contains("SYNTHETIC-NAME-CANARY"), "{text}");
    drop((a, b));
    assert_eq!(d.stop().0, Some(0));
}

/// Give `pid`'s file a `startedAt` `started_secs_ago` and the modification time `mtime` (seconds
/// after the epoch), as a file Claude Code wrote that long ago would have.
fn age(reg: &Registry, pid: u32, started_secs_ago: i64, mtime: i64) {
    let path = reg.dir.join(format!("{pid}.json"));
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["startedAt"] = (jiff::Timestamp::now().as_millisecond() - started_secs_ago * 1000).into();
    let tmp = reg.dir.join(format!("{pid}.json.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(mtime).unwrap()))
        .unwrap();
}

/// v0.4.1 (REQUIREMENTS.md §24.1): a state's start is its registry file's modification time, and
/// a restart keeps it while the state and the file are unchanged. A file rewritten while ccwm is
/// down makes it a lower bound.
#[test]
fn a_waiting_session_keeps_its_start_across_a_daemon_restart() {
    const DAY: i64 = 86_400;
    let t = common::tempdir();
    let (env, reg, d, token) = start(&t, true);
    let alpha = env.home.join("dev/alpha");
    let claude = StepClaude::start(&env, "c1", &[]);
    let now = jiff::Timestamp::now().as_second();
    let began = now - 6 * DAY;
    reg.write(&File {
        waiting_for: Some("input needed"),
        ..file(claude.pid(), SID, &alpha, "waiting")
    });
    age(&reg, claude.pid(), 7 * DAY, began);
    wait_live(
        &d,
        &token,
        "alpha",
        Some(("needs_input", "reported")),
        Duration::from_secs(8),
    );
    let v = live(&d, &token, "alpha");
    assert_eq!(v["needs_input_since"], began, "the file's time: {v}");
    assert!(
        v.get("since_at_least").is_none(),
        "seen while running: exact: {v}"
    );

    assert_eq!(d.stop().0, Some(0));
    let d = Daemon::start(&env, &[]);
    let token = d.login(&env);
    let v = live(&d, &token, "alpha");
    assert_eq!(
        (&v["state"], &v["needs_input_since"]),
        (&Value::from("needs_input"), &Value::from(began)),
        "kept across the restart: {v}"
    );
    assert!(v.get("since_at_least").is_none(), "{v}");

    // Rewritten while ccwm is down: the newer time, and only "at least".
    assert_eq!(d.stop().0, Some(0));
    let rewritten = now - DAY;
    age(&reg, claude.pid(), 7 * DAY, rewritten);
    // From here ccwm only reads: Claude Code's config folder (the registry file whose time it
    // reads, the session files) and the project stay byte for byte as they were.
    let untouched = || {
        let mut s = common::snapshot(&env.claude_dir);
        s.extend(common::snapshot(&alpha));
        s
    };
    let before = untouched();
    let d = Daemon::start(&env, &[]);
    let token = d.login(&env);
    let v = live(&d, &token, "alpha");
    assert_eq!(v["needs_input_since"], rewritten, "{v}");
    assert_eq!(v["since_at_least"], true, "{v}");
    assert_eq!(d.stop().0, Some(0));
    // Another restart with nothing changed: still only a lower bound (never promoted to exact).
    let d = Daemon::start(&env, &[]);
    let token = d.login(&env);
    let v = live(&d, &token, "alpha");
    assert_eq!(
        (&v["needs_input_since"], &v["since_at_least"]),
        (&Value::from(rewritten), &Value::from(true)),
        "{v}"
    );
    assert_eq!(d.stop().0, Some(0));
    assert_eq!(
        untouched(),
        before,
        "ccwm changed nothing outside its own folders"
    );
    drop(claude);
}
