//! The open Claude Code processes of the activity indicator, without I/O (REQUIREMENTS.md
//! §21.2a, §21.6, §21.7, §22.5, §22.6).
//!
//! **One record per process** (identity: pid, start time, boot id), holding one session id at a
//! time. A record has two parts: the **hook state** — the v0.2 state machine over hook events and
//! the ends of a turn recorded in session files — and the **registry part**, the state Claude
//! Code itself reports in its session registry (§22). The state shown is the registry's while
//! the process has a valid registry file with a status, else the hook state; every state carries
//! its source ([`Provenance`]). Nothing is ever derived from a timeout.
//!
//! Several processes may hold the same session id (a session continued in a second terminal):
//! the session's state is the most urgent of theirs, and each process closes on its own.
//!
//! Also here: the per-project aggregate and the three filters, the limits (256 interactive and,
//! apart from them, 64 non-interactive processes), the counters and the debug log of recent
//! events (`ccwm hooks events`).

use super::proc::{Found, Identity};
use crate::claude::hook::{Event, Notice, Report, Source};
use crate::claude::parse::{TurnEnd, TurnFact};
use crate::claude::registry::{Entry, Status, WaitingFor};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// At most this many interactive processes are tracked (§22.6).
pub const MAX_INTERACTIVE: usize = 256;
/// Apart from them, at most this many non-interactive (hidden) ones (§22.6): a fan-out of
/// `claude -p` runs can never keep an interactive session out.
pub const MAX_NONINTERACTIVE: usize = 64;
/// The debug log keeps this many entries (the newest).
pub const LOG_SIZE: usize = 256;
/// The unassigned reason of a session whose project root is not registered (yet): the session
/// file registers it (§4.3); hook events and the registry never do.
pub const NOT_REGISTERED: &str = "not_registered";

/// Why an event was refused (§21.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Malformed,
    NoClaudeAncestor,
    PidMismatch,
    Limit,
    /// The `ccwm hook` process that connected was gone (or its pid reused) when the daemon
    /// handled its event (v0.2 review L7): nothing can be said about its ancestry.
    ClientGone,
}

impl Refusal {
    pub const ALL: [Self; 5] = [
        Self::Malformed,
        Self::NoClaudeAncestor,
        Self::PidMismatch,
        Self::Limit,
        Self::ClientGone,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::NoClaudeAncestor => "no_claude_ancestor",
            Self::PidMismatch => "pid_mismatch",
            Self::Limit => "limit",
            Self::ClientGone => "client_gone",
        }
    }
}

/// A process's activity (§21.6, §22.5), in the order of the aggregate (most urgent first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    NeedsApproval,
    /// A question or a dialog waits for the user's answer ("Needs your answer"; registry only).
    NeedsInput,
    Working,
    /// A background task runs after the turn ended (registry only).
    WorkingBackground,
    Waiting,
    Unknown,
}

impl State {
    pub const ALL: [Self; 6] = [
        Self::NeedsApproval,
        Self::NeedsInput,
        Self::Working,
        Self::WorkingBackground,
        Self::Waiting,
        Self::Unknown,
    ];

    /// The project's place when live sessions come first (§21.8, §22.6): 0 leads. Needs approval
    /// and needs input are one urgent group; both working states one group.
    pub fn rank(self) -> i64 {
        match self {
            Self::NeedsApproval | Self::NeedsInput => 0,
            Self::Working | Self::WorkingBackground => 1,
            Self::Waiting => 2,
            Self::Unknown => 3,
        }
    }

    /// The state named by [`Self::as_str`] (a stored start, v0.4.1).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NeedsApproval => "needs_approval",
            Self::NeedsInput => "needs_input",
            Self::Working => "working",
            Self::WorkingBackground => "working_background",
            Self::Waiting => "waiting",
            Self::Unknown => "unknown",
        }
    }
}

/// Where a shown state comes from (§22.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Claude Code's own session registry.
    Reported,
    /// A hook event.
    Hook,
    /// An end of a turn recorded in the session file (§21.2a).
    Recorded,
    /// Only that the process runs: the state is not known.
    Process,
}

/// The state an event leads to from `current` (`None`: not tracked), ignoring staleness
/// (ARCHITECTURE.md §15, the state machine). `SessionEnd` is handled by the caller. Hook events
/// only ever lead to needs approval, working, waiting or unknown.
pub fn next_state(current: Option<State>, event: Event) -> State {
    match event {
        Event::SessionStart(Source::Compact) => current.unwrap_or(State::Unknown),
        Event::SessionStart(_) => State::Waiting,
        Event::UserPromptSubmit => State::Working,
        Event::Notification(Notice::PermissionPrompt) => State::NeedsApproval,
        Event::Notification(Notice::IdlePrompt) | Event::Stop | Event::StopFailure => {
            State::Waiting
        }
        // A turn that ended stays ended until the next prompt *(choice, for review)*.
        Event::PostToolUse | Event::PostToolUseFailure | Event::PostToolBatch => match current {
            Some(State::Waiting) => State::Waiting,
            _ => State::Working,
        },
        Event::SessionEnd => current.unwrap_or(State::Unknown),
    }
}

/// The state a registry file reports (§22.5), or `None` when it has no `status` yet.
pub fn registry_state(status: Option<Status>, waiting_for: Option<WaitingFor>) -> Option<State> {
    Some(match status? {
        Status::Busy => State::Working,
        Status::Shell => State::WorkingBackground,
        Status::Idle => State::Waiting,
        Status::Waiting => match waiting_for {
            Some(
                WaitingFor::PermissionPrompt
                | WaitingFor::WorkerRequest
                | WaitingFor::SandboxRequest,
            ) => State::NeedsApproval,
            Some(WaitingFor::InputNeeded | WaitingFor::DialogOpen) => State::NeedsInput,
            Some(WaitingFor::Other) | None => State::Unknown,
        },
        Status::Other => State::Unknown,
    })
}

