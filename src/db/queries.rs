//! Typed read queries. All SQL is parameterized; `LIKE` input is escaped.

use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection, OptionalExtension};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Asc,
    Desc,
}

/// A project's **last activity** (REQUIREMENTS.md §5.3, v0.2.1): the newer of its latest
/// meaningful file change (`activity_at`) and its latest Claude Code session activity
/// (`session_at`); either alone when the other is unknown, `NULL` when both are. The one
/// definition behind the activity status, the default sort, the activity filters and the summary
/// counts. A macro, so it can be spliced into `concat!` SQL constants.
macro_rules! last_activity_sql {
    () => {
        "max(coalesce(p.activity_at, p.session_at), coalesce(p.session_at, p.activity_at))"
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    /// Last activity: file change or session, whichever is newer (§5.4 default, v0.2.1).
    Activity,
    /// Latest meaningful file change only (the §5.4 default before v0.2.1).
    File,
    Name,
    /// Latest Git commit.
    Commit,
    /// Latest Claude Code session activity.
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filters {
    pub q: Option<String>,
    pub include_missing: bool,
    /// Only missing projects ("Missing only"; implies `include_missing`).
    pub missing_only: bool,
    pub include_ignored: bool,
    /// Only projects with uncommitted changes (staged, modified or untracked).
    pub dirty: bool,
    pub activity: Option<crate::activity::Range>,
    /// Only projects with at least one indexed session.
    pub has_sessions: bool,
    /// Privacy mode: `q` matches the name and branch only, never the (hidden) path.
    pub private: bool,
    /// v0.2: only these projects (the activity indicator's filter; at most 256 ids, from the
    /// daemon's memory). `Some(empty)` matches nothing.
    pub live: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListParams {
    pub filters: Filters,
    pub sort: SortBy,
    pub order: Order,
    pub limit: u32,
    /// Keyset position: the last row of the previous page.
    pub after: Option<After>,
    /// v0.2, "Show live sessions first" (REQUIREMENTS.md §21.8): these projects lead, by rank
    /// (0 first: needs approval, working, waiting, unknown); every other project has
    /// [`NOT_LIVE`] and follows. The requested sort orders each rank. `None`: one rank for all.
    pub live_ranks: Option<std::collections::BTreeMap<String, i64>>,
}

/// The rank of a project without an open session in [`ListParams::live_ranks`].
pub const NOT_LIVE: i64 = 4;

/// A keyset position: the sort values of one row (see [`list_projects`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    pub live_rank: i64,
    pub k1: i64,
    pub sort_key: String,
    pub id: String,
}

impl After {
    /// The position right after `row`.
    pub fn of(row: &ProjectRow) -> Self {
        Self {
            live_rank: row.live_rank,
            k1: row.k1,
            sort_key: row.sort_key.clone(),
            id: row.id.clone(),
        }
    }
}

/// The Git cache of one project as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRow {
    pub fetched_at: i64,
    pub state: String,
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: Option<i64>,
    pub behind: Option<i64>,
    pub staged: Option<i64>,
    pub modified: Option<i64>,
    pub untracked: Option<i64>,
    pub head_commit: Option<String>,
    pub head_subject: Option<String>,
    pub head_author: Option<String>,
    pub head_time: Option<i64>,
    pub remote_url: Option<String>,
    /// JSON file lists; only read for the detail view.
    pub files: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    /// Stored normalized name ([`crate::db::sort_key`]); used for cursors.
    pub sort_key: String,
    /// The primary keyset value for the requested sort (see [`list_projects`]).
    pub k1: i64,
    /// The leading keyset value: the project's rank in [`ListParams::live_ranks`]
    /// ([`NOT_LIVE`] outside a listing).
    pub live_rank: i64,
    pub name: String,
    pub path: String,
    pub sources: Vec<String>,
    pub first_seen_at: i64,
    pub activity_at: Option<i64>,
    pub activity_kind: Option<String>,
    pub activity_path: Option<String>,
    pub missing_since: Option<i64>,
    pub ignored: bool,
    pub git: Option<GitRow>,
    pub sessions: SessionSummary,
}

/// The per-project session summary shown on cards and in the table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSummary {
    pub count: u64,
    /// Last activity of the most recent session.
    pub latest_at: Option<i64>,
    /// The most recent session's recorded (redacted) title.
    pub latest_title: Option<String>,
    /// v0.4 (B2): the most recent session's id — never sent; the service asks the indicator
    /// whether it is open (`LatestSessionView::live`).
    pub latest_id: Option<String>,
}

