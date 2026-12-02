//! Security acceptance test 11: Landlock denies writes outside ccwm's directories and outbound
//! connects, for the process itself, for threads created afterwards and for child processes, while
//! the allowed operations still work.
//!
//! This test has its own `main` (`harness = false` in Cargo.toml): libtest runs every test on a
//! spawned thread, but `sandbox::apply` must run while the process is single-threaded (it reports
//! `not_enforced` otherwise, finding M4). The confined part runs in a re-executed copy of this
//! binary (`child` mode) that applies the **real** `sandbox::daemon_policy()` on its main thread,
//! exactly like `ccwm serve`, and reports each probe's errno on stdout as `PROBE key=value`.
//! Grandchildren (`op` mode) check that the ruleset is inherited.
//!
//! The `seccomp` child mode (M4) installs the real socket filter ([`sandbox::deny_new_sockets`])
//! after the Landlock ruleset, like `ccwm serve` does once its listeners are bound, and checks
//! that a thread created *before* the filter (TSYNC), threads created after it and grandchildren
//! cannot create sockets or socket pairs of any family (v0.1.0 review M1: a datagram socket pair
//! reaches a path-based datagram socket, with a control run before the filter), nor use
//! `io_uring` or the x32 entry points; that the peer check's `NETLINK_SOCK_DIAG` socket, opened
//! before the filter, still answers while a new one is refused; that ccwm's Git inspection still
//! starts its processes; and that the daemon-level write and connect probes are denied.
//!
//! The real daemon's own confinement (its worker and blocking-pool thread probes) is checked in
//! `tests/process.rs`. Set `CCWM_REQUIRE_LANDLOCK=1` to fail instead of skip when Landlock is
//! unavailable.

use cc_workspace_manager::paths::Dirs;
use cc_workspace_manager::sandbox::{self, UNCONFINED_BY_LANDLOCK};
use nix::errno::Errno;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::net::{TcpListener, TcpStream};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr as UnixAddr, UnixDatagram, UnixListener, UnixStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;

const ENV_MODE: &str = "CCWM_SANDBOX_CHILD_MODE";
const ENV_ROOT: &str = "CCWM_SANDBOX_CHILD_ROOT";
const ENV_PORTS: &str = "CCWM_SANDBOX_CHILD_PORTS"; // "<listener port>,<allowed bind port>"
const ENV_ABSTRACT: &str = "CCWM_SANDBOX_CHILD_ABSTRACT";
/// `config` mode: Claude Code's config directory to decide the read rule for (§22.9).
const ENV_CONFIG: &str = "CCWM_SANDBOX_CHILD_CONFIG";
const REQUIRE: &str = "CCWM_REQUIRE_LANDLOCK";
/// The Landlock ABI the kernel is known to have (CI sets it from its own probe of the kernel):
/// the assertions that need an ABI up to it must run, not skip.
const REQUIRE_ABI: &str = "CCWM_REQUIRE_LANDLOCK_ABI";

/// [`REQUIRE_ABI`] as a number; 0 when it is not set (nothing is required).
fn required_abi() -> u64 {
    match std::env::var(REQUIRE_ABI) {
        Ok(v) => v
            .parse()
            .unwrap_or_else(|_| panic!("{REQUIRE_ABI}={v:?} is not a number")),
        Err(_) => 0,
    }
}

// ---- probe helpers ------------------------------------------------------------------------------

fn probe(key: &str, value: impl std::fmt::Display) {
    println!("PROBE {key}={value}");
}

/// `ok`, or the errno name (`EACCES`, `EPERM`, …) of the failure.
fn outcome<T>(r: io::Result<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => match e.raw_os_error() {
            Some(code) => format!("{:?}", Errno::from_raw(code)),
            None => format!("error:{:?}", e.kind()),
        },
    }
}

/// Run one operation in a grandchild (this binary in `op` mode) and return its outcome line.
fn in_grandchild(op: &str, arg: &str) -> String {
    match Command::new(std::env::current_exe().unwrap())
        .env(ENV_MODE, "op")
        .args([op, arg])
        .output()
    {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(e) => format!("spawn:{}", outcome::<()>(Err(e))),
    }
}

struct Layout {
    root: PathBuf,
    rw: PathBuf,
    ro: PathBuf,
    outside: PathBuf,
    exe_dir: PathBuf,
}

impl Layout {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            rw: root.join("rw"),
            ro: root.join("ro"),
            outside: root.join("outside"),
            exe_dir: std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .to_path_buf(),
        }
    }

    /// ccwm's four directories live under `rw`; the discovery root is `ro` (plus this binary's
    /// directory, so the confined process may re-execute itself for the grandchild probes).
    fn dirs(&self) -> Dirs {
        Dirs {
            config: self.rw.join("config"),
            data: self.rw.join("data"),
            state: self.rw.join("state"),
            runtime: self.rw.join("run"),
        }
    }
}

// ---- child modes --------------------------------------------------------------------------------

