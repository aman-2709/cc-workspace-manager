//! Claude Code's session registry (REQUIREMENTS.md §22.2–§22.3; ARCHITECTURE.md §16): the file
//! each running Claude Code process keeps at `<config dir>/sessions/<pid>.json` with its own
//! current state. This is the **only** module that knows that format.
//!
//! **Untrusted input, bounded.** The directory is opened by descriptor, never through a symlink.
//! Only entries named `<pid>.json` (a pid between 1 and [`MAX_PID`], no leading zero) are files of
//! the registry; **every other entry is counted and never opened** — Claude Code keeps other
//! entries there, its own markers among them. A file is read only if it is a regular file owned
//! by the user (its mode is not checked), at most [`MAX_FILE_BYTES`]; at most [`MAX_FILES`] files
//! per pass. Unchanged files (identity, size, modification and change times, from an `fstatat`
//! that opens nothing) are not read again.
//!
//! **Allowlist.** Only `pid`, `sessionId`, `cwd`, `startedAt`, `procStart`, `kind`, `entrypoint`,
//! `status` and `waitingFor` are declared. Names (`name`), paths (`logPath`,
//! `messagingSocketPath`), identifiers (`bridgeSessionId`, `hostSessionId`, `jobId`), `tmux`,
//! `peerFeatures`, `pidDomain` and anything added later are skipped by serde without being
//! decoded. A declared field of an unexpected JSON type is absent.
//!
//! **Unknown values** of `status` or `waitingFor` are kept as `Other` and counted: the indicator
//! shows such a process as "Session open" and never guesses (§22.3).

use super::hook::MAX_PID;
use super::record::{lenient_decimal, lenient_f64, lenient_string, lenient_u64, ObjectOnly};
use super::resume::is_lower_uuid;
use crate::discovery::dirfd::{DirHandle, Kind as EntryKind, OpenError, Stamp};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The registry's directory below Claude Code's config directory.
pub const DIR: &str = "sessions";
/// A larger file is not read (`too_large`).
pub const MAX_FILE_BYTES: u64 = 64 * 1024;
/// At most this many `<pid>.json` files are read per pass; the rest are counted (`limit`).
pub const MAX_FILES: usize = 512;
/// The longest cwd accepted, as for a cwd recorded in a session file (§7.3).
pub const MAX_CWD_BYTES: usize = 4096;
/// A `startedAt` later than now by more than this (milliseconds) is refused (`bad_start`).
pub const MAX_START_AHEAD_MS: f64 = 5_000.0;

/// `status`: what the process says it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Busy,
    Idle,
    Waiting,
    /// A background shell runs after the turn ended.
    Shell,
    /// A value this version of ccwm does not know (counted, never guessed).
    Other,
}

impl Status {
    fn parse(s: &str) -> Self {
        match s {
            "busy" => Self::Busy,
            "idle" => Self::Idle,
            "waiting" => Self::Waiting,
            "shell" => Self::Shell,
            _ => Self::Other,
        }
    }
}

/// `waitingFor`: what a `waiting` process waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingFor {
    PermissionPrompt,
    InputNeeded,
    /// Mapped, not seen in step 0 (untested).
    DialogOpen,
    /// Mapped, not seen in step 0 (untested).
    WorkerRequest,
    /// Mapped, not seen in step 0 (untested).
    SandboxRequest,
    Other,
}

impl WaitingFor {
    fn parse(s: &str) -> Self {
        match s {
            "permission prompt" => Self::PermissionPrompt,
            "input needed" => Self::InputNeeded,
            "dialog open" => Self::DialogOpen,
            "worker request" => Self::WorkerRequest,
            "sandbox request" => Self::SandboxRequest,
            _ => Self::Other,
        }
    }
}

/// `status` and `waitingFor` as this version understands them: `waitingFor` only of a `waiting`
/// process. Shared by the registry and `claude agents --json` (`claude::agents`).
pub(crate) fn state_of(
    status: Option<&str>,
    waiting_for: Option<&str>,
) -> (Option<Status>, Option<WaitingFor>) {
    let status = status.map(Status::parse);
    let waiting_for = (status == Some(Status::Waiting))
        .then(|| waiting_for.map(WaitingFor::parse))
        .flatten();
    (status, waiting_for)
}

/// What `ccwm doctor --cross-check` compares of one registered process (REQUIREMENTS.md §22.8):
/// its pid, session id and state — never its cwd. A value this version does not know compares
/// as `other`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    pub pid: u32,
    pub session_id: String,
    pub status: Option<Status>,
    pub waiting_for: Option<WaitingFor>,
}

impl From<&Entry> for Observed {
    fn from(e: &Entry) -> Self {
        Self {
            pid: e.pid,
            session_id: e.session_id.clone(),
            status: e.status,
            waiting_for: e.waiting_for,
        }
    }
}

/// `kind`: an interactive session or a background one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Interactive,
    Bg,
    Other,
}

/// One valid file of the registry. Its `Debug` leaves the cwd out (it is never logged).
#[derive(Clone, PartialEq)]
pub struct Entry {
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    /// `startedAt`, milliseconds since the epoch (the wall clock of the writing process).
    pub started_at_ms: f64,
    /// `procStart` when it is a decimal number: the process's start time in clock ticks since boot
    /// (field 22 of `/proc/<pid>/stat`, REQUIREMENTS.md §22.4).
    pub proc_start: Option<u64>,
    pub kind: Kind,
    /// `entrypoint` is `sdk-cli`: a non-interactive run (§22.4).
    pub sdk_entrypoint: bool,
    /// `None`: the file has no `status` yet (just registered).
    pub status: Option<Status>,
    /// Only kept when `status` is `waiting`.
    pub waiting_for: Option<WaitingFor>,
    /// The version of the file this was parsed from (device, inode, size, modification and change
    /// times, owner): equal from one pass to the next while the file is unchanged.
    pub file: Stamp,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("pid", &self.pid)
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .field("sdk_entrypoint", &self.sdk_entrypoint)
            .field("status", &self.status)
            .field("waiting_for", &self.waiting_for)
            .finish_non_exhaustive()
    }
}

