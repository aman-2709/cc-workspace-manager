//! The service layer: every operation exposed by the HTTP API and the Unix socket lives here, so the
//! transports contain no business logic.

use crate::activity::{Classifier, Filter};
use crate::api_error::{ApiError, Code};
use crate::auth::bootstrap::{BootstrapStore, BOOTSTRAP_TTL_SECS};
use crate::auth::sessions::{AuthedSession, IssuedSession, Sessions};
use crate::auth::tokens::{base64url_decode, base64url_encode};
use crate::claude::cli::{CliCheck, CliState, Verifier};
use crate::claude::resume;
use crate::clock::Clock;
use crate::config::Config;
use crate::db::queries::{self, Filters, ListParams, Order, SortBy};
use crate::db::reader::Reader;
use crate::db::writer::Writer;
use crate::discovery::status::{DiscoverySnapshot, SharedStatus};
use crate::events::{next_batch, Batch, Change, Hub, Notifier};
use crate::git::GitSummary;
use crate::presence::store::LiveFilter;
use crate::presence::{EventsView, HookRequest, HooksStatus, Presence};
use crate::sandbox::SandboxReport;
use crate::tracker::{Control, Tracker};
use crate::view::{self, Privacy, ProjectDetail, ProjectView, PromptView, ResumeView, SessionView};
use crate::watch::{MonitorStatus, SharedMonitor};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{mpsc, watch};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The Git commit this binary was built from (`build.rs`): `<12 hex>[-dirty]` or `unknown`.
pub const COMMIT: &str = env!("CCWM_GIT_COMMIT");
pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 200;
/// `GET /projects/{id}/sessions`: latest sessions, default 1, at most 10 (§12).
pub const MAX_SESSIONS: u32 = 10;
/// Continuation links followed at most this far (cycle-safe).
const MAX_CONTINUATIONS: usize = 16;
const MAX_QUERY_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Health {
    pub status: &'static str,
    pub version: &'static str,
    pub commit: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BootstrapIssued {
    pub bootstrap_token: String,
    pub expires_in: i64,
    /// The TCP port the daemon actually bound (the CLI takes it from here, never from a probe).
    pub port: u16,
}

/// Raw, unvalidated `GET /projects` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectsQuery {
    pub q: Option<String>,
    pub sort: Option<String>,
    pub order: Option<String>,
    pub activity: Option<String>,
    pub dirty: Option<String>,
    pub include_missing: Option<String>,
    /// Only missing projects ("Missing only" in the activity filter).
    pub missing_only: Option<String>,
    pub include_ignored: Option<String>,
    pub has_sessions: Option<String>,
    pub privacy: Option<String>,
    pub limit: Option<String>,
    pub cursor: Option<String>,
    /// v0.2: `waiting` ("Waiting for me": waiting or needs approval), `working` or `open`.
    pub live: Option<String>,
}

/// `?privacy=1` on the detail and status endpoints.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyQuery {
    pub privacy: Option<String>,
}

impl PrivacyQuery {
    pub fn privacy(&self) -> Result<Privacy, ApiError> {
        flag(self.privacy.as_deref(), "privacy").map(Privacy::from_flag)
    }
}

/// `GET /projects/{id}/sessions` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsQuery {
    pub limit: Option<String>,
    pub privacy: Option<String>,
    /// v0.4 (§23.9 B1): `1` reads the prompts from the session files; default `0`, which opens no
    /// session file and caches nothing (`not_requested`).
    pub prompts: Option<String>,
    /// v0.4.1 (§24.5): `1` follows the newest `limit` sessions with the project's other open
    /// ones; default `0`.
    pub open: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProjectsPage {
    pub items: Vec<ProjectView>,
    pub next_cursor: Option<String>,
    pub total: u64,
}