/// Escape `%`, `_` and `\` so user text is matched literally.
pub fn like_pattern(q: &str) -> String {
    let mut out = String::with_capacity(q.len() + 2);
    out.push('%');
    for ch in q.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

const PROJECT_COLUMNS: &str = "p.id, p.name, p.canonical_path, p.first_seen_at,
    (SELECT group_concat(source) FROM (SELECT source FROM project_sources s WHERE s.project_id = p.id ORDER BY source)),
    p.sort_key, p.activity_at, p.activity_kind, p.activity_path, p.missing_since,
    (i.canonical_path IS NOT NULL),
    g.fetched_at, g.state, g.branch, g.detached, g.upstream, g.ahead, g.behind, g.staged, g.modified,
    g.untracked, g.head_commit, g.head_subject, g.head_author, g.head_time, g.remote_url,
    p.session_count, p.session_at,
    (SELECT title FROM sessions s WHERE s.project_id = p.id
       ORDER BY coalesce(s.last_activity_at, -9223372036854775807) DESC, s.id LIMIT 1),
    (SELECT id FROM sessions s WHERE s.project_id = p.id
       ORDER BY coalesce(s.last_activity_at, -9223372036854775807) DESC, s.id LIMIT 1)";

/// Index of `k1` (and then `files`) after [`PROJECT_COLUMNS`].
const AFTER_COLUMNS: usize = 30;

const PROJECT_JOINS: &str = "FROM projects p
    LEFT JOIN git_cache g ON g.project_id = p.id
    LEFT JOIN ignored_paths i ON i.canonical_path = p.canonical_path";

/// Rows are read with [`PROJECT_COLUMNS`] at indexes 0..30, then either `k1` and the live rank
/// (a listing) or a placeholder and `files` (one project).
fn project_from_row(
    r: &rusqlite::Row<'_>,
    k1_at: Option<usize>,
    files_at: Option<usize>,
) -> rusqlite::Result<ProjectRow> {
    let sources: Option<String> = r.get(4)?;
    let git = match r.get::<_, Option<i64>>(11)? {
        None => None,
        Some(fetched_at) => Some(GitRow {
            fetched_at,
            state: r.get(12)?,
            branch: r.get(13)?,
            detached: r.get::<_, Option<bool>>(14)?.unwrap_or(false),
            upstream: r.get(15)?,
            ahead: r.get(16)?,
            behind: r.get(17)?,
            staged: r.get(18)?,
            modified: r.get(19)?,
            untracked: r.get(20)?,
            head_commit: r.get(21)?,
            head_subject: r.get(22)?,
            head_author: r.get(23)?,
            head_time: r.get(24)?,
            remote_url: r.get(25)?,
            files: files_at.map(|i| r.get(i)).transpose()?.flatten(),
        }),
    };
    Ok(ProjectRow {
        id: r.get(0)?,
        name: r.get(1)?,
        path: r.get(2)?,
        first_seen_at: r.get(3)?,
        sources: sources
            .map(|s| s.split(',').map(str::to_string).collect())
            .unwrap_or_default(),
        sort_key: r.get(5)?,
        activity_at: r.get(6)?,
        activity_kind: r.get(7)?,
        activity_path: r.get(8)?,
        missing_since: r.get(9)?,
        ignored: r.get(10)?,
        git,
        sessions: SessionSummary {
            count: u64::try_from(r.get::<_, i64>(26)?).unwrap_or(0),
            latest_at: r.get(27)?,
            latest_title: r.get(28)?,
            latest_id: r.get(29)?,
        },
        k1: k1_at.map(|i| r.get(i)).transpose()?.unwrap_or(0),
        live_rank: k1_at.map(|i| r.get(i + 1)).transpose()?.unwrap_or(NOT_LIVE),
    })
}

/// The `WHERE` clause for [`Filters`], using parameters `?1`..`?10` (`?2`: 0 present only,
/// 1 present and missing, 2 missing only; `?10`: a JSON array of project ids, or `NULL`).
/// The activity range (`?5`..`?7`) applies to the last activity, like the status it filters by.
const FILTER_SQL: &str = concat!(
    "(?1 IS NULL OR p.name LIKE ?1 ESCAPE '\\' OR (NOT ?9 AND p.canonical_path LIKE ?1 ESCAPE '\\')
                           OR (NOT ?9 AND g.branch LIKE ?1 ESCAPE '\\'))
     AND (CASE ?2 WHEN 0 THEN p.missing_since IS NULL WHEN 2 THEN p.missing_since IS NOT NULL
          ELSE 1 END)
     AND (?3 OR i.canonical_path IS NULL)
     AND (NOT ?4 OR coalesce(g.staged, 0) + coalesce(g.modified, 0) + coalesce(g.untracked, 0) > 0)
     AND (?5 IS NULL OR ",
    last_activity_sql!(),
    " >= ?5)
     AND (?6 IS NULL OR ",
    last_activity_sql!(),
    " < ?6)
     AND (NOT ?7 OR ",
    last_activity_sql!(),
    " IS NULL)
     AND (NOT ?8 OR p.session_count > 0)
     AND (?10 IS NULL OR p.id IN (SELECT value FROM json_each(?10)))"
);

fn filter_values(f: &Filters) -> Vec<Value> {
    let range = f.activity.unwrap_or_default();
    let opt = |v: Option<i64>| v.map_or(Value::Null, Value::Integer);
    vec![
        f.q.as_deref()
            .map(like_pattern)
            .map_or(Value::Null, Value::Text),
        Value::Integer(if f.missing_only {
            2
        } else {
            i64::from(f.include_missing)
        }),
        Value::Integer(i64::from(f.include_ignored)),
        Value::Integer(i64::from(f.dirty)),
        opt(range.from),
        opt(range.until),
        Value::Integer(i64::from(range.unknown)),
        Value::Integer(i64::from(f.has_sessions)),
        Value::Integer(i64::from(f.private)),
        f.live.as_ref().map_or(Value::Null, |ids| {
            Value::Text(serde_json::Value::from(ids.clone()).to_string())
        }),
    ]
}

/// The primary sort key `k1`, ascending in every case: a time sort maps "newest first" to the
/// negated time, and unknown times to `i64::MAX`, so unknowns sort last in both orders and the
/// tie-break by name stays ascending. Name sorts use a constant and flip the whole order instead.
fn k1_expr(sort: SortBy, order: Order) -> &'static str {
    match (sort, order) {
        (SortBy::Activity, Order::Desc) => {
            concat!("coalesce(-", last_activity_sql!(), ", 9223372036854775807)")
        }
        (SortBy::Activity, Order::Asc) => {
            concat!("coalesce(", last_activity_sql!(), ", 9223372036854775807)")
        }
        (SortBy::File, Order::Desc) => "coalesce(-p.activity_at, 9223372036854775807)",
        (SortBy::File, Order::Asc) => "coalesce(p.activity_at, 9223372036854775807)",
        (SortBy::Commit, Order::Desc) => "coalesce(-g.head_time, 9223372036854775807)",
        (SortBy::Commit, Order::Asc) => "coalesce(g.head_time, 9223372036854775807)",
        (SortBy::Session, Order::Desc) => "coalesce(-p.session_at, 9223372036854775807)",
        (SortBy::Session, Order::Asc) => "coalesce(p.session_at, 9223372036854775807)",
        (SortBy::Name, _) => "0",
    }
}

/// One page of projects plus the total number of matches (ignoring the cursor).
pub fn list_projects(
    conn: &Connection,
    p: &ListParams,
) -> rusqlite::Result<(Vec<ProjectRow>, u64)> {
    let mut values = filter_values(&p.filters);
    let total: i64 = conn.query_row(
        &format!("SELECT count(*) {PROJECT_JOINS} WHERE {FILTER_SQL}"),
        params_from_iter(values.iter()),
        |r| r.get(0),
    )?;
    let (dir, cmp) = match (p.sort, p.order) {
        (SortBy::Name, Order::Desc) => ("DESC", "<"),
        _ => ("ASC", ">"),
    };
    let k1 = k1_expr(p.sort, p.order);
    // The live rank leads in ascending order whatever the direction of the rest, so the keyset
    // condition is spelled out: a later rank, or the same rank and a later (k1, key, id).
    let rank = format!("coalesce(lr.value, {NOT_LIVE})");
    let sql = format!(
        "SELECT {PROJECT_COLUMNS}, {k1} AS k1, {rank} AS live_rank {PROJECT_JOINS}
         LEFT JOIN json_each(?15) lr ON lr.key = p.id
         WHERE {FILTER_SQL} AND (?11 IS NULL OR {rank} > ?16
               OR ({rank} = ?16 AND ({k1}, p.sort_key, p.id) {cmp} (?11, ?12, ?13)))
         ORDER BY live_rank ASC, k1 {dir}, p.sort_key {dir}, p.id {dir}
         LIMIT ?14"
    );
    match &p.after {
        Some(a) => values.extend([
            Value::Integer(a.k1),
            Value::Text(a.sort_key.clone()),
            Value::Text(a.id.clone()),
        ]),
        None => values.extend([Value::Null, Value::Null, Value::Null]),
    }
    values.push(Value::Integer(i64::from(p.limit)));
    values.push(p.live_ranks.as_ref().map_or(Value::Null, |ranks| {
        Value::Text(serde_json::to_string(ranks).unwrap_or_else(|_| "{}".into()))
    }));
    values.push(Value::Integer(
        p.after.as_ref().map_or(NOT_LIVE, |a| a.live_rank),
    ));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(values.iter()), |r| {
            project_from_row(r, Some(AFTER_COLUMNS), None)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((rows, u64::try_from(total).unwrap_or(0)))
}

/// One project with its Git file lists, whatever its missing/ignored state.
pub fn get_project(conn: &Connection, id: &str) -> rusqlite::Result<Option<ProjectRow>> {
    conn.query_row(
        &format!("SELECT {PROJECT_COLUMNS}, 0, g.files {PROJECT_JOINS} WHERE p.id = ?1"),
        [id],
        |r| project_from_row(r, None, Some(AFTER_COLUMNS + 1)),
    )
    .optional()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatCounts {
    pub total: u64,
    pub today: u64,
    pub week: u64,
    pub inactive: u64,
    pub dormant: u64,
    pub unknown: u64,
    pub dirty: u64,
    /// v0.2.2: projects whose uncommitted changes are not known — Git status not run (old Git,
    /// refused, failed, partial clone), Git missing, or not checked yet; projects that are not
    /// Git repositories are known to have none.
    pub dirty_unknown: u64,
    pub missing: u64,
    /// Indexed sessions of the present, non-ignored projects.
    pub sessions: u64,
}

/// Counts over present, non-ignored projects (missing ones counted separately), bucketed by last
/// activity with the same boundaries as the activity filters.
pub fn stat_counts(
    conn: &Connection,
    b: &crate::activity::Boundaries,
) -> rusqlite::Result<StatCounts> {
    let n = |v: Option<i64>| u64::try_from(v.unwrap_or(0)).unwrap_or(0);
    let last = last_activity_sql!();
    conn.query_row(
        &format!(
            "SELECT count(*) FILTER (WHERE p.missing_since IS NULL),
                    count(*) FILTER (WHERE p.missing_since IS NULL AND {last} >= ?1),
                    count(*) FILTER (WHERE p.missing_since IS NULL AND {last} >= ?2),
                    count(*) FILTER (WHERE p.missing_since IS NULL AND {last} >= ?3 AND {last} < ?2),
                    count(*) FILTER (WHERE p.missing_since IS NULL AND {last} < ?3),
                    count(*) FILTER (WHERE p.missing_since IS NULL AND {last} IS NULL),
                    count(*) FILTER (WHERE p.missing_since IS NULL
                        AND coalesce(g.staged, 0) + coalesce(g.modified, 0) + coalesce(g.untracked, 0) > 0),
                    count(*) FILTER (WHERE p.missing_since IS NOT NULL),
                    count(*) FILTER (WHERE p.missing_since IS NULL
                        AND (g.project_id IS NULL OR (g.state <> 'not_git' AND g.staged IS NULL))),
                    sum(p.session_count) FILTER (WHERE p.missing_since IS NULL)
             {PROJECT_JOINS} WHERE i.canonical_path IS NULL"
        ),
        rusqlite::params![b.today, b.recent, b.inactive],
        |r| {
            Ok(StatCounts {
                total: n(r.get(0)?),
                today: n(r.get(1)?),
                week: n(r.get(2)?),
                inactive: n(r.get(3)?),
                dormant: n(r.get(4)?),
                unknown: n(r.get(5)?),
                dirty: n(r.get(6)?),
                missing: n(r.get(7)?),
                dirty_unknown: n(r.get(8)?),
                sessions: n(r.get(9)?),
            })
        },
    )
}

/// How many of `ids` are present, non-ignored projects (the activity indicator's filter counts,
/// on the same terms as the other summary counts).
pub fn count_present(conn: &Connection, ids: &[String]) -> rusqlite::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    conn.query_row(
        &format!(
            "SELECT count(*) {PROJECT_JOINS} WHERE p.missing_since IS NULL AND i.canonical_path IS NULL
             AND p.id IN (SELECT value FROM json_each(?1))"
        ),
        [serde_json::Value::from(ids.to_vec()).to_string()],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| u64::try_from(n).unwrap_or(0))
}

/// What the tracker needs to know about every registered project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracked {
    pub id: String,
    pub path: String,
    pub missing: bool,
    pub ignored: bool,
    pub activity_at: Option<i64>,
}

pub fn tracked_projects(conn: &Connection) -> rusqlite::Result<Vec<Tracked>> {
    conn.prepare(&format!(
        "SELECT p.id, p.canonical_path, p.missing_since IS NOT NULL, i.canonical_path IS NOT NULL, p.activity_at
         {PROJECT_JOINS} ORDER BY coalesce(-p.activity_at, 9223372036854775807), p.sort_key, p.id"
    ))?
    .query_map([], |r| {
        Ok(Tracked {
            id: r.get(0)?,
            path: r.get(1)?,
            missing: r.get(2)?,
            ignored: r.get(3)?,
            activity_at: r.get(4)?,
        })
    })?
    .collect()
}

/// Missing projects that a newly registered project `new_id` is a moved copy of (§4.5): the same
/// HEAD commit and remote for Git projects (`head` given), else the same marker hash without Git.
pub fn move_sources(
    conn: &Connection,
    new_id: &str,
    head: Option<&str>,
    remote: Option<&str>,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare(
        "SELECT o.id FROM projects n
           JOIN projects o ON o.missing_since IS NOT NULL AND o.id <> n.id
           LEFT JOIN git_cache og ON og.project_id = o.id
         WHERE n.id = ?1 AND (
           (?2 IS NOT NULL AND og.head_commit = ?2 AND og.remote_url IS ?3)
           OR (?2 IS NULL AND n.marker_hash IS NOT NULL AND o.marker_hash = n.marker_hash
               AND og.head_commit IS NULL))",
    )?
    .query_map(rusqlite::params![new_id, head, remote], |r| r.get(0))?
    .collect()
}

pub fn project_path(conn: &Connection, id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT canonical_path FROM projects WHERE id = ?1",
        [id],
        |r| r.get(0),
    )
    .optional()
}

/// Recent file events of a project, newest first (tests and diagnostics).
pub fn file_events(conn: &Connection, id: &str) -> rusqlite::Result<Vec<(i64, String, String)>> {
    conn.prepare("SELECT at, kind, path FROM file_events WHERE project_id = ?1 ORDER BY id DESC")?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
}

pub fn count_projects(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row("SELECT count(*) FROM projects", [], |r| r.get::<_, i64>(0))
        .map(|n| u64::try_from(n).unwrap_or(0))
}

pub fn get_meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

// ---- Claude Code sessions (M3) -------------------------------------------------------------

/// Everything the session ingest needs to continue parsing a file incrementally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionState {
    pub id: String,
    pub file_path: String,
    pub project_id: Option<String>,
    pub unassigned: Option<String>,
    pub aggregate: crate::claude::parse::Aggregate,
    pub checkpoint: crate::claude::parse::Checkpoint,
}