/// The hook state of a process: the v0.2 state machine (§21.6) and the recorded facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookState {
    pub state: State,
    /// When `state` was entered: whole seconds (shown) and milliseconds (orders the recorded
    /// facts, §21.2a).
    pub since: i64,
    pub since_ms: i64,
    /// The current turn's prompt id (`UserPromptSubmit`), when known.
    pub prompt_id: Option<String>,
    /// `Hook`, `Recorded`, or `Process` (no event yet: unknown).
    pub source: Provenance,
}

impl HookState {
    fn new(state: State, now_ms: i64, source: Provenance) -> Self {
        Self {
            state,
            since: now_ms.div_euclid(1000),
            since_ms: now_ms,
            prompt_id: None,
            source,
        }
    }

    fn enter(&mut self, state: State, now_ms: i64, source: Provenance) -> bool {
        if self.state == state {
            return false;
        }
        self.state = state;
        self.since = now_ms.div_euclid(1000);
        self.since_ms = now_ms;
        self.source = source;
        true
    }
}

/// What the process's registry file says (§22.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegPart {
    /// `None`: the file has no `status` yet; the hook state applies meanwhile.
    pub state: Option<State>,
    /// When `state` began (§24.1): the modification time of the file that first showed it,
    /// clamped to the process's life — or, across a restart, the stored start.
    pub since: i64,
    /// `since` is a lower bound: the file may have been rewritten while ccwm was not reading it.
    pub since_at_least: bool,
    /// The file's modification time (nanoseconds) when it was last read.
    pub file_mtime_ns: i64,
    /// The session id the file named last: a change is a new session in this process (`/clear`).
    pub file_session: String,
}

impl RegPart {
    /// What to store for this part (§24.1), or nothing while the file has no state.
    fn stored(&self, identity: &Identity) -> Option<StoredStart> {
        self.state.map(|state| StoredStart {
            identity: identity.clone(),
            state,
            since: self.since,
            since_at_least: self.since_at_least,
            file_mtime_ns: self.file_mtime_ns,
        })
    }
}

/// An open Claude Code process.
#[derive(Clone, PartialEq, Eq)]
pub struct Open {
    pub identity: Identity,
    /// The session the process holds now.
    pub session_id: String,
    pub interactive: bool,
    /// The cwd of the session's first event or of the registry file (untrusted; never logged).
    pub first_cwd: String,
    pub opened_at: i64,
    pub hook: HookState,
    pub registry: Option<RegPart>,
    /// A hook event was applied: the process is persisted (a registry-only one is read again at
    /// start instead).
    pub hooked: bool,
    /// The registered project the first cwd names, or why there is none (`unassigned`); both
    /// `None` until it was resolved.
    pub project: Option<String>,
    pub unassigned: Option<&'static str>,
}

impl Open {
    /// A process opened at `now_ms` holding `session_id`, its hook state `state`.
    pub fn new(
        identity: Identity,
        session_id: String,
        interactive: bool,
        first_cwd: String,
        now_ms: i64,
        state: State,
    ) -> Self {
        Self {
            identity,
            session_id,
            interactive,
            first_cwd,
            opened_at: now_ms.div_euclid(1000),
            hook: HookState::new(state, now_ms, Provenance::Hook),
            registry: None,
            hooked: false,
            project: None,
            unassigned: None,
        }
    }

    /// The state shown, since when (seconds), and where it comes from (§22.5).
    pub fn shown(&self) -> (State, i64, Provenance) {
        match &self.registry {
            Some(RegPart {
                state: Some(s),
                since,
                ..
            }) => (*s, *since, Provenance::Reported),
            _ => (self.hook.state, self.hook.since, self.hook.source),
        }
    }

    /// Whether the time [`Self::shown`] gives is a lower bound (a registry state first read after
    /// a start, §24.1).
    pub fn shown_at_least(&self) -> bool {
        matches!(
            &self.registry,
            Some(RegPart {
                state: Some(_),
                since_at_least: true,
                ..
            })
        )
    }

    fn visible(&self, show_noninteractive: bool) -> bool {
        self.interactive || show_noninteractive
    }

    /// The process takes `session_id` (a new session in the same process): a fresh hook state,
    /// the new cwd, the project to be resolved again.
    fn switch_session(&mut self, session_id: &str, cwd: &str, state: State, now_ms: i64) {
        self.session_id = session_id.to_string();
        self.first_cwd = cwd.to_string();
        self.hook = HookState::new(state, now_ms, Provenance::Hook);
        self.project = None;
        self.unassigned = None;
    }
}

impl std::fmt::Debug for Open {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Open")
            .field("identity", &self.identity)
            .field("session_id", &self.session_id)
            .field("interactive", &self.interactive)
            .field(
                "first_cwd",
                &format_args!("<{} bytes>", self.first_cwd.len()),
            )
            .field("opened_at", &self.opened_at)
            .field("hook", &self.hook)
            .field("registry", &self.registry)
            .field("hooked", &self.hooked)
            .field("project", &self.project)
            .field("unassigned", &self.unassigned)
            .finish()
    }
}

/// What an accepted event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A session not tracked in this process is open now, in this hook state.
    Opened(State),
    /// The session moved here from a process that is gone.
    NewProcess(State),
    /// The hook state changed.
    Changed(State),
    /// Nothing changed.
    Unchanged(State),
    /// The event belongs to an older prompt than the current one: ignored, counted.
    Stale,
    /// `SessionEnd`: the process's session is closed.
    Closed,
    /// `SessionEnd` for a session that was not open.
    Ignored,
    /// `SessionEnd` from a process that does not hold the session while one that does still runs
    /// (the same session resumed in a second terminal; v0.2 review L1): ignored.
    OtherProcess,
}

