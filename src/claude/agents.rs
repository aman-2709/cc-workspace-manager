//! `ccwm doctor --cross-check` (REQUIREMENTS.md §22.8): the user's own `claude agents --json`, run
//! **by the CLI** — never by the daemon, so outside its sandbox, with the user's rights: an
//! exception to §8, opt-in, once per invocation. `claude` by absolute path, 10 s, at most 4 MiB of
//! output, stdin closed, the environment of [`crate::sandbox::child_command`] (no session-IPC
//! variables) plus the requests not to update or send anything that `claude --version` gets.
//!
//! Its output is compared with the daemon's view of the registry (`registry.view`): pids, session
//! ids and states. **Allowlist:** only `pid`, `sessionId`, `status` and `waitingFor` of each entry
//! are declared; `cwd`, `name` and everything else are skipped by serde without being decoded.
//! What is printed: counts, and per pid the names of the fields that differ — never a cwd, a name
//! or an id.

use super::hook::MAX_PID;
use super::record::{lenient_string, lenient_u64};
use super::registry::{state_of, Observed};
use super::resume::is_lower_uuid;
use crate::git::run::{run, RunError};
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::time::Duration;

pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_OUTPUT: usize = 4 * 1024 * 1024;

/// Why there is nothing to compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// It could not be started.
    Spawn,
    TimedOut,
    /// More than [`MAX_OUTPUT`] bytes (it was killed).
    TooLarge,
    /// It exited with another status than 0 (`None`: killed by a signal).
    Exit(Option<i32>),
    NotJson,
    NotAnArray,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn => f.write_str("it could not be started"),
            Self::TimedOut => write!(f, "it did not finish within {} s", TIMEOUT.as_secs()),
            Self::TooLarge => write!(f, "its output exceeded {} MiB", MAX_OUTPUT >> 20),
            Self::Exit(Some(code)) => write!(f, "it exited with status {code}"),
            Self::Exit(None) => f.write_str("it was killed by a signal"),
            Self::NotJson => f.write_str("its output is not JSON"),
            Self::NotAnArray => f.write_str("its output is not a JSON array"),
        }
    }
}

/// What `claude agents --json` listed, as far as the cross-check reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Entries with a valid pid and session id (a pid listed twice is in `duplicates` instead).
    pub sessions: Vec<Observed>,
    /// Objects without a `pid` (background jobs): not in the registry, not compared.
    pub without_pid: u32,
    /// Entries that are not objects, or whose pid or session id is not valid.
    pub malformed: u32,
    /// Pids listed more than once: not compared.
    pub duplicates: Vec<u32>,
}

/// The allowlisted fields of one entry.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Record {
    /// `Some(None)`: the key is there but not a non-negative integer.
    #[serde(deserialize_with = "present_u64")]
    pid: Option<Option<u64>>,
    #[serde(deserialize_with = "lenient_string")]
    session_id: Option<String>,
    #[serde(deserialize_with = "lenient_string")]
    status: Option<String>,
    #[serde(deserialize_with = "lenient_string")]
    waiting_for: Option<String>,
}

/// A key that is present, whatever its value: `Some(lenient value)`.
fn present_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<u64>>, D::Error> {
    lenient_u64(d).map(Some)
}

/// One element of the array: an object, or anything else (consumed without being kept).
enum Item {
    Object(Record),
    Other,
}