pub fn session_states(conn: &Connection) -> rusqlite::Result<Vec<SessionState>> {
    use crate::claude::parse::{Aggregate, Checkpoint, Counts};
    let u = |v: i64| u64::try_from(v).unwrap_or(0);
    conn.prepare(
        "SELECT s.id, s.file_path, s.project_id, s.unassigned, s.first_cwd, s.last_cwd, s.started_at,
                s.last_activity_at, s.title, s.git_branch, s.version, s.entrypoint, s.continued_in,
                s.derived_from, s.is_sidechain,
                c.dev, c.ino, c.size, c.offset, c.mtime_ns, c.lines, c.malformed, c.oversized,
                c.unknown, c.foreign_id, c.partial, c.tail_hash
         FROM sessions s JOIN session_file_checkpoints c ON c.session_id = s.id",
    )?
    .query_map([], |r| {
        let derived: Option<String> = r.get(13)?;
        Ok(SessionState {
            id: r.get(0)?,
            file_path: r.get(1)?,
            project_id: r.get(2)?,
            unassigned: r.get(3)?,
            aggregate: Aggregate {
                first_cwd: r.get(4)?,
                last_cwd: r.get(5)?,
                started_at: r.get(6)?,
                last_activity_at: r.get(7)?,
                title: r.get(8)?,
                git_branch: r.get(9)?,
                version: r.get(10)?,
                entrypoint: r.get(11)?,
                continued_in: r.get(12)?,
                derived_from: derived
                    .and_then(|d| serde_json::from_str(&d).ok())
                    .unwrap_or_default(),
                is_sidechain: r.get(14)?,
                counts: Counts {
                    lines: u(r.get(20)?),
                    malformed: u(r.get(21)?),
                    oversized: u(r.get(22)?),
                    unknown: u(r.get(23)?),
                    foreign: u(r.get(24)?),
                },
            },
            checkpoint: Checkpoint {
                dev: u(r.get(15)?),
                ino: u(r.get(16)?),
                size: u(r.get(17)?),
                offset: u(r.get(18)?),
                mtime_ns: r.get(19)?,
                partial: r.get(25)?,
                tail_hash: r.get(26)?,
            },
        })
    })?
    .collect()
}