impl Outcome {
    pub fn text(self) -> String {
        match self {
            Self::Opened(s) => format!("opened: {}", s.as_str()),
            Self::NewProcess(s) => format!("new process: {}", s.as_str()),
            Self::Changed(s) => format!("→ {}", s.as_str()),
            Self::Unchanged(s) => format!("unchanged: {}", s.as_str()),
            Self::Stale => "stale (an older prompt)".into(),
            Self::Closed => "closed".into(),
            Self::Ignored => "ignored (not open)".into(),
            Self::OtherProcess => "ignored (another process)".into(),
        }
    }
}

/// What a recorded fact did (§21.2a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactOutcome {
    /// A process of the session was in `working`, `needs_approval` or `unknown`: it waits now.
    Applied,
    /// The fact belongs to an older turn (another prompt id, or older than the state).
    OlderTurn,
    /// Waiting already, or the session is not open: nothing to do.
    Nothing,
}

/// What the database must do after a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Persist {
    Put(Box<Open>),
    /// The processes are gone: their rows go (open sessions and stored starts).
    Delete(Vec<Identity>),
    /// A registry state's start (§24.1): kept across a restart.
    RegPut(StoredStart),
    /// Stored starts that no longer apply (a file gone while its process runs; at start, those
    /// whose process was not found).
    RegDelete(Vec<Identity>),
}

/// A registry state's start as stored (§24.1, migration 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredStart {
    pub identity: Identity,
    pub state: State,
    pub since: i64,
    /// `since` was only a lower bound when stored: it stays one (never promoted to exact).
    pub since_at_least: bool,
    pub file_mtime_ns: i64,
}

/// An applied event: its outcome, the persistence it needs, the projects whose aggregate may
/// have changed (to publish), and the sessions it ended because their process holds another
/// one now (`SessionStart`, or an event of another session from the same process: one process
/// holds one session; v0.2 review L2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub outcome: Outcome,
    pub persist: Vec<Persist>,
    pub projects: Vec<String>,
    pub replaced: Vec<String>,
}

/// One line of the debug log: names, times and ids only — never a cwd, a pid or any text from a
/// session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: i64,
    /// The hook event; `None` for what the daemon did on its own (a process gone, a restore at
    /// start, a fact from a session file, the registry, "Clear session index").
    pub event: Option<&'static str>,
    /// `SessionStart`'s source or `Notification`'s type.
    pub detail: Option<&'static str>,
    pub session_id: Option<String>,
    /// Whether `ccwm hook` sent `CLAUDE_PID` (`None` when unknown or not an event).
    pub claude_pid_sent: Option<bool>,
    pub outcome: String,
}

/// The counters of §21.10 and §22.6.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Counters {
    pub received: u64,
    /// Events of an older prompt than their session's current one.
    pub stale: u64,
    /// Recorded facts from session files that ended a turn (§21.2a).
    pub session_file_facts: u64,
    pub refused: Refused,
    /// Processes not tracked because their kind's limit was reached (hook events and the
    /// registry alike; §22.6).
    pub limit_interactive: u64,
    pub limit_noninteractive: u64,
    /// Hook events that changed a process's hook state while its registry state was shown and
    /// differed (debugging the two sources; §22.5).
    pub disagreements: u64,
    pub last_event_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Refused {
    pub malformed: u64,
    pub no_claude_ancestor: u64,
    pub pid_mismatch: u64,
    pub limit: u64,
    pub client_gone: u64,
}

impl Refused {
    fn slot(&mut self, r: Refusal) -> &mut u64 {
        match r {
            Refusal::Malformed => &mut self.malformed,
            Refusal::NoClaudeAncestor => &mut self.no_claude_ancestor,
            Refusal::PidMismatch => &mut self.pid_mismatch,
            Refusal::Limit => &mut self.limit,
            Refusal::ClientGone => &mut self.client_gone,
        }
    }
}

/// A project's open processes as cards and rows show them (REQUIREMENTS.md §21.8, §22.10): no
/// path, pid, id or text — states, counts, times and provenance only, so privacy mode shows it
/// unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveView {
    /// The most urgent state of its shown processes.
    pub state: State,
    /// Shown open processes.
    pub sessions: u32,
    pub needs_approval: u32,
    pub needs_input: u32,
    pub working: u32,
    pub working_background: u32,
    pub waiting: u32,
    pub unknown: u32,
    /// When the one process entered its state (only with one).
    pub since: Option<i64>,
    /// The earliest entry into "needs approval" / "needs input" / "working on a background task"
    /// ("· N min", "· N h").
    pub needs_approval_since: Option<i64>,
    pub needs_input_since: Option<i64>,
    pub working_background_since: Option<i64>,
    /// Where `state` comes from (the most urgent process's source).
    pub provenance: Provenance,
    /// A time above is a lower bound (§24.1). Absent when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub since_at_least: bool,
}

/// One session's state for the detail panel: the most urgent of its processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionLive {
    pub state: State,
    pub since: i64,
    pub provenance: Provenance,
    /// `since` is a lower bound (§24.1). Absent when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub since_at_least: bool,
}

/// The toolbar filters (§21.8, §22.6): "Waiting for me" (waiting, needs approval, needs input),
/// "Working" (working, also on a background task), "Open" (any state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveFilter {
    WaitingForMe,
    Working,
    Open,
}

impl LiveFilter {
    pub const ALL: [Self; 3] = [Self::WaitingForMe, Self::Working, Self::Open];