/// Summary statistics (§9). Counts cover present, non-ignored projects; `missing` counts
/// missing, non-ignored ones. "This week" = today + recent (§5.3).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Stats {
    pub total_projects: u64,
    pub modified_today: u64,
    pub modified_this_week: u64,
    pub inactive: u64,
    pub dormant: u64,
    pub unknown_activity: u64,
    pub uncommitted_changes: u64,
    /// v0.2.2: projects whose uncommitted changes are not known (Git status unavailable). The UI
    /// shows "—" for `uncommitted_changes` while this is not 0, never a misleading count.
    pub uncommitted_unknown: u64,
    pub missing: u64,
    pub total_sessions: u64,
    /// v0.2: projects (present, not ignored) each toolbar filter of the activity indicator
    /// keeps, for its count.
    pub live: LiveStats,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct LiveStats {
    pub waiting_for_me: u64,
    pub working: u64,
    pub open: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DiscoveryBrief {
    pub phase: crate::discovery::status::Phase,
    pub last_success_at: Option<i64>,
    pub next_scan_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Queues {
    pub git_in_flight: usize,
    pub websocket_clients: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatus {
    pub version: &'static str,
    pub commit: &'static str,
    pub uptime_s: i64,
    pub port: u16,
    pub sandbox: SandboxReport,
    /// How the TCP peer check finds a connection's owner (`sock_diag` or `procfs`).
    pub peer_lookup: &'static str,
    pub discovery: DiscoveryBrief,
    pub monitoring: MonitorStatus,
    /// `null` when the tracker is not running (tests).
    pub git: Option<GitSummary>,
    /// The `claude` CLI check (§8); `null` before the first check.
    pub claude: Option<CliCheck>,
    pub queues: Queues,
    /// v0.2: the session activity indicator (§21.10): counts and times only.
    pub hooks: HooksStatus,
    /// v0.3: Claude Code's session registry, its last read (§22.10): counts and a time only.
    pub registry: crate::presence::RegistryStatus,
}

/// `GET /settings` (and the `PUT` response).
#[derive(Debug, Clone, Serialize)]
pub struct SettingsView {
    /// The saved configuration (path-bearing keys omitted in privacy mode).
    pub config: serde_json::Value,
    /// Saved values that differ from what the daemon runs with (they take effect at the next
    /// start).
    pub restart_required: Vec<&'static str>,
    pub effective: Effective,
    /// Ignored projects (un-ignore them here).
    pub ignored: Vec<IgnoredView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Effective {
    /// The roots discovery uses (`~/…`; omitted in privacy mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roots: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    pub default_exclusions: Vec<&'static str>,
    pub home_only_exclusions: Vec<&'static str>,
    /// Hidden directories (`.*`) are always skipped.
    pub hidden_excluded: bool,
    pub max_depth: usize,
    pub same_file_system: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct IgnoredView {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Cleared {
    pub status: &'static str,
    /// Projects whose session summary was reset (the projects themselves stay).
    pub projects_affected: usize,
}

/// Keys whose change needs a restart, and how to read each from a [`Config`].
type ConfigValue = fn(&Config) -> String;
const RESTART_KEYS: [(&str, ConfigValue); 10] = [
    ("server.port", |c| c.server.port.to_string()),
    ("discovery.roots", |c| format!("{:?}", c.discovery.roots)),
    ("discovery.exclude", |c| {
        format!("{:?}", c.discovery.exclude)
    }),
    ("discovery.max_depth", |c| c.discovery.max_depth.to_string()),
    ("discovery.same_file_system", |c| {
        c.discovery.same_file_system.to_string()
    }),
    ("watch.budget", |c| c.watch.budget.to_string()),
    ("watch.debounce_ms", |c| c.watch.debounce_ms.to_string()),
    ("activity.events_per_project", |c| {
        c.activity.events_per_project.to_string()
    }),
    ("git.allow_unhardened_status", |c| {
        c.git.allow_unhardened_status.to_string()
    }),
    ("sessions.dir", |c| format!("{:?}", c.sessions.dir)),
];

/// The keys `PUT /settings` may change: exactly those of the Settings page (§9). Everything else
/// (e.g. `git.allow_unhardened_status`, `watch.debounce_ms`) changes only by editing
/// `config.toml` (M3 security review, L7: a stolen browser token must not be able to weaken the
/// hardening persistently).
const SETTABLE: [(&str, &[&str]); 7] = [
    ("server", &["port"]),
    (
        "discovery",
        &[
            "roots",
            "exclude",
            "max_depth",
            "same_file_system",
            "scan_interval_secs",
            "missing_retention_days",
            "full_scan",
        ],
    ),
    ("watch", &["budget"]),
    ("activity", &["inactive_after_days", "dormant_after_days"]),
    ("sessions", &["dir", "store_prompt_text"]),
    ("indicator", &["show_noninteractive", "live_first"]),
    ("ui", &["default_view", "theme", "privacy"]),
];

/// The configuration the daemon started with, the one saved since, and where it lives.
struct SettingsState {
    running: Config,
    saved: Config,
    path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Accepted {
    pub status: &'static str,
    /// The requested scan has finished once discovery's `scans_finished` reaches this value.
    pub done_at_scans_finished: u64,
}

/// Keyset cursor; opaque to clients.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    s: String,
    o: String,
    /// The live rank (v0.2, "Show live sessions first"), 0 to [`queries::NOT_LIVE`].
    r: i64,
    v: i64,
    k: String,
    i: String,
}

/// Everything the service needs. `tracker` is `None` in tests that exercise the transports only.
pub struct Deps {
    pub clock: Arc<dyn Clock>,
    pub writer: Arc<Writer>,
    pub reader: Reader,
    pub discovery: SharedStatus,
    pub sandbox: SandboxReport,
    pub port: u16,
    pub home: PathBuf,
    pub classifier: Classifier,
    pub monitor: SharedMonitor,
    pub notifier: Notifier,
    pub tracker: Option<Arc<Tracker>>,
    /// The configuration file as loaded at startup (command-line overrides such as `--port` are
    /// not part of it) and the file `PUT /settings` writes (`None`: settings cannot be saved).
    pub config: Config,
    pub config_path: Option<PathBuf>,
    /// Claude Code's config directory (shown in Settings).
    pub session_dir: PathBuf,
    /// The discovery roots in use.
    pub roots: Vec<PathBuf>,
    pub claude: Option<Arc<Verifier>>,
    /// How the TCP peer check finds a connection's owner (`sock_diag` or `procfs`).
    pub peer_lookup: &'static str,
    /// The activity indicator's open sessions (v0.2, REQUIREMENTS.md §21).
    pub presence: Arc<Presence>,
}

pub struct Service {
    pub clock: Arc<dyn Clock>,
    pub writer: Arc<Writer>,
    pub reader: Reader,
    pub bootstrap: BootstrapStore,
    pub sessions: Sessions,
    pub discovery: SharedStatus,
    pub sandbox: SandboxReport,
    pub hub: Hub,
    pub notifier: Notifier,
    monitor: SharedMonitor,
    tracker: Option<Arc<Tracker>>,
    home: PathBuf,
    classifier: RwLock<Classifier>,
    settings: Mutex<SettingsState>,
    /// Held across a whole settings save (merge, validate, write, apply): saves never interleave.
    settings_update: tokio::sync::Mutex<()>,
    /// Tests only: widen the window between reading a prompt and caching it.
    prompt_read_delay_ms: std::sync::atomic::AtomicU64,
    session_dir: PathBuf,
    roots: Vec<PathBuf>,
    claude: Option<Arc<Verifier>>,
    peer_lookup: &'static str,
    /// Bumped whenever sessions are revoked; open WebSockets revalidate their token at once.
    auth_epoch: watch::Sender<u64>,
    port: u16,
    started_at: i64,
    /// Last monitoring message sent (to skip repeats).
    last_monitoring: Mutex<Option<String>>,
    presence: Arc<Presence>,
}

impl Service {
    pub fn new(d: Deps) -> Self {
        let started_at = d.clock.now();
        d.writer
            .set_store_prompts(d.config.sessions.store_prompt_text);
        Self {
            bootstrap: BootstrapStore::new(Arc::clone(&d.clock)),
            sessions: Sessions::new(
                Arc::clone(&d.writer),
                d.reader.clone(),
                Arc::clone(&d.clock),
            ),
            clock: d.clock,
            writer: d.writer,
            reader: d.reader,
            discovery: d.discovery,
            sandbox: d.sandbox,
            hub: Hub::default(),
            notifier: d.notifier,
            monitor: d.monitor,
            tracker: d.tracker,
            home: d.home,
            classifier: RwLock::new(d.classifier),
            settings: Mutex::new(SettingsState {
                saved: d.config.clone(),
                running: d.config,
                path: d.config_path,
            }),
            settings_update: tokio::sync::Mutex::new(()),
            prompt_read_delay_ms: std::sync::atomic::AtomicU64::new(0),
            session_dir: d.session_dir,
            roots: d.roots,
            claude: d.claude,
            peer_lookup: d.peer_lookup,
            auth_epoch: watch::channel(0).0,
            port: d.port,
            started_at,
            last_monitoring: Mutex::new(None),
            presence: d.presence,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Tests only: sleep this long after reading a prompt from a session file, before caching it
    /// (the in-flight read of M3 review M2).
    #[doc(hidden)]
    pub fn set_prompt_read_delay(&self, d: std::time::Duration) {
        self.prompt_read_delay_ms.store(
            u64::try_from(d.as_millis()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub fn health(&self) -> Health {
        Health {
            status: "ok",
            version: VERSION,
            commit: COMMIT,
        }
    }

    // ---- auth -------------------------------------------------------------------------------

    pub fn auth_bootstrap(&self) -> Result<BootstrapIssued, ApiError> {
        Ok(BootstrapIssued {
            bootstrap_token: self.bootstrap.issue()?,
            expires_in: BOOTSTRAP_TTL_SECS,
            port: self.port,
        })
    }

    pub async fn auth_exchange(&self, bootstrap_token: &str) -> Result<IssuedSession, ApiError> {
        if !self.bootstrap.redeem(bootstrap_token) {
            return Err(ApiError::unauthorized());
        }
        self.sessions.create().await
    }

    pub async fn authenticate(&self, token: &str) -> Result<AuthedSession, ApiError> {
        self.sessions.authenticate(token).await
    }

    pub async fn auth_rotate(&self, token: &str) -> Result<IssuedSession, ApiError> {
        self.sessions.rotate(token).await
    }

    pub async fn auth_logout(&self, token: &str) -> Result<(), ApiError> {
        self.sessions.logout(token).await?;
        self.revalidate_sockets();
        Ok(())
    }

    pub async fn auth_revoke_all(&self) -> Result<u64, ApiError> {
        let n = self.sessions.revoke_all().await?;
        self.revalidate_sockets();
        Ok(n)
    }

    /// Make every open WebSocket revalidate its token now (after purging expired sessions; the
    /// periodic check catches the rest within [`crate::http::ws::REVALIDATE`]).
    pub fn revalidate_sockets(&self) {
        self.auth_epoch.send_modify(|e| *e += 1);
    }

    /// Changes whenever sessions were revoked (WebSockets revalidate on change).
    pub fn auth_changes(&self) -> watch::Receiver<u64> {
        self.auth_epoch.subscribe()
    }

    // ---- projects ---------------------------------------------------------------------------

    fn classifier(&self) -> Classifier {
        self.classifier
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    fn view(&self, row: &queries::ProjectRow, now: i64, privacy: Privacy) -> ProjectView {
        let monitoring = if row.ignored || row.missing_since.is_some() {
            None
        } else {
            self.monitor.of(&row.id)
        };
        let mut v = view::project_view(
            row,
            &self.classifier(),
            now,
            &self.home,
            monitoring,
            privacy,
        );
        v.live = self.presence.live(&row.id);
        // B2: whether the latest recorded session is one of the open ones (by its state only).
        if let (Some(latest), Some(id)) = (
            v.sessions.latest.as_mut(),
            row.sessions.latest_id.as_deref(),
        ) {
            latest.live = self.presence.session_live(id);
        }
        v
    }

    pub async fn list_projects(&self, q: ProjectsQuery) -> Result<ProjectsPage, ApiError> {
        let now = self.clock.now();
        let v = validate_projects_query(&q, &self.classifier(), now)?;
        let privacy = Privacy::from_flag(v.params.filters.private);
        let limit = v.params.limit;
        let mut params = v.params.clone();
        params.limit = limit + 1;
        params.filters.live = v.live.map(|f| self.presence.projects_matching(f));
        params.live_ranks = self.presence.live_ranks().map(|ranks| {
            ranks
                .into_iter()
                .map(|(project, state)| (project, state.rank()))
                .collect()
        });
        let (mut rows, total) = self
            .reader
            .with(move |c| queries::list_projects(c, &params))
            .await?;
        let has_more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = match (has_more, rows.last()) {
            (true, Some(last)) => Some(encode_cursor(&v.sort, &v.order, last)),
            _ => None,
        };
        Ok(ProjectsPage {
            items: rows.iter().map(|r| self.view(r, now, privacy)).collect(),
            next_cursor,
            total,
        })
    }

    async fn row(&self, id: &str) -> Result<queries::ProjectRow, ApiError> {
        if !is_project_id(id) {
            return Err(ApiError::new(Code::NotFound, "no such project"));
        }
        let id = id.to_string();
        self.reader
            .with(move |c| queries::get_project(c, &id))
            .await?
            .ok_or_else(|| ApiError::new(Code::NotFound, "no such project"))
    }

    pub async fn project(&self, id: &str, privacy: Privacy) -> Result<ProjectDetail, ApiError> {
        let row = self.row(id).await?;
        Ok(ProjectDetail {
            project: self.view(&row, self.clock.now(), privacy),
            git_detail: row.git.as_ref().map(|g| view::git_detail(g, privacy)),
        })
    }

    /// A project's latest sessions with resume commands. Only with `prompts=1` are the last prompt
    /// (and, for an untitled session, the first prompt) read **now** from the session file (§7.3,
    /// §23.9 B1); without it no session file is opened and nothing is cached.
    pub async fn project_sessions(
        &self,
        id: &str,
        q: &SessionsQuery,
    ) -> Result<view::SessionList, ApiError> {
        let privacy = Privacy::from_flag(flag(q.privacy.as_deref(), "privacy")?);
        let prompts = flag(q.prompts.as_deref(), "prompts")?;
        let open = flag(q.open.as_deref(), "open")?;
        let limit = match q.limit.as_deref() {
            None => 1,
            Some(s) => match s.parse::<u32>() {
                Ok(n) if (1..=MAX_SESSIONS).contains(&n) => n,
                _ => {
                    return Err(ApiError::invalid(format!(
                        "limit must be an integer between 1 and {MAX_SESSIONS}"
                    )))
                }
            },
        };
        let row = self.row(id).await?;
        let pid = row.id.clone();
        let also = if open {
            self.presence.open_session_ids(&row.id)
        } else {
            Vec::new()
        };
        let rows = self
            .reader
            .with(move |c| queries::project_sessions(c, &pid, limit, &also))
            .await?;
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            items.push(self.session_view(r, privacy, prompts).await?);
        }
        Ok(view::SessionList {
            items,
            total: row.sessions.count,
        })
    }

    async fn session_view(
        &self,
        r: &queries::SessionRow,
        privacy: Privacy,
        prompts: bool,
    ) -> Result<SessionView, ApiError> {
        let resume = self.resume(r, privacy).await?;
        let store = self.store_prompts();
        let (last_prompt, first_prompt) = if privacy == Privacy::On {
            (
                PromptView::hidden(),
                r.title.is_none().then(PromptView::hidden),
            )
        } else if !prompts {
            // Not even the cached text: a prompt is shown only when it was asked for.
            (
                PromptView::not_requested(),
                r.title.is_none().then(PromptView::not_requested),
            )
        } else {
            let (path, want_first) = (PathBuf::from(&r.file_path), r.title.is_none());
            let cached = store
                .then(|| r.prompt_text.clone().map(|t| (t, r.prompt_at)))
                .flatten();
            let delay = std::time::Duration::from_millis(
                self.prompt_read_delay_ms
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
            let (last, first) = tokio::task::spawn_blocking(move || {
                let last = match cached {
                    Some((text, at)) => PromptView {
                        state: "found",
                        text: Some(text),
                        truncated: false,
                        at,
                        whole_file: None,
                    },
                    None => prompt_view(crate::claude::prompt::last_prompt(&path)),
                };
                let first =
                    want_first.then(|| prompt_view(crate::claude::prompt::first_prompt(&path)));
                std::thread::sleep(delay);
                (last, first)
            })
            .await
            .map_err(|_| ApiError::internal("prompt read failed"))?;
            // The writer stores it only if "Store prompt text" is still on when it executes this
            // (the setting may have been turned off while the file was read).
            if store && r.prompt_text.is_none() && last.state == "found" {
                self.writer
                    .cache_prompt(&r.id, last.text.clone().map(|t| (t, last.at)));
            }
            (last, first)
        };
        Ok(SessionView {
            id: r.id.clone(),
            started_at: r.started_at,
            last_activity_at: r.last_activity_at,
            duration_s: match (r.started_at, r.last_activity_at) {
                (Some(a), Some(b)) if b >= a => Some(b - a),
                _ => None,
            },
            title_source: r.title.as_ref().map(|_| view::TITLE_SOURCE_AI),
            title: privacy.keep(r.title.clone()),
            git_branch: privacy.keep(r.git_branch.clone()),
            version: r.version.clone(),
            first_cwd: privacy.keep(r.first_cwd.as_deref().map(resume::display)),
            last_cwd: privacy.keep(r.last_cwd.as_deref().map(resume::display)),
            cwd_changed: r.first_cwd.is_some() && r.first_cwd != r.last_cwd,
            last_prompt,
            first_prompt,
            resume,
            live: self.presence.session_live(&r.id),
        })
    }

    /// The resume command for `r`: if it was continued in another recorded session **of the
    /// same project**, the latest such continuation; always from that session's **first**
    /// recorded cwd (§8). A link to another project's or an unassigned session is not followed
    /// (a planted session file must not redirect the resume, M3 review L5): the session itself
    /// is offered with a warning and the target's cwd. A cwd with terminal control or bidi
    /// characters gets no command (M3 review M1) and is shown escaped.
    async fn resume(
        &self,
        r: &queries::SessionRow,
        privacy: Privacy,
    ) -> Result<ResumeView, ApiError> {
        let mut target = r.clone();
        let mut warnings = Vec::new();
        let mut continuation_cwd = None;
        let mut seen = vec![r.id.clone()];
        while let Some(next) = target.continued_in.clone() {
            if seen.contains(&next) || seen.len() > MAX_CONTINUATIONS {
                break;
            }
            seen.push(next.clone());
            let n = next.clone();
            match self
                .reader
                .with(move |c| queries::session_by_id(c, &n))
                .await?
            {
                Some(s) if s.project_id.is_some() && s.project_id == r.project_id => target = s,
                Some(s) => {
                    warnings.push(if s.project_id.is_some() {
                        "continuation_other_project"
                    } else {
                        "continuation_unassigned"
                    });
                    continuation_cwd = s.first_cwd.as_deref().map(resume::display);
                    break;
                }
                None => {
                    warnings.push("continuation_not_indexed");
                    break;
                }
            }
        }
        let cwd = target.first_cwd.clone();
        let command = cwd.as_deref().and_then(|c| resume::command(c, &target.id));
        match cwd.as_deref() {
            None => warnings.push("no_cwd"),
            Some(c) => {
                if resume::unsafe_cwd(c) {
                    warnings.push("cwd_unsafe_characters");
                }
                if !Path::new(c).is_dir() {
                    warnings.push("cwd_missing");
                }
            }
        }
        match self
            .claude
            .as_ref()
            .and_then(|v| v.cached())
            .map(|c| c.state)
        {
            Some(CliState::Verified) => {}
            Some(CliState::NotFound) => warnings.push("claude_not_found"),
            Some(CliState::NoResume) => warnings.push("resume_unsupported"),
            _ => warnings.push("claude_unverified"),
        }
        Ok(ResumeView {
            via_continuation: target.id != r.id,
            session_id: target.id,
            command: privacy.keep(command),
            cwd: privacy.keep(cwd.as_deref().map(resume::display)),
            continuation_cwd: privacy.keep(continuation_cwd),
            warnings,
        })
    }

    fn store_prompts(&self) -> bool {
        self.settings
            .lock()
            .map(|s| s.saved.sessions.store_prompt_text)
            .unwrap_or(false)
    }

    // ---- settings -------------------------------------------------------------------------------

    pub async fn settings(&self, privacy: Privacy) -> Result<SettingsView, ApiError> {
        let (saved, running, path) = {
            let st = self.settings.lock().map_err(ApiError::internal)?;
            (st.saved.clone(), st.running.clone(), st.path.clone())
        };
        let mut config = serde_json::to_value(&saved).map_err(ApiError::internal)?;
        if privacy == Privacy::On {
            for (section, key) in [
                ("discovery", "roots"),
                ("discovery", "exclude"),
                ("sessions", "dir"),
            ] {
                if let Some(o) = config.get_mut(section).and_then(|v| v.as_object_mut()) {
                    o.remove(key);
                }
            }
        }
        let ignored = self
            .reader
            .with(queries::ignored_projects)
            .await?
            .into_iter()
            .map(|(id, name, path)| IgnoredView {
                id,
                name,
                display_path: privacy.keep(Some(view::display_path(&path, &self.home))),
            })
            .collect();
        let shown = |p: &Path| view::display_path(&p.to_string_lossy(), &self.home);
        Ok(SettingsView {
            config,
            restart_required: RESTART_KEYS
                .iter()
                .filter(|(_, get)| get(&saved) != get(&running))
                .map(|(k, _)| *k)
                .collect(),
            effective: Effective {
                roots: privacy.keep(Some(self.roots.iter().map(|r| shown(r)).collect())),
                session_dir: privacy.keep(Some(shown(&self.session_dir))),
                config_path: privacy.keep(path.as_deref().map(shown)),
                default_exclusions: crate::discovery::exclusions::DEFAULT_EXCLUDED_NAMES.to_vec(),
                home_only_exclusions: crate::discovery::exclusions::HOME_ONLY_EXCLUDED.to_vec(),
                hidden_excluded: true,
                max_depth: running.discovery.max_depth,
                same_file_system: running.discovery.same_file_system,
            },
            ignored,
        })
    }

    /// Merge `patch` (a partial configuration object with only the §9 Settings keys) into the
    /// saved configuration, validate it, write the file atomically and apply what can change
    /// without a restart. One save at a time, from merge to apply (M3 review, M2): a save can
    /// never be lost to, or interleaved with, another. The UI sends only the fields the user
    /// changed, so a stale form cannot revert anything else.
    pub async fn update_settings(
        &self,
        patch: serde_json::Value,
        privacy: Privacy,
    ) -> Result<SettingsView, ApiError> {
        check_settable(&patch)?;
        self.check_patch_values(&patch)?;
        let _one_at_a_time = self.settings_update.lock().await;
        let (old, new, path) = {
            let st = self.settings.lock().map_err(ApiError::internal)?;
            let mut merged = serde_json::to_value(&st.saved).map_err(ApiError::internal)?;
            merge(&mut merged, &patch);
            let new: Config = serde_json::from_value(merged)
                .map_err(|e| ApiError::invalid(format!("invalid settings: {e}")))?;
            new.validate()
                .map_err(|e| ApiError::invalid(e.to_string()))?;
            (st.saved.clone(), new, st.path.clone())
        };
        let Some(path) = path else {
            return Err(ApiError::invalid(
                "settings cannot be saved: the daemon has no configuration file",
            ));
        };
        if old != new {
            let (cfg, p) = (new.clone(), path.clone());
            tokio::task::spawn_blocking(move || cfg.save(&p))
                .await
                .map_err(ApiError::internal)?
                .map_err(|e| {
                    tracing::warn!(error = %e, "saving the settings failed");
                    // The reason names the configuration file: not in privacy mode (review L3).
                    let reason = match privacy {
                        Privacy::On => String::new(),
                        Privacy::Off => format!(" ({e})"),
                    };
                    ApiError::invalid(format!(
                        "the configuration file could not be written{reason}; edit it by hand and restart"
                    ))
                })?;
        }
        if let Ok(mut st) = self.settings.lock() {
            st.saved = new.clone();
        }
        self.apply_live(&old, &new).await?;
        self.settings(privacy).await
    }

    /// Values a browser may not set even though `config.toml` may hold them: port 0 (tests only);
    /// a discovery root that is `/` or a folder that contains home (a Landlock read rule over
    /// everything at the next start); and a session directory that is one of those or home itself
    /// (the session directory is a hard boundary: as home, it would shut discovery out of the
    /// default root). v0.1.0 review I6 added the root check and home as a session directory.
    fn check_patch_values(&self, patch: &serde_json::Value) -> Result<(), ApiError> {
        if let Some(port) = patch.pointer("/server/port") {
            if port.as_u64().is_none_or(|p| !(1024..=65535).contains(&p)) {
                return Err(ApiError::invalid(
                    "server.port must be between 1024 and 65535",
                ));
            }
        }
        if let Some(dir) = patch.pointer("/sessions/dir").and_then(|d| d.as_str()) {
            let canonical = settable_path("sessions.dir", dir)?;
            if canonical == self.home || self.contains_home(&canonical) {
                return Err(ApiError::invalid(
                    "sessions.dir must not be /, your home folder or a folder that contains it",
                ));
            }
        }
        let roots = patch.pointer("/discovery/roots").and_then(|r| r.as_array());
        for root in roots.into_iter().flatten().filter_map(|r| r.as_str()) {
            if self.contains_home(&settable_path("discovery.roots", root)?) {
                return Err(ApiError::invalid(
                    "discovery.roots must not contain / or a folder that contains your home folder (your home folder itself is fine); such a root can only be set in config.toml",
                ));
            }
        }
        Ok(())
    }

    /// `/` or a strict ancestor of the home directory: what the sandbox report calls a broad
    /// read rule.
    fn contains_home(&self, canonical: &Path) -> bool {
        !crate::sandbox::broad_read_rules(&[canonical.to_path_buf()], &self.home).is_empty()
    }

    async fn apply_live(&self, old: &Config, new: &Config) -> Result<(), ApiError> {
        if old.activity.inactive_after_days != new.activity.inactive_after_days
            || old.activity.dormant_after_days != new.activity.dormant_after_days
        {
            let c = self.classifier().with_thresholds(&new.activity);
            if let Ok(mut g) = self.classifier.write() {
                *g = c;
            }
            self.notifier.status();
        }
        if let Some(t) = &self.tracker {
            t.set_live(crate::tracker::Live {
                interval: std::time::Duration::from_secs(new.discovery.scan_interval_secs),
                retention_secs: i64::from(new.discovery.missing_retention_days) * 86_400,
                full_scan: new.discovery.full_scan,
            });
        }
        if old.sessions.store_prompt_text && !new.sessions.store_prompt_text {
            // First forbid caching in the writer, then clear: a prompt read still in flight can
            // no longer be stored afterwards.
            self.writer.set_store_prompts(false);
            let n = self.writer.clear_prompt_cache().await?;
            tracing::info!(cleared = n, "stored prompt text deleted");
        } else if !old.sessions.store_prompt_text && new.sessions.store_prompt_text {
            self.writer.set_store_prompts(true);
        }
        self.presence
            .set_show_noninteractive(new.indicator.show_noninteractive);
        self.presence.set_live_first(new.indicator.live_first);
        Ok(())
    }

    /// "Clear session index": ccwm's derived session data only, never the session files. The
    /// projects stay; the index is rebuilt at the next reconciliation.
    pub async fn clear_session_index(&self) -> Result<Cleared, ApiError> {
        // The writer deletes the indicator's persisted open sessions in the same command (O16).
        let affected = self.writer.clear_session_index().await?;
        self.presence.clear();
        for id in &affected {
            self.notifier.project(id);
        }
        self.notifier.status();
        tracing::info!(projects = affected.len(), "session index cleared");
        Ok(Cleared {
            status: "cleared",
            projects_affected: affected.len(),
        })
    }

    /// Ignore (`true`) or un-ignore a project by its canonical path (§4.5). Idempotent.
    pub async fn set_ignored(
        &self,
        id: &str,
        ignored: bool,
        privacy: Privacy,
    ) -> Result<ProjectView, ApiError> {
        let row = self.row(id).await?;
        let changed = self
            .writer
            .set_ignored(&row.path, ignored, self.clock.now())
            .await?;
        if changed {
            self.control(if ignored {
                Control::Ignored(row.id.clone())
            } else {
                Control::Unignored(row.id.clone())
            });
            self.notifier.project(&row.id);
        }
        let row = self.row(id).await?;
        Ok(self.view(&row, self.clock.now(), privacy))
    }

    /// "Forget" a missing project: remove it from ccwm's database only (its directory is gone;
    /// nothing on disk is touched). Its sessions are resolved again at the next ingest.
    pub async fn forget(&self, id: &str) -> Result<(), ApiError> {
        let row = self.row(id).await?;
        if row.missing_since.is_none() {
            return Err(ApiError::invalid(
                "only a missing project can be forgotten (ignore a present one instead)",
            ));
        }
        if self.writer.forget(&row.id).await? {
            tracing::info!("a missing project was forgotten");
            self.notifier.removed(&row.id);
            self.notifier.status();
        }
        Ok(())
    }

    fn control(&self, c: Control) {
        if let Some(t) = &self.tracker {
            let t = Arc::clone(t);
            tokio::spawn(async move {
                if let Err(e) = t.on_control(c).await {
                    tracing::warn!(error = %e, "tracker request failed");
                }
            });
        }
    }

    /// Trigger a coalesced reconciliation (§4.5).
    pub fn refresh(&self) -> Result<Accepted, ApiError> {
        match &self.tracker {
            Some(t) => Ok(Accepted {
                status: "accepted",
                done_at_scans_finished: t.request_refresh(),
            }),
            None => Err(ApiError::internal("refresh requested without a tracker")),
        }
    }

    pub async fn stats(&self) -> Result<Stats, ApiError> {
        let b = self
            .classifier()
            .boundaries(self.clock.now())
            .ok_or_else(|| ApiError::internal("cannot compute day boundaries"))?;
        let sets = LiveFilter::ALL.map(|f| self.presence.projects_matching(f));
        let (c, live) = self
            .reader
            .with(move |c| {
                let counts = queries::stat_counts(c, &b)?;
                let [waiting, working, open] = &sets;
                let live = LiveStats {
                    waiting_for_me: queries::count_present(c, waiting)?,
                    working: queries::count_present(c, working)?,
                    open: queries::count_present(c, open)?,
                };
                Ok((counts, live))
            })
            .await?;
        Ok(Stats {
            total_projects: c.total,
            modified_today: c.today,
            modified_this_week: c.week,
            inactive: c.inactive,
            dormant: c.dormant,
            unknown_activity: c.unknown,
            uncommitted_changes: c.dirty,
            uncommitted_unknown: c.dirty_unknown,
            missing: c.missing,
            total_sessions: c.sessions,
            live,
        })
    }

    pub fn discovery_status(&self) -> DiscoverySnapshot {
        self.discovery.snapshot()
    }

    /// The discovery status as JSON; in privacy mode without root, folder and dev-root paths.
    pub fn discovery_json(&self, privacy: Privacy) -> serde_json::Value {
        let mut v = serde_json::to_value(self.discovery_status()).unwrap_or_default();
        if privacy == Privacy::On {
            strip(&mut v, &["roots", "unreadable"], "path");
            if let Some(o) = v.as_object_mut() {
                o.insert("dev_roots".into(), serde_json::json!([]));
            }
            if let Some(sessions) = v.get_mut("sessions") {
                strip(sessions, &["unassigned_folders"], "folder");
            }
        }
        v
    }

    /// The service status as JSON; in privacy mode without program and sandbox rule paths.
    pub fn service_json(&self, privacy: Privacy) -> serde_json::Value {
        let mut v = serde_json::to_value(self.service_status()).unwrap_or_default();
        if privacy == Privacy::On {
            for section in ["git", "claude"] {
                if let Some(o) = v.get_mut(section).and_then(|s| s.as_object_mut()) {
                    o.remove("program");
                }
            }
            if let Some(o) = v.get_mut("sandbox").and_then(|s| s.as_object_mut()) {
                o.insert("broad_read_rules".into(), serde_json::json!([]));
                // The discovery root that covers Claude Code's config directory (§22.9).
                if let Some(c) = o.get_mut("config_dir").and_then(|c| c.as_object_mut()) {
                    c.remove("root");
                }
                // The notes can name paths too (the broad read rules again, a rule that could
                // not be added): only their number is kept (v0.1.0 review L3).
                let hidden = o
                    .get("notes")
                    .and_then(|n| n.as_array())
                    .map_or(0, Vec::len);
                o.insert("notes".into(), serde_json::json!([]));
                o.insert("notes_hidden".into(), serde_json::json!(hidden));
            }
        }
        v
    }

    pub fn service_status(&self) -> ServiceStatus {
        let d = self.discovery.snapshot();
        ServiceStatus {
            version: VERSION,
            commit: COMMIT,
            uptime_s: (self.clock.now() - self.started_at).max(0),
            port: self.port,
            sandbox: self.sandbox.clone(),
            peer_lookup: self.peer_lookup,
            discovery: DiscoveryBrief {
                phase: d.phase,
                last_success_at: d.last_success_at,
                next_scan_at: d.next_scan_at,
            },
            monitoring: self.monitor.snapshot(),
            git: self.tracker.as_ref().map(|t| t.git.summary()),
            claude: self.claude.as_ref().and_then(|v| v.cached()),
            queues: Queues {
                git_in_flight: self.tracker.as_ref().map_or(0, |t| t.git.in_flight()),
                websocket_clients: self.hub.clients(),
            },
            hooks: self.presence.status(),
            registry: self.presence.registry_status(),
        }
    }

    // ---- activity indicator (v0.2) -----------------------------------------------------------

    /// `hook.event` from `ccwm hook` (REQUIREMENTS.md §21.4–§21.6), with the socket peer's pid.
    /// Answered as soon as the event is validated, walked and applied in memory; an
    /// `invalid_argument` error names the reason of a refusal.
    pub fn hook_event(
        &self,
        peer_pid: Option<i32>,
        request: HookRequest,
    ) -> Result<serde_json::Value, ApiError> {
        let reported = self
            .presence
            .report(peer_pid, request)
            .map_err(|r| ApiError::invalid(r.as_str()))?;
        if reported.resolve {
            // The tracker finds the session's project from its cwd (§21.6, O14); the answer to
            // `ccwm hook` never waits for it.
            self.control(Control::ResolveSessions);
        }
        Ok(serde_json::json!({ "accepted": true }))
    }

    /// `registry.view` for `ccwm doctor --cross-check` (REQUIREMENTS.md §22.8), Unix socket only:
    /// the registry read **now** (a change in flight is not waited for by the watch's debounce),
    /// and what it accepted. A process it opened is resolved to its project as after any read.
    pub async fn registry_view(&self) -> Result<crate::presence::RegistryView, ApiError> {
        let p = Arc::clone(&self.presence);
        let resolve = tokio::task::spawn_blocking(move || p.refresh_registry())
            .await
            .map_err(ApiError::internal)?;
        if resolve {
            self.control(Control::ResolveSessions);
        }
        Ok(self.presence.registry_view())
    }

    /// The counters and debug log of hook events (`ccwm hooks events`): names, times and session
    /// ids only.
    pub fn hook_events(&self) -> EventsView {
        self.presence.events()
    }

    // ---- live updates -----------------------------------------------------------------------

    /// Turn coalesced changes into WebSocket messages until `stop` or every producer is gone.
    pub async fn run_publisher(
        self: Arc<Self>,
        mut changes: mpsc::Receiver<Change>,
        mut stop: watch::Receiver<bool>,
    ) {
        loop {
            let batch = tokio::select! {
                b = next_batch(&mut changes) => b,
                () = crate::events::until_stopped(&mut stop) => None,
            };
            let Some(batch) = batch else { break };
            if let Err(e) = self.publish(batch).await {
                tracing::warn!(error = %e, "publishing live updates failed");
            }
        }
    }

    pub async fn publish(&self, batch: Batch) -> Result<(), ApiError> {
        if self.hub.clients() == 0 {
            return Ok(());
        }
        if self.notifier.take_lost() {
            self.hub.send(&crate::events::resync());
            return Ok(());
        }
        let now = self.clock.now();
        for id in &batch.changed {
            let id2 = id.clone();
            match self
                .reader
                .with(move |c| queries::get_project(c, &id2))
                .await?
            {
                Some(row) => self.hub.send_pair(
                    &serde_json::json!({"type": "project", "project": self.view(&row, now, Privacy::Off)}),
                    &serde_json::json!({"type": "project", "project": self.view(&row, now, Privacy::On)}),
                ),
                None => self
                    .hub
                    .send(&serde_json::json!({"type": "project_removed", "id": id})),
            }
        }
        for id in &batch.removed {
            self.hub
                .send(&serde_json::json!({"type": "project_removed", "id": id}));
        }
        if !batch.changed.is_empty() || !batch.removed.is_empty() || batch.status {
            self.hub
                .send(&serde_json::json!({"type": "stats", "stats": self.stats().await?}));
        }
        if batch.status {
            self.hub.send_pair(
                &serde_json::json!({"type": "discovery", "status": self.discovery_json(Privacy::Off)}),
                &serde_json::json!({"type": "discovery", "status": self.discovery_json(Privacy::On)}),
            );
            let monitoring = serde_json::json!({
                "type": "monitoring",
                "monitoring": self.monitor.snapshot(),
            });
            let text = monitoring.to_string();
            let mut last = self.last_monitoring.lock().map_err(ApiError::internal)?;
            if last.as_deref() != Some(text.as_str()) {
                self.hub.send(&monitoring);
                *last = Some(text);
            }
        }
        Ok(())
    }
}

/// A read session prompt as the API shows it.
fn prompt_view(r: std::io::Result<crate::claude::prompt::Found>) -> PromptView {
    use crate::claude::prompt::Found;
    match r {
        Ok(Found::Prompt(p)) => PromptView {
            state: "found",
            text: Some(p.text),
            truncated: p.truncated,
            at: p.at,
            whole_file: None,
        },
        Ok(Found::None { whole_file }) => PromptView {
            state: "none",
            text: None,
            truncated: false,
            at: None,
            whole_file: Some(whole_file),
        },
        Err(_) => PromptView {
            state: "unreadable",
            text: None,
            truncated: false,
            at: None,
            whole_file: None,
        },
    }
}

/// Only the §9 Settings keys ([`SETTABLE`]), each section an object.
fn check_settable(patch: &serde_json::Value) -> Result<(), ApiError> {
    let Some(sections) = patch.as_object() else {
        return Err(ApiError::invalid("the settings must be a JSON object"));
    };
    let not_here = |key: &str| {
        ApiError::invalid(format!(
            "{key} cannot be changed here; edit config.toml and restart ccwm"
        ))
    };
    for (section, value) in sections {
        let keys = SETTABLE
            .iter()
            .find(|(s, _)| s == section)
            .map(|(_, k)| *k)
            .ok_or_else(|| not_here(section))?;
        let Some(fields) = value.as_object() else {
            return Err(ApiError::invalid(format!("{section} must be an object")));
        };
        if let Some(k) = fields.keys().find(|k| !keys.contains(&k.as_str())) {
            return Err(not_here(&format!("{section}.{k}")));
        }
    }
    Ok(())
}

/// Remove `key` from every object in the arrays `arrays` of `v`.
fn strip(v: &mut serde_json::Value, arrays: &[&str], key: &str) {
    for a in arrays {
        if let Some(items) = v.get_mut(*a).and_then(|x| x.as_array_mut()) {
            for item in items {
                if let Some(o) = item.as_object_mut() {
                    o.remove(key);
                }
            }
        }
    }
}

/// A path value of `PUT /settings` (`key` names it in the error): absolute and without `..`,
/// with symlinks resolved when it exists, so that a link to `/` is judged as `/`. A `.`
/// component is allowed: `Path::components` drops it, and `/home/u/./dev` is `/home/u/dev`
/// (v0.1.1 review I1: the message promised a check of `.` that never ran).
fn settable_path(key: &str, value: &str) -> Result<PathBuf, ApiError> {
    use std::path::Component;
    let p = Path::new(value);
    let plain = p.is_absolute()
        && p.components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    if !plain {
        return Err(ApiError::invalid(format!(
            "{key} must be an absolute path without `..`"
        )));
    }
    Ok(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

/// Deep-merge the JSON object `patch` into `base` (objects merge, everything else replaces).
fn merge(base: &mut serde_json::Value, patch: &serde_json::Value) {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(slot) if slot.is_object() && v.is_object() => merge(slot, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// Project ids are 32 lowercase hex characters (`db::writer::random_id`).
pub fn is_project_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone)]
struct ValidQuery {
    sort: String,
    order: String,
    params: ListParams,
    /// The toolbar filter of the activity indicator; its project ids are filled in by
    /// `list_projects` (they come from the daemon's memory, not the query).
    live: Option<LiveFilter>,
}

fn encode_cursor(sort: &str, order: &str, last: &queries::ProjectRow) -> String {
    let c = Cursor {
        s: sort.into(),
        o: order.into(),
        r: last.live_rank,
        v: last.k1,
        k: last.sort_key.clone(),
        i: last.id.clone(),
    };
    base64url_encode(serde_json::to_string(&c).unwrap_or_default().as_bytes())
}

fn decode_cursor(raw: &str, sort: &str, order: &str) -> Result<queries::After, ApiError> {
    let bad = || ApiError::invalid("invalid cursor");
    let bytes = base64url_decode(raw).ok_or_else(bad)?;
    let c: Cursor = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if c.s != sort
        || c.o != order
        || !is_project_id(&c.i)
        || c.k.len() > 1024
        || !(0..=queries::NOT_LIVE).contains(&c.r)
    {
        return Err(bad());
    }
    Ok(queries::After {
        live_rank: c.r,
        k1: c.v,
        sort_key: c.k,
        id: c.i,
    })
}

/// `1`/`true` or `0`/`false`; absent = false.
fn flag(v: Option<&str>, name: &str) -> Result<bool, ApiError> {
    match v {
        None | Some("0" | "false") => Ok(false),
        Some("1" | "true") => Ok(true),
        Some(_) => Err(ApiError::invalid(format!(
            "{name} must be 1, 0, true or false"
        ))),
    }
}

fn validate_projects_query(
    q: &ProjectsQuery,
    classifier: &Classifier,
    now: i64,
) -> Result<ValidQuery, ApiError> {
    let search = match q.q.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) if s.chars().count() > MAX_QUERY_CHARS => {
            return Err(ApiError::invalid("q is too long"))
        }
        Some(s) if s.chars().any(char::is_control) => {
            return Err(ApiError::invalid("q contains control characters"))
        }
        Some(s) => Some(s.to_string()),
    };
    let sort_name = q.sort.as_deref().unwrap_or("activity");
    let sort = match sort_name {
        "activity" => SortBy::Activity,
        "file" => SortBy::File,
        "name" => SortBy::Name,
        "commit" => SortBy::Commit,
        "session" => SortBy::Session,
        _ => {
            return Err(ApiError::invalid(
                "sort must be one of: activity, file, name, commit, session",
            ))
        }
    };
    // Times default to newest first, names to A-Z.
    let default_order = if sort == SortBy::Name { "asc" } else { "desc" };
    let order_name = q.order.as_deref().unwrap_or(default_order);
    let order = match order_name {
        "asc" => Order::Asc,
        "desc" => Order::Desc,
        _ => return Err(ApiError::invalid("order must be asc or desc")),
    };
    let activity = match q.activity.as_deref() {
        None | Some("all") => None,
        Some(a) => {
            let f = Filter::parse(a).ok_or_else(|| {
                ApiError::invalid(
                    "activity must be one of: all, today, week, inactive, dormant, unknown",
                )
            })?;
            Some(
                classifier
                    .range(f, now)
                    .ok_or_else(|| ApiError::internal("cannot compute day boundaries"))?,
            )
        }
    };
    let limit = match q.limit.as_deref() {
        None => DEFAULT_LIMIT,
        Some(s) => match s.parse::<u32>() {
            Ok(n) if (1..=MAX_LIMIT).contains(&n) => n,
            _ => {
                return Err(ApiError::invalid(format!(
                    "limit must be an integer between 1 and {MAX_LIMIT}"
                )))
            }
        },
    };
    let after = q
        .cursor
        .as_deref()
        .map(|c| decode_cursor(c, sort_name, order_name))
        .transpose()?;
    let live = match q.live.as_deref() {
        None | Some("") => None,
        Some(l) => Some(
            LiveFilter::parse(l)
                .ok_or_else(|| ApiError::invalid("live must be one of: waiting, working, open"))?,
        ),
    };
    Ok(ValidQuery {
        sort: sort_name.to_string(),
        order: order_name.to_string(),
        params: ListParams {
            filters: Filters {
                q: search,
                include_missing: flag(q.include_missing.as_deref(), "include_missing")?,
                missing_only: flag(q.missing_only.as_deref(), "missing_only")?,
                include_ignored: flag(q.include_ignored.as_deref(), "include_ignored")?,
                dirty: flag(q.dirty.as_deref(), "dirty")?,
                activity,
                has_sessions: flag(q.has_sessions.as_deref(), "has_sessions")?,
                private: flag(q.privacy.as_deref(), "privacy")?,
                live: None,
            },
            sort,
            order,
            limit,
            after,
            live_ranks: None,
        },
        live,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ActivityConfig;

    fn q(f: impl FnOnce(&mut ProjectsQuery)) -> Result<ValidQuery, ApiError> {
        let mut query = ProjectsQuery::default();
        f(&mut query);
        let c = Classifier::new(jiff::tz::TimeZone::UTC, &ActivityConfig::default());
        validate_projects_query(&query, &c, 1_800_000_000)
    }

    #[test]
    fn defaults() {
        let v = q(|_| {}).unwrap();
        assert_eq!(
            (v.sort.as_str(), v.order.as_str(), v.params.limit),
            ("activity", "desc", 50)
        );
        assert_eq!(v.params.filters, Filters::default());
        assert_eq!(q(|x| x.sort = Some("name".into())).unwrap().order, "asc");
        assert_eq!(q(|x| x.sort = Some("commit".into())).unwrap().order, "desc");
        // v0.2.1: `activity` is the last activity (the default); `file` the file change alone.
        let file = q(|x| x.sort = Some("file".into())).unwrap();
        assert_eq!(
            (file.params.sort, file.order.as_str()),
            (SortBy::File, "desc")
        );
        assert_eq!(q(|_| {}).unwrap().params.sort, SortBy::Activity);
    }

    #[test]
    fn validation_errors() {
        assert_eq!(
            q(|x| x.sort = Some("session".into())).unwrap().order,
            "desc"
        );
        for bad_sort in ["bogus", "sessions", "Name"] {
            assert!(q(|x| x.sort = Some(bad_sort.into())).is_err(), "{bad_sort}");
        }
        assert!(q(|x| x.order = Some("sideways".into())).is_err());
        for bad in ["0", "201", "-1", "abc", "", "1.5", "99999999999"] {
            assert!(q(|x| x.limit = Some(bad.into())).is_err(), "{bad:?}");
        }
        assert!(q(|x| x.q = Some("a".repeat(201))).is_err());
        assert!(q(|x| x.q = Some("a\nb".into())).is_err());
        assert!(q(|x| x.activity = Some("yesterday".into())).is_err());
        for name in [
            "dirty",
            "include_missing",
            "include_ignored",
            "has_sessions",
            "privacy",
        ] {
            let r = q(|x| {
                let v = Some("yes".to_string());
                match name {
                    "dirty" => x.dirty = v,
                    "include_missing" => x.include_missing = v,
                    "has_sessions" => x.has_sessions = v,
                    "privacy" => x.privacy = v,
                    _ => x.include_ignored = v,
                }
            });
            assert!(r.is_err(), "{name}");
        }
        assert!(
            q(|x| x.limit = Some("200".into())).is_ok()
                && q(|x| x.limit = Some("1".into())).is_ok()
        );
    }

    #[test]
    fn filters_are_parsed() {
        let v = q(|x| {
            x.activity = Some("week".into());
            x.dirty = Some("1".into());
            x.include_missing = Some("true".into());
            x.include_ignored = Some("0".into());
        })
        .unwrap();
        let f = v.params.filters;
        assert!(f.dirty && f.include_missing && !f.include_ignored);
        assert!(f.activity.unwrap().from.is_some());
        assert!(q(|x| x.activity = Some("all".into()))
            .unwrap()
            .params
            .filters
            .activity
            .is_none());
        assert!(
            q(|x| x.activity = Some("unknown".into()))
                .unwrap()
                .params
                .filters
                .activity
                .unwrap()
                .unknown
        );
    }

    #[test]
    fn blank_search_is_no_search_and_text_is_trimmed() {
        assert_eq!(
            q(|x| x.q = Some("   ".into())).unwrap().params.filters.q,
            None
        );
        assert_eq!(
            q(|x| x.q = Some(" abc ".into()))
                .unwrap()
                .params
                .filters
                .q
                .as_deref(),
            Some("abc")
        );
    }

    fn row(k1: i64) -> queries::ProjectRow {
        queries::ProjectRow {
            id: "0123456789abcdef0123456789abcdef".into(),
            sort_key: "key".into(),
            k1,
            live_rank: 2,
            name: "n".into(),
            path: "/p".into(),
            sources: vec![],
            first_seen_at: 0,
            activity_at: None,
            activity_kind: None,
            activity_path: None,
            missing_since: None,
            ignored: false,
            git: None,
            sessions: queries::SessionSummary::default(),
        }
    }

    #[test]
    fn merge_patches_nested_objects_and_replaces_everything_else() {
        let mut base = serde_json::json!({"a": {"x": 1, "y": [1, 2]}, "b": true});
        merge(
            &mut base,
            &serde_json::json!({"a": {"y": [3], "z": "n"}, "c": null}),
        );
        assert_eq!(
            base,
            serde_json::json!({"a": {"x": 1, "y": [3], "z": "n"}, "b": true, "c": null})
        );
    }

    #[test]
    fn cursor_roundtrip_and_forgery() {
        let c = encode_cursor("name", "desc", &row(-5));
        assert_eq!(
            decode_cursor(&c, "name", "desc").unwrap(),
            queries::After {
                live_rank: 2,
                k1: -5,
                sort_key: "key".to_string(),
                id: "0123456789abcdef0123456789abcdef".to_string(),
            }
        );
        assert!(decode_cursor(&c, "name", "asc").is_err(), "order mismatch");
        assert!(
            decode_cursor(&c, "activity", "desc").is_err(),
            "sort mismatch"
        );
        assert!(decode_cursor("not base64 ***", "name", "asc").is_err());
        assert!(decode_cursor(&base64url_encode(b"{}"), "name", "asc").is_err());
        assert!(decode_cursor(
            &base64url_encode(br#"{"s":"name","o":"asc","v":0,"k":"x","i":"short"}"#),
            "name",
            "asc"
        )
        .is_err());
        assert!(decode_cursor(
            &base64url_encode(
                br#"{"s":"name","o":"asc","v":0,"k":"x","i":"0123456789abcdef0123456789abcdef","z":1}"#
            ),
            "name",
            "asc"
        )
        .is_err());
        assert!(
            decode_cursor(
                &base64url_encode(
                    br#"{"s":"name","o":"asc","k":"x","i":"0123456789abcdef0123456789abcdef"}"#
                ),
                "name",
                "asc"
            )
            .is_err(),
            "an M1 cursor (no v) is rejected"
        );
        let with_rank = |r: &str| {
            base64url_encode(
                format!(r#"{{"s":"name","o":"asc","r":{r},"v":0,"k":"x","i":"0123456789abcdef0123456789abcdef"}}"#)
                    .as_bytes(),
            )
        };
        assert_eq!(
            decode_cursor(&with_rank("4"), "name", "asc")
                .unwrap()
                .live_rank,
            4
        );
        for bad in ["-1", "5", "1.5", "\"0\""] {
            assert!(
                decode_cursor(&with_rank(bad), "name", "asc").is_err(),
                "rank {bad}"
            );
        }
        assert!(
            decode_cursor(
                &base64url_encode(
                    br#"{"s":"name","o":"asc","v":0,"k":"x","i":"0123456789abcdef0123456789abcdef"}"#
                ),
                "name",
                "asc"
            )
            .is_err(),
            "a v0.1 cursor (no r) is rejected"
        );
    }

    #[test]
    fn project_ids_are_strict() {
        assert!(is_project_id("0123456789abcdef0123456789abcdef"));
        for bad in [
            "",
            "0123456789ABCDEF0123456789abcdef",
            "../../etc/passwd",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdefg",
        ] {
            assert!(!is_project_id(bad), "{bad}");
        }
    }
}
