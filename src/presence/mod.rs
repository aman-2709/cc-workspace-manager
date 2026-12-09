//! The activity indicator's daemon side (REQUIREMENTS.md §21, §22; ARCHITECTURE.md §15, §16):
//! hook events from `ccwm hook` and which Claude Code process each came from ([`proc`]), Claude
//! Code's session registry (`claude::registry`, checked against `/proc`), the open processes and
//! their states ([`store`]), the ends of a turn recorded in session files (§21.2a), persistence
//! across restarts, the liveness sweep, and what the API and the UI show.
//!
//! Hook events and the registry are **never activity** (§21.1): nothing here touches activity
//! times, the sort orders of §5.4, watches or ignore rules, and nothing here registers a project.
//! The listing's "live sessions first" grouping (§21.8, [`Presence::live_ranks`]) is a separate
//! leading key that the UI shows and the toggle turns off.

pub mod proc;
pub mod store;

use crate::claude::hook::{Malformed, Report};
use crate::claude::parse::TurnFact;
use crate::claude::registry;
use crate::clock::Clock;
use crate::db::reader::Reader;
use crate::db::writer::Writer;
use crate::events::Notifier;
use proc::{Found, Identity, ProcFs, StartCheck};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use store::{
    Counters, FactOutcome, LiveFilter, LiveView, LogEntry, OpenCounts, Outcome, Persist, Refusal,
    RegItem, SessionLive, Store,
};

/// Open processes are checked this often while any is tracked (§21.6, O13), and the registry is
/// read again at the same pace (§22.7).
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// A `hook.event` request as the socket protocol parsed it.
pub type HookRequest = Result<Report, Malformed>;

/// `hooks.events` (`ccwm hooks events`): the counters and the debug log.
#[derive(Debug, Clone, Serialize)]
pub struct EventsView {
    /// When the daemon started (Unix seconds): a new value means the log started over.
    pub started_at: i64,
    #[serde(flatten)]
    pub counters: Counters,
    /// Every tracked process, and the non-interactive ones among them (whatever the toggle).
    pub open: usize,
    pub open_noninteractive: usize,
    /// The debug log's size: older entries are dropped.
    pub kept: usize,
    pub events: Vec<LogEntry>,
}

/// `hooks` of `/service/status` and `ccwm status` (§21.10).
#[derive(Debug, Clone, Serialize)]
pub struct HooksStatus {
    #[serde(flatten)]
    pub counts: OpenCounts,
    #[serde(flatten)]
    pub counters: Counters,
}

/// The session registry's last read (§22.10): counts only — no path, pid or id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RegistryStatus {
    /// `recognized`, `absent` or `unreadable`; `None` before the first read (or without a
    /// registry: no Claude Code config directory).
    pub state: Option<&'static str>,
    /// `<pid>.json` files seen, accepted (valid, their process recognized), refused by reason.
    pub files: u32,
    pub accepted: u32,
    pub rejected: BTreeMap<&'static str, u32>,
    /// Accepted files with a value this version does not know (shown as "Session open").
    pub unknown_values: u32,
    /// Accepted files whose process was recognized by the wall-clock fallback (no `procStart`).
    pub fallback_start_checks: u32,
    /// Entries of the directory that are not `<pid>.json` (never opened).
    pub other_entries: u32,
    /// When it was read (Unix seconds).
    pub last_read_at: Option<i64>,
}

/// `registry.view` (§22.8): the last read and the processes it accepted. Never over HTTP.
#[derive(Debug, Clone, Serialize)]
pub struct RegistryView {
    pub status: RegistryStatus,
    /// The Claude Code config directory the registry is read in; `None` without one.
    pub config_dir: Option<std::path::PathBuf>,
    pub entries: Vec<registry::Observed>,
}

/// What an accepted event asks of the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reported {
    /// A process opened or took another session: its project is to be resolved.
    pub resolve: bool,
}

/// A registry file accepted by a full check: the version of the file, and what the check found.
struct Checked {
    file: crate::discovery::dirfd::Stamp,
    found: Found,
    check: StartCheck,
}

pub struct Presence {
    store: Mutex<Store>,
    proc: ProcFs,
    uid: u32,
    daemon_pid: u32,
    /// Read once: it changes only with a reboot, which ends the daemon too. Empty when it could
    /// not be read (then no persisted process can be verified at start).
    boot_id: String,
    writer: Arc<Writer>,
    clock: Arc<dyn Clock>,
    notifier: Notifier,
    /// Claude Code's session registry, when there is a config directory to read it in.
    registry: Option<Mutex<registry::Reader>>,
    /// The config directory `registry` reads (for `registry.view`).
    registry_config_dir: Option<std::path::PathBuf>,
    /// The last read: its counts, and what it accepted (for `ccwm doctor --cross-check`).
    registry_read: Mutex<(RegistryStatus, Vec<registry::Observed>)>,
    /// Per pid, the registry file version the last read accepted and the process it was checked
    /// against in full ([`ProcFs::validate_registered`]), for the cheap path of the next read.
    registry_checked: Mutex<HashMap<u32, Checked>>,
    /// `indicator.show_noninteractive` (§21.8, O17), live.
    show_noninteractive: AtomicBool,
    /// `indicator.live_first` (§21.8): projects with an open session lead the listing. Live.
    live_first: AtomicBool,
    started_at: i64,
}