    /// The `live` query value.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "waiting" => Some(Self::WaitingForMe),
            "working" => Some(Self::Working),
            "open" => Some(Self::Open),
            _ => None,
        }
    }

    pub fn matches(self, state: State) -> bool {
        match self {
            Self::WaitingForMe => matches!(
                state,
                State::Waiting | State::NeedsApproval | State::NeedsInput
            ),
            Self::Working => matches!(state, State::Working | State::WorkingBackground),
            Self::Open => true,
        }
    }
}

/// Open processes by state for `ccwm status` (shown ones only), the hidden non-interactive ones,
/// and the unassigned ones by reason.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OpenCounts {
    pub open: u32,
    pub needs_approval: u32,
    pub needs_input: u32,
    pub working: u32,
    pub working_background: u32,
    pub waiting: u32,
    pub unknown: u32,
    pub hidden_noninteractive: u32,
    pub unassigned: BTreeMap<&'static str, u32>,
}

impl OpenCounts {
    fn count(&mut self, state: State) {
        *match state {
            State::NeedsApproval => &mut self.needs_approval,
            State::NeedsInput => &mut self.needs_input,
            State::Working => &mut self.working,
            State::WorkingBackground => &mut self.working_background,
            State::Waiting => &mut self.waiting,
            State::Unknown => &mut self.unknown,
        } += 1;
    }
}

/// A valid registry file of a recognized process, as [`Store::apply_registry`] takes it.
#[derive(Debug, Clone)]
pub struct RegItem {
    pub found: Found,
    pub session_id: String,
    pub cwd: String,
    pub state: Option<State>,
    /// The file's modification time (nanoseconds) and the process's `startedAt` (milliseconds).
    pub file_mtime_ns: i64,
    pub started_at_ms: f64,
}

impl RegItem {
    pub fn new(found: Found, entry: &Entry) -> Self {
        Self {
            found,
            session_id: entry.session_id.clone(),
            cwd: entry.cwd.clone(),
            state: registry_state(entry.status, entry.waiting_for),
            file_mtime_ns: entry.file.mtime_ns,
            started_at_ms: entry.started_at_ms,
        }
    }

    /// When the file's state began, as far as the file says (§24.1): its modification time,
    /// clamped to the process's life (`startedAt` to now), in whole seconds.
    fn file_start(&self, now_ms: i64) -> i64 {
        let now = now_ms.div_euclid(1000);
        #[allow(clippy::cast_possible_truncation)]
        let started = (self.started_at_ms / 1000.0).floor() as i64;
        self.file_mtime_ns
            .div_euclid(1_000_000_000)
            .clamp(started.min(now), now)
    }
}

/// What a registry pass changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegApplied {
    pub projects: Vec<String>,
    /// A process opened or took another session: projects are to be resolved.
    pub resolve: bool,
    pub persist: Vec<Persist>,
    pub opened: usize,
    pub closed: usize,
}

#[derive(Debug, Default)]
pub struct Store {
    processes: HashMap<Identity, Open>,
    log: VecDeque<LogEntry>,
    seq: u64,
    counters: Counters,
    /// The sequence number of the last project resolution started ([`Self::cwds`]) and of the
    /// newest one applied ([`Self::assign`]): an older result never overwrites a newer one
    /// (v0.2 review L8).
    resolutions_started: u64,
    resolution_applied: u64,
    /// The registry starts stored by the previous run (§24.1), taken as their processes are seen
    /// again on the first pass.
    stored_starts: HashMap<Identity, StoredStart>,
    /// Registry passes since the start (or since "Clear session index"): a state first read on
    /// pass 0 may have begun before ccwm read the file.
    registry_passes: u64,
}

impl Store {
    /// Room for one more process of this kind (§22.6)? Counts the overflow when there is none.
    fn has_room(&mut self, interactive: bool) -> bool {
        let used = self
            .processes
            .values()
            .filter(|o| o.interactive == interactive)
            .count();
        let room = used
            < if interactive {
                MAX_INTERACTIVE
            } else {
                MAX_NONINTERACTIVE
            };
        if !room {
            if interactive {
                self.counters.limit_interactive += 1;
            } else {
                self.counters.limit_noninteractive += 1;
            }
        }
        room
    }