fn child_op(args: &[String]) {
    let (op, arg) = (args[0].as_str(), args[1].as_str());
    let result = match op {
        "write" => outcome(fs::write(arg, b"x")),
        "read" => outcome(fs::read(arg)),
        "connect" => outcome(TcpStream::connect((
            "127.0.0.1",
            arg.parse::<u16>().unwrap(),
        ))),
        "udp" => outcome(std::net::UdpSocket::bind(("127.0.0.1", 0))),
        "unix_connect" => outcome(UnixStream::connect(arg)),
        "socketpair_send" => outcome(socketpair_send(Path::new(arg))),
        _ => "bad-op".into(),
    };
    println!("{result}");
}

fn child_main(mode: &str) {
    let l = Layout::new(Path::new(&std::env::var(ENV_ROOT).unwrap()));
    let ports: Vec<u16> = std::env::var(ENV_PORTS)
        .unwrap()
        .split(',')
        .map(|p| p.parse().unwrap())
        .collect();
    let (listener_port, allowed_port) = (ports[0], ports[1]);

    if mode == "config" {
        config_probes(&l, allowed_port);
        return;
    }
    if mode == "threaded" {
        // M4: a thread that already exists when the sandbox is applied must make the report claim nothing.
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let report = sandbox::apply(&policy(&l, allowed_port)).unwrap();
        probe("report", serde_json::to_string(&report).unwrap());
        drop(tx);
        t.join().unwrap();
        return;
    }

    // For the seccomp mode: a loopback connection made before the sandbox (as the daemon's
    // listeners are), for the peer check's netlink lookup under the filter.
    let pre = (mode == "seccomp").then(|| {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        (server, client)
    });
    let policy = policy(&l, allowed_port);
    let report = sandbox::apply(&policy).unwrap();
    probe("report", serde_json::to_string(&report).unwrap());
    if let Some(connection) = pre {
        seccomp_probes(&l, &connection);
        return;
    }
    if mode == "ephemeral" {
        probe("bind_ephemeral", outcome(TcpListener::bind("127.0.0.1:0")));
        return;
    }
    let data = l.dirs().data;
    probe("write_inside", outcome(fs::write(data.join("a"), b"x")));
    probe(
        "write_outside",
        outcome(fs::write(l.outside.join("a"), b"x")),
    );
    probe(
        "write_in_readonly_root",
        outcome(fs::write(l.ro.join("new"), b"x")),
    );
    probe("read_allowed", outcome(fs::read(l.ro.join("f"))));
    probe("read_outside", outcome(fs::read(l.outside.join("f"))));
    probe(
        "unix_socket_bind_inside",
        outcome(UnixListener::bind(l.dirs().runtime.join("s.sock"))),
    );
    probe("devnull_write", outcome(fs::write("/dev/null", b"x")));
    probe(
        "tcp_connect",
        outcome(TcpStream::connect(("127.0.0.1", listener_port))),
    );
    probe(
        "tcp_bind_allowed_port",
        outcome(TcpListener::bind(("127.0.0.1", allowed_port))),
    );
    probe(
        "tcp_bind_other_port",
        outcome(TcpListener::bind(("127.0.0.1", 0))),
    );
    // Documented residual risk: path-based Unix sockets can be connected to anywhere (ABI <= 8).
    probe(
        "unix_connect_by_path_outside",
        outcome(UnixStream::connect(l.outside.join("u.sock"))),
    );
    // Scoped (ABI 6): abstract sockets and signals cannot reach processes outside the sandbox.
    let abstract_name = std::env::var(ENV_ABSTRACT).unwrap();
    probe(
        "abstract_unix_connect",
        outcome(
            UnixAddr::from_abstract_name(abstract_name.as_bytes())
                .and_then(|a| UnixStream::connect_addr(&a)),
        ),
    );
    probe(
        "signal_parent",
        outcome(nix::sys::signal::kill(nix::unistd::getppid(), None).map_err(io::Error::from)),
    );
    // Threads created after `apply` are confined too.
    let target = sandbox::probe_target(&policy);
    probe(
        "thread_probe",
        std::thread::spawn(move || sandbox::probe_read(target.as_deref()))
            .join()
            .unwrap(),
    );
    // Children inherit the ruleset (errno checked in the grandchild itself).
    probe(
        "grandchild_write_outside",
        in_grandchild("write", l.outside.join("g").to_str().unwrap()),
    );
    probe(
        "grandchild_read_outside",
        in_grandchild("read", l.outside.join("f").to_str().unwrap()),
    );
    probe(
        "grandchild_tcp_connect",
        in_grandchild("connect", &listener_port.to_string()),
    );
    probe(
        "grandchild_write_inside",
        in_grandchild("write", data.join("g").to_str().unwrap()),
    );
    git_probes(&l, listener_port);
    // A system binary can still be executed (git and claude live under the system paths).
    probe(
        "exec_system_binary",
        outcome(
            sandbox::child_command("/bin/sh")
                .args(["-c", "exit 0"])
                .status()
                .and_then(|s| {
                    s.success()
                        .then_some(())
                        .ok_or_else(|| io::Error::other("sh failed"))
                }),
        ),
    );
}