impl Presence {
    pub fn new(
        proc: ProcFs,
        uid: u32,
        daemon_pid: u32,
        writer: Arc<Writer>,
        clock: Arc<dyn Clock>,
        notifier: Notifier,
    ) -> Self {
        let boot_id = proc.boot_id().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "cannot read the boot id: open sessions cannot be restored after a restart");
            String::new()
        });
        Self {
            store: Mutex::new(Store::default()),
            proc,
            uid,
            daemon_pid,
            boot_id,
            started_at: clock.now(),
            writer,
            clock,
            notifier,
            registry: None,
            registry_config_dir: None,
            registry_read: Mutex::new((RegistryStatus::default(), Vec::new())),
            registry_checked: Mutex::new(HashMap::new()),
            show_noninteractive: AtomicBool::new(false),
            live_first: AtomicBool::new(true),
        }
    }

    /// Read Claude Code's session registry in `config_dir` (§22): only files owned by `owner`
    /// (the daemon passes its own uid, the user it runs as).
    #[must_use]
    pub fn with_registry(mut self, config_dir: &std::path::Path, owner: u32) -> Self {
        self.registry = Some(Mutex::new(registry::Reader::new(config_dir, owner)));
        self.registry_config_dir = Some(config_dir.to_path_buf());
        self
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist(&self, p: Persist) {
        match p {
            Persist::Put(open) => self.writer.put_open_session(&open),
            Persist::Delete(ids) => self.writer.delete_open_sessions(ids),
            // Without a boot id a start could match a process of an earlier boot (§24.1).
            Persist::RegPut(_) if self.boot_id.is_empty() => {}
            Persist::RegPut(start) => self.writer.put_registry_start(start),
            Persist::RegDelete(ids) => self.writer.delete_registry_starts(ids),
        }
    }

    fn publish(&self, projects: &[String]) {
        for id in projects {
            self.notifier.project(id);
        }
    }

    pub fn show_noninteractive(&self) -> bool {
        self.show_noninteractive.load(Ordering::Relaxed)
    }

    /// Turn the Settings toggle on or off (§21.8): the projects with a non-interactive process
    /// are published again.
    pub fn set_show_noninteractive(&self, on: bool) {
        if self.show_noninteractive.swap(on, Ordering::Relaxed) != on {
            let projects = self.store().noninteractive_projects();
            self.publish(&projects);
        }
    }

    /// Turn "Show live sessions first" on or off (§21.8): the projects with an open process are
    /// published again (their place in the listing changes).
    pub fn set_live_first(&self, on: bool) {
        if self.live_first.swap(on, Ordering::Relaxed) != on {
            let projects: Vec<String> = self
                .store()
                .live_ranks(self.show_noninteractive())
                .into_keys()
                .collect();
            self.publish(&projects);
        }
    }

    /// The listing's leading key when "Show live sessions first" is on: each project with a shown
    /// open process and its aggregate state. `None` when the toggle is off.
    pub fn live_ranks(&self) -> Option<BTreeMap<String, store::State>> {
        self.live_first
            .load(Ordering::Relaxed)
            .then(|| self.store().live_ranks(self.show_noninteractive()))
    }

    /// A `hook.event` from the socket peer `peer_pid` (§21.5, §21.6). Called by the socket
    /// handler while `ccwm hook` waits for its answer: validation, the process walk and the
    /// in-memory update only; the database write is queued, never awaited.
    pub fn report(&self, peer_pid: Option<i32>, request: HookRequest) -> Result<Reported, Refusal> {
        let now = self.clock.now();
        let at_ms = self.clock.now_ms();
        let report = match request {
            Ok(r) if r.claude_pid != Some(self.daemon_pid) => r,
            Ok(r) => {
                let session = Some(r.session_id.clone());
                return self.refuse(
                    now,
                    at_ms,
                    Some(r.event),
                    None,
                    session,
                    None,
                    Refusal::Malformed,
                );
            }
            Err(m) => {
                return self.refuse(
                    now,
                    at_ms,
                    None,
                    m.event,
                    m.session_id,
                    None,
                    Refusal::Malformed,
                );
            }
        };
        let sent = Some(report.claude_pid.is_some());
        let found = peer_pid
            .and_then(|p| u32::try_from(p).ok())
            .ok_or(Refusal::NoClaudeAncestor)
            .and_then(|peer| {
                self.proc
                    .find_claude(peer, report.claude_pid, self.uid, &self.boot_id)
            });
        let found = match found {
            Ok(f) => f,
            Err(r) => {
                let session = Some(report.session_id.clone());
                return self.refuse(now, at_ms, Some(report.event), None, session, sent, r);
            }
        };
        let mut store = self.store();
        store.received(now);
        let applied = store.apply(&report, &found, at_ms, |id| self.proc.alive(id));
        let outcome = match &applied {
            Ok(a) => {
                let text = a.outcome.text();
                if !found.interactive && matches!(a.outcome, Outcome::Opened(_)) {
                    format!("{text} (non-interactive)")
                } else {
                    text
                }
            }
            Err(r) => format!("refused: {}", r.as_str()),
        };
        // The session the process held before went first (it no longer exists for the event).
        for sid in applied.iter().flat_map(|a| &a.replaced) {
            store.log(
                at_ms,
                None,
                None,
                Some(sid.clone()),
                None,
                "closed: its process started another session".into(),
            );
        }
        store.log(
            at_ms,
            Some(report.event),
            None,
            Some(report.session_id.clone()),
            sent,
            outcome,
        );
        match applied {
            Ok(a) => {
                drop(store);
                tracing::trace!(event = report.event.name(), "hook event");
                let resolve = matches!(a.outcome, Outcome::Opened(_) | Outcome::NewProcess(_));
                for p in a.persist {
                    self.persist(p);
                }
                self.publish(&a.projects);
                Ok(Reported { resolve })
            }
            Err(r) => {
                store.refused(r);
                tracing::trace!(
                    event = report.event.name(),
                    refused = r.as_str(),
                    "hook event"
                );
                Err(r)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn refuse(
        &self,
        now: i64,
        at_ms: i64,
        event: Option<crate::claude::hook::Event>,
        event_name: Option<&'static str>,
        session_id: Option<String>,
        sent: Option<bool>,
        r: Refusal,
    ) -> Result<Reported, Refusal> {
        let mut store = self.store();
        store.received(now);
        store.refused(r);
        store.log(
            at_ms,
            event,
            event_name,
            session_id,
            sent,
            format!("refused: {}", r.as_str()),
        );
        drop(store);
        tracing::trace!(
            event = event
                .map(crate::claude::hook::Event::name)
                .or(event_name)
                .unwrap_or("?"),
            refused = r.as_str(),
            "hook event"
        );
        Err(r)
    }

    /// The ends of a turn the session ingest read from session files (§21.2a): each moves its
    /// session's processes to `waiting` when it belongs to the current turn. Logged unless there
    /// was nothing to change (a `turn_duration` after the `Stop` hook, a session that is not open).
    pub fn apply_facts(&self, facts: &[(String, TurnFact)]) {
        if facts.is_empty() {
            return;
        }
        let at_ms = self.clock.now_ms();
        let mut changed = Vec::new();
        let mut store = self.store();
        for (sid, fact) in facts {
            let (outcome, projects) = store.apply_fact(sid, fact, at_ms);
            if outcome != FactOutcome::Nothing {
                store.log(
                    at_ms,
                    None,
                    None,
                    Some(sid.clone()),
                    None,
                    store::fact_text(fact, outcome),
                );
            }
            changed.extend(projects);
        }
        drop(store);
        self.publish(&changed);
    }

    /// Read the session registry once (§22.3–§22.7): every valid file whose process is the one
    /// that wrote it updates or opens that process; refusals are counted. The directory and the
    /// `/proc` reads happen outside the store's lock. Returns whether projects are to be resolved
    /// (a process opened or took another session).
    pub fn refresh_registry(&self) -> bool {
        let Some(reader) = &self.registry else {
            return false;
        };
        let now = self.clock.now();
        let at_ms = self.clock.now_ms();
        #[allow(clippy::cast_precision_loss)]
        let pass = reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pass(at_ms as f64);
        let mut status = RegistryStatus {
            state: Some(match pass.state {
                registry::DirState::Recognized => "recognized",
                registry::DirState::Absent => "absent",
                registry::DirState::Unreadable => "unreadable",
            }),
            files: pass.files,
            unknown_values: pass.unknown_values,
            other_entries: pass.other_entries,
            last_read_at: Some(now),
            ..RegistryStatus::default()
        };
        for (reason, n) in &pass.rejected {
            *status.rejected.entry(reason.as_str()).or_default() += n;
        }
        let mut items = Vec::with_capacity(pass.entries.len());
        let mut observed = Vec::with_capacity(pass.entries.len());
        let mut checked = self
            .registry_checked
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut still = HashMap::with_capacity(pass.entries.len());
        for entry in &pass.entries {
            match self.check_registered(entry, checked.remove(&entry.pid)) {
                Ok(c) => {
                    if c.check == StartCheck::Fallback {
                        status.fallback_start_checks += 1;
                    }
                    items.push(RegItem::new(c.found.clone(), entry));
                    observed.push(registry::Observed::from(entry));
                    still.insert(entry.pid, c);
                }
                Err(r) => *status.rejected.entry(r.as_str()).or_default() += 1,
            }
        }
        *checked = still;
        drop(checked);
        status.accepted = u32::try_from(items.len()).unwrap_or(u32::MAX);
        *self.registry_read.lock().unwrap_or_else(|e| e.into_inner()) = (status, observed);
        let applied = self
            .store()
            .apply_registry(items, at_ms, |id| self.proc.alive(id));
        for p in applied.persist {
            self.persist(p);
        }
        self.publish(&applied.projects);
        applied.resolve
    }

    /// The process of a registry file. A file unchanged since the last read accepted it, whose
    /// process has the same identity (pid and start time) and is not a zombie, keeps that read's
    /// verdict: one `/proc/<pid>/stat` read, as for a session known from hooks (the sweep). Any
    /// other file — new, rewritten, or whose process is gone or another one now (pid reuse) — is
    /// checked in full (§22.4).
    fn check_registered(
        &self,
        entry: &registry::Entry,
        last: Option<Checked>,
    ) -> Result<Checked, proc::RegistryReject> {
        if let Some(last) = last {
            if last.file == entry.file && self.proc.alive(&last.found.identity) {
                return Ok(last);
            }
        }
        let (found, check) = self
            .proc
            .validate_registered(entry, self.uid, &self.boot_id)?;
        Ok(Checked {
            file: entry.file,
            found,
            check,
        })
    }

    /// The registry's last read, for `/service/status`, `ccwm status` and `ccwm doctor`.
    pub fn registry_status(&self) -> RegistryStatus {
        self.registry_read
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    /// The registry's last read with what it accepted, for `ccwm doctor --cross-check` over the
    /// Unix socket only (§22.8): pids, session ids and states, and the config directory read.
    pub fn registry_view(&self) -> RegistryView {
        let (status, entries) = self
            .registry_read
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        RegistryView {
            status,
            config_dir: self.registry_config_dir.clone(),
            entries,
        }
    }

    /// Start a project resolution: its sequence number and the open processes to resolve,
    /// identity and first cwd (never logged).
    pub fn cwds(&self) -> (u64, Vec<(Identity, String)>) {
        self.store().cwds()
    }

    /// The tracker's result of resolution `seq` ([`Self::cwds`]): a project id, or why there is
    /// none. A result older than one already applied is dropped (v0.2 review L8).
    pub fn assign(&self, seq: u64, results: Vec<(Identity, Result<String, &'static str>)>) {
        let changed = self.store().assign(seq, results);
        self.publish(&changed);
    }

    /// The aggregate shown for `project`, honouring the non-interactive toggle.
    pub fn live(&self, project: &str) -> Option<LiveView> {
        self.store().live(project, self.show_noninteractive())
    }

    /// One session's state for the detail panel.
    pub fn session_live(&self, session_id: &str) -> Option<SessionLive> {
        self.store()
            .session_live(session_id, self.show_noninteractive())
    }

    /// The sessions open in `project` (the details panel's listing, v0.4.1).
    pub fn open_session_ids(&self, project: &str) -> Vec<String> {
        self.store()
            .open_session_ids(project, self.show_noninteractive())
    }

    /// The projects a toolbar filter keeps.
    pub fn projects_matching(&self, filter: LiveFilter) -> Vec<String> {
        self.store()
            .projects_matching(filter, self.show_noninteractive())
    }

    pub fn status(&self) -> HooksStatus {
        let store = self.store();
        HooksStatus {
            counts: store.open_counts(self.show_noninteractive()),
            counters: store.counters().clone(),
        }
    }

    /// Close every process that is gone (§21.6, O13). The `/proc` reads happen outside the lock.
    /// Returns the sessions of the processes closed.
    pub fn sweep(&self) -> Vec<String> {
        let tracked = self.store().identities();
        let gone: Vec<Identity> = tracked
            .into_iter()
            .filter(|id| !self.proc.alive(id))
            .collect();
        if gone.is_empty() {
            return Vec::new();
        }
        let at_ms = self.clock.now_ms();
        let mut store = self.store();
        let mut closed = Vec::new();
        let mut deleted = Vec::new();
        let mut projects = Vec::new();
        for identity in gone {
            if let Some((sid, project, persisted)) = store.close(&identity) {
                store.log(
                    at_ms,
                    None,
                    None,
                    Some(sid.clone()),
                    None,
                    "closed: process gone".into(),
                );
                projects.extend(project);
                closed.push(sid);
                if persisted {
                    deleted.push(identity);
                }
            }
        }
        drop(store);
        self.writer.delete_open_sessions(deleted);
        self.publish(&projects);
        closed
    }

    /// At start, before the first read of the registry: the registry starts the previous run
    /// stored (§24.1). A start whose state and file are unchanged is kept exactly.
    pub async fn load_registry_starts(&self, reader: &Reader) -> crate::error::Result<usize> {
        if self.boot_id.is_empty() {
            return Ok(0); // the identities could not be told from an earlier boot's
        }
        let rows = reader.with(crate::db::queries::registry_starts).await?;
        let n = rows.len();
        self.store().load_starts(rows);
        Ok(n)
    }

    /// At start (§21.7, §22.7), after the first read of the registry: put back the persisted
    /// processes it did not already find whose process is still the same Claude Code process
    /// (same pid, start time and boot id), in the hook state `unknown`; delete the others. The
    /// interactive flag is read again. Returns (restored, dropped).
    pub async fn restore(&self, reader: &Reader) -> crate::error::Result<(usize, usize)> {
        let rows = reader.with(crate::db::queries::open_sessions).await?;
        let at_ms = self.clock.now_ms();
        let mut dropped = Vec::new();
        let mut restored = 0;
        let mut store = self.store();
        for mut open in rows {
            let sid = open.session_id.clone();
            if store.is_tracked(&open.identity) {
                // The registry knows it: its state is known already; the row stays.
                continue;
            }
            let verdict = (!self.boot_id.is_empty())
                .then(|| {
                    self.proc
                        .still_claude(&open.identity, self.uid, &self.boot_id)
                })
                .flatten();
            let identity = open.identity.clone();
            let kept = match verdict {
                Some(interactive) => {
                    open.interactive = interactive;
                    store.restore(open, at_ms)
                }
                None => false,
            };
            let outcome = if kept {
                "restored: unknown"
            } else {
                "dropped at start: process gone"
            };
            store.log(at_ms, None, None, Some(sid), None, outcome.into());
            if kept {
                restored += 1;
            } else {
                dropped.push(identity);
            }
        }
        drop(store);
        let n = dropped.len();
        self.writer.delete_open_sessions(dropped);
        // Stored starts the first read did not take: their process is gone or another one (§24.1).
        let unmatched = self.store().take_unmatched_starts();
        self.writer.delete_registry_starts(unmatched);
        Ok((restored, n))
    }

    /// "Clear session index" (§21.7, O16): the database rows go with the index (the writer
    /// deletes them in the same command); this empties the memory. The registry brings its
    /// processes back at its next read.
    pub fn clear(&self) {
        let at_ms = self.clock.now_ms();
        let mut store = self.store();
        let (n, projects) = store.clear();
        store.log(
            at_ms,
            None,
            None,
            None,
            None,
            format!("cleared: {n} open session(s) forgotten"),
        );
        drop(store);
        self.publish(&projects);
    }

    pub fn events(&self) -> EventsView {
        let store = self.store();
        let (open, open_noninteractive) = store.totals();
        EventsView {
            started_at: self.started_at,
            counters: store.counters().clone(),
            open,
            open_noninteractive,
            kept: store::LOG_SIZE,
            events: store.log_entries(),
        }
    }

    /// What runs every [`SWEEP_INTERVAL`] (blocking: `/proc` and the registry's directory): the
    /// [`Self::sweep`], then a read of the registry. One timer for both, so an idle daemon wakes
    /// once per interval (the tracker's `run_registry` calls it; a change of the registry is read
    /// on its own). Returns [`Self::refresh_registry`]'s answer: new processes to resolve.
    pub fn sweep_and_read_registry(&self) -> bool {
        let closed = self.sweep();
        if !closed.is_empty() {
            tracing::debug!(
                closed = closed.len(),
                "open sessions whose process is gone were closed"
            );
        }
        self.refresh_registry()
    }
}

#[cfg(test)]
mod tests {
    use super::proc::fake::{FakeProc, BOOT};
    use super::store::State;
    use super::*;
    use crate::claude::hook::{Event, Notice, Source};
    use crate::claude::parse::TurnEnd;
    use crate::clock::FakeClock;

    /// Apply a resolution started now (the latest, so it is never dropped as older).
    fn assign_now(p: &Presence, results: Vec<(Identity, Result<String, &'static str>)>) {
        let (seq, _) = p.cwds();
        p.assign(seq, results);
    }

    /// The identity of fake process `pid` (its start time read from the fake `/proc`).
    fn key(e: &Env, pid: u32) -> Identity {
        Identity {
            pid,
            start: ProcFs::new(e.fake.root()).stat(pid).unwrap().start,
            boot_id: BOOT.into(),
        }
    }

    /// Every tracked process in `project`.
    fn assign_all(p: &Presence, project: &str) {
        let (seq, cwds) = p.cwds();
        p.assign(
            seq,
            cwds.into_iter()
                .map(|(k, _)| (k, Ok(project.into())))
                .collect(),
        );
    }

    /// The fake processes' user: never this host's, so no test can lean on the real uid (the CI runner's
    /// differs). Files the tests write belong to the real user (`real_uid`).
    const UID: u32 = 54_321;

    /// The user the test runs as: the owner of the registry files it writes.
    fn real_uid() -> u32 {
        nix::unistd::geteuid().as_raw()
    }
    const DAEMON: u32 = 7;
    const A: &str = "0b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";
    const B: &str = "1b7c1f6e-3d2a-4c5b-9e8f-1a2b3c4d5e6f";
    const P1: &str = "9a8b7c6d-5e4f-4a3b-8c2d-000000000001";

    struct Env {
        fake: FakeProc,
        presence: Presence,
        writer: Arc<Writer>,
        reader: Reader,
        db: std::path::PathBuf,
        clock: Arc<FakeClock>,
        changes: tokio::sync::mpsc::Receiver<crate::events::Change>,
        notifier: Notifier,
        _dir: tempfile::TempDir,
    }

    /// A claude (100) with a hook process (300) under `sh` (200), as the live run had it.
    fn env() -> Env {
        let fake = FakeProc::new();
        fake.process(50, UID, 1, 10, &["systemd", "--user"]);
        fake.process(100, UID, 50, 20, &["claude"]);
        fake.process(200, UID, 100, 30, &["sh", "-c", "x"]);
        fake.process(300, UID, 200, 31, &["ccwm", "hook", "Stop"]);
        open_env(fake)
    }

    fn open_env(fake: FakeProc) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let writer = Arc::new(Writer::spawn(&db).unwrap());
        let reader = Reader::open(&db, 1).unwrap();
        let clock = Arc::new(FakeClock::new(1_000));
        let (notifier, changes) = Notifier::channel();
        let presence = Presence::new(
            ProcFs::new(fake.root()),
            UID,
            DAEMON,
            Arc::clone(&writer),
            clock.clone(),
            notifier.clone(),
        );
        Env {
            fake,
            presence,
            writer,
            reader,
            db,
            clock,
            changes,
            notifier,
            _dir: dir,
        }
    }

    fn report(event: Event, sid: &str, claude_pid: Option<u32>) -> HookRequest {
        Ok(Report {
            event,
            session_id: sid.into(),
            cwd: "/home/u/dev/SYNTHETIC-CWD-CANARY".into(),
            prompt_id: None,
            claude_pid,
        })
    }

    impl Env {
        async fn rows(&self) -> Vec<(String, u32)> {
            self.writer.flush().await.unwrap();
            self.reader
                .with(crate::db::queries::open_sessions)
                .await
                .unwrap()
                .into_iter()
                .map(|o| (o.session_id, o.identity.pid))
                .collect()
        }

        fn outcomes(&self) -> Vec<String> {
            self.presence
                .events()
                .events
                .into_iter()
                .map(|e| e.outcome)
                .collect()
        }

        fn outcomes_of(&self, p: &Presence) -> Vec<String> {
            p.events().events.into_iter().map(|e| e.outcome).collect()
        }

        fn restarted(&self) -> Presence {
            Presence::new(
                ProcFs::new(self.fake.root()),
                UID,
                DAEMON,
                Arc::clone(&self.writer),
                self.clock.clone(),
                self.notifier.clone(),
            )
        }

        /// The projects published since the last call.
        fn published(&mut self) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(c) = self.changes.try_recv() {
                if let crate::events::Change::Project(id) = c {
                    out.push(id);
                }
            }
            out.sort();
            out.dedup();
            out
        }
    }

    #[tokio::test]
    async fn events_open_change_and_close_sessions_and_the_database_follows() {
        let mut e = env();
        let p = &e.presence;
        assert_eq!(
            p.report(
                Some(300),
                report(Event::SessionStart(Source::Startup), A, Some(100))
            ),
            Ok(Reported { resolve: true })
        );
        // The tracker resolves the session's project; a state change then publishes it.
        let (seq, cwds) = p.cwds();
        assert_eq!(
            cwds,
            [(key(&e, 100), "/home/u/dev/SYNTHETIC-CWD-CANARY".to_string())]
        );
        p.assign(seq, vec![(key(&e, 100), Ok("proj".into()))]);
        assert_eq!(e.published(), ["proj"]);
        let p = &e.presence;
        assert_eq!(p.live("proj").unwrap().state, State::Waiting);
        assert_eq!(
            p.report(Some(300), report(Event::UserPromptSubmit, A, None)),
            Ok(Reported { resolve: false })
        );
        assert_eq!(p.live("proj").unwrap().state, State::Working);
        assert_eq!(e.published(), ["proj"]);
        let p = &e.presence;
        p.report(Some(300), report(Event::PostToolUse, A, None))
            .unwrap();
        assert!(
            e.published().is_empty(),
            "no state change, nothing published"
        );
        assert_eq!(e.rows().await, [(A.to_string(), 100)]);
        let v = e.presence.events();
        assert_eq!(
            (
                v.counters.received,
                v.open,
                v.open_noninteractive,
                v.counters.last_event_at
            ),
            (3, 1, 0, Some(1_000))
        );
        let p = &e.presence;
        p.report(Some(300), report(Event::SessionEnd, A, Some(100)))
            .unwrap();
        p.report(Some(300), report(Event::SessionEnd, B, None))
            .unwrap();
        assert_eq!(p.live("proj"), None);
        assert!(e.rows().await.is_empty());
        assert_eq!(
            e.outcomes(),
            [
                "opened: waiting",
                "→ working",
                "unchanged: working",
                "closed",
                "ignored (not open)"
            ]
        );
        assert_eq!(e.published(), ["proj"]);
        let log = e.presence.events().events;
        assert_eq!(log[0].detail, Some("startup"));
        assert_eq!(
            log.iter().map(|l| l.claude_pid_sent).collect::<Vec<_>>(),
            [
                Some(true),
                Some(false),
                Some(false),
                Some(true),
                Some(false)
            ]
        );
    }

    /// v0.2 review L1 and L2 per process (§22.6): the same session in a second terminal has a
    /// record of its own, each terminal's `SessionEnd` ends only its own; `/clear` with a lost
    /// `SessionEnd` ends the session the process held, deletes nothing but rewrites its row, and
    /// publishes the old project.
    #[tokio::test]
    async fn each_process_holds_one_session_and_ends_only_its_own() {
        let mut e = env();
        // A second Claude Code (110) with its own hook process (310).
        e.fake.process(110, UID, 50, 21, &["claude", "--resume", A]);
        e.fake.process(210, UID, 110, 32, &["sh", "-c", "x"]);
        e.fake.process(310, UID, 210, 33, &["ccwm", "hook", "Stop"]);
        let p = &e.presence;
        p.report(Some(300), report(Event::Stop, A, None)).unwrap();
        p.report(
            Some(310),
            report(Event::SessionStart(Source::Resume), A, None),
        )
        .unwrap();
        assign_all(p, "proj");
        assert_eq!(p.live("proj").unwrap().sessions, 2, "two processes");
        // The first terminal leaves: only its record closes.
        p.report(Some(300), report(Event::SessionEnd, A, None))
            .unwrap();
        assert_eq!(p.live("proj").unwrap().state, State::Waiting);
        assert_eq!(e.rows().await, [(A.to_string(), 110)]);
        e.published();
        // In the second process, `/clear` ends A (its SessionEnd lost) and starts B.
        let p = &e.presence;
        p.report(
            Some(310),
            report(Event::SessionStart(Source::Clear), B, None),
        )
        .unwrap();
        assert_eq!(e.published(), ["proj"]);
        assert_eq!(e.rows().await, [(B.to_string(), 110)]);
        assert_eq!(e.presence.live("proj"), None, "B is not assigned yet");
        assert_eq!(
            e.outcomes(),
            [
                "opened: waiting",
                "opened: waiting",
                "closed",
                "closed: its process started another session",
                "opened: waiting",
            ]
        );
        let log = e.presence.events().events;
        assert_eq!(
            (log[3].event, log[3].session_id.as_deref()),
            (None, Some(A))
        );
        assert_eq!(log[4].session_id.as_deref(), Some(B));
        assert_eq!(e.presence.events().open, 1);
    }

    /// v0.2 review L8: the result of a resolution that started earlier never overwrites a later
    /// one's.
    #[tokio::test]
    async fn an_older_resolution_result_is_dropped() {
        let mut e = env();
        let p = &e.presence;
        p.report(Some(300), report(Event::Stop, A, None)).unwrap();
        let (older, _) = p.cwds();
        let (newer, _) = p.cwds();
        assert!(newer > older);
        p.assign(newer, vec![(key(&e, 100), Ok("proj".into()))]);
        p.assign(older, vec![(key(&e, 100), Err(store::NOT_REGISTERED))]);
        assert_eq!(p.live("proj").unwrap().state, State::Waiting);
        assert_eq!(p.status().counts.unassigned.len(), 0);
        assert_eq!(e.published(), ["proj"]);
        // Started later than both: applied.
        let p = &e.presence;
        let (latest, _) = p.cwds();
        p.assign(latest, vec![(key(&e, 100), Err(store::NOT_REGISTERED))]);
        assert_eq!(p.live("proj"), None);
    }

    /// "Show live sessions first" (§21.8): the ranks follow the shown sessions' aggregate, the
    /// toggle turns them off, and a change republishes the projects with an open session.
    #[tokio::test]
    async fn live_ranks_follow_the_aggregate_and_the_toggle() {
        let mut e = env();
        let p = &e.presence;
        assert_eq!(p.live_ranks(), Some(Default::default()));
        p.report(Some(300), report(Event::UserPromptSubmit, A, None))
            .unwrap();
        assign_all(p, "proj");
        assert_eq!(
            p.live_ranks().unwrap().into_iter().collect::<Vec<_>>(),
            [("proj".to_string(), State::Working)]
        );
        e.published();
        let p = &e.presence;
        p.set_live_first(false);
        assert_eq!(p.live_ranks(), None);
        assert_eq!(e.published(), ["proj"]);
        let p = &e.presence;
        p.set_live_first(false);
        assert!(e.published().is_empty(), "no change, nothing published");
        let p = &e.presence;
        p.set_live_first(true);
        assert_eq!(e.published(), ["proj"]);
        // A hidden non-interactive session (another process) gives no rank until it is shown.
        e.fake.process(110, UID, 50, 21, &["claude", "-p", "x"]);
        e.fake.process(210, UID, 110, 32, &["sh", "-c", "x"]);
        e.fake.process(310, UID, 210, 33, &["ccwm", "hook", "Stop"]);
        let p = &e.presence;
        p.report(
            Some(310),
            report(Event::SessionStart(Source::Startup), B, None),
        )
        .unwrap();
        assign_now(
            p,
            vec![
                (key(&e, 100), Ok("proj".into())),
                (key(&e, 110), Ok("other".into())),
            ],
        );
        assert_eq!(
            p.live_ranks().unwrap().into_keys().collect::<Vec<_>>(),
            ["proj"],
            "B is hidden"
        );
        p.set_show_noninteractive(true);
        assert_eq!(
            p.live_ranks().unwrap().into_iter().collect::<Vec<_>>(),
            [
                ("other".to_string(), State::Waiting),
                ("proj".to_string(), State::Working)
            ]
        );
    }

    #[tokio::test]
    async fn refusals_are_counted_logged_and_change_nothing() {
        let e = env();
        let p = &e.presence;
        assert_eq!(
            p.report(Some(300), report(Event::Stop, A, Some(200))),
            Err(Refusal::PidMismatch)
        );
        e.fake.process(400, UID, 50, 40, &["ccwm", "hook", "Stop"]);
        assert_eq!(
            p.report(Some(400), report(Event::Stop, A, None)),
            Err(Refusal::NoClaudeAncestor)
        );
        assert_eq!(
            p.report(None, report(Event::Stop, A, None)),
            Err(Refusal::NoClaudeAncestor)
        );
        assert_eq!(
            p.report(Some(-1), report(Event::Stop, A, None)),
            Err(Refusal::NoClaudeAncestor)
        );
        // The hook process left before its event was handled (v0.2 review L7).
        assert_eq!(
            p.report(Some(999), report(Event::Stop, A, None)),
            Err(Refusal::ClientGone)
        );
        assert_eq!(
            p.report(Some(300), report(Event::Stop, A, Some(DAEMON))),
            Err(Refusal::Malformed)
        );
        assert_eq!(
            p.report(
                Some(300),
                Err(Malformed {
                    event: Some("Stop"),
                    session_id: None
                })
            ),
            Err(Refusal::Malformed)
        );
        let v = p.events();
        assert_eq!(v.open, 0);
        assert_eq!(v.counters.received, 7);
        let r = &v.counters.refused;
        assert_eq!(
            (
                r.malformed,
                r.no_claude_ancestor,
                r.pid_mismatch,
                r.limit,
                r.client_gone
            ),
            (2, 3, 1, 0, 1)
        );
        assert_eq!(v.events[4].outcome, "refused: client_gone");
        assert_eq!(v.events[6].event, Some("Stop"));
        assert!(e.rows().await.is_empty());
    }

    #[tokio::test]
    async fn a_non_interactive_session_is_hidden_until_the_toggle_is_on() {
        let mut e = env();
        e.fake
            .process(100, UID, 50, 20, &["claude", "-p", "SYNTHETIC-ARGV-PROMPT"]);
        e.presence
            .report(Some(300), report(Event::UserPromptSubmit, A, None))
            .unwrap();
        assign_all(&e.presence, "proj");
        let v = e.presence.events();
        assert_eq!((v.open, v.open_noninteractive), (1, 1));
        assert_eq!(e.outcomes(), ["opened: working (non-interactive)"]);
        assert_eq!(e.presence.live("proj"), None);
        assert!(e.presence.projects_matching(LiveFilter::Open).is_empty());
        assert_eq!(e.presence.status().counts.hidden_noninteractive, 1);
        e.published();
        e.presence.set_show_noninteractive(true);
        assert_eq!(e.published(), ["proj"], "republished");
        assert_eq!(e.presence.live("proj").unwrap().state, State::Working);
        assert_eq!(e.presence.projects_matching(LiveFilter::Working), ["proj"]);
        e.presence.set_show_noninteractive(true);
        assert!(e.published().is_empty(), "no change, nothing published");
        let shown = serde_json::to_string(&e.presence.events()).unwrap()
            + &serde_json::to_string(&e.presence.status()).unwrap()
            + &serde_json::to_string(&e.presence.live("proj")).unwrap();
        assert!(
            !shown.contains("SYNTHETIC"),
            "no argv, cwd or prompt in the views: {shown}"
        );
    }

    #[tokio::test]
    async fn recorded_facts_end_the_current_turn_and_are_logged() {
        let mut e = env();
        let with_prompt = |event, p: &str| {
            let mut r = report(event, A, None).unwrap();
            r.prompt_id = Some(p.into());
            Ok(r)
        };
        e.presence
            .report(Some(300), with_prompt(Event::UserPromptSubmit, P1))
            .unwrap();
        assign_all(&e.presence, "proj");
        e.presence
            .report(
                Some(300),
                with_prompt(Event::Notification(Notice::PermissionPrompt), P1),
            )
            .unwrap();
        e.published();
        // "No" in the dialog: only the session file says so.
        let older = TurnFact {
            end: TurnEnd::Interrupted,
            prompt_id: Some("9a8b7c6d-5e4f-4a3b-8c2d-000000000009".into()),
            at_ms: 2_000_000,
        };
        let current = TurnFact {
            end: TurnEnd::Interrupted,
            prompt_id: Some(P1.into()),
            at_ms: 1_000_500,
        };
        e.presence
            .apply_facts(&[(A.into(), older), (B.into(), current.clone())]);
        assert_eq!(
            e.presence.live("proj").unwrap().state,
            State::NeedsApproval,
            "an older turn, a session not open"
        );
        e.presence.apply_facts(&[(A.into(), current.clone())]);
        assert_eq!(e.presence.live("proj").unwrap().state, State::Waiting);
        assert_eq!(e.published(), ["proj"]);
        e.presence.apply_facts(&[(A.into(), current)]);
        let out = e.outcomes();
        assert_eq!(
            &out[out.len() - 2..],
            [
                "interrupted (session file): an older turn, ignored",
                "interrupted (session file): → waiting"
            ],
            "nothing logged when nothing changes"
        );
        assert_eq!(e.presence.status().counters.session_file_facts, 1);
    }

    #[tokio::test]
    async fn the_sweep_closes_sessions_whose_process_is_gone() {
        let mut e = env();
        e.presence
            .report(Some(300), report(Event::Stop, A, None))
            .unwrap();
        e.fake.process(500, UID, 50, 50, &["claude"]);
        e.fake.process(510, UID, 500, 51, &["ccwm", "hook", "Stop"]);
        e.presence
            .report(Some(510), report(Event::Stop, B, None))
            .unwrap();
        assign_now(
            &e.presence,
            vec![
                (key(&e, 100), Ok("p".into())),
                (key(&e, 500), Err(store::NOT_REGISTERED)),
            ],
        );
        assert!(e.presence.sweep().is_empty(), "both alive");
        e.published();
        e.fake.remove(100);
        e.fake.process(500, UID, 50, 99, &["claude"]);
        let mut closed = e.presence.sweep();
        closed.sort();
        assert_eq!(closed, [A, B]);
        assert_eq!(e.presence.events().open, 0);
        assert_eq!(e.published(), ["p"]);
        assert!(e.rows().await.is_empty());
        assert!(e.outcomes().ends_with(&[
            "closed: process gone".to_string(),
            "closed: process gone".to_string()
        ]));
    }

    #[tokio::test]
    async fn a_zombie_is_gone_and_a_new_process_takes_the_session_over() {
        let e = env();
        e.presence
            .report(Some(300), report(Event::Stop, A, None))
            .unwrap();
        e.fake
            .process_full(100, "claude", UID, UID, 50, 20, 'Z', &[b"claude"]);
        e.fake.process(600, UID, 50, 60, &["claude", "--resume", A]);
        e.fake.process(610, UID, 600, 61, &["ccwm", "hook", "Stop"]);
        let r = e
            .presence
            .report(
                Some(610),
                report(Event::Notification(Notice::IdlePrompt), A, None),
            )
            .unwrap();
        assert!(r.resolve, "a new process: resolved again");
        assert_eq!(e.rows().await, [(A.to_string(), 600)]);
        assert!(e.presence.sweep().is_empty());
        assert_eq!(e.outcomes(), ["opened: waiting", "new process: waiting"]);
    }

    #[tokio::test]
    async fn a_restart_restores_live_sessions_as_unknown_and_drops_the_others() {
        let e = env();
        e.fake.process(500, UID, 50, 50, &["claude"]);
        e.fake.process(510, UID, 500, 51, &["ccwm", "hook", "Stop"]);
        e.presence
            .report(Some(300), report(Event::UserPromptSubmit, A, None))
            .unwrap();
        e.presence
            .report(Some(510), report(Event::Stop, B, None))
            .unwrap();
        e.writer.flush().await.unwrap();
        e.fake.process(100, UID, 50, 20, &["claude", "--print"]);
        e.fake.remove(500);
        let restarted = e.restarted();
        assert_eq!(restarted.restore(&e.reader).await.unwrap(), (1, 1));
        assign_all(&restarted, "proj");
        restarted.set_show_noninteractive(true);
        assert_eq!(
            restarted.live("proj").unwrap().state,
            State::Unknown,
            "never guessed"
        );
        let v = restarted.events();
        assert_eq!(
            (v.open, v.open_noninteractive, v.counters.received),
            (1, 1, 0)
        );
        let mut outcomes: Vec<String> = v.events.iter().map(|l| l.outcome.clone()).collect();
        outcomes.sort();
        assert_eq!(
            outcomes,
            ["dropped at start: process gone", "restored: unknown"]
        );
        assert_eq!(e.rows().await, [(A.to_string(), 100)]);
        e.fake.set_boot_id("2d2c3b4a-0000-4000-8000-00000000b007");
        assert_eq!(e.restarted().restore(&e.reader).await.unwrap(), (0, 1));
        assert!(e.rows().await.is_empty());
        assert_eq!(BOOT.len(), 36);
    }

    #[tokio::test]
    async fn clear_session_index_empties_memory_and_database() {
        let mut e = env();
        e.presence
            .report(Some(300), report(Event::Stop, A, None))
            .unwrap();
        assign_all(&e.presence, "proj");
        assert_eq!(e.rows().await.len(), 1);
        e.published();
        e.writer.clear_session_index().await.unwrap();
        e.presence.clear();
        assert!(e.rows().await.is_empty());
        assert_eq!(e.presence.events().open, 0);
        assert_eq!(e.published(), ["proj"]);
        assert_eq!(
            e.outcomes().last().unwrap(),
            "cleared: 1 open session(s) forgotten"
        );
        e.presence
            .report(Some(300), report(Event::Stop, A, None))
            .unwrap();
        assert_eq!(e.presence.events().open, 1);
    }

    #[tokio::test]
    async fn the_cwd_reaches_only_the_open_sessions_table() {
        let e = env();
        e.presence
            .report(Some(300), report(Event::Stop, A, None))
            .unwrap();
        let view = serde_json::to_string(&e.presence.events()).unwrap()
            + &serde_json::to_string(&e.presence.status()).unwrap();
        assert!(!view.contains("CANARY"), "{view}");
        e.writer.flush().await.unwrap();
        let cwd: String = rusqlite::Connection::open(&e.db)
            .unwrap()
            .query_row("SELECT first_cwd FROM open_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cwd, "/home/u/dev/SYNTHETIC-CWD-CANARY");
    }

    // ---- v0.4.1: when a state began (REQUIREMENTS.md §24.1) -----------------------------------
    // The fake clock starts at 1,000 s; the files say `startedAt` 900 s.

    /// One session's start and whether it is a lower bound.
    fn start_of(p: &Presence, sid: &str) -> (i64, bool) {
        let l = p.session_live(sid).unwrap();
        (l.since, l.since_at_least)
    }

    /// A Presence over `e`'s database that loaded the stored starts, as the daemon does at start.
    async fn started(e: &Env, reg: &Registry) -> Presence {
        let p = e.restarted().with_registry(reg.0.path(), real_uid());
        p.load_registry_starts(&e.reader).await.unwrap();
        p
    }

    #[tokio::test]
    async fn a_new_state_starts_at_the_file_mtime() {
        let e = env();
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        e.clock.advance(100); // 1,100 s
        reg.file_at(100, A, BUSY, 1_050);
        p.refresh_registry();
        assert_eq!(
            start_of(&p, A),
            (1_050, true),
            "first read after a start: a lower bound"
        );
        reg.file_at(100, A, PERMISSION, 1_080);
        p.refresh_registry();
        assert_eq!(start_of(&p, A), (1_080, false), "seen while running: exact");
        assert_eq!(
            p.live("proj").map(|l| l.needs_approval_since),
            None,
            "(not assigned yet)"
        );
        assign_all(&p, "proj");
        let live = p.live("proj").unwrap();
        assert_eq!(
            (live.needs_approval_since, live.since_at_least),
            (Some(1_080), false)
        );
    }

    #[tokio::test]
    async fn a_rewrite_without_a_change_keeps_the_start() {
        let e = env();
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        reg.file_at(100, A, BUSY, 950);
        p.refresh_registry();
        e.clock.advance(100);
        reg.file_at(100, A, PERMISSION, 1_040);
        p.refresh_registry();
        reg.file_at(100, A, PERMISSION, 1_090);
        p.refresh_registry();
        assert_eq!(start_of(&p, A), (1_040, false));
    }

    #[tokio::test]
    async fn a_restart_keeps_the_start_of_an_unchanged_state() {
        let e = env();
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        reg.file_at(100, A, BUSY, 950);
        p.refresh_registry();
        e.clock.advance(100);
        reg.file_at(100, A, PERMISSION, 1_040);
        p.refresh_registry();
        e.writer.flush().await.unwrap();
        drop(p);
        e.clock.advance(5 * 86_400); // days later
        let again = started(&e, &reg).await;
        again.refresh_registry();
        assert_eq!(
            start_of(&again, A),
            (1_040, false),
            "the stored start, exact"
        );
    }

    #[tokio::test]
    async fn a_restart_after_a_rewrite_gives_a_lower_bound() {
        let e = env();
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        e.clock.advance(100);
        reg.file_at(100, A, PERMISSION, 1_040);
        p.refresh_registry();
        reg.file_at(100, A, BUSY, 1_041);
        p.refresh_registry();
        reg.file_at(100, A, PERMISSION, 1_042);
        p.refresh_registry();
        e.writer.flush().await.unwrap();
        drop(p);
        // While ccwm is down the file is rewritten (the state may have changed and come back).
        reg.file_at(100, A, PERMISSION, 1_070);
        e.clock.advance(100);
        let again = started(&e, &reg).await;
        again.refresh_registry();
        assert_eq!(start_of(&again, A), (1_070, true));
    }

    #[tokio::test]
    async fn a_restart_without_a_stored_row_gives_a_lower_bound() {
        let e = env();
        let reg = Registry::new();
        reg.file_at(100, A, PERMISSION, 960);
        let p = started(&e, &reg).await;
        p.refresh_registry();
        assert_eq!(start_of(&p, A), (960, true));
    }

    /// Final review, important 1: a lower bound stored by one run stays a lower bound at the
    /// next, even with the state and the file unchanged (the time was never known exactly).
    #[tokio::test]
    async fn a_lower_bound_stays_a_lower_bound_across_restarts() {
        let e = env();
        let reg = Registry::new();
        reg.file_at(100, A, PERMISSION, 960);
        let p = started(&e, &reg).await;
        p.refresh_registry();
        assert_eq!(start_of(&p, A), (960, true));
        e.writer.flush().await.unwrap();
        drop(p);
        for _ in 0..2 {
            let again = started(&e, &reg).await;
            again.refresh_registry();
            assert_eq!(start_of(&again, A), (960, true), "still only a lower bound");
            e.writer.flush().await.unwrap();
        }
    }

    /// Without a boot id, no start is stored or loaded: a process could not be told from one
    /// of an earlier boot with the same pid and start time (§24.1).
    #[tokio::test]
    async fn without_a_boot_id_no_start_is_stored_or_loaded() {
        let e = env();
        let reg = Registry::new();
        reg.file_at(100, A, PERMISSION, 960);
        let p = started(&e, &reg).await;
        p.refresh_registry();
        e.writer.flush().await.unwrap();
        drop(p);
        let rows = || {
            rusqlite::Connection::open(&e.db)
                .unwrap()
                .query_row("SELECT count(*) FROM registry_states", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!(rows(), 1, "control: stored with a boot id");
        e.fake.set_boot_id("");
        let blind = e.restarted().with_registry(reg.0.path(), real_uid());
        assert_eq!(
            blind.load_registry_starts(&e.reader).await.unwrap(),
            0,
            "nothing loaded"
        );
        reg.file_at(100, A, BUSY, 980);
        blind.refresh_registry();
        e.writer.flush().await.unwrap();
        assert_eq!(rows(), 1, "nothing new stored");
    }

    #[tokio::test]
    async fn an_mtime_outside_the_process_life_is_clamped() {
        let e = env();
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        reg.file_at(100, A, BUSY, 100); // before `startedAt` (900 s)
        p.refresh_registry();
        assert_eq!(start_of(&p, A).0, 900);
        reg.file_at(100, A, PERMISSION, 50_000); // after now (1,000 s)
        p.refresh_registry();
        assert_eq!(start_of(&p, A).0, 1_000);
    }

    #[tokio::test]
    async fn a_row_from_another_boot_never_matches() {
        let e = env();
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        reg.file_at(100, A, PERMISSION, 950);
        p.refresh_registry();
        e.writer.flush().await.unwrap();
        drop(p);
        e.fake.set_boot_id("2d2c3b4a-0000-4000-8000-00000000b007");
        let again = started(&e, &reg).await;
        again.refresh_registry();
        assert_eq!(
            start_of(&again, A),
            (950, true),
            "not the stored start: a lower bound"
        );
    }

    #[tokio::test]
    async fn stored_starts_leave_with_their_process_and_at_the_next_start() {
        let e = env();
        e.fake.process(500, UID, 50, 50, &["claude"]);
        let reg = Registry::new();
        let p = started(&e, &reg).await;
        reg.file_at(100, A, PERMISSION, 950);
        reg.file(500, B, Some(50), BUSY);
        p.refresh_registry();
        let rows = |e: &Env| {
            rusqlite::Connection::open(&e.db)
                .unwrap()
                .query_row("SELECT count(*) FROM registry_states", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        e.writer.flush().await.unwrap();
        assert_eq!(rows(&e), 2);
        // 500 exits: its file and its process go.
        reg.remove(500);
        e.fake.remove(500);
        p.refresh_registry();
        e.writer.flush().await.unwrap();
        assert_eq!(rows(&e), 1);
        drop(p);
        // 100 exits while ccwm is down: its row goes at the next start.
        reg.remove(100);
        e.fake.remove(100);
        let again = started(&e, &reg).await;
        again.refresh_registry();
        again.restore(&e.reader).await.unwrap();
        e.writer.flush().await.unwrap();
        assert_eq!(rows(&e), 0);
    }

    // ---- v0.3: the session registry (REQUIREMENTS.md §22) -------------------------------------

    /// A Claude Code config directory with a `sessions/` registry, written as Claude Code does
    /// (a new file renamed into place).
    struct Registry(tempfile::TempDir);

    impl Registry {
        fn new() -> Self {
            let d = tempfile::tempdir().unwrap();
            std::fs::create_dir(d.path().join("sessions")).unwrap();
            Self(d)
        }

        fn put(&self, name: &str, body: &str) {
            let staged = self.0.path().join("staged");
            std::fs::write(&staged, body).unwrap();
            std::fs::rename(staged, self.0.path().join("sessions").join(name)).unwrap();
        }

        fn file(&self, pid: u32, sid: &str, proc_start: Option<u64>, status: &str) {
            let ps = proc_start.map_or(String::new(), |s| format!(r#","procStart":"{s}""#));
            self.put(
                &format!("{pid}.json"),
                &format!(
                    r#"{{"pid":{pid},"sessionId":"{sid}","cwd":"/home/u/dev/SYNTHETIC-CWD-CANARY","startedAt":900000,"kind":"interactive","entrypoint":"cli","name":"SYNTHETIC-NAME-CANARY"{ps}{status}}}"#
                ),
            );
        }

        fn remove(&self, pid: u32) {
            std::fs::remove_file(self.0.path().join("sessions").join(format!("{pid}.json")))
                .unwrap();
        }

        /// Give `pid`'s file the modification time `secs` (whole seconds after the epoch).
        fn touch(&self, pid: u32, secs: u64) {
            std::fs::File::options()
                .write(true)
                .open(self.0.path().join("sessions").join(format!("{pid}.json")))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .unwrap();
        }

        /// Write `pid`'s file with `status` and give it the modification time `secs`.
        fn file_at(&self, pid: u32, sid: &str, status: &str, secs: u64) {
            self.file(pid, sid, Some(20), status);
            self.touch(pid, secs);
        }
    }

    const BUSY: &str = r#","status":"busy""#;
    const IDLE: &str = r#","status":"idle""#;
    const PERMISSION: &str = r#","status":"waiting","waitingFor":"permission prompt""#;

    #[tokio::test]
    async fn the_registry_opens_processes_and_counts_what_it_refuses() {
        let mut e = env();
        e.fake.set_boot_time(800); // process 110 (start 21 ticks) started at 800.21 s
        e.fake.process(110, UID, 50, 21, &["claude"]);
        e.fake.process(500, UID, 50, 40, &["bash"]);
        e.fake.process(700, UID, 50, 41, &["claude"]);
        let reg = Registry::new();
        reg.file(100, A, Some(20), BUSY); // exact
        reg.file(110, B, None, IDLE); // the fallback
        reg.file(500, A, Some(40), BUSY); // not Claude Code
        reg.file(600, A, Some(1), BUSY); // no such process
        reg.file(700, A, Some(999), BUSY); // another process holds the pid
        reg.put(".marker", "SYNTHETIC-MARKER-CANARY");
        let p = e.restarted().with_registry(reg.0.path(), real_uid());
        assert!(p.refresh_registry(), "new processes: resolve");
        assign_all(&p, "proj");
        let live = p.live("proj").unwrap();
        assert_eq!(
            (
                live.state,
                live.sessions,
                live.working,
                live.waiting,
                live.provenance
            ),
            (State::Working, 2, 1, 1, store::Provenance::Reported)
        );
        let st = p.registry_status();
        assert_eq!(
            (
                st.state,
                st.files,
                st.accepted,
                st.fallback_start_checks,
                st.other_entries
            ),
            (Some("recognized"), 5, 2, 1, 1)
        );
        assert_eq!(
            st.rejected.into_iter().collect::<Vec<_>>(),
            [("gone", 1), ("not_claude", 1), ("reused", 1)]
        );
        assert!(
            e.rows().await.is_empty(),
            "registry-only processes are not persisted"
        );
        // `registry.view` (§22.8): the accepted processes only, with the state as read, and
        // the directory read; its counts are the status's.
        let view = p.registry_view();
        assert_eq!(view.status, p.registry_status());
        assert_eq!(view.config_dir.as_deref(), Some(reg.0.path()));
        let mut seen: Vec<(u32, &str, Option<registry::Status>)> = view
            .entries
            .iter()
            .map(|o| (o.pid, o.session_id.as_str(), o.status))
            .collect();
        seen.sort_unstable_by_key(|v| v.0);
        assert_eq!(
            seen,
            [
                (100, A, Some(registry::Status::Busy)),
                (110, B, Some(registry::Status::Idle))
            ]
        );
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("CANARY"), "no cwd or name: {json}");
        assert_eq!(
            e.outcomes_of(&p),
            ["registry: opened: working", "registry: opened: waiting"]
        );
        // The approval dialog, then the approval: at once, from the file.
        e.published();
        reg.file(100, A, Some(20), PERMISSION);
        assert!(!p.refresh_registry());
        assert_eq!(p.live("proj").unwrap().state, State::NeedsApproval);
        assert_eq!(e.published(), ["proj"]);
        reg.file(100, A, Some(20), BUSY);
        p.refresh_registry();
        assert_eq!(p.session_live(A).unwrap().state, State::Working);
        // Process 110 exits: its file goes, then the process.
        reg.remove(110);
        e.fake.remove(110);
        p.refresh_registry();
        assert_eq!(p.events().open, 1);
        // Nothing of the files' text reaches a view.
        let shown = serde_json::to_string(&p.events()).unwrap()
            + &serde_json::to_string(&p.status()).unwrap()
            + &serde_json::to_string(&p.registry_status()).unwrap()
            + &serde_json::to_string(&p.live("proj")).unwrap();
        assert!(!shown.contains("CANARY"), "{shown}");
    }

    /// §22.4, the cheap path: a file unchanged since the last read accepted it, whose process has
    /// the same identity, keeps that verdict with one liveness check. A rewritten file, a new
    /// process under the same pid (reuse) and a zombie are all checked in full.
    #[tokio::test]
    async fn an_unchanged_registry_file_gets_the_liveness_check_only_and_pid_reuse_is_still_caught()
    {
        let e = env(); // claude 100, started at 20 ticks
        let reg = Registry::new();
        reg.file(100, A, Some(20), BUSY);
        let p = e.restarted().with_registry(reg.0.path(), real_uid());
        assert!(p.refresh_registry());
        assign_all(&p, "proj");
        let read = |p: &Presence| {
            let st = p.registry_status();
            (st.accepted, st.rejected.into_iter().collect::<Vec<_>>())
        };
        assert_eq!(read(&p), (1, vec![]));

        // Taken: the same process (pid and start time) with another command line is not looked
        // at again while its file is unchanged.
        e.fake.process(100, UID, 50, 20, &["bash"]);
        p.refresh_registry();
        assert_eq!(read(&p), (1, vec![]), "unchanged file, same process");
        assert_eq!(p.live("proj").unwrap().state, State::Working);
        // A rewritten file (even with the same content) is checked in full.
        reg.file(100, A, Some(20), BUSY);
        p.refresh_registry();
        assert_eq!(
            read(&p),
            (0, vec![("not_claude", 1)]),
            "rewritten: full check"
        );
        e.fake.process(100, UID, 50, 20, &["claude"]);
        reg.file(100, A, Some(20), BUSY);
        p.refresh_registry();
        assert_eq!(read(&p), (1, vec![]));

        // Pid reuse with the file left as it was: another process (start 25) holds pid 100.
        e.fake.process(100, UID, 50, 25, &["claude"]);
        p.refresh_registry();
        assert_eq!(
            read(&p),
            (0, vec![("reused", 1)]),
            "the cheap path's identity check fails, the full check refuses it"
        );
        assert!(p.session_live(A).is_none(), "the old process is closed");

        // A zombie with its file unchanged: gone.
        reg.file(100, A, Some(25), BUSY);
        p.refresh_registry();
        assert_eq!(read(&p), (1, vec![]));
        e.fake
            .process_full(100, "claude", UID, UID, 50, 25, 'Z', &[b"claude"]);
        p.refresh_registry();
        assert_eq!(read(&p), (0, vec![("gone", 1)]));
        assert!(p.session_live(A).is_none());
    }

    /// The 5 s tick does both: a hook-known process that exited is closed, and the registry is
    /// read (a new process in it: resolve).
    #[tokio::test]
    async fn the_tick_sweeps_and_reads_the_registry() {
        let e = env();
        e.fake.process(500, UID, 50, 50, &["claude"]);
        e.fake.process(510, UID, 500, 51, &["ccwm", "hook", "Stop"]);
        let reg = Registry::new();
        let p = e.restarted().with_registry(reg.0.path(), real_uid());
        p.report(Some(510), report(Event::Stop, B, None)).unwrap();
        assert_eq!(p.events().open, 1);
        e.fake.remove(500);
        reg.file(100, A, Some(20), BUSY);
        assert!(
            p.sweep_and_read_registry(),
            "the registry's new process: resolve"
        );
        assert_eq!(p.registry_status().accepted, 1);
        assert_eq!(p.events().open, 1, "B's process is gone, A's is open");
        assign_all(&p, "proj");
        assert!(p.session_live(B).is_none());
        assert_eq!(p.session_live(A).unwrap().state, State::Working);
    }

    #[tokio::test]
    async fn at_start_the_registry_is_read_first_and_restore_skips_what_it_knows() {
        let e = env();
        e.fake.process(500, UID, 50, 50, &["claude"]);
        e.fake.process(510, UID, 500, 51, &["ccwm", "hook", "Stop"]);
        e.presence
            .report(Some(300), report(Event::UserPromptSubmit, A, None))
            .unwrap();
        e.presence
            .report(Some(510), report(Event::Stop, B, None))
            .unwrap();
        e.writer.flush().await.unwrap();
        let reg = Registry::new();
        reg.file(100, A, Some(20), IDLE);
        let restarted = e.restarted().with_registry(reg.0.path(), real_uid());
        restarted.refresh_registry();
        assert_eq!(
            restarted.restore(&e.reader).await.unwrap(),
            (1, 0),
            "B restored; A was known from the registry"
        );
        assign_all(&restarted, "proj");
        assert_eq!(
            restarted.session_live(A).map(|l| (l.state, l.provenance)),
            Some((State::Waiting, store::Provenance::Reported)),
            "not unknown: the registry said"
        );
        assert_eq!(
            restarted.session_live(B).map(|l| (l.state, l.provenance)),
            Some((State::Unknown, store::Provenance::Process))
        );
        assert_eq!(e.rows().await.len(), 2, "A's row stays (hook-known)");
    }

    #[tokio::test]
    async fn without_a_registry_directory_nothing_changes() {
        let e = env();
        let dir = tempfile::tempdir().unwrap();
        let p = e.restarted().with_registry(dir.path(), real_uid());
        assert!(!p.refresh_registry());
        assert_eq!(p.registry_status().state, Some("absent"));
        assert_eq!(
            e.restarted().registry_status().state,
            None,
            "no registry configured"
        );
        assert!(!e.restarted().refresh_registry());
    }

    #[tokio::test]
    async fn a_full_debug_log_fits_in_one_socket_response() {
        let e = env();
        for _ in 0..store::LOG_SIZE {
            e.presence
                .report(
                    Some(999_999),
                    report(
                        Event::Notification(Notice::PermissionPrompt),
                        A,
                        Some(4_194_304),
                    ),
                )
                .unwrap_err();
        }
        e.clock.advance(1_000_000_000);
        let v = e.presence.events();
        assert_eq!(v.events.len(), store::LOG_SIZE);
        let line = crate::ipc::protocol::encode_response(&Ok(serde_json::to_value(&v).unwrap()));
        assert!(
            line.len() < crate::client::MAX_RESPONSE_BYTES as usize * 3 / 4,
            "{} bytes",
            line.len()
        );
    }
}