/// One session as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub project_id: Option<String>,
    pub file_path: String,
    pub first_cwd: Option<String>,
    pub last_cwd: Option<String>,
    pub started_at: Option<i64>,
    pub last_activity_at: Option<i64>,
    pub title: Option<String>,
    pub git_branch: Option<String>,
    pub version: Option<String>,
    pub continued_in: Option<String>,
    pub prompt_text: Option<String>,
    pub prompt_at: Option<i64>,
}

const SESSION_COLUMNS: &str =
    "id, project_id, file_path, first_cwd, last_cwd, started_at, last_activity_at,
    title, git_branch, version, continued_in, prompt_text, prompt_at";

fn session_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        file_path: r.get(2)?,
        first_cwd: r.get(3)?,
        last_cwd: r.get(4)?,
        started_at: r.get(5)?,
        last_activity_at: r.get(6)?,
        title: r.get(7)?,
        git_branch: r.get(8)?,
        version: r.get(9)?,
        continued_in: r.get(10)?,
        prompt_text: r.get(11)?,
        prompt_at: r.get(12)?,
    })
}

/// A project's sessions, most recent activity first (unknown last): the newest `limit`, then those
/// of `also` (session ids) that are not among them, in the same order (v0.4.1, §24.5: the open
/// sessions the details panel lists). An id of `also` that is not one of the project's sessions
/// is skipped.
pub fn project_sessions(
    conn: &Connection,
    project_id: &str,
    limit: u32,
    also: &[String],
) -> rusqlite::Result<Vec<SessionRow>> {
    const ORDER: &str = "ORDER BY coalesce(last_activity_at, -9223372036854775807) DESC, id";
    let mut rows: Vec<SessionRow> = conn
        .prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions WHERE project_id = ?1 {ORDER} LIMIT ?2"
        ))?
        .query_map(
            rusqlite::params![project_id, i64::from(limit)],
            session_from_row,
        )?
        .collect::<rusqlite::Result<_>>()?;
    if also.is_empty() {
        return Ok(rows);
    }
    let ids = serde_json::to_string(also).expect("a list of strings serializes");
    let more: Vec<SessionRow> = conn
        .prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions WHERE project_id = ?1
             AND id IN (SELECT value FROM json_each(?2)) {ORDER}"
        ))?
        .query_map(rusqlite::params![project_id, ids], session_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    for row in more {
        if !rows.iter().any(|r| r.id == row.id) {
            rows.push(row);
        }
    }
    Ok(rows)
}