    /// An event that passed validation and the process walk, at `now_ms`. `alive` says whether
    /// another process holding the same session still runs.
    pub fn apply(
        &mut self,
        report: &Report,
        found: &Found,
        now_ms: i64,
        alive: impl Fn(&Identity) -> bool,
    ) -> Result<Applied, Refusal> {
        let sid = &report.session_id;
        let key = &found.identity;
        let applied = |outcome, persist, projects: Vec<String>, replaced| Applied {
            outcome,
            persist,
            projects,
            replaced,
        };
        if report.event == Event::SessionEnd {
            if self
                .processes
                .get(key)
                .is_some_and(|o| &o.session_id == sid)
            {
                let o = self.processes.remove(key).expect("checked above");
                return Ok(applied(
                    Outcome::Closed,
                    vec![Persist::Delete(vec![key.clone()])],
                    o.project.into_iter().collect(),
                    vec![],
                ));
            }
            // Not this process's session. Processes that hold it and are gone may be ended by
            // the one that reports for it; while one that holds it runs, nothing (L1).
            let holders: Vec<Identity> = self
                .processes
                .iter()
                .filter(|(_, o)| &o.session_id == sid)
                .map(|(k, _)| k.clone())
                .collect();
            if holders.is_empty() {
                return Ok(applied(Outcome::Ignored, vec![], vec![], vec![]));
            }
            if holders.iter().any(&alive) {
                return Ok(applied(Outcome::OtherProcess, vec![], vec![], vec![]));
            }
            let projects = holders
                .iter()
                .filter_map(|k| self.processes.remove(k)?.project)
                .collect();
            return Ok(applied(
                Outcome::Closed,
                vec![Persist::Delete(holders)],
                projects,
                vec![],
            ));
        }
        let exempt = matches!(
            report.event,
            Event::SessionStart(_) | Event::UserPromptSubmit
        );
        if let Some(open) = self.processes.get_mut(key) {
            if &open.session_id != sid {
                // One process holds one session: this one moved on (`/clear`, `/resume`, or the
                // first event after a lost `SessionStart`).
                let old = open.session_id.clone();
                let mut projects: Vec<String> = open.project.iter().cloned().collect();
                let state = next_state(None, report.event);
                open.switch_session(sid, &report.cwd, state, now_ms);
                if !matches!(report.event, Event::SessionStart(_)) {
                    open.hook.prompt_id.clone_from(&report.prompt_id);
                }
                open.hooked = true;
                projects.sort();
                return Ok(applied(
                    Outcome::Opened(state),
                    vec![Persist::Put(Box::new(open.clone()))],
                    projects,
                    vec![old],
                ));
            }
            let mut persist = Vec::new();
            if !open.hooked {
                open.hooked = true;
                persist.push(Persist::Put(Box::new(open.clone())));
            }
            let stale = !exempt
                && matches!((&report.prompt_id, &open.hook.prompt_id), (Some(p), Some(c)) if p != c);
            if stale {
                self.counters.stale += 1;
                return Ok(applied(Outcome::Stale, persist, vec![], vec![]));
            }
            match report.event {
                Event::UserPromptSubmit => open.hook.prompt_id.clone_from(&report.prompt_id),
                Event::SessionStart(Source::Compact) => {}
                Event::SessionStart(_) => open.hook.prompt_id = None,
                // Not known (restored, hooks added during a turn): the event tells the turn.
                _ if open.hook.prompt_id.is_none() => {
                    open.hook.prompt_id.clone_from(&report.prompt_id);
                }
                _ => {}
            }
            let to = next_state(Some(open.hook.state), report.event);
            let changed = open.hook.enter(to, now_ms, Provenance::Hook);
            if changed && matches!(open.registry, Some(RegPart { state: Some(r), .. }) if r != to) {
                self.counters.disagreements += 1;
            }
            let outcome = if changed {
                Outcome::Changed(to)
            } else {
                Outcome::Unchanged(to)
            };
            let projects = if changed {
                open.project.iter().cloned().collect()
            } else {
                Vec::new()
            };
            return Ok(applied(outcome, persist, projects, vec![]));
        }
        // A new process. If the session was in processes that are gone, it moved here.
        let gone: Vec<Identity> = self
            .processes
            .iter()
            .filter(|(k, o)| &o.session_id == sid && !alive(k))
            .map(|(k, _)| k.clone())
            .collect();
        // A session moving from a gone process frees that process's place.
        if gone.is_empty() && !self.has_room(found.interactive) {
            return Err(Refusal::Limit);
        }
        let mut open = Open::new(
            key.clone(),
            sid.clone(),
            found.interactive,
            report.cwd.clone(),
            now_ms,
            next_state(None, report.event),
        );
        open.hooked = true;
        let mut persist = Vec::new();
        let mut projects = Vec::new();
        let mut outcome = Outcome::Opened(open.hook.state);
        if let Some(prev) = gone.first().and_then(|k| self.processes.get(k)).cloned() {
            // Carry the session over: its cwd, opening time and current turn.
            open.first_cwd = prev.first_cwd;
            open.opened_at = prev.opened_at;
            open.hook = prev.hook;
            open.project = prev.project;
            open.unassigned = prev.unassigned;
            if !exempt
                && matches!((&report.prompt_id, &open.hook.prompt_id), (Some(p), Some(c)) if p != c)
            {
                self.counters.stale += 1;
            } else {
                if open.hook.prompt_id.is_none() || report.event == Event::UserPromptSubmit {
                    open.hook.prompt_id.clone_from(&report.prompt_id);
                }
                if matches!(report.event, Event::SessionStart(s) if s != Source::Compact) {
                    open.hook.prompt_id = None;
                }
                let to = next_state(Some(open.hook.state), report.event);
                open.hook.enter(to, now_ms, Provenance::Hook);
            }
            outcome = Outcome::NewProcess(open.hook.state);
            for k in &gone {
                projects.extend(self.processes.remove(k).and_then(|o| o.project));
            }
            persist.push(Persist::Delete(gone));
        } else if !matches!(report.event, Event::SessionStart(_)) {
            open.hook.prompt_id.clone_from(&report.prompt_id); // hooks added during a turn
        }
        persist.push(Persist::Put(Box::new(open.clone())));
        projects.extend(open.project.clone());
        projects.sort();
        projects.dedup();
        self.processes.insert(key.clone(), open);
        Ok(applied(outcome, persist, projects, vec![]))
    }

