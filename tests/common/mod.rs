//! Shared test scaffolding: a real `Service` over a temp database with a fake clock.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{Request, Response};
use axum::Router;
use cc_workspace_manager::activity::Classifier;
use cc_workspace_manager::clock::FakeClock;
use cc_workspace_manager::config::ActivityConfig;
use cc_workspace_manager::db::reader::Reader;
use cc_workspace_manager::db::writer::{ProjectUpsert, Source, Writer};
use cc_workspace_manager::discovery::status::SharedStatus;
use cc_workspace_manager::events::Notifier;
use cc_workspace_manager::http;
use cc_workspace_manager::sandbox::SandboxReport;
use cc_workspace_manager::service::{Deps, Service};
use cc_workspace_manager::watch::SharedMonitor;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

pub mod claude;
pub mod daemon;

/// A temporary directory with mode 0700 regardless of the umask: ccwm refuses group-writable
/// ancestors that do not belong to the user's private group.
pub fn tempdir() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    t
}

/// Coverage is skipped because this machine lacks something: print the notice (CI copies every
/// `NOTICE:` line to the job summary) — except in CI (`CI` is set), where it is a failure: a
/// runner that silently lost a tool would otherwise pass with less tested (v0.1.0 review,
/// test-coverage gap 7).
pub fn skipped_coverage(what: &str) {
    assert!(
        std::env::var_os("CI").is_none(),
        "{what}: this coverage is required in CI"
    );
    eprintln!("NOTICE: {what}");
}

/// An executable script written so that it can be run at once (no `ETXTBSY`): see
/// [`cc_workspace_manager::synth::write_executable`].
pub fn write_executable(path: &Path, content: &str) {
    cc_workspace_manager::synth::write_executable(path, content).unwrap();
}

/// Send `request` on a connection the server is expected to **drop without answering**, and
/// return every byte that came back (the caller asserts that there is none).
///
/// The server closes a rejected connection on its own schedule, so the client cannot know
/// whether its request is still accepted: the write fails with `EPIPE`/`ECONNRESET` when the
/// server closed first, or it succeeds and the read then ends with EOF, or with `ECONNRESET`
/// when the server closed with the request unread. All of these are "dropped". Whatever the
/// write did, the connection is read to its end afterwards, so "nothing was sent back" is
/// checked in every case and never inferred from an error. Any other error panics, and so does
/// a connection that is still open after five seconds (it was not dropped).
pub async fn response_to_a_dropped_connection<S>(mut stream: S, request: &[u8]) -> Vec<u8>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use std::io::ErrorKind::{BrokenPipe, ConnectionReset};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if let Err(e) = stream.write_all(request).await {
        assert!(
            matches!(e.kind(), BrokenPipe | ConnectionReset),
            "writing to a connection that should be dropped: {e}"
        );
    }
    let mut received = Vec::new();
    let read = stream.read_to_end(&mut received);
    match tokio::time::timeout(std::time::Duration::from_secs(5), read).await {
        Ok(Ok(_)) => {}
        // Bytes read before the reset stay in `received`.
        Ok(Err(e)) => assert!(
            e.kind() == ConnectionReset,
            "reading from a connection that should be dropped: {e}"
        ),
        Err(_) => panic!("the connection was not closed: got {received:?} so far"),
    }
    received
}

/// An executable `<dir>/<name>.sh` that creates `<dir>/<name>.ran`, then runs `body`.
/// Returns `(script, sentinel)`.
pub fn sentinel_script(
    dir: &Path,
    name: &str,
    body: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let sentinel = dir.join(format!("{name}.ran"));
    let script = dir.join(format!("{name}.sh"));
    write_executable(
        &script,
        &format!("#!/bin/sh\ntouch '{}'\n{body}\n", sentinel.display()),
    );
    (script, sentinel)
}

/// How a promisor partial clone reaches a program when `status`/`log` lazily fetch a missing
/// object (M2 security review, H1). Each re-enables its transport in the repository's config.
#[derive(Clone, Copy, Debug)]
pub enum Promisor {
    /// `ext::` runs a command as the transport.
    Ext,
    /// `file://` runs `remote.<name>.uploadpack`.
    FileUploadPack,
    /// `ssh://` runs `core.sshCommand`.
    SshCommand,
}

pub const PROMISORS: [Promisor; 3] = [
    Promisor::Ext,
    Promisor::FileUploadPack,
    Promisor::SshCommand,
];