pub fn session_by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<SessionRow>> {
    conn.query_row(
        &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1"),
        [id],
        session_from_row,
    )
    .optional()
}

/// Session totals for the discovery status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionCounts {
    pub indexed: u64,
    pub malformed: u64,
    pub oversized: u64,
    pub unknown: u64,
    /// `(reason, sessions)` of the unassigned sessions.
    pub unassigned: Vec<(String, u64)>,
    /// `(reason, first cwd, sessions)`: the folders most unassigned sessions were started in,
    /// most first (at most [`MAX_UNASSIGNED_FOLDERS`]).
    pub unassigned_folders: Vec<(String, Option<String>, u64)>,
}

/// Folders listed in [`SessionCounts::unassigned_folders`].
pub const MAX_UNASSIGNED_FOLDERS: u32 = 10;

pub fn session_counts(conn: &Connection) -> rusqlite::Result<SessionCounts> {
    let n = |v: Option<i64>| u64::try_from(v.unwrap_or(0)).unwrap_or(0);
    let (indexed, malformed, oversized, unknown) = conn.query_row(
        "SELECT (SELECT count(*) FROM sessions), sum(malformed), sum(oversized), sum(unknown)
         FROM session_file_checkpoints",
        [],
        |r| Ok((n(r.get(0)?), n(r.get(1)?), n(r.get(2)?), n(r.get(3)?))),
    )?;
    let unassigned = conn
        .prepare(
            "SELECT unassigned, count(*) FROM sessions WHERE unassigned IS NOT NULL
             GROUP BY unassigned ORDER BY unassigned",
        )?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, n(r.get(1)?))))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let unassigned_folders = conn
        .prepare(
            "SELECT unassigned, first_cwd, count(*) AS n FROM sessions
             WHERE unassigned IS NOT NULL GROUP BY unassigned, first_cwd
             ORDER BY n DESC, unassigned, first_cwd LIMIT ?1",
        )?
        .query_map([MAX_UNASSIGNED_FOLDERS], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, n(r.get(2)?)))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(SessionCounts {
        indexed,
        malformed,
        oversized,
        unknown,
        unassigned,
        unassigned_folders,
    })
}