/// v0.1.0 review M1: a datagram socket pair needs no `socket()`, and one end can be pointed at a
/// path-based datagram socket outside the sandbox (Landlock ABI ≤ 8 does not confine that).
fn socketpair_send(to: &Path) -> io::Result<usize> {
    let (a, _b) = UnixDatagram::pair()?;
    a.send_to(b"ccwm-test-datagram", to)
}

/// System calls without a safe wrapper (`io_uring_setup`, the x32 entry points), made by a
/// `python3` child through ctypes (this crate forbids `unsafe`; the child inherits the filter).
/// Prints one `PROBE <prefix><name>=<ok|errno name>` line per call.
fn raw_syscall_probes(prefix: &str) {
    use nix::libc;
    const X32: i64 = 0x4000_0000;
    // The system interpreter: inside the sandbox's read set, whatever `PATH` holds.
    let system = std::ffi::OsStr::new("/usr/bin:/bin");
    let Some(python) = cc_workspace_manager::paths::find_executable("python3", Some(system)) else {
        probe("python3", "missing");
        return;
    };
    // (name, number, arguments): AF_UNIX = 1, SOCK_DGRAM = 2; a null parameter block.
    let calls = [
        ("io_uring_setup", libc::SYS_io_uring_setup, "1, 0"),
        ("x32_socket", X32 | libc::SYS_socket, "1, 2, 0"),
        ("x32_socketpair", X32 | libc::SYS_socketpair, "1, 2, 0, 0"),
        ("x32_io_uring_setup", X32 | libc::SYS_io_uring_setup, "1, 0"),
    ];
    let mut script = String::from(
        "import ctypes, errno\nlibc = ctypes.CDLL(None, use_errno=True)\nL = ctypes.c_long\n",
    );
    for (name, nr, args) in calls {
        script.push_str(&format!(
            "ctypes.set_errno(0)\nr = libc.syscall(L({nr}), *[L(a) for a in ({args},)])\n\
             print('PROBE {prefix}{name}=' + ('ok' if r >= 0 else errno.errorcode.get(ctypes.get_errno(), 'errno')))\n"
        ));
    }
    match sandbox::child_command(&python)
        .args(["-c", &script])
        .output()
    {
        Ok(out) if out.status.success() => print!("{}", String::from_utf8_lossy(&out.stdout)),
        other => probe("python3", format!("failed:{other:?}").replace('\n', " ")),
    }
}

/// After the Landlock ruleset (the daemon's order): the seccomp socket filter and what it denies.
fn seccomp_probes(l: &Layout, (server, client): &(TcpListener, TcpStream)) {
    use cc_workspace_manager::http::peer::SockDiag;
    // Daemon-level probes before the filter (they need socket()).
    probe("daemon_write_outside", sandbox::probe_write(&l.outside));
    probe("daemon_write_readonly_root", sandbox::probe_write(&l.ro));
    probe("daemon_write_inside", sandbox::probe_write(&l.dirs().data));
    probe("daemon_connect", sandbox::probe_connect());
    // Control (M1): under Landlock alone the datagram reaches the socket outside the sandbox.
    probe(
        "control_socketpair_send_before_filter",
        outcome(socketpair_send(&l.outside.join("d.sock"))),
    );
    // Control: what the kernel itself answers to these calls without the filter.
    raw_syscall_probes("control_");
    // The peer check's netlink socket is opened before the filter, as `select_lookup` does.
    let diag = SockDiag::open();
    // A thread that exists before the filter is installed (TSYNC must cover it).
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<String>();
    let early = std::thread::spawn(move || {
        go_rx.recv().unwrap();
        done_tx.send(sandbox::probe_socket()).unwrap();
    });
    let applied = sandbox::deny_new_sockets();
    probe(
        "seccomp_applied",
        outcome(applied.map_err(io::Error::other)),
    );
    probe("socket_main", sandbox::probe_socket());
    go_tx.send(()).unwrap();
    probe("socket_thread_created_before", done_rx.recv().unwrap());
    early.join().unwrap();
    probe(
        "socket_thread_created_after",
        std::thread::spawn(sandbox::probe_socket).join().unwrap(),
    );
    probe(
        "unix_connect_by_path_outside",
        outcome(UnixStream::connect(l.outside.join("u.sock"))),
    );
    probe("socketpair", outcome(UnixStream::pair()));
    probe(
        "socketpair_send",
        outcome(socketpair_send(&l.outside.join("d.sock"))),
    );
    probe(
        "grandchild_socketpair_send",
        in_grandchild(
            "socketpair_send",
            l.outside.join("d.sock").to_str().unwrap(),
        ),
    );
    raw_syscall_probes("");
    probe(
        "netlink_route",
        outcome(
            nix::sys::socket::socket(
                nix::sys::socket::AddressFamily::Netlink,
                nix::sys::socket::SockType::Datagram,
                nix::sys::socket::SockFlag::SOCK_CLOEXEC,
                nix::sys::socket::SockProtocol::NetlinkRoute,
            )
            .map_err(io::Error::from),
        ),
    );
    // No exception for the peer check any more: a new sock_diag socket is refused, the one
    // opened before the filter still answers.
    probe("netlink_sock_diag_new", outcome(SockDiag::open()));
    let me = nix::unistd::geteuid().as_raw();
    probe(
        "netlink_sock_diag",
        match diag.and_then(|d| d.query(client.local_addr().unwrap(), server.local_addr().unwrap()))
        {
            Ok(Some(uid)) if uid == me => "ok".to_string(),
            other => format!("{other:?}"),
        },
    );
    probe("grandchild_udp", in_grandchild("udp", ""));
    probe(
        "grandchild_unix_connect",
        in_grandchild("unix_connect", l.outside.join("u.sock").to_str().unwrap()),
    );
    probe(
        "exec_after_filter",
        outcome(
            sandbox::child_command("/bin/sh")
                .args(["-c", "exit 0"])
                .status()
                .and_then(|s| {
                    s.success()
                        .then_some(())
                        .ok_or_else(|| io::Error::other("sh failed"))
                }),
        ),
    );
    // ccwm's own Git inspection (several processes, pipes, a process group) under the filter:
    // std starts them with posix_spawn, which needs no socket pair (its fork/exec path does).
    match cc_workspace_manager::git::find_on_path(std::env::var_os("PATH").as_deref()) {
        Some(git) => {
            let g = cc_workspace_manager::git::Git::detect(Some(git), &l.ro, false);
            probe(
                "git_inspect_after_filter",
                g.inspect(&l.ro.join("repo")).state.as_str(),
            );
        }
        None => probe("git", "missing"),
    }
}