/// Make `r` (a repository with at least one commit) a promisor partial clone whose `HEAD` commit
/// object is missing and whose transport runs `helper` (which must not read stdin: Git would wait
/// for it). `git(args)` runs plain Git in `r` and panics on failure.
pub fn make_promisor(r: &Path, vector: Promisor, helper: &Path, git: &dyn Fn(&[&str]) -> String) {
    let h = helper.to_str().unwrap();
    let head = git(&["rev-parse", "HEAD"]);
    let head = head.trim();
    fs::remove_file(r.join(".git/objects").join(&head[..2]).join(&head[2..])).unwrap();
    git(&["config", "extensions.partialClone", "origin"]);
    git(&["config", "remote.origin.promisor", "true"]);
    let missing = r.join("no-such-remote");
    let (url, extra) = match vector {
        Promisor::Ext => (
            format!("ext::sh {h}"),
            [("protocol.ext.allow", "always"); 2],
        ),
        Promisor::FileUploadPack => (
            format!("file://{}", missing.display()),
            [
                ("remote.origin.uploadpack", h),
                ("protocol.file.allow", "always"),
            ],
        ),
        Promisor::SshCommand => (
            "ssh://git@example.invalid/x.git".to_string(),
            [("core.sshCommand", h), ("protocol.ssh.allow", "always")],
        ),
    };
    git(&["config", "remote.origin.url", &url]);
    for (k, v) in extra {
        git(&["config", k, v]);
    }
}

/// The home directory the test service assumes (seeded projects live below it).
pub const HOME: &str = "/home/u";

/// A port that is only used for Host/Origin/CSP arithmetic in oneshot tests.
pub const PORT: u16 = 18765;
pub const START: i64 = 1_800_000_000;

pub struct Env {
    pub service: Arc<Service>,
    pub clock: Arc<FakeClock>,
    pub writer: Arc<Writer>,
    pub router: Router,
    /// The database file (its WAL and SHM sit next to it).
    pub db: std::path::PathBuf,
    /// The configuration file `PUT /settings` writes.
    pub config_path: std::path::PathBuf,
    /// The activity indicator (v0.2); its `/proc` is the real one unless [`env_with_proc`].
    pub presence: Arc<cc_workspace_manager::presence::Presence>,
    /// Receives what the service publishes (when it is not consumed elsewhere).
    pub changes: Option<tokio::sync::mpsc::Receiver<cc_workspace_manager::events::Change>>,
    _dir: tempfile::TempDir,
}

pub async fn env() -> Env {
    env_with_sandbox(SandboxReport::disabled("test")).await
}

/// [`env`] with a given sandbox report (what the service status shows).
pub async fn env_with_sandbox(sandbox: SandboxReport) -> Env {
    build_env(
        sandbox,
        cc_workspace_manager::presence::proc::ProcFs::default(),
    )
    .await
}

/// [`env`] whose activity indicator reads a fake `/proc` tree at `proc_root` ([`FakeProc`]).
pub async fn env_with_proc(proc_root: &Path) -> Env {
    build_env(
        SandboxReport::disabled("test"),
        cc_workspace_manager::presence::proc::ProcFs::new(proc_root),
    )
    .await
}

async fn build_env(
    sandbox: SandboxReport,
    proc: cc_workspace_manager::presence::proc::ProcFs,
) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    // The folder's name is a canary: privacy mode must never send the configuration path.
    let config_path = dir.path().join("CANARY-CONFIG-DIR").join("config.toml");
    fs::create_dir(config_path.parent().unwrap()).unwrap();
    let clock = Arc::new(FakeClock::new(START));
    let writer = Arc::new(Writer::spawn(&db).unwrap());
    let reader = Reader::open(&db, 2).unwrap();
    let (notifier, changes) = Notifier::channel();
    let presence = Arc::new(cc_workspace_manager::presence::Presence::new(
        proc,
        nix::unistd::geteuid().as_raw(),
        std::process::id(),
        writer.clone(),
        clock.clone(),
        notifier.clone(),
    ));
    let service = Arc::new(Service::new(Deps {
        clock: clock.clone(),
        writer: writer.clone(),
        reader,
        discovery: SharedStatus::default(),
        sandbox,
        port: PORT,
        home: std::path::PathBuf::from(HOME),
        classifier: Classifier::new(jiff::tz::TimeZone::UTC, &ActivityConfig::default()),
        monitor: SharedMonitor::default(),
        notifier,
        tracker: None,
        config: cc_workspace_manager::config::Config::default(),
        config_path: Some(config_path.clone()),
        session_dir: std::path::PathBuf::from(HOME).join(".claude"),
        roots: vec![std::path::PathBuf::from(HOME)],
        claude: None,
        peer_lookup: "procfs",
        presence: presence.clone(),
    }));
    let router = http::router(service.clone());
    Env {
        service,
        clock,
        writer,
        router,
        config_path,
        db,
        presence,
        changes: Some(changes),
        _dir: dir,
    }
}