    /// A recorded end of a turn from session `id`'s file (§21.2a): for each process holding
    /// it, `working`, `needs_approval` or `unknown` → `waiting`, for the current turn only — the
    /// fact's prompt id equals the hook state's, or (without either) the record is not older than
    /// that state. Returns what it did and the projects whose aggregate changed.
    pub fn apply_fact(
        &mut self,
        id: &str,
        fact: &TurnFact,
        now_ms: i64,
    ) -> (FactOutcome, Vec<String>) {
        let mut outcome = FactOutcome::Nothing;
        let mut projects = Vec::new();
        for open in self.processes.values_mut().filter(|o| o.session_id == id) {
            if open.hook.state == State::Waiting {
                continue;
            }
            let current_turn = match (&fact.prompt_id, &open.hook.prompt_id) {
                (Some(p), Some(c)) => p == c,
                _ => fact.at_ms >= open.hook.since_ms,
            };
            if !current_turn {
                if outcome == FactOutcome::Nothing {
                    outcome = FactOutcome::OlderTurn;
                }
                continue;
            }
            open.hook
                .enter(State::Waiting, now_ms, Provenance::Recorded);
            outcome = FactOutcome::Applied;
            projects.extend(open.project.clone());
        }
        if outcome == FactOutcome::Applied {
            self.counters.session_file_facts += 1;
        }
        projects.sort();
        projects.dedup();
        (outcome, projects)
    }

    /// One pass of the session registry (§22.5–§22.7) at `now_ms`: `items` are the valid files
    /// whose process was recognized. A process seen for the first time opens (within its kind's
    /// limit); a changed state or session is applied; a process whose file is gone keeps its
    /// hook state while it runs (`alive`) and closes when it does not.
    pub fn apply_registry(
        &mut self,
        items: Vec<RegItem>,
        now_ms: i64,
        alive: impl Fn(&Identity) -> bool,
    ) -> RegApplied {
        let mut out = RegApplied::default();
        let mut seen: HashSet<Identity> = HashSet::new();
        for item in items {
            let key = item.found.identity.clone();
            seen.insert(key.clone());
            if !self.processes.contains_key(&key) {
                if !self.has_room(item.found.interactive) {
                    self.log(
                        now_ms,
                        None,
                        None,
                        Some(item.session_id.clone()),
                        None,
                        "registry: refused (limit)".into(),
                    );
                    continue;
                }
                let mut open = Open::new(
                    key.clone(),
                    item.session_id.clone(),
                    item.found.interactive,
                    item.cwd.clone(),
                    now_ms,
                    State::Unknown,
                );
                open.hook.source = Provenance::Process;
                let stored = self.stored_starts.remove(&key);
                let (since, since_at_least) = match (item.state, stored) {
                    (Some(s), Some(st))
                        if st.state == s && st.file_mtime_ns == item.file_mtime_ns =>
                    {
                        // Never after now (the clock went back between runs): then a lower bound.
                        let now = now_ms.div_euclid(1000);
                        (st.since.min(now), st.since_at_least || st.since > now)
                    }
                    _ => (item.file_start(now_ms), self.registry_passes == 0),
                };
                open.registry = Some(RegPart {
                    state: item.state,
                    since,
                    since_at_least,
                    file_mtime_ns: item.file_mtime_ns,
                    file_session: item.session_id.clone(),
                });
                out.persist.extend(
                    open.registry
                        .as_ref()
                        .and_then(|r| r.stored(&key))
                        .map(Persist::RegPut),
                );
                let shown = open.shown().0;
                let suffix = if item.found.interactive {
                    ""
                } else {
                    " (non-interactive)"
                };
                self.log(
                    now_ms,
                    None,
                    None,
                    Some(item.session_id.clone()),
                    None,
                    format!("registry: opened: {}{suffix}", shown.as_str()),
                );
                self.processes.insert(key, open);
                out.opened += 1;
                out.resolve = true;
                continue;
            }
            let open = self.processes.get_mut(&key).expect("checked above");
            let file_changed_session = open
                .registry
                .as_ref()
                .is_none_or(|r| r.file_session != item.session_id);
            let mut log = Vec::new();
            if file_changed_session && open.session_id != item.session_id {
                // A new session in this process (`/clear`, `/resume`), named by the file.
                log.push((
                    Some(open.session_id.clone()),
                    "closed: its process started another session".to_string(),
                ));
                out.projects.extend(open.project.clone());
                open.switch_session(&item.session_id, &item.cwd, State::Unknown, now_ms);
                open.hook.source = Provenance::Process;
                if open.hooked {
                    out.persist.push(Persist::Put(Box::new(open.clone())));
                }
                out.resolve = true;
                log.push((
                    Some(item.session_id.clone()),
                    "registry: session changed".to_string(),
                ));
            }
            let part = open.registry.get_or_insert_with(|| RegPart {
                state: None,
                since: item.file_start(now_ms),
                since_at_least: false,
                file_mtime_ns: item.file_mtime_ns,
                file_session: item.session_id.clone(),
            });
            part.file_session = item.session_id.clone();
            let rewritten = part.file_mtime_ns != item.file_mtime_ns;
            part.file_mtime_ns = item.file_mtime_ns;
            let changed = part.state != item.state;
            if changed {
                part.state = item.state;
                part.since = item.file_start(now_ms);
                part.since_at_least = false;
                out.projects.extend(open.project.clone());
                if let Some(s) = item.state {
                    log.push((
                        Some(open.session_id.clone()),
                        format!("registry: → {}", s.as_str()),
                    ));
                }
            }
            // A new state, or the same one in a rewritten file (its start stays): store it.
            if changed || rewritten {
                out.persist.extend(part.stored(&key).map(Persist::RegPut));
            }
            for (sid, text) in log {
                self.log(now_ms, None, None, sid, None, text);
            }
        }
        // Processes whose file is gone: the hook state applies while they run.
        let lost: Vec<Identity> = self
            .processes
            .iter()
            .filter(|(k, o)| o.registry.is_some() && !seen.contains(*k))
            .map(|(k, _)| k.clone())
            .collect();
        for key in lost {
            if alive(&key) {
                let open = self.processes.get_mut(&key).expect("listed above");
                open.registry = None;
                out.persist.push(Persist::RegDelete(vec![key.clone()]));
                out.projects.extend(open.project.clone());
                let sid = open.session_id.clone();
                self.log(
                    now_ms,
                    None,
                    None,
                    Some(sid),
                    None,
                    "registry: file gone".into(),
                );
            } else if let Some(open) = self.processes.remove(&key) {
                out.projects.extend(open.project.clone());
                // Its stored start goes too (a registry process always has one row or none).
                out.persist.push(Persist::Delete(vec![key.clone()]));
                out.closed += 1;
                self.log(
                    now_ms,
                    None,
                    None,
                    Some(open.session_id),
                    None,
                    "closed: process gone".into(),
                );
            }
        }
        self.registry_passes += 1;
        out.projects.sort();
        out.projects.dedup();
        out
    }

