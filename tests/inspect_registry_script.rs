//! The session-registry inspection script (§19) must never print content. These tests run it ONLY
//! against synthetic directories seeded with canary strings, with a fake `claude` process (`sleep`
//! started with `argv[0]` `claude`), and assert what it prints and that no canary reaches the output.

use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/inspect-session-registry.py"
);
const SID: &str = "11111111-2222-4333-8444-555555555555";
const OTHER_SID: &str = "22222222-2222-4333-8444-555555555555";
const CANARIES: [&str; 9] = [
    "CANARY_CWD",
    "CANARY_NAME",
    "CANARY_LOG_PATH",
    "CANARY_SOCKET",
    "CANARY_PANE",
    "CANARY_WAITING_FOR_FREE_TEXT",
    "CANARY_KEY_PATH",
    "CANARY_INVALID_JSON",
    "CANARY_OTHER_ENTRY",
];

fn python_available() -> bool {
    let ok = Command::new("python3").arg("--version").output().is_ok();
    if !ok {
        eprintln!("NOTICE: python3 is not installed; skipping the registry-script test");
    }
    ok
}

/// A process whose `argv[0]` is `claude`, killed and reaped on drop.
struct FakeClaude(Child);

impl FakeClaude {
    fn start() -> Self {
        let child = Command::new("sleep")
            .arg0("claude")
            .arg("120")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for FakeClaude {
    fn drop(&mut self) {
        self.kill();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A registry record with canaries in every field the script must not print.
fn record(pid: u32, sid: &str, cwd: &str, status: &str, waiting_for: Option<&str>) -> String {
    let wf = waiting_for.map_or(String::new(), |w| format!(r#","waitingFor":"{w}""#));
    let t = now_ms();
    format!(
        r#"{{"pid":{pid},"sessionId":"{sid}","cwd":"{cwd}","startedAt":{t},"procStart":"1","version":"2.1.332","kind":"interactive","entrypoint":"cli","name":"CANARY_NAME","nameSource":"derived","logPath":"/CANARY_LOG_PATH","messagingSocketPath":"/CANARY_SOCKET","tmux":{{"pane":"CANARY_PANE"}},"/CANARY_KEY_PATH":1,"status":"{status}"{wf},"statusUpdatedAt":{t},"updatedAt":{t}}}"#
    )
}

/// `<root>/sessions/` with the given files written atomically (staged outside, renamed in).
fn put(root: &Path, name: &str, body: &str) {
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    fs::create_dir_all(root.join("sessions")).unwrap();
    let tmp = staging.join(name);
    fs::write(&tmp, body).unwrap();
    fs::rename(&tmp, root.join("sessions").join(name)).unwrap();
}

fn run(args: &[&str], root: &Path, stdin: Option<&str>) -> (String, Vec<serde_json::Value>) {
    let mut child = Command::new("python3")
        .arg("-I")
        .arg(SCRIPT)
        .args(args)
        .arg("--root")
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        if let Some(s) = stdin {
            input.write_all(s.as_bytes()).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse(String::from_utf8(out.stdout).unwrap())
}

fn parse(stdout: String) -> (String, Vec<serde_json::Value>) {
    let lines = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    (stdout, lines)
}

fn assert_clean(stdout: &str, root: &Path, pids: &[u32]) {
    for canary in CANARIES {
        assert!(!stdout.contains(canary), "leaked {canary:?}:\n{stdout}");
    }
    for sid in [SID, OTHER_SID] {
        assert!(!stdout.contains(sid), "a session id was printed:\n{stdout}");
    }
    assert!(
        !stdout.contains(root.to_str().unwrap()),
        "a path was printed:\n{stdout}"
    );
    for pid in pids {
        assert!(
            !stdout.contains(&format!("{pid}.json"))
                && !stdout.contains(&format!(" {pid},"))
                && !stdout.contains(&format!(" {pid}}}")),
            "a pid was printed:\n{stdout}"
        );
    }
}

fn events<'a>(lines: &'a [serde_json::Value], kind: &str) -> Vec<&'a serde_json::Value> {
    lines.iter().filter(|l| l["event"] == kind).collect()
}

#[test]
fn snapshot_prints_structure_and_checks_but_no_content() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let live = FakeClaude::start();
    let other = FakeClaude::start();
    let dead_pid = 4_194_000;
    put(
        root,
        &format!("{}.json", live.pid()),
        &record(
            live.pid(),
            SID,
            "/CANARY_CWD",
            "waiting",
            Some("permission prompt"),
        ),
    );
    // Same session id in a second process; a free-text waitingFor must not be printed.
    put(
        root,
        &format!("{}.json", other.pid()),
        &record(
            other.pid(),
            SID,
            "/CANARY_CWD",
            "waiting",
            Some("CANARY_WAITING_FOR_FREE_TEXT value"),
        ),
    );
    put(
        root,
        &format!("{dead_pid}.json"),
        &record(dead_pid, OTHER_SID, "relative/CANARY_CWD", "busy", None),
    );
    // The file name and the pid inside disagree.
    put(
        root,
        "77.json",
        &record(78, OTHER_SID, "/CANARY_CWD", "idle", None),
    );
    put(root, "88.json", "{not json CANARY_INVALID_JSON");
    put(root, "CANARY_OTHER_ENTRY", "x");
    put(root, ".marker", "x");
    let target = root.join("staging/target.json");
    fs::write(&target, record(1, SID, "/CANARY_CWD", "idle", None)).unwrap();
    std::os::unix::fs::symlink(&target, root.join("sessions/99.json")).unwrap();

    let (stdout, lines) = run(&["snapshot"], root, None);
    assert_clean(&stdout, root, &[live.pid(), other.pid(), dead_pid]);

    let files = events(&lines, "file");
    assert_eq!(files.len(), 6, "{stdout}");
    let by_label = |l: &str| *files.iter().find(|f| f["label"] == l).unwrap();
    // Labels follow the numeric order of the pids: 77, 88, 99, then the three others.
    let mut pids = [live.pid(), other.pid(), dead_pid];
    pids.sort();
    let label_of = |pid: u32| format!("P{}", 4 + pids.iter().position(|p| *p == pid).unwrap());

    let first = by_label(&label_of(live.pid()));
    assert_eq!(first["file"]["parse"], "ok");
    assert_eq!(first["file"]["owner_is_you"], true);
    assert_eq!(first["enums"]["status"], "waiting");
    assert_eq!(first["enums"]["waitingFor"], "permission prompt");
    assert_eq!(first["enums"]["kind"], "interactive");
    assert_eq!(first["enums"]["entrypoint"], "cli");
    assert_eq!(first["enums"]["nameSource"], "derived");
    let c = &first["checks"];
    for (k, v) in [
        ("pid_field_matches_filename", true),
        ("pid_alive", true),
        ("pid_same_uid", true),
        ("pid_argv0_is_claude", true),
        ("pid_noninteractive_flag", false),
        ("sessionId_is_uuid", true),
        ("cwd_is_absolute", true),
    ] {
        assert_eq!(c[k], v, "{k}: {first}");
    }
    let lag = c["startedAt_minus_process_start_s"].as_f64().unwrap();
    assert!((-1.5..60.0).contains(&lag), "{lag}");
    assert_eq!(c["procStart_unit"], "other (digit string)");
    assert!(c["statusUpdatedAt_age_s"].as_f64().unwrap() < 60.0);
    let keys = first["keys"].as_object().unwrap();
    for k in [
        "pid",
        "cwd",
        "name",
        "tmux",
        "tmux.pane",
        "<key>",
        "waitingFor",
    ] {
        assert!(keys.contains_key(k), "{k} missing: {keys:?}");
    }
    assert_eq!(keys["tmux"], serde_json::json!(["object"]));

    let second = by_label(&label_of(other.pid()));
    assert_eq!(second["enums"]["waitingFor"], "<other: 34 chars>");
    assert_eq!(
        second["checks"]["session_group"], first["checks"]["session_group"],
        "the same session id gets the same anonymous group"
    );

    let dead = by_label(&label_of(dead_pid));
    assert_eq!(dead["checks"]["pid_alive"], false);
    assert_eq!(dead["checks"]["cwd_is_absolute"], false);
    assert_ne!(
        dead["checks"]["session_group"],
        first["checks"]["session_group"]
    );

    assert_eq!(
        by_label("P1")["checks"]["pid_field_matches_filename"],
        false
    );
    assert_eq!(by_label("P2")["file"]["parse"], "invalid_json");
    assert_eq!(by_label("P3")["file"]["parse"], "symlink");

    let summary = events(&lines, "summary");
    assert_eq!(summary[0]["other_entries"], 2);
    assert_eq!(summary[0]["pid_files_shown"], 6);
}

#[test]
fn only_cwd_under_counts_the_other_files_without_printing_them() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let a = FakeClaude::start();
    let b = FakeClaude::start();
    put(
        root,
        &format!("{}.json", a.pid()),
        &record(a.pid(), SID, "/tmp/CANARY_CWD/project/sub", "busy", None),
    );
    put(
        root,
        &format!("{}.json", b.pid()),
        &record(
            b.pid(),
            OTHER_SID,
            "/tmp/CANARY_CWD/project-other",
            "idle",
            None,
        ),
    );
    let (stdout, lines) = run(
        &["snapshot", "--only-cwd-under", "/tmp/CANARY_CWD/project"],
        root,
        None,
    );
    assert_clean(&stdout, root, &[a.pid(), b.pid()]);
    let files = events(&lines, "file");
    assert_eq!(files.len(), 1, "{stdout}");
    assert_eq!(files[0]["enums"]["status"], "busy");
    assert_eq!(events(&lines, "summary")[0]["pid_files_filtered_out"], 1);
}

#[test]
fn watch_reports_status_changes_removals_and_a_process_that_dies() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let root = t.path().to_path_buf();
    let mut claude = FakeClaude::start();
    let other = FakeClaude::start();
    let pid = claude.pid();
    let name = format!("{pid}.json");
    put(&root, &name, &record(pid, SID, "/CANARY_CWD", "busy", None));
    put(
        &root,
        &format!("{}.json", other.pid()),
        &record(other.pid(), OTHER_SID, "/CANARY_CWD", "idle", None),
    );

    let watcher = Command::new("python3")
        .arg("-I")
        .arg(SCRIPT)
        .args(["watch", "--interval", "0.05", "--duration", "4.5", "--root"])
        .arg(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    put(
        &root,
        &name,
        &record(
            pid,
            SID,
            "/CANARY_CWD",
            "waiting",
            Some("permission prompt"),
        ),
    );
    std::thread::sleep(Duration::from_millis(600));
    put(&root, &name, &record(pid, SID, "/CANARY_CWD", "busy", None));
    std::thread::sleep(Duration::from_millis(600));
    claude.kill();
    std::thread::sleep(Duration::from_millis(900));
    fs::remove_file(root.join("sessions").join(format!("{}.json", other.pid()))).unwrap();
    let out = watcher.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (stdout, lines) = parse(String::from_utf8(out.stdout).unwrap());
    assert_clean(&stdout, &root, &[pid, other.pid()]);

    assert_eq!(events(&lines, "watch_started")[0]["marks"], false);
    let appeared = events(&lines, "appeared");
    assert_eq!(appeared.len(), 2, "{stdout}");
    let label = appeared
        .iter()
        .find(|a| a["enums"]["status"] == "busy")
        .unwrap()["label"]
        .clone();
    let rewrites: Vec<_> = events(&lines, "rewritten")
        .into_iter()
        .filter(|r| r["label"] == label)
        .collect();
    assert_eq!(rewrites.len(), 2, "{stdout}");
    assert_eq!(rewrites[0]["changed"]["enums.status"], "waiting");
    assert_eq!(
        rewrites[0]["changed"]["enums.waitingFor"],
        "permission prompt"
    );
    assert_eq!(rewrites[1]["changed"]["enums.status"], "busy");
    assert_eq!(rewrites[1]["changed"]["enums.waitingFor"], "<absent>");
    assert_eq!(rewrites[1]["write_no"], 3);
    for key in ["statusUpdatedAt_moved", "updatedAt_moved"] {
        assert!(rewrites.iter().all(|r| r[key].is_boolean()), "{stdout}");
    }
    let gone = events(&lines, "process_gone_file_remains");
    assert_eq!(gone.len(), 1, "{stdout}");
    assert_eq!(gone[0]["label"], label);
    let removed = events(&lines, "removed");
    assert_eq!(removed.len(), 1, "{stdout}");
    assert_ne!(removed[0]["label"], label);

    let history = &events(&lines, "summary")[0]["status_history"][label.as_str().unwrap()];
    let states: Vec<(String, String)> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h[1].as_str().unwrap().into(), h[2].as_str().unwrap().into()))
        .collect();
    assert_eq!(
        states,
        [
            ("busy".into(), "<absent>".into()),
            ("waiting".into(), "permission prompt".into()),
            ("busy".into(), "<absent>".into()),
        ]
    );
}

#[test]
fn agents_json_is_described_and_cross_checked_against_the_registry() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let claude = FakeClaude::start();
    let pid = claude.pid();
    put(
        root,
        &format!("{pid}.json"),
        &record(
            pid,
            SID,
            "/CANARY_CWD",
            "waiting",
            Some("permission prompt"),
        ),
    );
    let agents = format!(
        r#"[
          {{"pid":{pid},"cwd":"/CANARY_CWD","kind":"interactive","startedAt":1,"sessionId":"{SID}","name":"CANARY_NAME","status":"waiting","waitingFor":"permission prompt"}},
          {{"pid":{pid},"cwd":"/CANARY_CWD","kind":"interactive","startedAt":1,"sessionId":"{OTHER_SID}","status":"busy"}},
          {{"id":"abcd1234","cwd":"/CANARY_CWD","kind":"background","startedAt":1,"state":"done"}},
          "CANARY_NAME"
        ]"#
    );
    let (stdout, lines) = run(&["agents-json"], root, Some(&agents));
    assert_clean(&stdout, root, &[pid]);
    assert!(!stdout.contains("abcd1234"), "a job id was printed");
    let entries = events(&lines, "entry");
    assert_eq!(entries.len(), 4, "{stdout}");
    let c0 = &entries[0]["checks"];
    assert_eq!(c0["in_registry"], true);
    for f in ["status", "waitingFor", "sessionId", "cwd", "kind"] {
        assert_eq!(c0[format!("registry_{f}_equal")], true, "{f}: {c0}");
    }
    assert_eq!(c0["pid_argv0_is_claude"], true);
    let c1 = &entries[1]["checks"];
    assert_eq!(c1["registry_status_equal"], false);
    assert_eq!(c1["registry_sessionId_equal"], false);
    assert_ne!(c1["session_group"], c0["session_group"]);
    assert_eq!(entries[2]["enums"]["state"], "done");
    assert_eq!(entries[2]["enums"]["kind"], "background");
    assert!(entries[2]["checks"]
        .as_object()
        .unwrap()
        .get("in_registry")
        .is_none());
    assert_eq!(entries[3]["error"], "not_an_object (string)");

    let (_, lines) = run(&["agents-json"], root, Some("CANARY_NAME is not json"));
    assert_eq!(lines[0]["error"], "not_json");
}