/// A fake `/proc` tree for the activity indicator's process walk (REQUIREMENTS.md §21.5).
pub struct FakeProc {
    pub dir: tempfile::TempDir,
}

impl FakeProc {
    pub const BOOT: &'static str = "1d2c3b4a-0000-4000-8000-00000000b007";

    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let boot = dir.path().join("sys/kernel/random");
        fs::create_dir_all(&boot).unwrap();
        fs::write(boot.join("boot_id"), format!("{}\n", Self::BOOT)).unwrap();
        Self { dir }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    /// A running process of this user: parent, start time and argv.
    pub fn process(&self, pid: u32, ppid: u32, start: u64, argv: &[&str]) {
        let uid = nix::unistd::geteuid().as_raw();
        let d = self.root().join(pid.to_string());
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("status"),
            format!("Name:\tx\nPPid:\t{ppid}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        )
        .unwrap();
        let middle = vec!["0"; 18].join(" ");
        fs::write(
            d.join("stat"),
            format!("{pid} (x) S {middle} {start} 0 0\n"),
        )
        .unwrap();
        let mut cmdline = Vec::new();
        for a in argv {
            cmdline.extend_from_slice(a.as_bytes());
            cmdline.push(0);
        }
        fs::write(d.join("cmdline"), cmdline).unwrap();
    }

    pub fn remove(&self, pid: u32) {
        fs::remove_dir_all(self.root().join(pid.to_string())).unwrap();
    }
}

impl Env {
    pub async fn seed(&self, names: &[&str]) {
        let batch = names
            .iter()
            .map(|n| ProjectUpsert {
                canonical_path: format!("{HOME}/{n}"),
                name: (*n).to_string(),
                source: Source::Marker,
                marker_hash: None,
            })
            .collect();
        self.writer.upsert_projects(batch, START).await.unwrap();
    }

    /// bootstrap -> exchange, the way the real flow does it.
    pub async fn login(&self) -> String {
        let b = self.service.auth_bootstrap().unwrap();
        self.service
            .auth_exchange(&b.bootstrap_token)
            .await
            .unwrap()
            .session_token
    }

    pub async fn send(&self, req: Request<Body>) -> Response<Body> {
        self.router.clone().oneshot(req).await.unwrap()
    }

    /// Every byte the database holds (main file, WAL, SHM), for "nothing was stored" checks.
    pub fn db_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for suffix in ["", "-wal", "-shm"] {
            let mut p = self.db.as_os_str().to_owned();
            p.push(suffix);
            if let Ok(b) = fs::read(&p) {
                out.extend(b);
            }
        }
        out
    }

