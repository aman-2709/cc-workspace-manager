//! The JSON shape of projects in REST responses and WebSocket events (ARCHITECTURE.md §8).
//! Built from database rows plus what only the running daemon knows (time zone, monitoring).
//! Unknown values are `null`, never `0` or an invented string.
//!
//! **Privacy mode** (REQUIREMENTS.md §10) is applied here, on the server: [`Privacy::On`] omits
//! absolute paths, user names (Git authors), remote URLs, session titles, prompts, cwds and
//! resume commands from the payload itself, so they never reach the browser.

use crate::activity::{Classifier, Status};
use crate::db::queries::{GitRow, ProjectRow, SessionSummary};
use crate::watch::{Monitoring, PollReason};
use serde::Serialize;
use std::path::Path;

/// Whether a payload is for a client in privacy mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Privacy {
    #[default]
    Off,
    On,
}

impl Privacy {
    pub fn from_flag(on: bool) -> Self {
        if on {
            Self::On
        } else {
            Self::Off
        }
    }

    /// `v` unless privacy mode is on.
    pub fn keep<T>(self, v: Option<T>) -> Option<T> {
        match self {
            Self::Off => v,
            Self::On => None,
        }
    }
}

/// How a session's title was obtained (shown next to it).
pub const TITLE_SOURCE_AI: &str = "ai_title";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LatestSessionView {
    /// The most recent session's recorded title (redacted); omitted in privacy mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `ai_title`: an AI-generated title recorded by Claude Code; `null` when none is recorded.
    pub title_source: Option<&'static str>,
    pub last_activity_at: Option<i64>,
    /// v0.4 (B2, REQUIREMENTS.md §23.9): this session's state when it is open and shown, else
    /// `null` — states and times only, the same in privacy mode (§21.10); never its id. Set by the
    /// service.
    pub live: Option<crate::presence::store::SessionLive>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SessionsView {
    pub count: u64,
    pub latest: Option<LatestSessionView>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ActivityView {
    /// The bucket of the **last activity** (`last_at`; REQUIREMENTS.md §5.3, v0.2.1).
    pub status: Status,
    /// The latest meaningful file change.
    pub at: Option<i64>,
    /// Local calendar days since `at` (0 = today; never negative), from the classifier's calendar
    /// calculation, so the UI's "N days ago" agrees with the server's days. `null` when unknown.
    pub days_ago: Option<i64>,
    /// v0.2.1: the last activity — the newer of `at` and the latest session's activity; `at`
    /// alone without a session. What `status`, the default sort, the filters and the summary
    /// counts use.
    pub last_at: Option<i64>,
    /// Local calendar days since `last_at`, like `days_ago`.
    pub last_days_ago: Option<i64>,
    /// `inferred` (file times from a walk) or `observed` (live events).
    pub kind: Option<String>,
    /// The latest modified file, relative to the project.
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CommitView {
    pub subject: Option<String>,
    pub time: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GitView {
    pub state: String,
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: Option<i64>,
    pub behind: Option<i64>,
    pub staged: Option<i64>,
    pub modified: Option<i64>,
    pub untracked: Option<i64>,
    /// Uncommitted changes (staged, modified or untracked); `null` if status was not run.
    pub dirty: Option<bool>,
    pub commit: Option<CommitView>,
    pub checked_at: i64,
    /// Privacy mode (v0.4.1, §24.4): the branch, the upstream and the commit subject are
    /// omitted; the UI then names no branch at all. Absent when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub names_hidden: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProjectView {
    pub id: String,
    pub name: String,
    /// Canonical absolute path (omitted in privacy mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `~/…` when the project is inside the home directory, else the absolute path (omitted in
    /// privacy mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_path: Option<String>,
    pub sources: Vec<String>,
    pub first_seen_at: i64,
    pub activity: ActivityView,
    /// `null` until Git was inspected.
    pub git: Option<GitView>,
    pub missing_since: Option<i64>,
    pub ignored: bool,
    /// `watched`, `partial` (root live, some subtrees checked at each scan), `polled` (checked
    /// at each scan), or `null` when not monitored (ignored, missing, not yet set up).
    pub monitoring: Option<Monitoring>,
    pub monitoring_reason: Option<PollReason>,
    pub sessions: SessionsView,
    /// v0.2: the project's open Claude Code sessions (states, counts and times only; the same in
    /// privacy mode), `null` without any (REQUIREMENTS.md §21.8). Set by the service.
    pub live: Option<crate::presence::store::LiveView>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HeadView {
    pub hash: String,
    pub short: String,
    /// Omitted in privacy mode (v0.4.1, §24.4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Omitted in privacy mode (a user name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub time: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GitDetail {
    pub head: Option<HeadView>,
    /// Sanitized: credentials removed. Omitted in privacy mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// Staged / modified / untracked files, each capped at 200 (counts are in `git`). Omitted in
    /// privacy mode (v0.4.1, §24.4); the counts stay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProjectDetail {
    #[serde(flatten)]
    pub project: ProjectView,
    pub git_detail: Option<GitDetail>,
}

/// `~` for the home directory itself, `~/rel` inside it, the path unchanged elsewhere.
pub fn display_path(path: &str, home: &Path) -> String {
    let p = Path::new(path);
    if home.as_os_str().len() <= 1 {
        return path.to_string(); // no meaningful home ("/" or empty)
    }
    match p.strip_prefix(home) {
        Ok(rel) if rel.as_os_str().is_empty() => "~".to_string(),
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.to_string(),
    }
}

fn git_view(g: &GitRow, privacy: Privacy) -> GitView {
    let counts = [g.staged, g.modified, g.untracked];
    let dirty = if counts.iter().all(Option::is_some) {
        Some(counts.iter().flatten().sum::<i64>() > 0)
    } else {
        None
    };
    GitView {
        state: g.state.clone(),
        branch: privacy.keep(g.branch.clone()),
        detached: g.detached,
        upstream: privacy.keep(g.upstream.clone()),
        ahead: g.ahead,
        behind: g.behind,
        staged: g.staged,
        modified: g.modified,
        untracked: g.untracked,
        dirty,
        commit: (g.head_subject.is_some() || g.head_time.is_some()).then(|| CommitView {
            subject: privacy.keep(g.head_subject.clone()),
            time: g.head_time,
        }),
        checked_at: g.fetched_at,
        names_hidden: privacy == Privacy::On,
    }
}

fn sessions_view(s: &SessionSummary, privacy: Privacy) -> SessionsView {
    SessionsView {
        count: s.count,
        latest: (s.count > 0).then(|| LatestSessionView {
            title_source: s.latest_title.as_ref().map(|_| TITLE_SOURCE_AI),
            title: privacy.keep(s.latest_title.clone()),
            last_activity_at: s.latest_at,
            live: None,
        }),
    }
}

pub fn project_view(
    row: &ProjectRow,
    classifier: &Classifier,
    now: i64,
    home: &Path,
    monitoring: Option<(Monitoring, Option<PollReason>)>,
    privacy: Privacy,
) -> ProjectView {
    ProjectView {
        id: row.id.clone(),
        name: row.name.clone(),
        path: privacy.keep(Some(row.path.clone())),
        display_path: privacy.keep(Some(display_path(&row.path, home))),
        sources: row.sources.clone(),
        first_seen_at: row.first_seen_at,
        activity: {
            let last_at = crate::activity::last_activity(row.activity_at, row.sessions.latest_at);
            let days = |at: Option<i64>| {
                at.and_then(|at| classifier.days_ago(at, now))
                    .map(|d| d.max(0))
            };
            ActivityView {
                status: classifier.status(last_at, now),
                at: row.activity_at,
                days_ago: days(row.activity_at),
                last_at,
                last_days_ago: days(last_at),
                kind: row.activity_kind.clone(),
                path: privacy.keep(row.activity_path.clone()),
            }
        },
        git: row.git.as_ref().map(|g| git_view(g, privacy)),
        missing_since: row.missing_since,
        ignored: row.ignored,
        monitoring: monitoring.map(|m| m.0),
        monitoring_reason: monitoring.and_then(|m| m.1),
        sessions: sessions_view(&row.sessions, privacy),
        live: None,
    }
}

pub fn git_detail(g: &GitRow, privacy: Privacy) -> GitDetail {
    GitDetail {
        head: g.head_commit.as_ref().map(|h| HeadView {
            short: h.chars().take(12).collect(),
            hash: h.clone(),
            subject: privacy.keep(g.head_subject.clone()),
            author: privacy.keep(g.head_author.clone()),
            time: g.head_time,
        }),
        remote_url: privacy.keep(g.remote_url.clone()),
        files: privacy.keep(
            g.files
                .as_deref()
                .and_then(|f| serde_json::from_str(f).ok()),
        ),
    }
}

/// A prompt read on demand (redacted, truncated), or why there is none.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PromptView {
    /// `found`, `none` (no genuine prompt in the window read), `unreadable` (the session file
    /// could not be read), `hidden` (privacy mode) or `not_requested` (v0.4: the listing was
    /// asked without `prompts=1`, so the file was not read; §23.9 B1).
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub truncated: bool,
    pub at: Option<i64>,
    /// The whole file was searched (`false`: only the 4 MiB window at its start or end).
    pub whole_file: Option<bool>,
}

impl PromptView {
    pub fn hidden() -> Self {
        Self::without_text("hidden")
    }

    pub fn not_requested() -> Self {
        Self::without_text("not_requested")
    }

    fn without_text(state: &'static str) -> Self {
        Self {
            state,
            text: None,
            truncated: false,
            at: None,
            whole_file: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResumeView {
    /// The session the command resumes: the latest recorded continuation, if any.
    pub session_id: String,
    /// `cd -- '<first recorded cwd>' && claude --resume <id>`; `null` without a valid id or cwd,
    /// and omitted in privacy mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The cwd the command changes to (omitted in privacy mode; escaped when it holds control or
    /// bidi characters, see `resume::display`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// With `continuation_other_project` / `continuation_unassigned`: the first cwd of the
    /// continuation that was not followed (omitted otherwise and in privacy mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation_cwd: Option<String>,
    /// The command resumes a later session this one was continued in.
    pub via_continuation: bool,
    /// `claude_not_found`, `claude_unverified`, `resume_unsupported`, `cwd_missing`, `no_cwd`,
    /// `cwd_unsafe_characters`, `continuation_not_indexed`, `continuation_other_project`,
    /// `continuation_unassigned`.
    pub warnings: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SessionView {
    pub id: String,
    pub started_at: Option<i64>,
    pub last_activity_at: Option<i64>,
    /// Seconds between the first and last recorded activity (only when both are known).
    pub duration_s: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub title_source: Option<&'static str>,
    pub git_branch: Option<String>,
    /// Claude Code version that wrote the session.
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_cwd: Option<String>,
    /// The session changed directory after it started.
    pub cwd_changed: bool,
    pub last_prompt: PromptView,
    /// Only when the session has no recorded title (labelled "first prompt").
    pub first_prompt: Option<PromptView>,
    pub resume: ResumeView,
    /// v0.2: the session's state when it is open and shown (§21.8), else `null`.
    pub live: Option<crate::presence::store::SessionLive>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SessionList {
    pub items: Vec<SessionView>,
    /// Sessions of the project in the index.
    pub total: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_paths_are_home_relative() {
        let home = Path::new("/home/u");
        assert_eq!(display_path("/home/u/dev/x", home), "~/dev/x");
        assert_eq!(display_path("/home/u", home), "~");
        assert_eq!(
            display_path("/home/user2/x", home),
            "/home/user2/x",
            "prefix of a name"
        );
        assert_eq!(display_path("/srv/code", home), "/srv/code");
        assert_eq!(display_path("/srv/code", Path::new("/")), "/srv/code");
    }

    fn git(staged: Option<i64>) -> GitRow {
        GitRow {
            fetched_at: 5,
            state: "ok".into(),
            branch: Some("main".into()),
            detached: false,
            upstream: None,
            ahead: None,
            behind: None,
            staged,
            modified: staged.map(|_| 0),
            untracked: staged.map(|_| 0),
            head_commit: Some("a".repeat(40)),
            head_subject: Some("s".into()),
            head_author: Some("A".into()),
            head_time: Some(9),
            remote_url: None,
            files: Some(r#"{"staged":["x"],"modified":[],"untracked":[]}"#.into()),
        }
    }

    #[test]
    fn dirty_is_unknown_without_status_and_detail_shortens_the_hash() {
        assert_eq!(git_view(&git(Some(0)), Privacy::Off).dirty, Some(false));
        assert_eq!(git_view(&git(Some(2)), Privacy::Off).dirty, Some(true));
        assert_eq!(git_view(&git(None), Privacy::Off).dirty, None);
        let d = git_detail(&git(Some(1)), Privacy::Off);
        assert_eq!(d.head.as_ref().unwrap().short.len(), 12);
        assert_eq!(d.head.unwrap().author.as_deref(), Some("A"));
        assert_eq!(d.files.unwrap()["staged"][0], "x");
        let private = serde_json::to_value(git_detail(&git(Some(1)), Privacy::On)).unwrap();
        assert!(private["head"].get("author").is_none(), "{private}");
        assert!(private.get("remote_url").is_none());
        // v0.4.1 (§24.4): commit subjects and file names are hidden too.
        assert!(private["head"].get("subject").is_none(), "{private}");
        assert!(private.get("files").is_none(), "{private}");
    }

    #[test]
    fn days_ago_comes_from_the_same_calendar_calculation_as_the_status() {
        use jiff::tz::TimeZone;
        let c = Classifier::new(
            TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap(),
            &crate::config::ActivityConfig::default(),
        );
        // 2026-06-30 10:00 EDT; the change was 2026-06-23 23:00 EDT (6.46 × 24 h earlier).
        let now = 1_782_828_000;
        let row = |at: Option<i64>| ProjectRow {
            id: "a".repeat(32),
            sort_key: "p".into(),
            k1: 0,
            live_rank: crate::db::queries::NOT_LIVE,
            name: "p".into(),
            path: "/home/u/p".into(),
            sources: vec!["marker".into()],
            first_seen_at: 0,
            activity_at: at,
            activity_kind: Some("observed".into()),
            activity_path: None,
            missing_since: None,
            ignored: false,
            git: None,
            sessions: SessionSummary::default(),
        };
        let v = project_view(
            &row(Some(now - 155 * 3600)),
            &c,
            now,
            Path::new("/home/u"),
            None,
            Privacy::Off,
        );
        assert_eq!(v.activity.days_ago, Some(7));
        assert_eq!(v.activity.status, Status::Inactive);
        let v = project_view(
            &row(Some(now + 3600)),
            &c,
            now,
            Path::new("/home/u"),
            None,
            Privacy::Off,
        );
        assert_eq!(
            v.activity.days_ago,
            Some(0),
            "future times count as today, never negative"
        );
        assert_eq!(v.activity.status, Status::Today);
        let v = project_view(
            &row(None),
            &c,
            now,
            Path::new("/home/u"),
            None,
            Privacy::Off,
        );
        assert_eq!(
            (v.activity.days_ago, v.activity.status),
            (None, Status::Unknown)
        );
        assert_eq!((v.activity.last_at, v.activity.last_days_ago), (None, None));

        // v0.2.1: the status follows the last activity — a session newer than the file change
        // makes the project "Today" while `at`/`days_ago` keep the file time; without a session
        // the file time is the last activity.
        let with_session = |file: Option<i64>, session: Option<i64>| {
            let mut r = row(file);
            r.sessions = SessionSummary {
                count: u64::from(session.is_some()),
                latest_at: session,
                latest_title: None,
                latest_id: None,
            };
            project_view(&r, &c, now, Path::new("/home/u"), None, Privacy::Off).activity
        };
        let a = with_session(Some(now - 155 * 3600), Some(now - 600));
        assert_eq!(
            (a.at, a.days_ago),
            (Some(now - 155 * 3600), Some(7)),
            "the file time stays"
        );
        assert_eq!(
            (a.last_at, a.last_days_ago, a.status),
            (Some(now - 600), Some(0), Status::Today)
        );
        let a = with_session(Some(now - 600), Some(now - 155 * 3600));
        assert_eq!(
            (a.last_at, a.status),
            (Some(now - 600), Status::Today),
            "the newer one wins"
        );
        let a = with_session(Some(now - 155 * 3600), None);
        assert_eq!(
            (a.last_at, a.last_days_ago, a.status),
            (Some(now - 155 * 3600), Some(7), Status::Inactive),
            "fallback"
        );
        let a = with_session(None, Some(now - 155 * 3600));
        assert_eq!(
            (a.at, a.last_at, a.status),
            (None, Some(now - 155 * 3600), Status::Inactive),
            "a session alone"
        );
    }
}