impl<'de> Deserialize<'de> for Item {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Item;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_map<A: MapAccess<'de>>(self, m: A) -> Result<Item, A::Error> {
                Record::deserialize(de::value::MapAccessDeserializer::new(m)).map(Item::Object)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Item, A::Error> {
                while s.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Item::Other)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Item, E> {
                Ok(Item::Other)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Item, E> {
                Ok(Item::Other)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Item, E> {
                Ok(Item::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Item, E> {
                Ok(Item::Other)
            }
            fn visit_str<E>(self, _: &str) -> Result<Item, E> {
                Ok(Item::Other)
            }
            fn visit_unit<E>(self) -> Result<Item, E> {
                Ok(Item::Other)
            }
        }
        d.deserialize_any(V)
    }
}

/// Run `claude agents --json` (`program`: an absolute path) and parse its output.
pub fn list(program: &Path) -> Result<Listing, Failure> {
    list_with(program, TIMEOUT, MAX_OUTPUT)
}

/// [`list`] with its limits (tests).
pub fn list_with(program: &Path, timeout: Duration, max_output: usize) -> Result<Listing, Failure> {
    let mut cmd = crate::sandbox::child_command(program);
    cmd.args(["agents", "--json"])
        .envs(super::cli::QUIET_ENV)
        .current_dir("/");
    let out = match run(cmd, timeout, max_output) {
        Ok(o) => o,
        Err(RunError::Spawn(_)) => return Err(Failure::Spawn),
        Err(RunError::Timeout) => return Err(Failure::TimedOut),
        Err(RunError::TooLarge) => return Err(Failure::TooLarge),
    };
    if !out.success() {
        return Err(Failure::Exit(out.code));
    }
    parse(&out.stdout)
}

/// Parse the output: one JSON array (whitespace around it allowed).
pub fn parse(bytes: &[u8]) -> Result<Listing, Failure> {
    let value: Result<Vec<Item>, _> = serde_json::from_slice(bytes);
    let items = match value {
        Ok(items) => items,
        // Valid JSON, but not an array of values: say which.
        Err(e) if e.is_data() => return Err(Failure::NotAnArray),
        Err(_) => return Err(Failure::NotJson),
    };
    let mut listing = Listing::default();
    let mut seen: BTreeMap<u32, u32> = BTreeMap::new();
    let mut sessions = Vec::new();
    for item in items {
        let Item::Object(r) = item else {
            listing.malformed += 1;
            continue;
        };
        let Some(pid) = r.pid else {
            listing.without_pid += 1;
            continue;
        };
        let pid = pid
            .and_then(|p| u32::try_from(p).ok())
            .filter(|p| (1..=MAX_PID).contains(p));
        let session_id = r.session_id.filter(|s| is_lower_uuid(s));
        let (Some(pid), Some(session_id)) = (pid, session_id) else {
            listing.malformed += 1;
            continue;
        };
        *seen.entry(pid).or_default() += 1;
        let (status, waiting_for) = state_of(r.status.as_deref(), r.waiting_for.as_deref());
        sessions.push(Observed {
            pid,
            session_id,
            status,
            waiting_for,
        });
    }
    listing.duplicates = seen
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(p, _)| *p)
        .collect();
    sessions.retain(|o| seen.get(&o.pid) == Some(&1));
    sessions.sort_by_key(|o| o.pid);
    listing.sessions = sessions;
    Ok(listing)
}

/// The result of comparing `claude agents --json` with the daemon's registry view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrossCheck {
    /// Pids both list with the same session id and state.
    pub agree: u32,
    /// Pids both list, with the names of the fields that differ (`sessionId`, `status`,
    /// `waitingFor`, as Claude Code names them).
    pub differ: Vec<(u32, Vec<&'static str>)>,
    pub only_in_claude: Vec<u32>,
    pub only_in_ccwm: Vec<u32>,
    /// Pids whose entry in the daemon's view changed between the reads before and after
    /// `claude agents --json`: not compared (a state change during the check is no
    /// disagreement).
    pub changed_during: Vec<u32>,
}

/// Compare `listing` with the daemon's views `before` and `after` it was taken.
pub fn compare(before: &[Observed], listing: &Listing, after: &[Observed]) -> CrossCheck {
    let by_pid = |v: &[Observed]| -> BTreeMap<u32, Observed> {
        v.iter().map(|o| (o.pid, o.clone())).collect()
    };
    let (before, after) = (by_pid(before), by_pid(after));
    let claude = by_pid(&listing.sessions);
    let duplicates: BTreeSet<u32> = listing.duplicates.iter().copied().collect();
    let pids: BTreeSet<u32> = before
        .keys()
        .chain(after.keys())
        .chain(claude.keys())
        .copied()
        .filter(|p| !duplicates.contains(p))
        .collect();
    let mut out = CrossCheck::default();
    for pid in pids {
        if before.get(&pid) != after.get(&pid) {
            out.changed_during.push(pid);
            continue;
        }
        match (claude.get(&pid), after.get(&pid)) {
            (Some(c), Some(d)) => {
                let fields: Vec<&'static str> = [
                    (c.session_id != d.session_id, "sessionId"),
                    (c.status != d.status, "status"),
                    (c.waiting_for != d.waiting_for, "waitingFor"),
                ]
                .into_iter()
                .filter_map(|(differs, name)| differs.then_some(name))
                .collect();
                if fields.is_empty() {
                    out.agree += 1;
                } else {
                    out.differ.push((pid, fields));
                }
            }
            (Some(_), None) => out.only_in_claude.push(pid),
            (None, Some(_)) => out.only_in_ccwm.push(pid),
            (None, None) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::registry::{Status, WaitingFor};

    const A: &str = "0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";
    const B: &str = "1b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";

    fn obs(pid: u32, sid: &str, status: Option<Status>, wf: Option<WaitingFor>) -> Observed {
        Observed {
            pid,
            session_id: sid.into(),
            status,
            waiting_for: wf,
        }
    }

    #[test]
    fn the_listing_keeps_pid_session_and_state_only() {
        let text = format!(
            r#"[
              {{"pid":42,"cwd":"/CANARY","kind":"interactive","startedAt":1,"sessionId":"{A}","name":"CANARY","status":"waiting","waitingFor":"permission prompt"}},
              {{"pid":43,"sessionId":"{B}","status":"busy","waitingFor":"input needed"}},
              {{"pid":44,"sessionId":"{B}","status":"later-value"}},
              {{"pid":45,"sessionId":"{B}"}},
              {{"id":"abcd1234","cwd":"/CANARY","kind":"background","state":"done"}},
              "CANARY", 7, null, [1, [2]], true,
              {{"pid":"46","sessionId":"{A}"}},
              {{"pid":0,"sessionId":"{A}"}},
              {{"pid":4194305,"sessionId":"{A}"}},
              {{"pid":47,"sessionId":"NOT-A-UUID"}},
              {{"pid":48}}
            ]"#
        );
        let l = parse(text.as_bytes()).unwrap();
        assert_eq!(
            l.sessions,
            vec![
                obs(
                    42,
                    A,
                    Some(Status::Waiting),
                    Some(WaitingFor::PermissionPrompt)
                ),
                obs(43, B, Some(Status::Busy), None), // waitingFor only while waiting
                obs(44, B, Some(Status::Other), None),
                obs(45, B, None, None),
            ]
        );
        assert_eq!(l.without_pid, 1, "a background job");
        // Five non-objects, a string pid, pid 0, a pid past MAX_PID, a bad and a missing id.
        assert_eq!(l.malformed, 10);
        assert!(l.duplicates.is_empty());
    }

    #[test]
    fn a_pid_listed_twice_is_not_compared() {
        let text = format!(
            r#"[{{"pid":42,"sessionId":"{A}"}},{{"pid":42,"sessionId":"{B}"}},{{"pid":43,"sessionId":"{A}"}}]"#
        );
        let l = parse(text.as_bytes()).unwrap();
        assert_eq!(l.duplicates, vec![42]);
        assert_eq!(l.sessions, vec![obs(43, A, None, None)]);
        let view = [obs(42, A, None, None), obs(43, A, None, None)];
        let c = compare(&view, &l, &view);
        assert_eq!(c.agree, 1);
        assert!(c.only_in_ccwm.is_empty(), "{c:?}");
    }

    #[test]
    fn output_that_is_not_an_array_of_values_is_refused() {
        assert_eq!(parse(b"[]"), Ok(Listing::default()));
        assert_eq!(parse(b"  [ ]\n"), Ok(Listing::default()));
        assert_eq!(parse(b"CANARY is not json"), Err(Failure::NotJson));
        assert_eq!(parse(b"[1,"), Err(Failure::NotJson));
        assert_eq!(parse(b""), Err(Failure::NotJson));
        assert_eq!(parse(b"[] []"), Err(Failure::NotJson));
        assert_eq!(parse(br#"{"pid":1}"#), Err(Failure::NotAnArray));
        assert_eq!(parse(b"\"x\""), Err(Failure::NotAnArray));
    }

    /// Fields the cross-check must not read stay undecoded: raw invalid UTF-8 in `cwd`, `name`
    /// and an unknown field still parses (serde_json validates only strings it decodes).
    #[test]
    fn unread_fields_stay_undecoded_even_with_invalid_utf8() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"[{\"pid\":42,\"cwd\":\"/\xff\xfe\",\"name\":\"\xff\",\"x\":{\"y\":\"\xfe\"},\"sessionId\":\"");
        bytes.extend_from_slice(A.as_bytes());
        bytes.extend_from_slice(b"\",\"status\":\"idle\"}]");
        let l = parse(&bytes).unwrap();
        assert_eq!(l.sessions, vec![obs(42, A, Some(Status::Idle), None)]);
    }

    #[test]
    fn the_comparison_names_fields_and_sets_aside_what_changed_during_it() {
        let w = Some(Status::Waiting);
        let view = [
            obs(1, A, Some(Status::Busy), None),
            obs(2, A, w, Some(WaitingFor::PermissionPrompt)),
            obs(3, A, Some(Status::Idle), None),
            obs(4, A, None, None),
            obs(6, A, Some(Status::Idle), None),
        ];
        let listing = Listing {
            sessions: vec![
                obs(1, A, Some(Status::Busy), None),
                obs(2, B, w, Some(WaitingFor::InputNeeded)),
                obs(3, A, Some(Status::Busy), None),
                obs(5, A, None, None),
                obs(6, A, Some(Status::Busy), None),
            ],
            ..Listing::default()
        };
        let mut after = view.to_vec();
        after[4].status = Some(Status::Busy); // pid 6 started working during the check
        let c = compare(&view, &listing, &after);
        assert_eq!(c.agree, 1);
        assert_eq!(
            c.differ,
            vec![(2, vec!["sessionId", "waitingFor"]), (3, vec!["status"])]
        );
        assert_eq!(c.only_in_claude, vec![5]);
        assert_eq!(c.only_in_ccwm, vec![4]);
        assert_eq!(c.changed_during, vec![6]);
        // A process that appeared or left between the two reads is set aside too.
        let c = compare(&view[..1], &Listing::default(), &view[..2]);
        assert_eq!((c.changed_during, c.only_in_ccwm), (vec![2], vec![1]));
        assert_eq!(
            compare(&[], &Listing::default(), &[]),
            CrossCheck::default()
        );
    }

    /// A stand-in `claude` (`body` after a shebang), run right after it is written.
    fn fake(dir: &Path, body: &str) -> std::path::PathBuf {
        let program = dir.join("claude");
        crate::synth::write_executable(&program, &format!("#!/bin/sh\n{body}\n")).unwrap();
        program
    }

    #[test]
    fn it_runs_agents_json_from_root_with_stdin_closed_and_the_quiet_environment() {
        let t = tempfile::tempdir().unwrap();
        let record = t.path().join("record");
        let program = fake(
            t.path(),
            &format!(
                r#"{{ printf '%s|' "$@"; pwd; cat; echo "$DISABLE_AUTOUPDATER$CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"; }} > '{}'
printf '[{{"pid":42,"sessionId":"{A}","status":"idle"}}]'"#,
                record.display()
            ),
        );
        let l = list(&program).unwrap();
        assert_eq!(l.sessions, vec![obs(42, A, Some(Status::Idle), None)]);
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            "agents|--json|/\n11\n",
            "the arguments, the working directory, nothing on stdin, the quiet variables"
        );
    }