/// Test 11, Git-subprocess variant: Git started by the confined process cannot connect out or
/// write outside ccwm's directories, while ccwm's hardened inspection still works.
fn git_probes(l: &Layout, listener_port: u16) {
    let Some(git) = cc_workspace_manager::git::find_on_path(std::env::var_os("PATH").as_deref())
    else {
        probe("git", "missing");
        return;
    };
    let classify = |out: io::Result<std::process::Output>| match out {
        Ok(o) if o.status.success() => "ok".to_string(),
        Ok(o) if String::from_utf8_lossy(&o.stderr).contains("Permission denied") => {
            "EACCES".to_string()
        }
        Ok(o) => format!(
            "failed:{}",
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("")
        ),
        Err(e) => outcome::<()>(Err(e)),
    };
    // Plain Git, protocols allowed: only the kernel can stop this connect.
    probe(
        "git_connect",
        classify(
            sandbox::child_command(&git)
                .args(["-c", "protocol.allow=always", "ls-remote"])
                .arg(format!("git://127.0.0.1:{listener_port}/x"))
                .env("GIT_TERMINAL_PROMPT", "0")
                .output(),
        ),
    );
    probe(
        "git_write_outside",
        classify(
            sandbox::child_command(&git)
                .args(["init", "-q"])
                .arg(l.outside.join("gitrepo"))
                .output(),
        ),
    );
    let g = cc_workspace_manager::git::Git::detect(Some(git), &l.ro, false);
    probe("git_inspect", g.inspect(&l.ro.join("repo")).state.as_str());
}

/// The daemon's own policy builder, fed with this layout.
fn policy(l: &Layout, port: u16) -> sandbox::Policy {
    policy_for(l, &l.ro.join("claude"), port).1
}

/// The daemon's own decision and policy builder for the config directory `config`: decided like
/// `ccwm serve` does, before the sandbox.
fn policy_for(l: &Layout, config: &Path, port: u16) -> (sandbox::ConfigDirAccess, sandbox::Policy) {
    let roots = [l.ro.clone(), l.exe_dir.clone()];
    let access = sandbox::ConfigDirAccess::decide(&roots, config);
    let policy = sandbox::daemon_policy(&roots, config, &access, &l.dirs(), port);
    (access, policy)
}

/// §22.9 in the confined child: the rule decided for `ENV_CONFIG`, reads beside and inside its
/// `projects/` and `sessions/`; then, after the parent changed the directory (a line on stdin),
/// the same reads again and a pass of the registry reader (A4: a `sessions/` created again under
/// a narrow rule is unreadable, and the reader says so).
fn config_probes(l: &Layout, port: u16) {
    let config = PathBuf::from(std::env::var(ENV_CONFIG).unwrap());
    let (access, policy) = policy_for(l, &config, port);
    probe(
        "rule",
        serde_json::to_value(&access).unwrap()["rule"]
            .as_str()
            .unwrap(),
    );
    let mut report = sandbox::apply(&policy).unwrap();
    report.record_config_dir(access);
    probe("report", serde_json::to_string(&report).unwrap());
    let reads = |when: &str| {
        probe(
            &format!("{when}_beside"),
            outcome(fs::read(config.join(".credentials.json"))),
        );
        probe(
            &format!("{when}_projects"),
            outcome(fs::read(config.join("projects/p/s.jsonl"))),
        );
        probe(
            &format!("{when}_sessions"),
            outcome(fs::read(config.join("sessions/1.json"))),
        );
        probe(
            &format!("{when}_list_sessions"),
            outcome(fs::read_dir(config.join("sessions"))),
        );
    };
    reads("before");
    probe("ready", "1");
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    reads("after");
    let mut reader = cc_workspace_manager::claude::registry::Reader::new(
        &config,
        nix::unistd::geteuid().as_raw(),
    );
    probe("registry_after", format!("{:?}", reader.pass(0.0).state));
}