impl Entry {
    /// A value this version does not know: an unknown `status`, or `waiting` with an unknown or
    /// missing `waitingFor`.
    pub fn has_unknown_value(&self) -> bool {
        match self.status {
            Some(Status::Other) => true,
            Some(Status::Waiting) => matches!(self.waiting_for, None | Some(WaitingFor::Other)),
            _ => false,
        }
    }
}

/// Why a `<pid>.json` file was not used (counted by reason).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reject {
    /// A symlink, a directory, a FIFO or a device.
    NotRegular,
    OtherOwner,
    TooLarge,
    Unreadable,
    /// Not one JSON object, or a declared field that is not valid (e.g. invalid UTF-8).
    Malformed,
    /// `pid` missing or not the file's name.
    PidMismatch,
    BadSessionId,
    BadCwd,
    /// `startedAt` missing, not positive, or in the future.
    BadStart,
    /// Past [`MAX_FILES`] in one pass.
    Limit,
}

impl Reject {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRegular => "not_regular",
            Self::OtherOwner => "other_owner",
            Self::TooLarge => "too_large",
            Self::Unreadable => "unreadable",
            Self::Malformed => "malformed",
            Self::PidMismatch => "pid_mismatch",
            Self::BadSessionId => "bad_session_id",
            Self::BadCwd => "bad_cwd",
            Self::BadStart => "bad_start",
            Self::Limit => "limit",
        }
    }
}

/// The registry directory itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirState {
    /// Listed (whatever its files hold).
    Recognized,
    /// No such directory: no Claude Code session has registered yet, or Claude Code is older.
    Absent,
    /// It exists but cannot be listed (e.g. a directory created again after ccwm's sandbox was
    /// applied: REQUIREMENTS.md §22.9) — never followed through a symlink either.
    Unreadable,
}

/// The result of one pass over the directory.
#[derive(Debug, Clone, PartialEq)]
pub struct Pass {
    pub state: DirState,
    pub entries: Vec<Entry>,
    pub rejected: BTreeMap<Reject, u32>,
    /// Valid files with a value this version does not know (also in `entries`).
    pub unknown_values: u32,
    /// Entries that are not `<pid>.json` (never opened).
    pub other_entries: u32,
    /// `<pid>.json` entries seen.
    pub files: u32,
    /// Files opened and parsed in this pass (the others were unchanged).
    pub read: u32,
}

impl Pass {
    fn empty(state: DirState) -> Self {
        Self {
            state,
            entries: Vec::new(),
            rejected: BTreeMap::new(),
            unknown_values: 0,
            other_entries: 0,
            files: 0,
            read: 0,
        }
    }

    fn reject(&mut self, r: Reject) {
        *self.rejected.entry(r).or_default() += 1;
    }
}

/// The allowlisted fields of a registry file.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Record {
    #[serde(deserialize_with = "lenient_u64")]
    pid: Option<u64>,
    #[serde(deserialize_with = "lenient_string")]
    session_id: Option<String>,
    #[serde(deserialize_with = "lenient_string")]
    cwd: Option<String>,
    #[serde(deserialize_with = "lenient_f64")]
    started_at: Option<f64>,
    #[serde(deserialize_with = "lenient_decimal")]
    proc_start: Option<u64>,
    #[serde(deserialize_with = "lenient_string")]
    kind: Option<String>,
    #[serde(deserialize_with = "lenient_string")]
    entrypoint: Option<String>,
    #[serde(deserialize_with = "lenient_string")]
    status: Option<String>,
    #[serde(deserialize_with = "lenient_string")]
    waiting_for: Option<String>,
}

/// Parse one file's bytes: exactly one JSON object (whitespace around it allowed).
fn parse_record(bytes: &[u8]) -> Result<Record, Reject> {
    serde_json::from_slice::<ObjectOnly<Record>>(bytes)
        .map(|o| o.0)
        .map_err(|_| Reject::Malformed)
}

/// Check a parsed record against its file's pid and the time now (ms since the epoch); `file` is
/// the stamp of the version it was parsed from.
fn validate(r: &Record, file: Stamp, file_pid: u32, now_ms: f64) -> Result<Entry, Reject> {
    if r.pid != Some(u64::from(file_pid)) {
        return Err(Reject::PidMismatch);
    }
    let session_id = r
        .session_id
        .as_deref()
        .filter(|s| is_lower_uuid(s))
        .ok_or(Reject::BadSessionId)?;
    let cwd = r
        .cwd
        .as_deref()
        .filter(|c| c.starts_with('/') && c.len() <= MAX_CWD_BYTES && !c.contains('\0'))
        .ok_or(Reject::BadCwd)?;
    let started_at_ms = r
        .started_at
        .filter(|t| *t > 0.0 && *t <= now_ms + MAX_START_AHEAD_MS)
        .ok_or(Reject::BadStart)?;
    let (status, waiting_for) = state_of(r.status.as_deref(), r.waiting_for.as_deref());
    Ok(Entry {
        pid: file_pid,
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        started_at_ms,
        proc_start: r.proc_start,
        kind: match r.kind.as_deref() {
            Some("interactive") => Kind::Interactive,
            Some("bg") => Kind::Bg,
            _ => Kind::Other,
        },
        sdk_entrypoint: r.entrypoint.as_deref() == Some("sdk-cli"),
        status,
        waiting_for,
        file,
    })
}