    /// A request with correct Host and Origin, a JSON body and a bearer token.
    pub async fn send_json(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: &str,
    ) -> Response<Body> {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("origin", format!("http://127.0.0.1:{PORT}"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(req).await
    }

    /// GET with correct Host (no Origin), optional bearer token.
    pub async fn get(&self, path: &str, token: Option<&str>) -> Response<Body> {
        let mut b = Request::builder()
            .uri(path)
            .header("host", format!("127.0.0.1:{PORT}"));
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    /// POST with correct Host and Origin, JSON body, optional bearer token.
    pub async fn post(&self, path: &str, token: Option<&str>, body: &str) -> Response<Body> {
        let mut b = Request::builder()
            .method("POST")
            .uri(path)
            .header("host", format!("127.0.0.1:{PORT}"))
            .header("origin", format!("http://127.0.0.1:{PORT}"))
            .header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        self.send(b.body(Body::from(body.to_string())).unwrap())
            .await
    }
}

pub async fn json(resp: Response<Body>) -> (u16, serde_json::Value) {
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let v = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::Value::String(String::from_utf8_lossy(&bytes).into_owned())
    });
    (status, v)
}

pub fn code(v: &serde_json::Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("<none>")
}

/// Every entry's mode, mtime, ctime, size, inode and (for files) content: for "nothing was modified" checks.
pub fn snapshot(root: &Path) -> Vec<String> {
    snapshot_excluding(root, &[])
}

/// Like [`snapshot`], skipping the subtrees in `skip` (ccwm's own directories, which it writes).
pub fn snapshot_excluding(root: &Path, skip: &[std::path::PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        if skip.iter().any(|s| p.starts_with(s)) {
            continue;
        }
        let md = fs::symlink_metadata(&p).unwrap();
        out.push(format!(
            "{} mode={:o} mtime={}.{} ctime={} size={} ino={}",
            p.display(),
            md.mode(),
            md.mtime(),
            md.mtime_nsec(),
            md.ctime(),
            md.size(),
            md.ino()
        ));
        if md.is_dir() {
            stack.extend(fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
        } else if md.is_file() {
            out.push(format!("  content={:?}", fs::read(&p).unwrap()));
        }
    }
    out.sort();
    out
}

// ---- a minimal blocking WebSocket client (client crates are banned, even for tests) --------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Text(String),
    /// Close frame with its status code (`None` if it carried none).
    Close(Option<u16>),
    Other(u8),
}

pub struct WsClient {
    s: std::net::TcpStream,
}

impl WsClient {
    /// Upgrade `GET /api/v1/ws` on `addr` (Host is `127.0.0.1:<host_port>`). `Err((status, head))`
    /// if the server did not switch protocols.
    pub fn connect(
        addr: std::net::SocketAddr,
        host_port: u16,
        origin: Option<&str>,
    ) -> Result<Self, (u16, String)> {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(addr).map_err(|e| (0, e.to_string()))?;
        s.set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .unwrap();
        let mut req = format!(
            "GET /api/v1/ws HTTP/1.1\r\nHost: 127.0.0.1:{host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"
        );
        if let Some(o) = origin {
            req.push_str(&format!("Origin: {o}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes())
            .map_err(|e| (0, e.to_string()))?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match s.read(&mut b) {
                Ok(1) => head.push(b[0]),
                _ => break,
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        if status != 101 {
            return Err((status, head));
        }
        Ok(Self { s })
    }

    /// Send a masked text frame (clients must mask).
    pub fn send_text(&mut self, text: &str) {
        use std::io::Write;
        let payload = text.as_bytes();
        let mut f = vec![0x81u8];
        match payload.len() {
            n if n < 126 => f.push(0x80 | u8::try_from(n).unwrap()),
            n => {
                f.push(0x80 | 126);
                f.extend_from_slice(&u16::try_from(n).unwrap().to_be_bytes());
            }
        }
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        let _ = self.s.write_all(&f);
    }

    /// The next frame, or `None` if the connection ended or nothing arrived within `timeout`.
    pub fn recv(&mut self, timeout: std::time::Duration) -> Option<Frame> {
        use std::io::Read;
        self.s.set_read_timeout(Some(timeout)).unwrap();
        let mut h = [0u8; 2];
        self.s.read_exact(&mut h).ok()?;
        let opcode = h[0] & 0x0f;
        let mut len = u64::from(h[1] & 0x7f);
        if len == 126 {
            let mut b = [0u8; 2];
            self.s.read_exact(&mut b).ok()?;
            len = u64::from(u16::from_be_bytes(b));
        } else if len == 127 {
            let mut b = [0u8; 8];
            self.s.read_exact(&mut b).ok()?;
            len = u64::from_be_bytes(b);
        }
        let mut payload = vec![0u8; usize::try_from(len).ok()?];
        self.s.read_exact(&mut payload).ok()?;
        Some(match opcode {
            1 => Frame::Text(String::from_utf8_lossy(&payload).into_owned()),
            8 => Frame::Close(
                (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]])),
            ),
            o => Frame::Other(o),
        })
    }

    /// Next text frame parsed as JSON, skipping nothing; panics on anything else.
    pub fn recv_json(&mut self, timeout: std::time::Duration) -> serde_json::Value {
        match self.recv(timeout) {
            Some(Frame::Text(t)) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected a text frame, got {other:?}"),
        }
    }
}