#[test]
fn a_missing_sessions_directory_and_the_policy_print_no_content() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let (_, lines) = run(&["snapshot"], t.path(), None);
    assert_eq!(lines[0]["event"], "no_sessions_directory");

    let out = Command::new("python3")
        .args(["-I", SCRIPT, "--policy"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["enum_fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "waitingFor"));
    assert!(v["never_printed"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "cwd"));
}

/// Wait until `path` holds a line with `"event": "<event>"`, at most 10 s.
fn wait_for_event(path: &Path, event: &str) {
    let needle = format!(r#""event": "{event}""#);
    for _ in 0..200 {
        if fs::read_to_string(path).is_ok_and(|s| s.contains(&needle)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no {event} event in {}", path.display());
}

fn wait_with_timeout(child: &mut Child) -> std::process::ExitStatus {
    for _ in 0..200 {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    panic!("the watcher did not stop within 10 s of the signal");
}

/// Ctrl-C reaches every process of a pipeline (`| tee` exits before the summary is written): the
/// summary must land in `--output` whatever happened to stdout, as whole lines, without a traceback.
#[test]
fn a_stop_signal_writes_the_summary_to_the_output_file_even_when_stdout_is_gone() {
    if !python_available() {
        return;
    }
    for signal in ["INT", "TERM", "HUP"] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let claude = FakeClaude::start();
        let out_file = root.join("watch.jsonl");
        let mut watcher = Command::new("python3")
            .arg("-I")
            .arg(SCRIPT)
            .args(["watch", "--interval", "0.05", "--output"])
            .arg(&out_file)
            .arg("--root")
            .arg(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The reader of stdout goes away first, as `tee` does on Ctrl-C.
        drop(watcher.stdout.take());
        wait_for_event(&out_file, "watch_started");
        put(
            root,
            &format!("{}.json", claude.pid()),
            &record(claude.pid(), SID, "/CANARY_CWD", "busy", None),
        );
        wait_for_event(&out_file, "appeared");
        let sent = Command::new("kill")
            .args(["-s", signal, &watcher.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let status = wait_with_timeout(&mut watcher);
        let mut stderr = String::new();
        std::io::Read::read_to_string(&mut watcher.stderr.take().unwrap(), &mut stderr).unwrap();
        assert!(
            status.success(),
            "SIG{signal}: {status:?}, stderr: {stderr}"
        );
        assert!(
            !stderr.contains("Traceback") && !stderr.contains("BrokenPipe"),
            "SIG{signal}: {stderr}"
        );
        let (text, lines) = parse(fs::read_to_string(&out_file).unwrap());
        assert_clean(&text, root, &[claude.pid()]);
        let last = lines.last().unwrap();
        assert_eq!(last["event"], "summary", "SIG{signal}:\n{text}");
        assert_eq!(last["stopped_by"], "signal");
        let history = last["status_history"].as_object().unwrap();
        assert_eq!(history.len(), 1, "{text}");
        assert_eq!(history.values().next().unwrap()[0][1], "busy");
    }
}

#[test]
fn output_never_overwrites_a_file_and_carries_the_same_lines_as_stdout() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let existing = root.join("existing.jsonl");
    fs::write(&existing, "keep me\n").unwrap();
    let out = Command::new("python3")
        .arg("-I")
        .arg(SCRIPT)
        .args(["snapshot", "--output"])
        .arg(&existing)
        .arg("--root")
        .arg(root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "a usage error");
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep me\n");

    let claude = FakeClaude::start();
    put(
        root,
        &format!("{}.json", claude.pid()),
        &record(claude.pid(), SID, "/CANARY_CWD", "idle", None),
    );
    let copy = root.join("copy.jsonl");
    let out_copy = copy.to_str().unwrap().to_string();
    let (stdout, lines) = run(&["snapshot", "--output", &out_copy], root, None);
    assert_eq!(fs::read_to_string(&copy).unwrap(), stdout);
    assert_eq!(events(&lines, "file").len(), 1);
    let summary = events(&lines, "summary");
    assert_eq!(summary[0]["pid_files_shown"], 1);
}

#[test]
fn a_duration_stop_says_so_in_the_summary() {
    if !python_available() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let (_, lines) = run(&["watch", "--duration", "0.3"], t.path(), None);
    let summary = events(&lines, "summary");
    assert_eq!(summary[0]["stopped_by"], "duration");
}