/// The pid a registry file name stands for: `<pid>.json`, no leading zero, 1..=[`MAX_PID`].
pub fn pid_of(name: &OsStr) -> Option<u32> {
    let stem = name.to_str()?.strip_suffix(".json")?;
    let digits = !stem.is_empty()
        && stem.len() <= 10
        && !stem.starts_with('0')
        && stem.bytes().all(|b| b.is_ascii_digit());
    let pid: u32 = if digits {
        stem.parse().ok()?
    } else {
        return None;
    };
    (pid <= MAX_PID).then_some(pid)
}

/// Reads the registry, keeping what it parsed of each file until the file changes.
pub struct Reader {
    dir: PathBuf,
    uid: u32,
    cache: HashMap<OsString, (Stamp, Result<Record, Reject>)>,
}

impl Reader {
    /// `config_dir` is Claude Code's config directory; `uid` the user whose files are read.
    pub fn new(config_dir: &Path, uid: u32) -> Self {
        Self {
            dir: config_dir.join(DIR),
            uid,
            cache: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// One pass over the directory at `now_ms` (milliseconds since the epoch).
    pub fn pass(&mut self, now_ms: f64) -> Pass {
        let mut dir = match DirHandle::open_root(&self.dir) {
            Ok(d) => d,
            Err(OpenError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                self.cache.clear();
                return Pass::empty(DirState::Absent);
            }
            Err(_) => {
                self.cache.clear();
                return Pass::empty(DirState::Unreadable);
            }
        };
        let mut pass = Pass::empty(DirState::Recognized);
        let (entries, errors) = dir.entries();
        for _ in errors {
            pass.reject(Reject::Unreadable);
        }
        // In pid order: directory order is not sorted (ext4 hash order), and the limit and the
        // log must not depend on it.
        let mut files: Vec<(u32, crate::discovery::dirfd::Entry)> = Vec::new();
        for entry in entries {
            match pid_of(&entry.name) {
                Some(pid) => files.push((pid, entry)),
                None => pass.other_entries += 1,
            }
        }
        files.sort_by_key(|(pid, _)| *pid);
        let mut seen: Vec<OsString> = Vec::new();
        for (pid, entry) in files {
            pass.files += 1;
            if pass.files as usize > MAX_FILES {
                pass.reject(Reject::Limit);
                continue;
            }
            if entry.kind != EntryKind::File {
                pass.reject(Reject::NotRegular);
                continue;
            }
            seen.push(entry.name.clone());
            let (stamp, record) = match self.record(&dir, &entry.name, &mut pass) {
                Ok(r) => r,
                Err(reject) => {
                    pass.reject(reject);
                    continue;
                }
            };
            match validate(record, stamp, pid, now_ms) {
                Ok(e) => {
                    if e.has_unknown_value() {
                        pass.unknown_values += 1;
                    }
                    pass.entries.push(e);
                }
                Err(reject) => pass.reject(reject),
            }
        }
        self.cache.retain(|name, _| seen.contains(name));
        pass
    }

    /// The parsed record of `name` and the stamp of the version it was parsed from, from the
    /// cache while the file is unchanged.
    fn record(
        &mut self,
        dir: &DirHandle,
        name: &OsStr,
        pass: &mut Pass,
    ) -> Result<(Stamp, &Record), Reject> {
        let stamp = dir.stamp(name).map_err(|_| Reject::Unreadable)?;
        check_stamp(&stamp, self.uid)?;
        let fresh = self.cache.get(name).is_some_and(|(s, _)| *s == stamp);
        if !fresh {
            pass.read += 1;
            let read = read_file(dir, name, self.uid);
            self.cache
                .insert(name.to_os_string(), (read.0.unwrap_or(stamp), read.1));
        }
        let (stamp, parsed) = &self.cache[name];
        match parsed {
            Ok(r) => Ok((*stamp, r)),
            Err(e) => Err(*e),
        }
    }
}

fn check_stamp(stamp: &Stamp, uid: u32) -> Result<(), Reject> {
    if !stamp.regular {
        Err(Reject::NotRegular)
    } else if stamp.uid != uid {
        Err(Reject::OtherOwner)
    } else if stamp.size > MAX_FILE_BYTES {
        Err(Reject::TooLarge)
    } else {
        Ok(())
    }
}

/// Open and parse `name` (never through a symlink). Returns the open file's own stamp (the cache
/// key: what was read) and the result.
fn read_file(dir: &DirHandle, name: &OsStr, uid: u32) -> (Option<Stamp>, Result<Record, Reject>) {
    let Some(file) = dir.open_regular(name) else {
        return (None, Err(Reject::NotRegular));
    };
    let Ok(stamp) = Stamp::of_file(&file) else {
        return (None, Err(Reject::Unreadable));
    };
    if let Err(r) = check_stamp(&stamp, uid) {
        return (Some(stamp), Err(r));
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return (Some(stamp), Err(Reject::Unreadable));
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return (Some(stamp), Err(Reject::TooLarge));
    }
    (Some(stamp), parse_record(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SID: &str = "3f1c2b4a-5d6e-4f70-8a91-b2c3d4e5f607";
    const NOW: f64 = 1_800_000_000_000.0;

    fn me() -> u32 {
        nix::unistd::geteuid().as_raw()
    }

    /// A valid record as written text, `extra` (`,"key":value,…`) appended as is: only for keys
    /// the base has not (serde refuses duplicate fields).
    fn record_raw(pid: u32, extra: &str) -> String {
        format!(
            r#"{{"pid":{pid},"sessionId":"{SID}","cwd":"/home/synthetic/project","startedAt":1799999990000,"procStart":"123456","kind":"interactive","entrypoint":"cli"{extra}}}"#
        )
    }

    /// A valid record with the fields of `extra` (`,"key":value,…`) added or replacing the base's.
    fn record(pid: u32, extra: &str) -> String {
        let mut base: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&record_raw(pid, "")).unwrap();
        let over: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&format!("{{{}}}", extra.trim_start_matches(','))).unwrap();
        base.extend(over);
        serde_json::Value::Object(base).to_string()
    }

    /// A config dir whose `sessions/` holds `files` (name, content).
    fn config(files: &[(&str, &str)]) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let s = t.path().join(DIR);
        fs::create_dir(&s).unwrap();
        for (name, body) in files {
            fs::write(s.join(name), body).unwrap();
        }
        t
    }

    fn pass_of(t: &tempfile::TempDir) -> Pass {
        Reader::new(t.path(), me()).pass(NOW)
    }

    fn rejected(p: &Pass, r: Reject) -> u32 {
        p.rejected.get(&r).copied().unwrap_or(0)
    }

    #[test]
    fn file_names_are_pids_without_leading_zeros() {
        for (name, pid) in [
            ("1.json", Some(1)),
            ("4242.json", Some(4242)),
            ("4194304.json", Some(4_194_304)),
            ("4194305.json", None),
            ("0.json", None),
            ("0123.json", None),
            (".json", None),
            ("123.json.tmp", None),
            ("123.JSON", None),
            ("12a.json", None),
            ("99999999999.json", None),
            (".marker", None),
            ("SYNTHETIC-NAME-CANARY", None),
        ] {
            assert_eq!(pid_of(OsStr::new(name)), pid, "{name}");
        }
    }

    #[test]
    fn a_valid_file_gives_its_entry_and_the_states_map() {
        for (extra, status, waiting) in [
            ("", None, None),
            (r#","status":"busy""#, Some(Status::Busy), None),
            (r#","status":"idle""#, Some(Status::Idle), None),
            (r#","status":"shell""#, Some(Status::Shell), None),
            (
                r#","status":"waiting","waitingFor":"permission prompt""#,
                Some(Status::Waiting),
                Some(WaitingFor::PermissionPrompt),
            ),
            (
                r#","status":"waiting","waitingFor":"input needed""#,
                Some(Status::Waiting),
                Some(WaitingFor::InputNeeded),
            ),
            (
                r#","status":"waiting","waitingFor":"dialog open""#,
                Some(Status::Waiting),
                Some(WaitingFor::DialogOpen),
            ),
            (
                r#","status":"waiting","waitingFor":"worker request""#,
                Some(Status::Waiting),
                Some(WaitingFor::WorkerRequest),
            ),
            (
                r#","status":"waiting","waitingFor":"sandbox request""#,
                Some(Status::Waiting),
                Some(WaitingFor::SandboxRequest),
            ),
            // waitingFor is only kept with `waiting`.
            (
                r#","status":"busy","waitingFor":"permission prompt""#,
                Some(Status::Busy),
                None,
            ),
        ] {
            let t = config(&[("4242.json", &record(4242, extra))]);
            let p = pass_of(&t);
            assert_eq!(p.state, DirState::Recognized);
            assert_eq!(p.entries.len(), 1, "{extra}: {p:?}");
            let e = &p.entries[0];
            assert_eq!((e.status, e.waiting_for), (status, waiting), "{extra}");
            assert_eq!(e.pid, 4242);
            assert_eq!(e.session_id, SID);
            assert_eq!(e.cwd, "/home/synthetic/project");
            assert_eq!(e.proc_start, Some(123_456));
            assert_eq!(e.kind, Kind::Interactive);
            assert!(!e.sdk_entrypoint);
            assert_eq!(p.unknown_values, 0, "{extra}");
        }
    }

    #[test]
    fn unknown_values_are_kept_as_other_and_counted() {
        for extra in [
            r#","status":"thinking""#,
            r#","status":"waiting","waitingFor":"a brand new reason""#,
            r#","status":"waiting""#,
        ] {
            let t = config(&[("4242.json", &record(4242, extra))]);
            let p = pass_of(&t);
            assert_eq!(p.entries.len(), 1, "{extra}");
            assert!(p.entries[0].has_unknown_value(), "{extra}");
            assert_eq!(p.unknown_values, 1, "{extra}");
        }
    }

    #[test]
    fn kind_entrypoint_and_proc_start_forms() {
        let cases = [
            (
                r#","kind":"bg","jobId":"x""#,
                Kind::Bg,
                false,
                Some(123_456),
            ),
            (
                r#","entrypoint":"sdk-cli""#,
                Kind::Interactive,
                true,
                Some(123_456),
            ),
            (
                r#","kind":"daemon-worker""#,
                Kind::Other,
                false,
                Some(123_456),
            ),
            (r#","procStart":4242"#, Kind::Interactive, false, Some(4242)),
            (r#","procStart":"12x""#, Kind::Interactive, false, None),
            (r#","procStart":"""#, Kind::Interactive, false, None),
            (r#","procStart":-5"#, Kind::Interactive, false, None),
            (r#","procStart":1.5"#, Kind::Interactive, false, None),
            (r#","procStart":null"#, Kind::Interactive, false, None),
        ];
        for (extra, kind, sdk, proc_start) in cases {
            let body = record(4242, extra);
            let t = config(&[("4242.json", &body)]);
            let p = pass_of(&t);
            assert_eq!(p.entries.len(), 1, "{extra}: {p:?}");
            let e = &p.entries[0];
            assert_eq!(
                (e.kind, e.sdk_entrypoint, e.proc_start),
                (kind, sdk, proc_start),
                "{extra}"
            );
        }
    }

    #[test]
    fn validation_rejects_by_reason() {
        let base = |sid: &str, cwd: &str, start: &str| {
            format!(
                r#"{{"pid":4242,"sessionId":"{sid}","cwd":"{cwd}","startedAt":{start},"status":"idle"}}"#
            )
        };
        let long = format!("/{}", "a".repeat(MAX_CWD_BYTES));
        let cases: Vec<(String, Reject)> = vec![
            (record(4243, ""), Reject::PidMismatch),
            (
                r#"{"sessionId":"3f1c2b4a-5d6e-4f70-8a91-b2c3d4e5f607","cwd":"/x","startedAt":1}"#
                    .into(),
                Reject::PidMismatch,
            ),
            (r#"{"pid":"4242"}"#.into(), Reject::PidMismatch),
            (base(&SID.to_uppercase(), "/x", "1"), Reject::BadSessionId),
            (base("not-a-uuid", "/x", "1"), Reject::BadSessionId),
            (base(SID, "relative/x", "1"), Reject::BadCwd),
            (base(SID, "/x\\u0000y", "1"), Reject::BadCwd),
            (base(SID, &long, "1"), Reject::BadCwd),
            (base(SID, "/x", "0"), Reject::BadStart),
            (base(SID, "/x", "-1"), Reject::BadStart),
            (base(SID, "/x", "\"1799999990000\""), Reject::BadStart),
            (
                base(SID, "/x", &format!("{}", NOW + 6_000.0)),
                Reject::BadStart,
            ),
            ("[4242]".into(), Reject::Malformed),
            ("".into(), Reject::Malformed),
            ("{\"pid\":4242".into(), Reject::Malformed),
            (format!("{} trailing", record(4242, "")), Reject::Malformed),
        ];
        for (body, reason) in cases {
            let t = config(&[("4242.json", &body)]);
            let p = pass_of(&t);
            assert!(p.entries.is_empty(), "{body}");
            assert_eq!(rejected(&p, reason), 1, "{body}: {p:?}");
        }
        // A start up to 5 s ahead is accepted (clocks of two processes).
        let t = config(&[("4242.json", &base(SID, "/x", &format!("{}", NOW + 4_000.0)))]);
        assert_eq!(pass_of(&t).entries.len(), 1);
    }

    #[test]
    fn skipped_fields_stay_undecoded_even_with_invalid_utf8() {
        const RAW: &[u8] = b"\xff\xfe\xc3(";
        let mut body = Vec::new();
        body.extend_from_slice(b"{\"name\":\"");
        body.extend_from_slice(RAW);
        body.extend_from_slice(b"\",\"logPath\":\"/");
        body.extend_from_slice(RAW);
        body.extend_from_slice(b"\",\"bridgeSessionId\":\"");
        body.extend_from_slice(RAW);
        body.extend_from_slice(b"\",\"tmux\":{\"pane\":\"");
        body.extend_from_slice(RAW);
        body.extend_from_slice(b"\"},");
        body.extend_from_slice(&record(4242, r#","status":"idle""#).as_bytes()[1..]);
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(DIR)).unwrap();
        fs::write(t.path().join(DIR).join("4242.json"), &body).unwrap();
        let p = Reader::new(t.path(), me()).pass(NOW);
        assert_eq!(p.entries.len(), 1, "{p:?}");
        // The same bytes in a declared field make the file malformed.
        let bad = record(4242, "").replace("/home/synthetic/project", "/home/\u{1}");
        let mut bytes = bad.into_bytes();
        let at = bytes.iter().position(|b| *b == 1).unwrap();
        bytes.splice(at..=at, RAW.iter().copied());
        fs::write(t.path().join(DIR).join("4242.json"), &bytes).unwrap();
        let p = Reader::new(t.path(), me()).pass(NOW);
        assert_eq!(rejected(&p, Reject::Malformed), 1, "{p:?}");
    }

    #[test]
    fn deep_nesting_in_a_skipped_field_costs_no_stack() {
        let deep = format!("{}{}", "[".repeat(1_000_000), "]".repeat(1_000_000));
        let body = record_raw(4242, &format!(r#","peerFeatures":{deep}"#));
        assert!(
            body.len() as u64 > MAX_FILE_BYTES,
            "too large to be read at all"
        );
        let t = config(&[("4242.json", &body)]);
        assert_eq!(rejected(&pass_of(&t), Reject::TooLarge), 1);
        // Within the size limit, nesting deeper than serde_json's recursion limit is skipped.
        let deep = format!("{}{}", "[".repeat(20_000), "]".repeat(20_000));
        let t = config(&[(
            "4242.json",
            &record_raw(4242, &format!(r#","peerFeatures":{deep}"#)),
        )]);
        assert_eq!(pass_of(&t).entries.len(), 1);
    }

    #[test]
    fn size_owner_and_file_type_are_checked_before_reading() {
        let big = format!(
            "{}{}",
            record_raw(4242, r#","name":""#).trim_end_matches('}'),
            "x".repeat(MAX_FILE_BYTES as usize) + "\"}"
        );
        let t = config(&[("4242.json", &big)]);
        let p = pass_of(&t);
        assert_eq!(rejected(&p, Reject::TooLarge), 1);
        assert_eq!(p.read, 0, "a too large file is never opened");

        let t = config(&[("4242.json", &record(4242, ""))]);
        let p = Reader::new(t.path(), me() + 1).pass(NOW);
        assert_eq!(rejected(&p, Reject::OtherOwner), 1);
        assert_eq!(p.read, 0, "another user's file is never opened");

        let t = config(&[]);
        let s = t.path().join(DIR);
        fs::write(t.path().join("target.json"), record(4242, "")).unwrap();
        std::os::unix::fs::symlink(t.path().join("target.json"), s.join("4242.json")).unwrap();
        fs::create_dir(s.join("4243.json")).unwrap();
        nix::unistd::mkfifo(&s.join("4244.json"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let p = pass_of(&t);
        assert_eq!(rejected(&p, Reject::NotRegular), 3, "{p:?}");
        assert!(p.entries.is_empty());
        assert_eq!(p.read, 0);
    }

    #[test]
    fn other_entries_are_counted_never_opened() {
        let t = config(&[
            (".marker", "x"),
            ("SYNTHETIC-NAME-CANARY", "x"),
            ("123.json.tmp", "x"),
            ("0.json", "x"),
            ("4242.json", &record(4242, "")),
        ]);
        let p = pass_of(&t);
        assert_eq!(p.other_entries, 4);
        assert_eq!(p.files, 1);
        assert_eq!(p.read, 1, "only the pid file was opened");
        assert!(p.rejected.is_empty(), "{p:?}");
    }

    #[test]
    fn at_most_512_files_are_read_per_pass() {
        let t = config(&[]);
        let s = t.path().join(DIR);
        for pid in 1..=513u32 {
            fs::write(s.join(format!("{pid}.json")), record(pid, "")).unwrap();
        }
        let p = pass_of(&t);
        assert_eq!(p.files, 513);
        assert_eq!(p.entries.len(), 512);
        assert_eq!(rejected(&p, Reject::Limit), 1);
    }

    #[test]
    fn a_missing_or_unreadable_directory_is_not_an_empty_one() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(pass_of(&t).state, DirState::Absent);
        fs::create_dir(t.path().join(DIR)).unwrap();
        assert_eq!(pass_of(&t).state, DirState::Recognized);
        assert!(pass_of(&t).entries.is_empty());
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(t.path().join(DIR), fs::Permissions::from_mode(0o000)).unwrap();
        let p = pass_of(&t);
        fs::set_permissions(t.path().join(DIR), fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(p.state, DirState::Unreadable);
        // A symlink in the directory's place is never followed.
        let u = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(t.path().join(DIR), u.path().join(DIR)).unwrap();
        assert_eq!(pass_of(&u).state, DirState::Unreadable);
    }

    #[test]
    fn unchanged_files_are_not_read_again_and_a_rewrite_is() {
        let t = config(&[("4242.json", &record(4242, r#","status":"idle""#))]);
        let mut r = Reader::new(t.path(), me());
        let p = r.pass(NOW);
        assert_eq!((p.read, p.entries[0].status), (1, Some(Status::Idle)));
        let first = p.entries[0].file;
        let p = r.pass(NOW);
        assert_eq!(p.read, 0, "unchanged: not read");
        assert_eq!(p.entries[0].status, Some(Status::Idle));
        assert_eq!(p.entries[0].file, first, "unchanged: the same stamp");
        // Claude Code writes a new file each time (rename): a new identity, and a new stamp
        // even when the content is the same.
        let staged = t.path().join("staged");
        fs::write(&staged, record(4242, r#","status":"idle""#)).unwrap();
        fs::rename(&staged, t.path().join(DIR).join("4242.json")).unwrap();
        let p = r.pass(NOW);
        assert_eq!((p.read, p.entries[0].status), (1, Some(Status::Idle)));
        assert_ne!(p.entries[0].file, first, "same content, another file");
        fs::write(&staged, record(4242, r#","status":"busy""#)).unwrap();
        fs::rename(&staged, t.path().join(DIR).join("4242.json")).unwrap();
        let p = r.pass(NOW);
        assert_eq!((p.read, p.entries[0].status), (1, Some(Status::Busy)));
        let renamed = p.entries[0].file;
        // A rewrite in place changes the change time at least.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(
            t.path().join(DIR).join("4242.json"),
            record(4242, r#","status":"shell""#),
        )
        .unwrap();
        let p = r.pass(NOW);
        assert_eq!(p.entries[0].status, Some(Status::Shell));
        assert_ne!(
            p.entries[0].file, renamed,
            "rewritten in place: another stamp"
        );
        // Removed: gone from the pass and from the cache.
        fs::remove_file(t.path().join(DIR).join("4242.json")).unwrap();
        let p = r.pass(NOW);
        assert!(p.entries.is_empty());
        assert!(r.cache.is_empty());
    }

    // ---- the versioned fixtures (tests/fixtures/registry/<version>/) -------------------------

    /// The Claude Code versions with fixtures, each with the canaries its skipped fields carry.
    /// 2.1.334 (the maintainer's snapshot, 2026-12-02) adds `formerNames` (an array of
    /// `{name, sessionId, until}`), `parkedJobId`, a boolean `asksForConvertedSkills` and a null
    /// `bridgeSessionId`, all skipped.
    const VERSIONS: [(&str, &[&str]); 2] = [
        ("2.1.332", &CANARIES_2_1_332),
        ("2.1.334", &CANARIES_2_1_334),
    ];
    const CANARIES_2_1_332: [&str; 6] = [
        "SYNTHETIC-NAME-CANARY",
        "SYNTHETIC-SOCKET-CANARY",
        "SYNTHETIC-BRIDGE-CANARY",
        "SYNTHETIC-PIDDOMAIN-CANARY",
        "SYNTHETIC-FEATURE-CANARY",
        "SYNTHETIC-JOB-CANARY",
    ];
    const CANARIES_2_1_334: [&str; 9] = [
        "SYNTHETIC-NAME-CANARY",
        "SYNTHETIC-SOCKET-CANARY",
        "SYNTHETIC-BRIDGE-CANARY",
        "SYNTHETIC-PIDDOMAIN-CANARY",
        "SYNTHETIC-FEATURE-CANARY",
        "SYNTHETIC-JOB-CANARY",
        "SYNTHETIC-FORMER-NAME-CANARY",
        "SYNTHETIC-FORMER-SESSION-CANARY",
        "SYNTHETIC-PARKED-JOB-CANARY",
    ];

    fn fixture_dir(version: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/registry")
            .join(version)
    }

    /// Write `text` into a fresh config dir as `<pid>.json` and read it.
    fn read_bytes(pid: u64, text: &[u8]) -> Pass {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(DIR)).unwrap();
        fs::write(t.path().join(DIR).join(format!("{pid}.json")), text).unwrap();
        // The fixtures' startedAt is in 2025; "now" only has to be later.
        Reader::new(t.path(), me()).pass(NOW)
    }

    /// Read the fixture `name` of `version`.
    fn read_fixture(version: &str, name: &str) -> (Pass, String) {
        let text = fs::read_to_string(fixture_dir(version).join(name)).unwrap();
        (read_bytes(fixture_pid(&text), text.as_bytes()), text)
    }

    fn fixture_pid(fixture: &str) -> u64 {
        serde_json::from_str::<serde_json::Value>(fixture).unwrap()["pid"]
            .as_u64()
            .unwrap()
    }

    #[test]
    fn every_fixture_shape_of_every_version_gives_its_entry_and_no_skipped_field() {
        use Status::*;
        use WaitingFor::*;
        // (file, status, waitingFor, kind, sdk-cli entry point, an unknown value)
        type Expected = (
            &'static str,
            Option<Status>,
            Option<WaitingFor>,
            Kind,
            bool,
            bool,
        );
        let table: [Expected; 11] = [
            (
                "interactive-registered.json",
                None,
                None,
                Kind::Interactive,
                false,
                false,
            ),
            (
                "interactive-idle.json",
                Some(Idle),
                None,
                Kind::Interactive,
                false,
                false,
            ),
            (
                "interactive-busy.json",
                Some(Busy),
                None,
                Kind::Interactive,
                false,
                false,
            ),
            (
                "interactive-shell.json",
                Some(Shell),
                None,
                Kind::Interactive,
                false,
                false,
            ),
            (
                "interactive-waiting-permission.json",
                Some(Waiting),
                Some(PermissionPrompt),
                Kind::Interactive,
                false,
                false,
            ),
            (
                "interactive-waiting-input.json",
                Some(Waiting),
                Some(InputNeeded),
                Kind::Interactive,
                false,
                false,
            ),
            (
                "print.json",
                Some(Busy),
                None,
                Kind::Interactive,
                true,
                false,
            ),
            ("bg.json", Some(Idle), None, Kind::Bg, false, false),
            (
                "untested-dialog-open.json",
                Some(Waiting),
                Some(DialogOpen),
                Kind::Interactive,
                false,
                false,
            ),
            (
                "untested-worker-request.json",
                Some(Waiting),
                Some(WorkerRequest),
                Kind::Interactive,
                false,
                false,
            ),
            (
                "untested-sandbox-request.json",
                Some(Waiting),
                Some(SandboxRequest),
                Kind::Interactive,
                false,
                false,
            ),
        ];
        for (version, canaries) in VERSIONS {
            let mut tested = std::collections::BTreeSet::new();
            let mut canaries_present = std::collections::BTreeSet::new();
            for (file, status, waiting, kind, sdk, unknown) in table {
                let (p, text) = read_fixture(version, file);
                let name = format!("{version}/{file}");
                assert_eq!(p.entries.len(), 1, "{name}: {p:?}");
                let e = &p.entries[0];
                assert_eq!(
                    (
                        e.status,
                        e.waiting_for,
                        e.kind,
                        e.sdk_entrypoint,
                        e.has_unknown_value()
                    ),
                    (status, waiting, kind, sdk, unknown),
                    "{name}"
                );
                assert_eq!(
                    e.proc_start,
                    Some(1_234_567),
                    "{name}: procStart is a decimal string"
                );
                let shown = format!("{e:?} {} {} {}", e.session_id, e.cwd, e.pid);
                for c in canaries {
                    assert!(!shown.contains(c), "{name}: {c} reached the entry");
                    if text.contains(c) {
                        canaries_present.insert(c);
                    }
                }
                tested.insert(file.to_string());
            }
            let on_disk: std::collections::BTreeSet<String> = fs::read_dir(fixture_dir(version))
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".json"))
                .collect();
            assert_eq!(
                on_disk, tested,
                "{version}: every fixture file is in the table"
            );
            assert_eq!(
                canaries_present.len(),
                canaries.len(),
                "{version}: the fixtures carry every canary"
            );
        }
    }

    /// The fields 2.1.334 added are skipped without being decoded, even nested: raw invalid UTF-8
    /// in `formerNames[].name`, `formerNames[].sessionId` and `parkedJobId` of every 2.1.334
    /// fixture leaves the record readable, with the same entry. (serde_json validates UTF-8 only in
    /// strings it decodes: declaring any of these fields would make the file malformed.)
    #[test]
    fn the_2_1_334_additions_are_skipped_undecoded_even_nested() {
        const RAW: &[u8] = b"\xff\xfe\xc3(";
        // Every occurrence of `from` in `bytes` replaced by RAW.
        let swap = |bytes: &[u8], from: &str| -> Vec<u8> {
            let (mut out, mut rest) = (Vec::new(), bytes);
            while let Some(at) = rest.windows(from.len()).position(|w| w == from.as_bytes()) {
                out.extend_from_slice(&rest[..at]);
                out.extend_from_slice(RAW);
                rest = &rest[at + from.len()..];
            }
            out.extend_from_slice(rest);
            out
        };
        let (mut nested, mut parked) = (0, 0);
        for f in fs::read_dir(fixture_dir("2.1.334")).unwrap() {
            let path = f.unwrap().path();
            let file = path.file_name().unwrap().to_str().unwrap().to_string();
            let (want, text) = read_fixture("2.1.334", &file);
            // The shapes the snapshot reported.
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert!(v["asksForConvertedSkills"].is_boolean(), "{file}");
            let formers = v["formerNames"].as_array().expect("formerNames: an array");
            for former in formers {
                let keys: Vec<&str> = former
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                assert_eq!(keys, ["name", "sessionId", "until"], "{file}");
            }
            nested += formers.len();
            parked += usize::from(v.get("parkedJobId").is_some());

            let mut raw = text.clone().into_bytes();
            for canary in [
                "SYNTHETIC-FORMER-NAME-CANARY",
                "SYNTHETIC-FORMER-SESSION-CANARY",
                "SYNTHETIC-PARKED-JOB-CANARY",
            ] {
                raw = swap(&raw, canary);
            }
            assert!(
                std::str::from_utf8(&raw).is_err() || formers.is_empty(),
                "{file}"
            );
            let got = read_bytes(fixture_pid(&text), &raw);
            assert_eq!(got.entries.len(), 1, "{file}: {got:?}");
            assert_eq!(
                format!("{:?}", got.entries[0]),
                format!("{:?}", want.entries[0]),
                "{file}: the same entry"
            );
        }
        assert!(
            nested >= 10,
            "the fixtures carry nested former names: {nested}"
        );
        assert!(parked >= 2, "and parkedJobId: {parked}");
        // The same bytes in a declared field make the file malformed (the swap bites).
        let text = fs::read_to_string(fixture_dir("2.1.334").join("bg.json")).unwrap();
        let bad = swap(text.as_bytes(), "/home/synthetic/project");
        assert_eq!(
            rejected(&read_bytes(fixture_pid(&text), &bad), Reject::Malformed),
            1
        );
    }

    /// The step 0 timeline replayed through the reader: every write gives the status, waitingFor,
    /// session, kind and entry point it wrote; a removed file is gone; a killed process's file stays.
    #[test]
    fn the_step_0_timeline_reads_back_as_written() {
        let text = fs::read_to_string(fixture_dir("2.1.332").join("replay/step0.jsonl")).unwrap();
        let mut lines = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
        let sessions = lines.next().unwrap()["sessions"].clone();
        let base: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            &fs::read_to_string(fixture_dir("2.1.332").join("interactive-registered.json"))
                .unwrap(),
        )
        .unwrap();
        let pid_of_proc = |p: &str| 5000 + "BCPGKN".find(p).unwrap() as u32;
        let t = config(&[]);
        let dir = t.path().join(DIR);
        let mut reader = Reader::new(t.path(), me());
        let mut checked = 0;
        for ev in lines {
            let proc = ev["proc"].as_str().unwrap();
            let pid = pid_of_proc(proc);
            let file = dir.join(format!("{pid}.json"));
            match ev["op"].as_str().unwrap() {
                "write" => {
                    let mut r = base.clone();
                    r.insert("pid".into(), pid.into());
                    r.insert(
                        "sessionId".into(),
                        sessions[ev["session"].as_str().unwrap()].clone(),
                    );
                    for k in ["status", "waitingFor", "kind", "entrypoint"] {
                        if let Some(v) = ev.get(k) {
                            r.insert(k.into(), v.clone());
                        }
                    }
                    // Atomically, as Claude Code does: a new file renamed into place.
                    let staged = t.path().join("staged");
                    fs::write(&staged, serde_json::Value::Object(r).to_string()).unwrap();
                    fs::rename(&staged, &file).unwrap();
                    let p = reader.pass(NOW);
                    let e = p.entries.iter().find(|e| e.pid == pid).unwrap();
                    let want = |k: &str| ev.get(k).and_then(|v| v.as_str()).map(str::to_string);
                    assert_eq!(
                        e.status.map(|s| serde_json::to_value(s)
                            .unwrap()
                            .as_str()
                            .unwrap()
                            .to_string()),
                        want("status"),
                        "{ev}"
                    );
                    assert_eq!(
                        e.waiting_for.is_some(),
                        ev.get("waitingFor").is_some(),
                        "{ev}"
                    );
                    assert_eq!(
                        e.session_id,
                        sessions[ev["session"].as_str().unwrap()],
                        "{ev}"
                    );
                    assert_eq!(
                        e.kind == Kind::Bg,
                        want("kind").as_deref() == Some("bg"),
                        "{ev}"
                    );
                    assert_eq!(
                        e.sdk_entrypoint,
                        want("entrypoint").as_deref() == Some("sdk-cli"),
                        "{ev}"
                    );
                }
                "remove" => {
                    fs::remove_file(&file).unwrap();
                    assert!(
                        reader.pass(NOW).entries.iter().all(|e| e.pid != pid),
                        "{ev}"
                    );
                }
                "kill" => {
                    // The process is gone, its file stays: still read (liveness is not the
                    // reader's business).
                    assert!(
                        reader.pass(NOW).entries.iter().any(|e| e.pid == pid),
                        "{ev}"
                    );
                }
                other => panic!("unknown op {other}"),
            }
            checked += 1;
        }
        assert_eq!(checked, 67);
        // The background session was still running when step 0's watch ended.
        let left: Vec<u32> = reader.pass(NOW).entries.iter().map(|e| e.pid).collect();
        assert_eq!(left, [pid_of_proc("G")]);
    }

    #[test]
    fn debug_output_never_shows_the_cwd() {
        let t = config(&[("4242.json", &record(4242, ""))]);
        let p = pass_of(&t);
        let shown = format!("{p:?}");
        assert!(!shown.contains("/home/synthetic/project"), "{shown}");
    }
}