    /// The starts the previous run stored (§24.1), for the first registry pass.
    pub fn load_starts(&mut self, rows: Vec<StoredStart>) {
        self.stored_starts = rows.into_iter().map(|r| (r.identity.clone(), r)).collect();
    }

    /// The stored starts the first pass did not take (their process is gone or another one):
    /// to delete.
    pub fn take_unmatched_starts(&mut self) -> Vec<Identity> {
        self.stored_starts.drain().map(|(k, _)| k).collect()
    }

    /// Count a received event (accepted or not).
    pub fn received(&mut self, now: i64) {
        self.counters.received += 1;
        self.counters.last_event_at = Some(now);
    }

    pub fn refused(&mut self, r: Refusal) {
        *self.counters.refused.slot(r) += 1;
    }

    /// The tracked processes (for the liveness sweep).
    pub fn identities(&self) -> Vec<Identity> {
        self.processes.keys().cloned().collect()
    }

    /// Close the process `identity`. Returns the session it held, its project, and whether it
    /// has rows to delete (persisted from hooks, or a stored registry start, §24.1).
    pub fn close(&mut self, identity: &Identity) -> Option<(String, Option<String>, bool)> {
        self.processes
            .remove(identity)
            .map(|o| (o.session_id, o.project, o.hooked || o.registry.is_some()))
    }

    /// Put back a persisted process at start (§21.7), its hook state `unknown` since `now_ms`.
    /// Refused beyond its kind's limit, or when the process is tracked already (the registry
    /// knows it).
    pub fn restore(&mut self, mut open: Open, now_ms: i64) -> bool {
        if self.processes.contains_key(&open.identity) || !self.has_room(open.interactive) {
            return false;
        }
        open.hook = HookState::new(State::Unknown, now_ms, Provenance::Process);
        open.registry = None;
        open.hooked = true;
        self.processes.insert(open.identity.clone(), open);
        true
    }

    /// Whether `identity` is tracked (with or without a registry file).
    pub fn is_tracked(&self, identity: &Identity) -> bool {
        self.processes.contains_key(identity)
    }