    #[test]
    fn a_failing_slow_or_flooding_claude_gives_nothing_to_compare() {
        let t = tempfile::tempdir().unwrap();
        let fast = Duration::from_secs(5);
        assert_eq!(
            list_with(&fake(t.path(), "echo '[]'; exit 3"), fast, 1024),
            Err(Failure::Exit(Some(3)))
        );
        assert_eq!(
            list_with(&fake(t.path(), "kill -9 $$"), fast, 1024),
            Err(Failure::Exit(None))
        );
        let started = std::time::Instant::now();
        assert_eq!(
            list_with(
                &fake(t.path(), "sleep 30"),
                Duration::from_millis(300),
                1024
            ),
            Err(Failure::TimedOut)
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "killed at the timeout"
        );
        assert_eq!(
            list_with(&fake(t.path(), "yes '[]'"), fast, 64 * 1024),
            Err(Failure::TooLarge)
        );
        assert_eq!(
            list_with(&fake(t.path(), "echo 'CANARY not json'"), fast, 1024),
            Err(Failure::NotJson)
        );
        assert_eq!(
            list_with(&t.path().join("missing"), fast, 1024),
            Err(Failure::Spawn)
        );
    }

    #[test]
    fn failures_say_what_happened_without_any_output() {
        for (f, want) in [
            (Failure::Spawn, "it could not be started"),
            (Failure::TimedOut, "it did not finish within 10 s"),
            (Failure::TooLarge, "its output exceeded 4 MiB"),
            (Failure::Exit(Some(3)), "it exited with status 3"),
            (Failure::Exit(None), "it was killed by a signal"),
            (Failure::NotJson, "its output is not JSON"),
            (Failure::NotAnArray, "its output is not a JSON array"),
        ] {
            assert_eq!(f.to_string(), want);
        }
    }
}