// ---- parent side ----------------------------------------------------------------------------------

struct Setup {
    _dir: tempfile::TempDir,
    layout: Layout,
    listener: TcpListener,
    _unix: UnixListener,
    /// A path-based datagram socket outside the sandbox (what `/dev/log` is to a real daemon).
    datagram: UnixDatagram,
    _abstract: UnixListener,
    abstract_name: String,
    allowed_port: u16,
}

fn setup() -> Setup {
    let t = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(t.path()).unwrap();
    let layout = Layout::new(&root);
    for d in [&layout.ro, &layout.outside, &layout.ro.join("claude")] {
        fs::create_dir_all(d).unwrap();
    }
    for d in layout.dirs().all() {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(layout.ro.join("f"), b"data").unwrap();
    // A real repository inside the readable root, for the confined Git inspection.
    let repo = layout.ro.join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("file"), b"x").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "file"][..],
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "x",
        ][..],
    ] {
        let _ = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &layout.ro)
            .output();
    }
    fs::write(layout.outside.join("f"), b"data").unwrap();
    let unix = UnixListener::bind(layout.outside.join("u.sock")).unwrap();
    let datagram = UnixDatagram::bind(layout.outside.join("d.sock")).unwrap();
    datagram.set_nonblocking(true).unwrap();
    let abstract_name = format!("ccwm-sandbox-test-{}", std::process::id());
    let abstract_listener =
        UnixListener::bind_addr(&UnixAddr::from_abstract_name(abstract_name.as_bytes()).unwrap())
            .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap(); // something the child must NOT reach
    let allowed_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Setup {
        _dir: t,
        layout,
        listener,
        _unix: unix,
        datagram,
        _abstract: abstract_listener,
        abstract_name,
        allowed_port,
    }
}