    /// "Clear session index" (§21.7, O16): no process is tracked any more. Returns how many
    /// were, and the projects they were in.
    pub fn clear(&mut self) -> (usize, Vec<String>) {
        self.stored_starts.clear();
        self.registry_passes = 0; // the files are read again as at a start (§24.1)
        let n = self.processes.len();
        let projects = self
            .processes
            .drain()
            .filter_map(|(_, o)| o.project)
            .collect();
        (n, projects)
    }

    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Start a project resolution: its sequence number, and the processes to resolve (identity
    /// and first cwd).
    pub fn cwds(&mut self) -> (u64, Vec<(Identity, String)>) {
        self.resolutions_started += 1;
        let cwds = self
            .processes
            .iter()
            .map(|(k, o)| (k.clone(), o.first_cwd.clone()))
            .collect();
        (self.resolutions_started, cwds)
    }

    /// The result of resolution `seq`: set each listed process's project (`Ok`) or unassigned
    /// reason (`Err`). A resolution older than one already applied changes nothing — it may
    /// have looked at the projects before one was registered (v0.2 review L8). Returns the
    /// projects whose aggregate changed (a process joined or left them).
    pub fn assign(
        &mut self,
        seq: u64,
        results: Vec<(Identity, Result<String, &'static str>)>,
    ) -> Vec<String> {
        if seq < self.resolution_applied {
            return Vec::new();
        }
        self.resolution_applied = seq;
        let mut changed = Vec::new();
        for (key, r) in results {
            let Some(open) = self.processes.get_mut(&key) else {
                continue; // closed meanwhile
            };
            let (project, unassigned) = match r {
                Ok(p) => (Some(p), None),
                Err(reason) => (None, Some(reason)),
            };
            if open.project != project {
                changed.extend(open.project.take());
                changed.extend(project.clone());
                open.project = project;
            }
            open.unassigned = unassigned;
        }
        changed.sort();
        changed.dedup();
        changed
    }

    /// The aggregate of `project`'s shown processes (§21.8, §22.6), or `None` without any.
    pub fn live(&self, project: &str, show_noninteractive: bool) -> Option<LiveView> {
        let mut v = LiveView {
            state: State::Unknown,
            sessions: 0,
            needs_approval: 0,
            needs_input: 0,
            working: 0,
            working_background: 0,
            waiting: 0,
            unknown: 0,
            since: None,
            needs_approval_since: None,
            needs_input_since: None,
            working_background_since: None,
            provenance: Provenance::Process,
            since_at_least: false,
        };
        let mut only_since = None;
        let mut first = true;
        // The earliest entry of a timed state, and whether that time is a lower bound (a tie
        // with a lower bound counts as one).
        let earliest =
            |slot: &mut Option<i64>, lower: &mut bool, since: i64, at_least: bool| match *slot {
                Some(s) if s < since => {}
                Some(s) if s == since => *lower |= at_least,
                _ => {
                    *slot = Some(since);
                    *lower = at_least;
                }
            };
        // `since_at_least` is true only for a time the aggregate reports (§24.1).
        let (mut approval_lower, mut input_lower, mut background_lower) = (false, false, false);
        let mut only_lower = false;
        for o in self
            .processes
            .values()
            .filter(|o| o.project.as_deref() == Some(project) && o.visible(show_noninteractive))
        {
            let (state, since, provenance) = o.shown();
            let at_least = o.shown_at_least();
            v.sessions += 1;
            if first || state < v.state {
                v.state = state;
                v.provenance = provenance;
                first = false;
            }
            only_since = Some(since);
            only_lower = at_least;
            match state {
                State::NeedsApproval => {
                    v.needs_approval += 1;
                    earliest(
                        &mut v.needs_approval_since,
                        &mut approval_lower,
                        since,
                        at_least,
                    );
                }
                State::NeedsInput => {
                    v.needs_input += 1;
                    earliest(&mut v.needs_input_since, &mut input_lower, since, at_least);
                }
                State::Working => v.working += 1,
                State::WorkingBackground => {
                    v.working_background += 1;
                    earliest(
                        &mut v.working_background_since,
                        &mut background_lower,
                        since,
                        at_least,
                    );
                }
                State::Waiting => v.waiting += 1,
                State::Unknown => v.unknown += 1,
            }
        }
        if v.sessions == 0 {
            return None;
        }
        v.since = if v.sessions == 1 { only_since } else { None };
        v.since_at_least =
            (v.sessions == 1 && only_lower) || approval_lower || input_lower || background_lower;
        Some(v)
    }

    /// One session's state (the detail panel): the most urgent of its shown processes.
    pub fn session_live(&self, id: &str, show_noninteractive: bool) -> Option<SessionLive> {
        self.processes
            .values()
            .filter(|o| o.session_id == id && o.visible(show_noninteractive))
            .map(|o| (o.shown(), o.shown_at_least()))
            .min_by_key(|((state, since, _), _)| (*state, *since))
            .map(|((state, since, provenance), since_at_least)| SessionLive {
                state,
                since,
                provenance,
                since_at_least,
            })
    }

    /// The ids of the sessions open in `project`'s shown processes, sorted, each once (v0.4.1,
    /// §24.5).
    pub fn open_session_ids(&self, project: &str, show_noninteractive: bool) -> Vec<String> {
        let mut out: Vec<String> = self
            .processes
            .values()
            .filter(|o| o.visible(show_noninteractive) && o.project.as_deref() == Some(project))
            .map(|o| o.session_id.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The projects with at least one shown process that `filter` matches, sorted.
    pub fn projects_matching(&self, filter: LiveFilter, show_noninteractive: bool) -> Vec<String> {
        let mut out: Vec<String> = self
            .processes
            .values()
            .filter(|o| o.visible(show_noninteractive) && filter.matches(o.shown().0))
            .filter_map(|o| o.project.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Each project with a shown process, and its aggregate state (the order of [`Self::live`]).
    pub fn live_ranks(&self, show_noninteractive: bool) -> BTreeMap<String, State> {
        let mut out: BTreeMap<String, State> = BTreeMap::new();
        for o in self
            .processes
            .values()
            .filter(|o| o.visible(show_noninteractive))
        {
            if let Some(p) = &o.project {
                let state = o.shown().0;
                out.entry(p.clone())
                    .and_modify(|s| *s = (*s).min(state))
                    .or_insert(state);
            }
        }
        out
    }

    /// The projects of the non-interactive processes (republished when the toggle changes).
    pub fn noninteractive_projects(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .processes
            .values()
            .filter(|o| !o.interactive)
            .filter_map(|o| o.project.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn open_counts(&self, show_noninteractive: bool) -> OpenCounts {
        let mut c = OpenCounts::default();
        for o in self.processes.values() {
            if !o.visible(show_noninteractive) {
                c.hidden_noninteractive += 1;
                continue;
            }
            c.open += 1;
            c.count(o.shown().0);
            if let Some(reason) = o.unassigned {
                *c.unassigned.entry(reason).or_default() += 1;
            }
        }
        c
    }

    /// All tracked processes, and how many of them are non-interactive (whatever the toggle).
    pub fn totals(&self) -> (usize, usize) {
        let hidden = self.processes.values().filter(|o| !o.interactive).count();
        (self.processes.len(), hidden)
    }

    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// Append a debug-log entry (the oldest goes beyond [`LOG_SIZE`]).
    pub fn log(
        &mut self,
        at_ms: i64,
        event: Option<Event>,
        event_name: Option<&'static str>,
        session_id: Option<String>,
        claude_pid_sent: Option<bool>,
        outcome: String,
    ) {
        self.seq += 1;
        if self.log.len() == LOG_SIZE {
            self.log.pop_front();
        }
        self.log.push_back(LogEntry {
            seq: self.seq,
            at_ms,
            event: event.map(Event::name).or(event_name),
            detail: event.and_then(Event::detail),
            session_id,
            claude_pid_sent,
            outcome,
        });
    }

    pub fn log_entries(&self) -> Vec<LogEntry> {
        self.log.iter().cloned().collect()
    }
}

/// The debug-log text of a fact's outcome.
pub fn fact_text(fact: &TurnFact, outcome: FactOutcome) -> String {
    let what = match fact.end {
        TurnEnd::Interrupted => "interrupted (session file)",
        TurnEnd::Ended => "turn ended (session file)",
    };
    match outcome {
        FactOutcome::Applied => format!("{what}: → waiting"),
        FactOutcome::OlderTurn => format!("{what}: an older turn, ignored"),
        FactOutcome::Nothing => format!("{what}: nothing to change"),
    }
}

#[cfg(test)]
mod tests;