/// Ignored projects `(id, name, canonical path)`, by name (Settings).
pub fn ignored_projects(conn: &Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    conn.prepare(
        "SELECT p.id, p.name, p.canonical_path FROM projects p
         JOIN ignored_paths i ON i.canonical_path = p.canonical_path ORDER BY p.sort_key, p.id",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
    .collect()
}

/// Development roots (§4.5): the parent directories of present projects found from sessions.
pub fn session_project_parents(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let paths: Vec<String> = conn
        .prepare(
            "SELECT p.canonical_path FROM projects p
             JOIN project_sources s ON s.project_id = p.id AND s.source = 'session'
             WHERE p.missing_since IS NULL",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut parents: Vec<String> = paths
        .iter()
        .filter_map(|p| {
            std::path::Path::new(p)
                .parent()?
                .to_str()
                .map(str::to_string)
        })
        .collect();
    parents.sort();
    parents.dedup();
    Ok(parents)
}

/// What an incoming session token resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub expires_at: i64,
    pub last_used_at: i64,
    pub rotated_at: i64,
    /// The stored digest that matched (current or previous); callers re-verify it in constant time.
    pub matched_hash: [u8; 32],
    /// True if the token matched the *previous* token (inside its rotation grace window).
    pub via_previous: bool,
}

/// Look up a session by token hash: the current token, or the previous one while its grace
/// window is open. Expiry is checked by the caller against its own clock.
pub fn find_session(
    conn: &Connection,
    token_hash: &[u8; 32],
    now: i64,
) -> rusqlite::Result<Option<SessionRecord>> {
    conn.query_row(
        "SELECT id, expires_at, last_used_at, rotated_at, (token_hash <> ?1) AS via_prev,
                CASE WHEN token_hash = ?1 THEN token_hash ELSE prev_token_hash END
         FROM auth_sessions
         WHERE token_hash = ?1 OR (prev_token_hash = ?1 AND prev_valid_until > ?2)",
        rusqlite::params![token_hash.as_slice(), now],
        |r| {
            Ok(SessionRecord {
                id: r.get(0)?,
                expires_at: r.get(1)?,
                last_used_at: r.get(2)?,
                rotated_at: r.get(3)?,
                via_previous: r.get::<_, i64>(4)? != 0,
                matched_hash: r
                    .get::<_, Vec<u8>>(5)?
                    .try_into()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
            })
        },
    )
    .optional()
}

/// Live session ids, most recently used first (tests and diagnostics).
pub fn session_ids_by_use(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT id FROM auth_sessions ORDER BY last_used_at DESC, created_at DESC")?
        .query_map([], |r| r.get(0))?
        .collect()
}

pub fn count_sessions(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row("SELECT count(*) FROM auth_sessions", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|n| u64::try_from(n).unwrap_or(0))
}

/// The persisted open sessions of the activity indicator (§21.7), oldest first. A row whose
/// values do not fit the types (impossible through the writer's checks) is an error.
/// The registry starts stored by the previous run (§24.1). A row naming a state this build does
/// not know is skipped (it would be a newer schema's).
pub fn registry_starts(
    conn: &Connection,
) -> rusqlite::Result<Vec<crate::presence::store::StoredStart>> {
    use crate::presence::{
        proc::Identity,
        store::{State, StoredStart},
    };
    let rows = conn
        .prepare(
            "SELECT pid, pid_start, boot_id, state, since, since_at_least, file_mtime_ns FROM registry_states
             ORDER BY pid, pid_start, boot_id",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, bool>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(
            |(pid, start, boot_id, state, since, since_at_least, file_mtime_ns)| {
                Some(StoredStart {
                    identity: Identity {
                        pid: u32::try_from(pid).ok()?,
                        start: u64::try_from(start).ok()?,
                        boot_id,
                    },
                    state: State::from_name(&state)?,
                    since,
                    since_at_least,
                    file_mtime_ns,
                })
            },
        )
        .collect())
}

pub fn open_sessions(conn: &Connection) -> rusqlite::Result<Vec<crate::presence::store::Open>> {
    use crate::presence::{
        proc::Identity,
        store::{Open, State},
    };
    let int = |v: i64, i: usize| {
        u64::try_from(v).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                i,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })
    };
    conn.prepare(
        "SELECT session_id, pid, pid_start, boot_id, first_cwd, opened_at FROM open_sessions
         ORDER BY opened_at, session_id, pid",
    )?
    .query_map([], |r| {
        let pid = u32::try_from(int(r.get(1)?, 1)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })?;
        let identity = Identity {
            pid,
            start: int(r.get(2)?, 2)?,
            boot_id: r.get(3)?,
        };
        let opened_at: i64 = r.get(5)?;
        // The interactive flag is read again from the process, the state set, at restore.
        let mut open = Open::new(
            identity,
            r.get(0)?,
            true,
            r.get(4)?,
            opened_at.saturating_mul(1000),
            State::Unknown,
        );
        open.hooked = true;
        Ok(open)
    })?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
        assert_eq!(like_pattern(""), "%%");
    }
}