fn run_child(mode: &str, s: &Setup) -> HashMap<String, String> {
    let out = Command::new(std::env::current_exe().unwrap())
        .env(ENV_MODE, mode)
        .env(ENV_ROOT, &s.layout.root)
        .env(
            ENV_PORTS,
            format!(
                "{},{}",
                s.listener.local_addr().unwrap().port(),
                s.allowed_port
            ),
        )
        .env(ENV_ABSTRACT, &s.abstract_name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "child failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
        .lines()
        .filter_map(|l| l.strip_prefix("PROBE "))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Run the `config` child for `config`; `change` runs (unconfined, here) between its two rounds
/// of reads.
fn run_config_child(s: &Setup, config: &Path, change: impl FnOnce()) -> HashMap<String, String> {
    use std::io::{BufRead, Write};
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env(ENV_MODE, "config")
        .env(ENV_ROOT, &s.layout.root)
        .env(
            ENV_PORTS,
            format!(
                "{},{}",
                s.listener.local_addr().unwrap().port(),
                s.allowed_port
            ),
        )
        .env(ENV_ABSTRACT, &s.abstract_name)
        .env(ENV_CONFIG, config)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = io::BufReader::new(child.stdout.take().unwrap()).lines();
    let mut probes = HashMap::new();
    let mut record = |line: &str| {
        if let Some((k, v)) = line.strip_prefix("PROBE ").and_then(|l| l.split_once('=')) {
            probes.insert(k.to_string(), v.to_string());
        }
    };
    for line in lines.by_ref() {
        let line = line.unwrap();
        let ready = line == "PROBE ready=1";
        record(&line);
        if ready {
            break;
        }
    }
    change();
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    for line in lines {
        record(&line.unwrap());
    }
    assert!(
        child.wait().unwrap().success(),
        "config child failed: {probes:#?}"
    );
    probes
}

/// A Claude Code config directory at `dir` with a credentials file beside `projects/` (a
/// session file in it) and, if `sessions`, a `sessions/` registry with one file.
fn config_dir(dir: &Path, sessions: bool) {
    fs::create_dir_all(dir.join("projects/p")).unwrap();
    fs::write(dir.join("projects/p/s.jsonl"), b"{}").unwrap();
    fs::write(dir.join(".credentials.json"), b"SYNTHETIC").unwrap();
    if sessions {
        fs::create_dir_all(dir.join("sessions")).unwrap();
        fs::write(dir.join("sessions/1.json"), b"{}").unwrap();
    }
}

/// `sessions/` removed and created again, with a file, as Claude Code would.
fn recreate_sessions(dir: &Path) {
    fs::remove_dir_all(dir.join("sessions")).unwrap();
    fs::create_dir(dir.join("sessions")).unwrap();
    fs::write(dir.join("sessions/1.json"), b"{}").unwrap();
}

fn report(p: &HashMap<String, String>) -> serde_json::Value {
    serde_json::from_str(&p["report"]).unwrap()
}

/// `false` (skip) if Landlock is not enforced here, unless `CCWM_REQUIRE_LANDLOCK=1`.
fn enforced(p: &HashMap<String, String>) -> bool {
    let r = report(p);
    if r["filesystem"] == true {
        return true;
    }
    assert!(
        std::env::var(REQUIRE).as_deref() != Ok("1"),
        "{REQUIRE}=1 but Landlock is not enforced: {r}"
    );
    eprintln!(
        "NOTICE: Landlock is not enforced on this kernel; skipping confinement assertions: {r}"
    );
    false
}

fn landlock_confines_the_process_threads_and_children() {
    let s = setup();
    let p = run_child("main", &s);
    if !enforced(&p) {
        return;
    }
    let want =
        |k: &str, v: &str| assert_eq!(p.get(k).map(String::as_str), Some(v), "probe {k}: {p:#?}");
    let r = report(&p);
    assert_eq!(r["threads_at_apply"], 1);
    assert_eq!(r["status"], "fully_enforced", "{r}");

    want("write_inside", "ok");
    want("write_outside", "EACCES");
    want("write_in_readonly_root", "EACCES");
    want("read_allowed", "ok");
    want("read_outside", "EACCES");
    want("unix_socket_bind_inside", "ok");
    want("devnull_write", "ok");
    want("thread_probe", sandbox::PROBE_DENIED);
    want("grandchild_write_outside", "EACCES");
    want("grandchild_read_outside", "EACCES");
    want("grandchild_write_inside", "ok");
    want("exec_system_binary", "ok");
    assert!(!s.layout.outside.join("a").exists() && !s.layout.outside.join("g").exists());

    // Residual risk, asserted so that a kernel/policy change is noticed and the docs updated.
    want("unix_connect_by_path_outside", "ok");
    for u in UNCONFINED_BY_LANDLOCK {
        assert!(
            r["unconfined"].as_array().unwrap().iter().any(|v| v == u),
            "{u}: {r}"
        );
    }

    if p.get("git").map(String::as_str) == Some("missing") {
        assert!(std::env::var_os("CI").is_none(), "git is required in CI");
        eprintln!("NOTICE: git not installed; Git-subprocess variant of test 11 skipped");
    } else {
        want("git_write_outside", "EACCES");
        assert!(!s.layout.outside.join("gitrepo").exists());
        want("git_inspect", "ok");
        if r["network"] == "tcp_only" {
            want("git_connect", "EACCES");
            s.listener.set_nonblocking(true).unwrap();
            assert!(
                matches!(s.listener.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
                "a confined Git process reached the listener"
            );
        }
    }

    if r["network"] == "tcp_only" {
        want("tcp_connect", "EACCES");
        want("tcp_bind_allowed_port", "ok");
        want("tcp_bind_other_port", "EACCES");
        want("grandchild_tcp_connect", "EACCES");
    } else {
        assert!(
            required_abi() < 4,
            "{REQUIRE_ABI}={} but the network rules (ABI 4) are not active: {r}",
            required_abi()
        );
        eprintln!(
            "NOTICE: Landlock network rules unavailable (ABI < 4); skipping network assertions"
        );
    }
    if r["abstract_unix_socket"] == true {
        want("abstract_unix_connect", "EPERM");
        want("signal_parent", "EPERM");
    } else {
        assert!(
            required_abi() < 6,
            "{REQUIRE_ABI}={} but the scopes (ABI 6) are not active: {r}",
            required_abi()
        );
        eprintln!("NOTICE: Landlock scopes unavailable (ABI < 6); skipping scope assertions");
        want("abstract_unix_connect", "ok");
    }
}

/// REQUIREMENTS.md §22.9: the config directory's read rule. Covered by a root: all of it is
/// readable (the documented residual risk). Narrow: only its `projects/` and `sessions/`, bound
/// to the directories that existed at start — one created again is unreadable, and the registry
/// reader reports `Unreadable` (A4). Broad: all of it, and a `sessions/` that appears later.
fn the_config_dir_rule_is_covered_narrow_or_broad() {
    let s = setup();
    let want = |p: &HashMap<String, String>, k: &str, v: &str| {
        assert_eq!(p.get(k).map(String::as_str), Some(v), "probe {k}: {p:#?}");
    };

    let covered = s.layout.ro.join("claude-covered");
    config_dir(&covered, true);
    let p = run_config_child(&s, &covered, || recreate_sessions(&covered));
    if !enforced(&p) {
        return;
    }
    want(&p, "rule", "covered");
    assert_eq!(
        report(&p)["config_dir"],
        serde_json::json!({"rule": "covered", "root": s.layout.ro})
    );
    want(&p, "before_beside", "ok");
    want(&p, "after_list_sessions", "ok");
    want(&p, "registry_after", "Recognized");

    let narrow = s.layout.outside.join("claude-narrow");
    config_dir(&narrow, true);
    let p = run_config_child(&s, &narrow, || recreate_sessions(&narrow));
    want(&p, "rule", "narrow");
    assert_eq!(
        report(&p)["config_dir"],
        serde_json::json!({"rule": "narrow"})
    );
    want(&p, "before_beside", "EACCES");
    want(&p, "before_projects", "ok");
    want(&p, "before_sessions", "ok");
    want(&p, "before_list_sessions", "ok");
    want(&p, "after_beside", "EACCES");
    want(&p, "after_projects", "ok");
    want(&p, "after_list_sessions", "EACCES");
    want(&p, "after_sessions", "EACCES");
    want(&p, "registry_after", "Unreadable");

    let broad = s.layout.outside.join("claude-broad");
    config_dir(&broad, false);
    let p = run_config_child(&s, &broad, || {
        fs::create_dir(broad.join("sessions")).unwrap();
        fs::write(broad.join("sessions/1.json"), b"{}").unwrap();
    });
    want(&p, "rule", "broad");
    want(&p, "before_beside", "ok");
    want(&p, "before_list_sessions", "ENOENT");
    want(&p, "after_list_sessions", "ok");
    want(&p, "after_sessions", "ok");
    want(&p, "registry_after", "Recognized");
}

fn ephemeral_bind_is_allowed_only_when_port_zero_is_granted() {
    // The daemon with `--port 0` (tests) grants port 0; here we grant a fixed port and check that
    // an ephemeral bind is then denied, documenting why `--port 0` needs the explicit rule.
    let s = setup();
    let p = run_child("ephemeral", &s);
    if !enforced(&p) {
        return;
    }
    if report(&p)["network"] == "tcp_only" {
        assert_eq!(p["bind_ephemeral"], "EACCES");
    }
}

fn a_second_thread_at_apply_time_makes_the_report_claim_nothing() {
    let s = setup();
    let p = run_child("threaded", &s);
    let r = report(&p);
    assert_eq!(r["status"], "not_enforced", "{r}");
    assert_eq!(r["filesystem"], false);
    assert_eq!(r["network"], "none");
    assert!(r["threads_at_apply"].as_u64().unwrap() >= 2, "{r}");
}

/// M4 + the v0.1.0 fix pass: the seccomp socket filter (installed after Landlock, on every
/// thread) denies every new socket and socket pair, with no exception: the peer check's netlink
/// socket is opened before it and keeps working. It closes the two residuals Landlock leaves
/// open, including the datagram socket-pair route to path-based sockets (review M1, with a
/// control run), `io_uring` and the x32 entry points; the daemon-level write/connect probes are
/// denied by Landlock.
fn the_seccomp_filter_denies_every_new_socket_and_socket_pair() {
    let s = setup();
    let p = run_child("seccomp", &s);
    let want =
        |k: &str, v: &str| assert_eq!(p.get(k).map(String::as_str), Some(v), "probe {k}: {p:#?}");
    want("seccomp_applied", "ok");
    for k in [
        "socket_main",
        "socket_thread_created_before",
        "socket_thread_created_after",
    ] {
        want(k, sandbox::PROBE_EPERM);
    }
    want("unix_connect_by_path_outside", "EPERM");
    want("netlink_route", "EPERM");
    want("grandchild_udp", "EPERM");
    want("grandchild_unix_connect", "EPERM");
    // M1: before the filter the datagram left the sandbox (the control), after it nothing does.
    want("control_socketpair_send_before_filter", "ok");
    let mut buf = [0u8; 64];
    let n = s.datagram.recv(&mut buf).expect("the control datagram");
    assert_eq!(&buf[..n], b"ccwm-test-datagram");
    want("socketpair", "EPERM");
    want("socketpair_send", "EPERM");
    want("grandchild_socketpair_send", "EPERM");
    assert_eq!(
        s.datagram.recv(&mut buf).map_err(|e| e.kind()),
        Err(io::ErrorKind::WouldBlock),
        "a datagram left the sandbox after the filter"
    );
    if p.contains_key("python3") {
        assert!(
            std::env::var_os("CI").is_none(),
            "python3 is required in CI for the raw system call probes: {p:#?}"
        );
        eprintln!("NOTICE: python3 unavailable; skipping the io_uring and x32 assertions");
    } else {
        for k in [
            "io_uring_setup",
            "x32_socket",
            "x32_socketpair",
            "x32_io_uring_setup",
        ] {
            want(k, "EPERM");
            // The control shows the denial is the filter's (a kernel with io_uring disabled
            // answers EPERM on its own: then only the socket controls can tell).
            let control = p[&format!("control_{k}")].as_str();
            assert!(
                control != "EPERM" || k.contains("io_uring"),
                "control_{k} was already denied without the filter: {p:#?}"
            );
        }
    }
    want("exec_after_filter", "ok");
    want("netlink_sock_diag_new", "EPERM");
    want("netlink_sock_diag", "ok");
    if p.get("git").map(String::as_str) == Some("missing") {
        eprintln!("NOTICE: git is not installed; skipping the Git-under-seccomp assertion");
    } else {
        want("git_inspect_after_filter", "ok");
    }
    if !enforced(&p) {
        return;
    }
    want("daemon_write_outside", sandbox::PROBE_DENIED);
    want("daemon_write_readonly_root", sandbox::PROBE_DENIED);
    want("daemon_write_inside", sandbox::PROBE_ALLOWED);
    if report(&p)["network"] == "tcp_only" {
        want("daemon_connect", sandbox::PROBE_DENIED);
    }
    assert_eq!(
        fs::read_dir(&s.layout.outside).unwrap().count(),
        3,
        "nothing created outside (only the fixture file and the two sockets)"
    );
}

fn child_processes_do_not_inherit_session_ipc_variables() {
    // Safe: this harness-less test binary is single-threaded here.
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus");
    std::env::set_var("DBUS_EXTRA_THING", "x");
    std::env::set_var("SSH_AUTH_SOCK", "/nonexistent/agent");
    std::env::set_var("CCWM_KEEP_ME", "kept");
    // Set here, whatever the machine has: where it is unset (CI, a shell without a login
    // session) the check below would otherwise pass without the variable ever being dropped.
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    std::env::set_var("XDG_RUNTIME_DIR", "/nonexistent/runtime-dir");
    // Control: a plain child does inherit every one of them.
    let plain = std::process::Command::new("/usr/bin/env").output().unwrap();
    let plain = String::from_utf8_lossy(&plain.stdout);
    for set in [
        "DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus",
        "DBUS_EXTRA_THING=x",
        "SSH_AUTH_SOCK=/nonexistent/agent",
        "XDG_RUNTIME_DIR=/nonexistent/runtime-dir",
    ] {
        assert!(plain.lines().any(|l| l == set), "control: {set} not set");
    }
    let out = sandbox::child_command("/usr/bin/env").output().unwrap();
    let env = String::from_utf8_lossy(&out.stdout);
    for gone in [
        "DBUS_SESSION_BUS_ADDRESS=",
        "DBUS_EXTRA_THING=",
        "SSH_AUTH_SOCK=",
        "XDG_RUNTIME_DIR=",
    ] {
        assert!(
            !env.lines().any(|l| l.starts_with(gone)),
            "{gone} leaked:\n{env}"
        );
    }
    assert!(env.lines().any(|l| l == "CCWM_KEEP_ME=kept"));
    for k in [
        "DBUS_SESSION_BUS_ADDRESS",
        "DBUS_EXTRA_THING",
        "SSH_AUTH_SOCK",
        "CCWM_KEEP_ME",
    ] {
        std::env::remove_var(k);
    }
    match runtime_dir {
        Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
        None => std::env::remove_var("XDG_RUNTIME_DIR"),
    }
}

fn main() {
    if let Ok(mode) = std::env::var(ENV_MODE) {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if mode == "op" {
            child_op(&args);
        } else {
            child_main(&mode);
        }
        return;
    }
    let tests: [(&str, fn()); 6] = [
        (
            "the_config_dir_rule_is_covered_narrow_or_broad",
            the_config_dir_rule_is_covered_narrow_or_broad,
        ),
        (
            "landlock_confines_the_process_threads_and_children",
            landlock_confines_the_process_threads_and_children,
        ),
        (
            "ephemeral_bind_is_allowed_only_when_port_zero_is_granted",
            ephemeral_bind_is_allowed_only_when_port_zero_is_granted,
        ),
        (
            "a_second_thread_at_apply_time_makes_the_report_claim_nothing",
            a_second_thread_at_apply_time_makes_the_report_claim_nothing,
        ),
        (
            "the_seccomp_filter_denies_every_new_socket_and_socket_pair",
            the_seccomp_filter_denies_every_new_socket_and_socket_pair,
        ),
        (
            "child_processes_do_not_inherit_session_ipc_variables",
            child_processes_do_not_inherit_session_ipc_variables,
        ),
    ];
    // `cargo test -- <filter>` passes the filter; flags such as --nocapture are ignored here.
    let filter = std::env::args().skip(1).find(|a| !a.starts_with('-'));
    let mut failed = Vec::new();
    for (name, test) in tests {
        if filter.as_deref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        match catch_unwind(AssertUnwindSafe(test)) {
            Ok(()) => println!("test {name} ... ok"),
            Err(_) => {
                println!("test {name} ... FAILED");
                failed.push(name);
            }
        }
    }
    if failed.is_empty() {
        println!("test result: ok");
    } else {
        println!("test result: FAILED: {failed:?}");
        std::process::exit(1);
    }
}
