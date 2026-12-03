// CC Workspace Manager: vanilla JS, no framework. Data reaches the DOM only via textContent and DOM APIs.
// (A repository test forbids HTML-string injection APIs in this directory.)
"use strict";

const STORAGE_KEY = "ccwm.session";
const PREFS_KEY = "ccwm.prefs";
const API = "/api/v1";
const PAGE_LIMIT = 200;
const TABLE_PAGE = 100;
const SEARCH_DEBOUNCE_MS = 250;
const REFETCH_DEBOUNCE_MS = 400;
const ROTATION_CHECK_MS = 10 * 60 * 1000;
const WS_CLOSE_UNAUTHORIZED = 4401;

// ---- pure helpers (unit-tested with `node --test tests/ui`) ------------------------------------

function parseFragmentToken(hash) {
  const m = /^#bt=([A-Za-z0-9_-]{43})$/.exec(hash || "");
  return m ? m[1] : null;
}

function shouldRotate(session, nowSeconds) {
  return Boolean(session) && typeof session.rotate_after === "number" && nowSeconds >= session.rotate_after;
}

function plural(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

// Folders the last scan counted as unreadable (permission, vanished, changed, other).
function unreadableCount(status) {
  const skipped = (status && status.skipped) || {};
  return (skipped.permission || 0) + (skipped.vanished || 0) + (skipped.changed || 0) + (skipped.other || 0);
}

function describeDiscovery(status) {
  if (!status) return "";
  if (status.phase === "scanning") {
    return `Scanning… ${plural(status.dirs_visited, "folder")} checked, ${plural(status.projects_found, "project")} found`;
  }
  const problems = unreadableCount(status);
  const last = status.last_success_at ? `Last scan ${new Date(status.last_success_at * 1000).toLocaleString()}` : "No completed scan yet";
  return problems > 0 ? `${last}, ${plural(problems, "folder")} could not be read` : last;
}

// The tooltip listing the unreadable folders ("" when there are none).
function describeUnreadable(status) {
  const total = unreadableCount(status);
  if (!total) return "";
  const listed = (status.unreadable || []).map((u) => `${u.path} (${u.reason})`);
  const more = total > listed.length ? [`… and ${total - listed.length} more`] : [];
  return [`Could not be read in the last scan:`, ...listed, ...more].join("\n");
}

// The one-line summary of the degraded-monitoring banner (details are behind a toggle).
function degradedSummary(m) {
  if (!m || !m.degraded) return "";
  const parts = [];
  if (m.watcher === "unavailable") parts.push("no inotify instance");
  if (m.partial_projects) parts.push(`${plural(m.partial_projects, "project")} partly watched`);
  if (m.polled_projects) parts.push(`${plural(m.polled_projects, "project")} checked only at each scan`);
  if (m.recovering_overflow) parts.push("catching up after lost file events");
  return `Monitoring is degraded${parts.length ? `: ${parts.join(", ")}` : ""}.`;
}

// The tail of `path` that fits in `max` characters, cut at a "/" boundary ("…/dev/project").
// The last component is always kept whole (CSS clips it if even that does not fit).
function truncatePath(path, max) {
  if (typeof path !== "string" || path.length <= max) return path;
  const parts = path.split("/");
  let tail = parts.pop();
  while (parts.length > 0) {
    const next = `${parts[parts.length - 1]}/${tail}`;
    if (`…/${next}`.length > max) break;
    tail = next;
    parts.pop();
  }
  return parts.length > 0 ? `…/${tail}` : tail;
}

function readSession(storage) {
  try {
    const s = JSON.parse(storage.getItem(STORAGE_KEY) || "null");
    return s && typeof s.token === "string" ? s : null;
  } catch (_) {
    return null;
  }
}

// Tabs share one session in localStorage. A 401 for token T clears the shared session only if the
// stored token is still T; if another tab has already rotated it, the newer token is adopted.
function shouldClearOnUnauthorized(stored, rejectedToken) {
  return !stored || stored.token === rejectedToken;
}

// The session this tab should use: the stored one if it differs from ours (another tab rotated or
// signed in), otherwise ours.
function preferStored(current, stored) {
  if (!stored) return current;
  if (!current || stored.token !== current.token) return stored;
  return current;
}

// `privacy` is null until this browser chose (then the Settings default applies). The theme is dark
// until the browser (or the Settings default) chooses another (v0.2.2).
const DEFAULT_PREFS = { view: "cards", theme: "dark", privacy: null };

function readPrefs(storage) {
  try {
    const p = JSON.parse(storage.getItem(PREFS_KEY) || "{}") || {};
    return {
      view: p.view === "table" ? "table" : "cards",
      theme: ["system", "light", "dark"].includes(p.theme) ? p.theme : DEFAULT_PREFS.theme,
      privacy: typeof p.privacy === "boolean" ? p.privacy : null,
    };
  } catch (_) {
    return { ...DEFAULT_PREFS };
  }
}

// The browser's choices win over the Settings defaults (`ui` of GET /settings).
function withServerDefaults(prefs, ui, stored) {
  const s = stored || {};
  const out = { ...prefs };
  if (!ui) return out;
  if (s.view === undefined && (ui.default_view === "table" || ui.default_view === "cards")) out.view = ui.default_view;
  if (s.theme === undefined && ["system", "light", "dark"].includes(ui.theme)) out.theme = ui.theme;
  if (typeof s.privacy !== "boolean" && typeof ui.privacy === "boolean") out.privacy = ui.privacy;
  return out;
}

// The sort menu (REQUIREMENTS.md §5.4): `activity` is the last activity (file change or session,
// whichever is newer; the default), `file` the file change alone (v0.2.1).
const SORT_OPTIONS = [
  ["activity:desc", "Last activity, newest first"],
  ["activity:asc", "Last activity, oldest first"],
  ["file:desc", "Last file change, newest first"],
  ["commit:desc", "Latest commit, newest first"],
  ["session:desc", "Latest session, newest first"],
  ["name:asc", "Name, A to Z"],
  ["name:desc", "Name, Z to A"],
];
// The activity filter: the same buckets as the badge, by last activity.
const ACTIVITY_FILTERS = [["all", "All activity"], ["today", "Active today"], ["week", "This week"], ["inactive", "Inactive"],
  ["dormant", "Dormant"], ["unknown", "Unknown"], ["missing", "Missing only"]];

const DEFAULT_QUERY = { q: "", sort: "activity", order: "desc", activity: "all", dirty: false, missing: false, ignored: false, sessions: false, live: "" };

// The query string for the current search, sort and filters. Both views use exactly this.
// In privacy mode the server omits hidden fields and does not search them.
function buildQuery(state, limit, cursor, privacy) {
  const qs = new URLSearchParams();
  const q = (state.q || "").trim();
  if (q) qs.set("q", q);
  qs.set("sort", state.sort);
  qs.set("order", state.order);
  // "Missing only" lives in the activity filter but is its own server flag.
  if (state.activity === "missing") qs.set("missing_only", "1");
  else if (state.activity && state.activity !== "all") qs.set("activity", state.activity);
  if (state.dirty) qs.set("dirty", "1");
  if (state.missing && state.activity !== "missing") qs.set("include_missing", "1");
  if (state.ignored) qs.set("include_ignored", "1");
  if (state.sessions) qs.set("has_sessions", "1");
  if (LIVE_FILTERS.some(([v]) => v === state.live)) qs.set("live", state.live);
  if (privacy) qs.set("privacy", "1");
  qs.set("limit", String(limit));
  if (cursor) qs.set("cursor", cursor);
  return qs.toString();
}

// ---- v0.2: the session activity indicator (REQUIREMENTS.md §21.8) ------------------------------
// The server sends states, counts and times only (the same in privacy mode); the dot is
// decorative, the label is text, and the tooltip gives the details.

// Most urgent first (§22.6): the order of the counts in a tooltip.
const LIVE_LABEL = {
  needs_approval: "Needs approval", needs_input: "Needs your answer", working: "Working",
  working_background: "Working (background task)", waiting: "Waiting for input", unknown: "Session open",
};
const LIVE_WORDS = {
  needs_approval: "needs approval", needs_input: "needs your answer", working: "working",
  working_background: "working on a background task", waiting: "waiting for input", unknown: "state unknown",
};
const LIVE_CLASS = {
  needs_approval: "needs-approval", needs_input: "needs-input", working: "working",
  working_background: "working-background", waiting: "waiting", unknown: "unknown",
};
// The states whose label counts the time since the earliest entry into them (§21.8, §22.5): the
// field of the aggregate that holds it. Minutes, then whole hours.
const TIMED_SINCE = {
  needs_approval: "needs_approval_since", needs_input: "needs_input_since", working_background: "working_background_since",
};
// Where a state comes from (§22.5), named in the tooltip.
const PROVENANCE = {
  reported: "Reported by Claude Code", hook: "From Claude Code hooks", recorded: "From the session file",
  process: "The process runs; its state is not known",
};
// Only hooks miss an approval (the registry reports it): shown only with a hook's state.
const APPROVAL_NOTE = "Claude Code does not report an approval: a tool you approved that is still running shows here until it finishes.";
// The toolbar filters: the `live` query value and the button's text.
const LIVE_FILTERS = [["waiting", "Waiting for me"], ["working", "Working"], ["open", "Open"]];
const LIVE_STATS = { waiting: "waiting_for_me", working: "working", open: "open" };

// A timed state's label ("Needs approval", "Needs your answer", "Working (background task)"), and
// from the first full minute since `since` "… · N min", from the first full hour "… · N h".
function timedLabel(state, since, now) {
  const m = typeof since === "number" ? Math.floor(Math.max(0, now - since) / 60) : 0;
  if (m < 1) return LIVE_LABEL[state];
  return `${LIVE_LABEL[state]} · ${m >= 60 ? `${Math.floor(m / 60)} h` : `${m} min`}`;
}

// The visible label of a project's (or one session's) indicator: the most urgent state; for a
// timed state, from the first full minute, "· N min" (or "· N h"); with more than one open session,
// "· N open" ("Working · 2 open", "Needs approval · 3 min · 2 open"). The only place a label is
// built: the first render and the minute counter both call it.
// With the state unknown and several sessions open, the count is the label: "2 sessions open"
// (not "Session open · 2 open").
function liveLabel(live, now) {
  if (live.state === "unknown" && live.sessions > 1) return `${live.sessions} sessions open`;
  const since = TIMED_SINCE[live.state];
  const base = since ? timedLabel(live.state, live[since], now) : LIVE_LABEL[live.state];
  return live.sessions > 1 ? `${base} · ${live.sessions} open` : base;
}

// "2 open sessions: 1 needs approval, 1 working".
function liveCounts(live) {
  const parts = Object.keys(LIVE_LABEL).filter((k) => live[k] > 0).map((k) => `${live[k]} ${LIVE_WORDS[k]}`);
  return `${plural(live.sessions, "open session")}: ${parts.join(", ")}`;
}

// What a project's (or one session's) indicator shows: its classes, its visible label and the
// text of its tooltip and accessible name: the state (or the counts, and when a timed state began),
// where the state comes from, and with a hook's "needs approval" what hooks cannot see. `null`
// without an open session. The tooltip holds everything the label says, so a label cut short
// ("…" in a narrow cell or card) loses nothing.
function liveDescriptor(live, now) {
  if (!live || !LIVE_LABEL[live.state]) return null;
  const label = liveLabel(live, now);
  const clock = (t) => new Date(t * 1000).toLocaleTimeString();
  const since = typeof live.since === "number" ? ` since ${clock(live.since)}` : "";
  const timed = live[TIMED_SINCE[live.state]];
  const began = typeof timed === "number" ? `; ${LIVE_WORDS[live.state]} since ${clock(timed)}` : "";
  const notes = [live.sessions > 1 ? `${liveCounts(live)}${began}` : `Claude Code session: ${LIVE_WORDS[live.state]}${since}`];
  if (PROVENANCE[live.provenance]) notes.push(PROVENANCE[live.provenance]);
  if (live.state === "needs_approval" && live.provenance === "hook") notes.push(APPROVAL_NOTE);
  return { cls: `live live--${LIVE_CLASS[live.state]}`, label, title: notes.join(". ") };
}

// One session's state (the detail panel) as a one-session aggregate.
function sessionLive(s) {
  if (!s || !LIVE_LABEL[s.state]) return null;
  const live = { state: s.state, sessions: 1, [s.state]: 1, since: s.since, provenance: s.provenance };
  for (const [state, key] of Object.entries(TIMED_SINCE)) live[key] = s.state === state ? s.since : null;
  return live;
}

// A toolbar filter's text, with its count when the summary has one.
function liveFilterLabel(value, stats) {
  const f = LIVE_FILTERS.find(([v]) => v === value);
  if (!f) return "";
  const n = stats && stats.live && stats.live[LIVE_STATS[value]];
  return typeof n === "number" ? `${f[1]} (${n})` : f[1];
}

// The "no open session" state of a live filter (REQUIREMENTS.md §22.10), from the service
// status's `registry` and `sandbox.config_dir`: `{ text, hooks }`, where `hooks` asks for the
// optional-hooks sentence. Registry recognized: there is simply none open. Absent or unreadable
// (or not read): the indicator lacks its first source, so say so and offer hooks.
function noOpenSessionsHint(registry, configDir) {
  const state = registry && registry.state;
  if (state === "recognized") return { text: "No open Claude Code sessions.", hooks: false };
  if (state === "unreadable") {
    const restart = configDir && configDir.rule === "narrow";
    return {
      text: restart
        ? "Claude Code's sessions folder was created again after ccwm started and cannot be read until ccwm restarts (ccwm restart)."
        : "Claude Code's sessions folder cannot be read (ccwm status says more).",
      hooks: true,
    };
  }
  if (state === "absent") {
    return { text: "Claude Code's sessions folder does not exist yet: Claude Code creates it when a session starts.", hooks: true };
  }
  return { text: "ccwm has not read Claude Code's sessions folder.", hooks: true };
}

// `?privacy=1` for the detail and status endpoints.
function privacySuffix(privacy, sep = "?") {
  return privacy ? `${sep}privacy=1` : "";
}

// The one line about a project's Claude Code sessions (cards and table), in two parts: the
// recorded title of the latest session (null when there is none to show) and the rest. The title
// is text Claude Code wrote, and it can be worded like a status ("Resuming the session…"): the
// page shows it as a quotation, never as ccwm's own words about the project.
function sessionParts(sessions, now) {
  const f = sessionFacts(sessions, now);
  if (!f) return { title: null, rest: "No Claude Code session recorded" };
  if (f.title) return { title: f.title, rest: `${f.when} · ${f.count}` };
  if (f.hidden) return { title: null, rest: `Latest session ${f.when} · ${f.count}` };
  return { title: null, rest: `Untitled session · ${f.when} · ${f.count}` };
}

// What both session lines are made of: the latest session's title (null when there is none, or
// when privacy mode hid it: `hidden`), when it was last active, and the session count. `null`
// without a session.
function sessionFacts(sessions, now) {
  if (!sessions || !sessions.count) return null;
  const latest = sessions.latest || {};
  return {
    title: latest.title || null,
    hidden: !latest.title && Boolean(latest.title_source),
    when: typeof latest.last_activity_at === "number" ? relativeTime(latest.last_activity_at, now) : "time unknown",
    count: recordedCount(sessions.count),
  };
}

// "24 recorded sessions": the session files (transcripts) ccwm indexed for a project, open ones
// included. Never "open": the live line is the only sign of an open session.
function recordedCount(n) {
  return plural(n, "recorded session");
}
const RECORDED_NOTE = "Claude Code deletes a transcript after 30 days without activity by default (cleanupPeriodDays).";
const RECORDED_TIP = `Claude Code conversations recorded for this project (their transcripts on disk). ${RECORDED_NOTE}`;
const RECORDED_STAT_TIP = `Claude Code conversations recorded for your projects (their transcripts on disk); sessions outside every project are not counted. ${RECORDED_NOTE}`;

// The "Claude" section of a card, in two lines: the latest session (its title, shown as a
// quotation, and when) and the session count. `count` is null without a session.
function cardSessionLines(sessions, now) {
  const f = sessionFacts(sessions, now);
  if (!f) return { title: null, first: "No Claude Code sessions yet", count: null };
  if (f.title) return { title: f.title, first: f.when, count: f.count };
  return { title: null, first: `${f.hidden ? "Latest session" : "Untitled session"} · ${f.when}`, count: f.count };
}

const SESSION_TITLE_LABEL = "Session title";

// A session title as shown: in quotation marks (the page also sets it in italics).
function quotedTitle(title) {
  return `“${title}”`;
}

// The same line as plain text (the tooltip, which shows what an ellipsis cut off): a title is
// named as one.
function sessionSummary(sessions, now) {
  const { title, rest } = sessionParts(sessions, now);
  return title ? `${SESSION_TITLE_LABEL}: ${quotedTitle(title)} · ${rest}` : rest;
}

const RESUME_WARNINGS = {
  claude_not_found: "The claude command was not found on the daemon's PATH.",
  claude_unverified: "The claude command could not be verified (it may still work).",
  resume_unsupported: "This claude version does not list --resume in its help.",
  cwd_missing: "The session's working folder no longer exists.",
  no_cwd: "The session recorded no working folder.",
  cwd_unsafe_characters: "The working folder's name contains control or text-direction characters (shown escaped): no command is offered, because pasting it into a terminal could run something else.",
  continuation_not_indexed: "This session was continued in another session that ccwm has not indexed.",
  continuation_other_project: "This session was continued in a session of another project; that one is not offered here.",
  continuation_unassigned: "This session was continued in a session outside every project; that one is not offered here.",
};

function resumeWarningText(code) {
  return RESUME_WARNINGS[code] || code;
}

// "2 h 5 min", "40 s"; "" when unknown.
function durationText(seconds) {
  if (typeof seconds !== "number" || seconds < 0) return "";
  if (seconds < 60) return `${seconds} s`;
  const m = Math.floor(seconds / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return m % 60 ? `${h} h ${m % 60} min` : `${h} h`;
  return `${Math.floor(h / 24)} days`;
}

// Why no prompt text is shown.
function promptStateText(p, kind) {
  if (!p) return "";
  switch (p.state) {
    case "found": return "";
    case "hidden": return `The ${kind} is hidden in privacy mode.`;
    case "unreadable": return "The session file could not be read (it may have been deleted).";
    default: return p.whole_file === false
      ? `No ${kind} found in the part of the session file that was read (4 MiB).`
      : `No ${kind} recorded in this session.`;
  }
}

// Plain-language discovery scope for the Settings page.
function describeScope(settings) {
  if (!settings) return [];
  const e = settings.effective || {};
  const c = (settings.config && settings.config.discovery) || {};
  const roots = e.roots ? e.roots.join(", ") : "your discovery roots (hidden in privacy mode)";
  const skipped = [...(e.default_exclusions || []), ...(e.home_only_exclusions || []).map((n) => `${n} (directly in home)`)];
  const lines = [
    `Projects come from your Claude Code sessions (the folder each session started in, or the Git repository or CLAUDE.md folder around it) and from folders that contain a file named exactly CLAUDE.md.`,
    `ccwm looks in: ${roots}, up to ${e.max_depth} levels deep${e.same_file_system ? ", without crossing into other file systems" : ""}. Symlinked folders are not followed.`,
    `Always skipped: hidden folders (names starting with "."), ${skipped.join(", ")}.`,
  ];
  if (c.exclude && c.exclude.length) lines.push(`Also skipped (your exclusions): ${c.exclude.join(", ")}.`);
  lines.push(c.full_scan
    ? "CLAUDE.md files are searched in every root at every scan (\"Scan entire home\" is on)."
    : "After the first scan, CLAUDE.md files are searched only in the parent folders of projects found from sessions; turn on \"Scan entire home\" to search everywhere at every scan.");
  return lines;
}

// Switching views keeps search, sort and filters; only the table page resets.
function withView(state, view) {
  return { ...state, view: view === "table" ? "table" : "cards", page: 0 };
}

// Clicking a column header: a new sort starts in its natural order, the same one flips it.
function withSort(state, sort) {
  if (state.sort === sort) return { ...state, order: state.order === "asc" ? "desc" : "asc", page: 0 };
  return { ...state, sort, order: sort === "name" ? "asc" : "desc", page: 0 };
}

// Local calendar days from `at` to `now` (browser time zone), never negative.
function calendarDaysAgo(at, now) {
  const day = (t) => {
    const d = new Date(t * 1000);
    return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / 86400000;
  };
  return Math.max(0, Math.round(day(now) - day(at)));
}

// "N days ago" counts calendar days, exactly like the activity status: `daysAgo` comes from the
// server's classifier (the same calculation as the bucket); without it, local calendar days.
function relativeTime(at, now, daysAgo) {
  if (typeof at !== "number") return "unknown";
  const s = Math.max(0, now - at);
  const d = typeof daysAgo === "number" ? Math.max(0, daysAgo) : calendarDaysAgo(at, now);
  if (d === 0) {
    if (s < 60) return "just now";
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    return `${Math.floor(s / 3600)} h ago`;
  }
  if (d === 1) return "yesterday";
  if (d < 14) return `${d} days ago`;
  if (d < 60) return `${Math.floor(d / 7)} weeks ago`;
  return new Date(at * 1000).toLocaleDateString();
}

const ESTIMATED_NOTE = "Estimated from file times — not seen live";

// The last change as words, with its tooltip. A time inferred from file times (a scan, not a live
// event) says so in plain words: "about 2 days ago", or "(estimated)" after a phrase that takes no
// "about" ("yesterday", a date). `null` when the time is unknown.
function changeTime(activity, now) {
  if (!activity || typeof activity.at !== "number") return null;
  const rel = relativeTime(activity.at, now, activity.days_ago);
  const exact = new Date(activity.at * 1000).toLocaleString();
  if (activity.kind !== "inferred") return { text: rel, exact, title: `${exact} (observed)`, estimated: false };
  return { text: rel.endsWith(" ago") ? `about ${rel}` : `${rel} (estimated)`, exact, title: `${exact}\n${ESTIMATED_NOTE}`, estimated: true };
}

const STATUS_LABEL = { today: "Today", recent: "Recent", inactive: "Inactive", dormant: "Dormant", unknown: "Unknown" };

// The two lines of the activity badge's tooltip (REQUIREMENTS.md §5.3, v0.2.1): the last activity
// — the newer of the file change and the latest session, the one the badge is computed from —
// then both parts. A time is said as elsewhere on the page: the file time as the Files section
// says it ("about 2 days ago" when estimated), and the server's calendar days where it gave them.
function activityTip(activity, sessions, now) {
  const a = activity || {};
  const file = changeTime(a, now);
  const latest = sessions && sessions.count ? sessions.latest || {} : null;
  const at = latest ? latest.last_activity_at : null;
  let last = "unknown";
  if (typeof a.last_at === "number") {
    last = file && a.last_at === a.at ? file.text : relativeTime(a.last_at, now, a.last_days_ago);
  }
  let claude = "no sessions";
  if (latest) claude = typeof at === "number" ? relativeTime(at, now, at === a.last_at ? a.last_days_ago : undefined) : "time unknown";
  return [`Last activity: ${last}`, `Files: ${file ? file.text : "unknown"} · Claude: ${claude}`];
}

// A project's Git state in two parts: the branch (null when there is none to name) and its status.
function gitParts(git) {
  if (!git) return { branch: null, status: "Git not checked yet" };
  switch (git.state) {
    case "not_git": return { branch: null, status: "Not a Git repository" };
    case "git_missing": return { branch: null, status: "Git is not installed" };
    case "unsafe_repository": return { branch: null, status: "Git refused this repository (safe.directory)" };
    // v0.2.2: the limits of old Git are explained once (the Git notice, the detail panel), not
    // on every card.
    case "status_disabled_old_git":
    case "status_disabled_local_filters":
    case "status_disabled_attributes_file":
    case "partial_clone_no_lazy_fetch": return { branch: git.branch || "?", status: "status unavailable" };
    case "status_disabled_unsafe_config": return { branch: git.branch || "?", status: "status disabled, unsafe filter configuration" };
    case "partial_clone": return { branch: git.branch || null, status: "Git status unavailable (partial clone)" };
    case "timeout": return { branch: null, status: "Git timed out" };
    case "error": return { branch: null, status: "Git could not read this repository" };
    default: break;
  }
  const where = git.detached ? "detached HEAD" : (git.branch || "no branch");
  const parts = [];
  if (git.staged) parts.push(`${git.staged} staged`);
  if (git.modified) parts.push(`${git.modified} modified`);
  if (git.untracked) parts.push(`${git.untracked} untracked`);
  if (git.ahead) parts.push(`${git.ahead} ahead`);
  if (git.behind) parts.push(`${git.behind} behind`);
  return { branch: where, status: parts.length ? parts.join(", ") : "clean" };
}

// Why Git status is unavailable for a project, in the detail panel (null when it is not, or when
// another state already says why).
function gitUnavailableReason(git) {
  switch (git && git.state) {
    case "status_disabled_old_git":
      return "This Git is older than 2.26: ccwm cannot run Git status safely with it (see the Git notice).";
    case "status_disabled_local_filters":
      return "This repository's own Git configuration defines filter drivers. With Git older than 2.41, ccwm runs no Git status in such a repository (safe mode).";
    case "status_disabled_attributes_file":
      return "Attributes file too large for safe mode: an attributes file Git would read is 100 MiB or larger, or not a regular file.";
    case "partial_clone_no_lazy_fetch":
      return "Partial clone on a Git that ignores GIT_NO_LAZY_FETCH: Git status and the latest commit are not read here, because either would make Git start a fetch.";
    default: return null;
  }
}

// The one notice about the Git in use (v0.2.2), from the service status's `git`: a one-line
// summary and the details behind a toggle. null when nothing needs saying (hardened status, or no
// Git: every card says so then).
function gitNotice(git) {
  if (!git || !git.version) return null;
  const upgrade = "Install Git 2.41 or later for Git status in every repository.";
  // An older daemon does not report it: say nothing rather than guess.
  const lazy = git.honors_no_lazy_fetch === false
    ? "Partial clones: status unavailable on this Git (it ignores GIT_NO_LAZY_FETCH; Git 2.45 or later, or a build with the CVE-2024-32465 fix, honors it)."
    : null;
  const notice = (summary, details) => ({ summary, details: lazy ? [...details, lazy] : details });
  switch (git.status_mode) {
    case "safe": return notice(`Git ${git.version} is older than 2.41: Git status runs in safe mode.`, [
      "Git status is unavailable in repositories that define their own filter drivers, or whose attributes files are too large to check (the project's details say which).",
      "ccwm cannot defend against bugs in an unpatched Git: keep your distribution's Git updated.",
      upgrade,
    ]);
    case "disabled": return notice(`Git ${git.version} is too old: Git status is unavailable for every project.`,
      ["Safe mode needs Git 2.26 or later.", upgrade]);
    case "unhardened": return notice(`Git ${git.version} is older than 2.41 and Git status runs unhardened (git.allow_unhardened_status).`,
      ["A repository's own filter drivers are neutralized, but nothing else is checked.", upgrade]);
    default:
      return lazy ? { summary: `Git ${git.version} ignores GIT_NO_LAZY_FETCH: partial clones show "status unavailable".`, details: [lazy] } : null;
  }
}

// The "with uncommitted changes" statistic: its text and tooltip. While any project's status is
// unknown the count would understate, so it shows "—" (never a misleading 0).
function uncommittedStat(stats) {
  const known = stats.uncommitted_changes;
  const unknown = stats.uncommitted_unknown || 0;
  if (unknown === 0) return { text: String(known), title: undefined };
  const where = `Git status is unavailable for ${plural(unknown, "project")}`;
  return {
    text: "—",
    title: known > 0 ? `Not known exactly: at least ${known}; ${where}.` : `Not known: ${where}.`,
  };
}

// "main: 1 untracked" (table, detail panel).
function gitSummary(git) {
  const { branch, status } = gitParts(git);
  return branch ? `${branch}: ${status}` : status;
}

// "main · 1 untracked" (the Git section of a card).
function gitLine(git) {
  const { branch, status } = gitParts(git);
  return branch ? `${branch} · ${status}` : status;
}

// The actions of a project's "⋯" menu: a missing project can only be forgotten; a present one
// hidden or, when hidden, shown again. (The API and config still call hiding "ignore".)
function menuActions(p) {
  if (p.missing_since) return ["forget"];
  return [p.ignored ? "unhide" : "hide"];
}

// The state a card or row names in words: "Missing", "Hidden".
function stateTags(p) {
  const tags = [];
  if (p.missing_since) tags.push("Missing");
  if (p.ignored) tags.push("Hidden");
  return tags;
}

// The detail panel's "Found from": "CLAUDE.md and Claude Code sessions".
const SOURCE_WORDS = { marker: "CLAUDE.md", session: "Claude Code sessions" };
function foundFrom(sources) {
  const known = Object.keys(SOURCE_WORDS).filter((s) => (sources || []).includes(s)).map((s) => SOURCE_WORDS[s]);
  const other = (sources || []).filter((s) => !SOURCE_WORDS[s]);
  return [...known, ...other].join(" and ") || "unknown";
}

// The detail panel's "Watching": how changes in the project are found. `null` when the project is
// not monitored (hidden, missing, not set up yet).
const POLL_REASONS = {
  budget: "the watch budget is used up",
  kernel_limit: "the kernel's watch limit is reached",
  watcher_unavailable: "no inotify instance",
  truncated: "the project is larger than one walk examines",
};
function watchingText(monitoring, reason) {
  const why = POLL_REASONS[reason] ? ` (${POLL_REASONS[reason]})` : "";
  switch (monitoring) {
    case "watched": return "yes — changes are seen live";
    case "partial": return `partly — some folders are checked at each scan${why}`;
    case "polled": return `no — the project is checked at each scan${why}`;
    default: return null;
  }
}

function paginate(items, page, size) {
  const pages = Math.max(1, Math.ceil(items.length / size));
  const p = Math.min(Math.max(0, page), pages - 1);
  return { rows: items.slice(p * size, (p + 1) * size), page: p, pages };
}

// Exponential back-off for reconnecting: 1 s, 2 s, 4 s … at most 30 s.
function reconnectDelay(attempt) {
  return Math.min(30000, 1000 * 2 ** Math.min(Math.max(0, attempt), 5));
}

function wsUrl(loc) {
  return `ws://${loc.host}${API}/ws`;
}

// Only the fields of `patch` whose value differs from the saved `config` (the PUT body): a form
// rendered earlier never sends back values it did not change, so it cannot revert a change made
// elsewhere since (e.g. "Store prompt text" turned off in another tab).
function changedSettings(patch, config) {
  const out = {};
  for (const [section, fields] of Object.entries(patch)) {
    const saved = (config && config[section]) || {};
    for (const [key, value] of Object.entries(fields)) {
      if (JSON.stringify(value) !== JSON.stringify(saved[key])) {
        out[section] = { ...(out[section] || {}), [key]: value };
      }
    }
  }
  return out;
}

// What a save says: nothing pending, or which saved values wait for a restart.
function restartNote(keys, labels) {
  if (!keys || !keys.length) return "";
  return `Saved; takes effect after ccwm restart: ${keys.map((k) => (labels && labels[k]) || k).join(", ")}.`;
}

// Settings form values -> the PUT /settings patch (numbers parsed; path lists one per line).
// `null` entries (e.g. hidden in privacy mode) are left out.
function settingsPatch(v) {
  const int = (x) => (x === "" || x == null ? undefined : Number(x));
  const lines = (t) => (t == null ? undefined : String(t).split("\n").map((l) => l.trim()).filter(Boolean));
  const clean = (o) => Object.fromEntries(Object.entries(o).filter(([, x]) => x !== undefined));
  return {
    server: clean({ port: int(v.port) }),
    discovery: clean({
      roots: lines(v.roots), exclude: lines(v.exclude), scan_interval_secs: int(v.scan_interval_secs),
      missing_retention_days: int(v.missing_retention_days), max_depth: int(v.max_depth),
      full_scan: v.full_scan, same_file_system: v.same_file_system,
    }),
    watch: clean({ budget: int(v.budget) }),
    activity: clean({ inactive_after_days: int(v.inactive_after_days), dormant_after_days: int(v.dormant_after_days) }),
    sessions: clean({ store_prompt_text: v.store_prompt_text }),
    ui: clean({ default_view: v.default_view, theme: v.theme, privacy: v.ui_privacy }),
    indicator: clean({ show_noninteractive: v.show_noninteractive, live_first: v.live_first }),
  };
}

// The latest-commit text of a card or row: "—" when there is none (not Git, unborn, unknown).
function commitText(git) {
  return (git && git.commit && git.commit.subject) || "—";
}

if (typeof module !== "undefined") {
  module.exports = {
    parseFragmentToken, shouldRotate, describeDiscovery, readSession, shouldClearOnUnauthorized, preferStored,
    readPrefs, buildQuery, withView, withSort, relativeTime, gitSummary, paginate, reconnectDelay, wsUrl,
    plural, describeUnreadable, degradedSummary, truncatePath, calendarDaysAgo,
    withServerDefaults, privacySuffix, sessionParts, sessionSummary, resumeWarningText, durationText, promptStateText,
    describeScope, settingsPatch, changedSettings, restartNote, commitText,
    timedLabel, liveCounts, liveDescriptor, sessionLive, liveFilterLabel, noOpenSessionsHint, LIVE_FILTERS, APPROVAL_NOTE, PROVENANCE,
    liveLabel, recordedCount, activityTip, SORT_OPTIONS, ACTIVITY_FILTERS, RECORDED_TIP, RECORDED_STAT_TIP,
    changeTime, ESTIMATED_NOTE, gitParts, gitLine, cardSessionLines, gitUnavailableReason, gitNotice, uncommittedStat, menuActions, stateTags, foundFrom, watchingText,
    STORAGE_KEY, PREFS_KEY, DEFAULT_QUERY,
  };
}

// ---- browser-only code ------------------------------------------------------------------------

function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k === "class") el.className = v;
    else if (k === "text") el.textContent = v;
    else if (k.startsWith("on") && typeof v === "function") el.addEventListener(k.slice(2), v);
    else if (v === true) el.setAttribute(k, "");
    else if (v !== false && v != null) el.setAttribute(k, String(v));
  }
  for (const c of children) if (c != null) el.append(c);
  return el;
}

function startApp() {
  const main = document.getElementById("main");
  const discoveryEl = document.getElementById("discovery");
  const bannersEl = document.getElementById("banners");
  const signoutBtn = document.getElementById("signout");
  const themeWrap = document.getElementById("theme-wrap");
  const themeSel = document.getElementById("theme");
  const privacyBtn = document.getElementById("privacy");
  const settingsBtn = document.getElementById("settings-btn");
  const detailDlg = document.getElementById("detail");
  let session = readSession(window.localStorage);
  let prefs = readPrefs(window.localStorage);
  let page = "projects"; // or "settings"
  let detailFor = null; // the project shown in the detail dialog
  let state = { ...DEFAULT_QUERY, view: prefs.view, page: 0 };
  let items = [];
  let stats = null;
  let status = null;
  let monitoring = null;
  let gitStatus = null; // the service status's `git` (the Git notice)
  let registryStatus = null; // the service status's `registry` (the "no open session" hint)
  let configDirAccess = null; // the service status's `sandbox.config_dir` (same)
  let rotating = null;
  let ws = null;
  let wsAttempt = 0;
  let wsTimer = null;
  let wsConnected = false;
  let refetchTimer = null;
  let rotationTimer = null;
  let liveTimer = null;
  let loadSeq = 0;
  let ui = null; // the rendered toolbar/stats/content containers

  const now = () => Math.floor(Date.now() / 1000);
  const show = (...nodes) => { ui = null; main.replaceChildren(...nodes); };

  function applyTheme() {
    if (prefs.theme === "system") document.documentElement.removeAttribute("data-theme");
    else document.documentElement.setAttribute("data-theme", prefs.theme);
    themeSel.value = prefs.theme;
  }
  function savePrefs() { window.localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); }
  const priv = () => prefs.privacy === true;
  function applyPrivacy() {
    privacyBtn.setAttribute("aria-pressed", priv() ? "true" : "false");
    privacyBtn.textContent = priv() ? "Privacy: on" : "Privacy: off";
    const q = document.getElementById("q");
    if (q) q.placeholder = priv() ? "Search name or branch" : "Search name, path or branch";
  }
  applyTheme();
  applyPrivacy();
  themeSel.addEventListener("change", () => { prefs = { ...prefs, theme: themeSel.value }; savePrefs(); applyTheme(); });
  privacyBtn.addEventListener("click", () => {
    prefs = { ...prefs, privacy: !priv() };
    savePrefs();
    privacyChanged();
  });

  // Privacy mode changed (here or in another tab): every payload is refetched in the new mode.
  function privacyChanged() {
    applyPrivacy();
    if (ws && wsConnected) ws.send(JSON.stringify({ type: "privacy", on: priv() }));
    if (page === "settings") showSettings();
    else { reload(); }
    loadStatus();
    if (detailFor && detailDlg.open) openDetail(detailFor);
  }

  function saveSession(s) {
    session = { token: s.session_token, expires_at: s.expires_at, rotate_after: s.rotate_after };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(session));
    reconnectSoon(0); // the socket is bound to a token: rebind it to the new one
  }

  function stopLive() {
    if (ws) { const w = ws; ws = null; w.onclose = null; w.close(); }
    clearTimeout(wsTimer); clearTimeout(refetchTimer); clearInterval(rotationTimer); clearInterval(liveTimer);
    wsConnected = false;
  }

  function clearSession() {
    session = null;
    window.localStorage.removeItem(STORAGE_KEY); // the storage event signs the other tabs out too
    stopLive();
    signoutBtn.hidden = true;
    themeWrap.hidden = true;
    privacyBtn.hidden = true;
    settingsBtn.hidden = true;
    if (detailDlg.open) detailDlg.close();
    discoveryEl.textContent = "";
    for (const a of ["title", "tabindex", "aria-description"]) discoveryEl.removeAttribute(a);
    bannersEl.replaceChildren();
  }

  function showUnauthenticated(message) {
    clearSession();
    show(
      h("section", { class: "state", "aria-labelledby": "t" },
        h("h2", { id: "t", text: "Not signed in" }),
        h("p", { text: message || "This page needs a sign-in link from the ccwm daemon." }),
        h("p", {}, "Run ", h("code", { text: "ccwm open" }), " in a terminal to sign in.")),
    );
  }

  async function rawFetch(path, opts = {}, token = session && session.token) {
    const headers = { Accept: "application/json" };
    if (token) headers.Authorization = `Bearer ${token}`;
    if (opts.body !== undefined) headers["Content-Type"] = "application/json";
    return fetch(API + path, { method: opts.method || "GET", headers, body: opts.body, cache: "no-store", credentials: "omit" });
  }

  async function ensureFreshToken() {
    session = preferStored(session, readSession(window.localStorage)); // another tab may have rotated
    if (!shouldRotate(session, now())) return;
    if (!rotating) {
      rotating = rawFetch("/auth/rotate", { method: "POST" })
        .then(async (r) => { if (r.ok) saveSession(await r.json()); })
        .catch(() => {})
        .finally(() => { rotating = null; });
    }
    await rotating;
  }

  async function api(path, opts, retried = false) {
    await ensureFreshToken();
    const used = session && session.token;
    const r = await rawFetch(path, opts, used);
    if (r.status === 401) {
      const stored = readSession(window.localStorage);
      if (!retried && !shouldClearOnUnauthorized(stored, used)) {
        session = stored; // another tab holds a newer token: use it instead of signing everyone out
        return api(path, opts, true);
      }
      showUnauthenticated("Your session has expired or was revoked.");
      throw new Error("unauthenticated");
    }
    if (!r.ok) throw new Error(`request failed (${r.status})`);
    return r.status === 204 ? null : r.json();
  }

  async function loadAll() {
    const all = [];
    let cursor = null;
    do {
      const got = await api(`/projects?${buildQuery(state, PAGE_LIMIT, cursor, priv())}`);
      all.push(...got.items);
      cursor = got.next_cursor;
    } while (cursor);
    return all;
  }

  // ---- rendering ----------------------------------------------------------------------------

  function timeEl(activity) {
    const t = changeTime(activity, now());
    if (!t) return h("span", { text: "Last change unknown" });
    return h("time", {
      datetime: new Date(activity.at * 1000).toISOString(), title: t.title, tabindex: "0",
      "aria-label": `Last change ${t.exact}, ${t.estimated ? ESTIMATED_NOTE.toLowerCase() : "observed"}`, text: t.text,
    });
  }

  // A path on one line, fitted to the element's width by `fitPaths` (cut at a "/"); `full` in the
  // tooltip.
  function pathLine(shown, full, tag = "p", cls = "line path") {
    return h(tag, { class: cls, title: full, "data-path": shown }, h("bdi", { text: shown }));
  }

  function pathEl(p, tag = "p") {
    const shown = p.display_path || p.path;
    if (!shown) return h(tag, { class: "line path", text: "Path hidden (privacy mode)" });
    return pathLine(shown, p.path, tag);
  }

  // Table action: fetch the latest session's resume command and copy it (absent in privacy mode
  // and for projects without sessions).
  function copyResumeButton(p) {
    if (priv() || !p.sessions || !p.sessions.count) return null;
    const btn = h("button", { type: "button", class: "link small", "aria-label": `Copy the resume command of ${p.name}`, text: "Copy resume" });
    btn.addEventListener("click", async () => {
      try {
        const s = await api(`/projects/${encodeURIComponent(p.id)}/sessions?limit=1`);
        const cmd = s.items[0] && s.items[0].resume && s.items[0].resume.command;
        if (!cmd) { btn.textContent = "No command"; return; }
        await navigator.clipboard.writeText(cmd);
        btn.textContent = "Copied";
      } catch (e) {
        if (e.message === "unauthenticated") return;
        btn.textContent = "Open details to copy";
      }
      setTimeout(() => { btn.textContent = "Copy resume"; }, 2000);
    });
    return btn;
  }

  function detailsButton(p) {
    return h("button", { type: "button", class: "link small", "aria-label": `Details of ${p.name}`, text: "Details",
      onclick: () => openDetail(p) });
  }

  // Shorten every path in `root` to what fits, at a "/" boundary. The paths are monospace, so
  // one character width (measured once) gives the number of characters that fit.
  function fitPaths(root) {
    const els = root.querySelectorAll("[data-path]");
    if (els.length === 0) return;
    const probe = h("span", { class: "path probe", text: "0".repeat(32) });
    root.append(probe);
    const charWidth = probe.getBoundingClientRect().width / 32;
    probe.remove();
    for (const el of els) {
      const max = charWidth > 0 ? Math.max(1, Math.floor(el.clientWidth / charWidth)) : Infinity;
      el.firstChild.textContent = truncatePath(el.dataset.path, max);
    }
  }

  // A missing project can be forgotten (ccwm's database only; its folder is already gone).
  // Two clicks, like "Clear session index": no blocking confirm dialog. `attrs` makes it a menu item.
  function forgetButton(p, attrs = {}) {
    const label = `Forget ${p.name}`;
    const btn = h("button", { type: "button", class: "link small", "aria-label": label, text: "Forget",
      title: "Remove this missing project from ccwm (nothing on disk is touched)", ...attrs });
    let armed = false;
    btn.addEventListener("click", async () => {
      if (!armed) {
        armed = true;
        btn.textContent = "Confirm forget";
        btn.setAttribute("aria-label", `Confirm: ${label}`);
        setTimeout(() => { armed = false; btn.textContent = "Forget"; btn.setAttribute("aria-label", label); }, 4000);
        return;
      }
      btn.disabled = true;
      try {
        await api(`/projects/${encodeURIComponent(p.id)}`, { method: "DELETE" });
        closeMenu();
        items = items.filter((x) => x.id !== p.id);
        if (detailFor && detailFor.id === p.id) detailDlg.close();
        renderContent();
      } catch (e) {
        if (e.message !== "unauthenticated") { btn.disabled = false; btn.textContent = "Not forgotten"; }
      }
    });
    return btn;
  }

  // "Missing", "Hidden": the state of a card or row in words (the footer of a card, the actions of
  // a row). An empty element without one (it still takes the free space in a card's footer).
  function stateTagsEl(p) {
    const tags = stateTags(p);
    if (!tags.length) return h("span", { class: "tags" });
    return h("ul", { class: "tags badges", "aria-label": "State" }, ...tags.map((t) => h("li", { class: "badge warn", text: t })));
  }

  // ---- the "⋯" menu of a card or row: Hide / Unhide, or Forget for a missing project ----------
  // A popover in the top layer, so neither a card nor the table's scroll box clips it; the button
  // is its invoker (a click opens and closes it, a click elsewhere closes it). Keyboard: Enter,
  // Space, Down or Up opens it on its first item; Up, Down, Home and End move; Escape or Tab
  // closes it and returns to the button. While it is open, a re-render waits (a live update
  // would otherwise remove it, and the armed "Confirm forget" with it).
  const MENU_ROOM = 96; // px below the button the menu needs to open downwards

  // A popover (fixed, in the top layer) under `anchor`, right-aligned with it; above it when the
  // window has less than `room` px below. The ⋯ menu and the activity tooltip use it.
  function placeUnder(pop, anchor, room) {
    const r = anchor.getBoundingClientRect();
    const below = r.bottom + 4 + room <= window.innerHeight;
    pop.style.right = `${Math.max(4, document.documentElement.clientWidth - r.right)}px`;
    pop.style.top = below ? `${r.bottom + 4}px` : "auto";
    pop.style.bottom = below ? "auto" : `${window.innerHeight - r.top + 4}px`;
  }

  // ---- the activity badge and its tooltip (REQUIREMENTS.md §5.3, v0.2.1) -------------------------
  // The badge is a text-styled button (focusable, announced as something to act on, and usable
  // by touch: a click or tap shows the tooltip), underlined; its two lines show in one shared
  // popover on hover, on keyboard focus and on click (not a native `title`, which keyboard focus
  // never shows), and reach screen readers as the badge's description (`aria-describedby` to a
  // hidden copy; the popover itself is `aria-hidden`, so nothing is read twice). Escape hides it;
  // the pointer may move onto it.
  const TIP_ROOM = 64;
  const tipEl = h("div", { class: "tip", popover: "manual", "aria-hidden": "true" });
  document.body.append(tipEl);
  let tipFor = null;
  let tipTimer = 0;
  let tipSeq = 0;

  function showTip(el) {
    clearTimeout(tipTimer);
    tipFor = el;
    tipEl.textContent = el.dataset.tip;
    placeUnder(tipEl, el, TIP_ROOM);
    if (!tipEl.matches(":popover-open")) tipEl.showPopover();
  }

  function hideTip(delay = 0) {
    clearTimeout(tipTimer);
    tipTimer = setTimeout(() => {
      tipFor = null;
      if (tipEl.matches(":popover-open")) tipEl.hidePopover();
    }, delay);
  }
  tipEl.addEventListener("mouseenter", () => clearTimeout(tipTimer));
  tipEl.addEventListener("mouseleave", () => hideTip(150));
  document.addEventListener("keydown", (ev) => { if (ev.key === "Escape" && tipFor) hideTip(0); });

  // The badge ("Today") and its hidden description, as two nodes to spread into a parent.
  function activityBadge(p, cls) {
    const status = p.activity.status;
    const lines = activityTip(p.activity, p.sessions, now());
    const id = `activity-tip-${++tipSeq}`;
    const badge = h("button", { type: "button", class: `${cls} has-tip`, "aria-describedby": id, "data-tip": lines.join("\n"),
      text: STATUS_LABEL[status] || status });
    badge.addEventListener("click", () => showTip(badge));
    badge.addEventListener("mouseenter", () => showTip(badge));
    badge.addEventListener("mouseleave", () => hideTip(150));
    badge.addEventListener("focus", () => showTip(badge));
    badge.addEventListener("blur", () => hideTip(0));
    return [badge, h("span", { id, hidden: true, text: lines.join(". ") })];
  }
  let menuSeq = 0;
  let openMenu = null;
  let renderPending = false;

  function closeMenu() {
    if (openMenu && openMenu.matches(":popover-open")) openMenu.hidePopover();
  }

  function menuItem(p, action) {
    const attrs = { role: "menuitem", tabindex: "-1", class: "menu-item" };
    if (action === "forget") return forgetButton(p, attrs);
    const hide = action === "hide";
    return h("button", { type: "button", ...attrs, text: hide ? "Hide" : "Unhide",
      title: hide ? "Hide this project and stop tracking it (nothing on disk changes)" : "Show this project in the list again",
      onclick: () => { closeMenu(); setIgnored(p, hide); } });
  }

  function moreMenu(p) {
    const id = `menu-${++menuSeq}`;
    const btn = h("button", { type: "button", class: "more", popovertarget: id, "aria-haspopup": "menu", "aria-expanded": "false",
      "aria-controls": id, "aria-label": `More actions for ${p.name}`, title: "More actions", text: "⋯" });
    const menu = h("div", { id, class: "menu", role: "menu", popover: "auto", "aria-label": `Actions for ${p.name}` },
      ...menuActions(p).map((a) => menuItem(p, a)));
    const entries = () => [...menu.querySelectorAll('[role="menuitem"]:not([disabled])')];
    menu.addEventListener("beforetoggle", (ev) => {
      if (ev.newState === "open") placeUnder(menu, btn, MENU_ROOM);
    });
    menu.addEventListener("toggle", (ev) => {
      const open = ev.newState === "open";
      btn.setAttribute("aria-expanded", open ? "true" : "false");
      if (open) {
        openMenu = menu;
        const first = entries()[0];
        if (first) first.focus();
        return;
      }
      if (openMenu === menu) openMenu = null;
      if (renderPending) { renderPending = false; renderContent(); }
    });
    menu.addEventListener("keydown", (ev) => {
      const e = entries();
      const go = (i) => { ev.preventDefault(); if (e.length) e[(i + e.length) % e.length].focus(); };
      const at = e.indexOf(document.activeElement);
      switch (ev.key) {
        case "ArrowDown": go(at + 1); break;
        case "ArrowUp": go(at - 1); break;
        case "Home": go(0); break;
        case "End": go(e.length - 1); break;
        case "Escape":
        case "Tab":
          ev.preventDefault();
          if (menu.matches(":popover-open")) menu.hidePopover();
          btn.focus();
          break;
        default: break;
      }
    });
    btn.addEventListener("keydown", (ev) => {
      if ((ev.key === "ArrowDown" || ev.key === "ArrowUp") && !menu.matches(":popover-open")) {
        ev.preventDefault();
        menu.showPopover();
      }
    });
    return [btn, menu];
  }

  // The activity indicator of a project or a session: a decorative dot, a text label, and the
  // details in the tooltip and (for screen readers) after the label. Nothing without an open
  // session to show.
  function liveEl(live) {
    const d = liveDescriptor(live, now());
    if (!d) return null;
    const el = h("span", { class: d.cls, title: d.title },
      h("span", { class: "live-dot", "aria-hidden": "true" }),
      h("span", { class: "live-label", text: d.label }),
      h("span", { class: "sr-only", text: `. ${d.title}` }));
    const since = TIMED_SINCE[live.state];
    if (since && typeof live[since] === "number") {
      el.dataset.state = live.state;
      el.dataset.timedSince = String(live[since]);
      el.dataset.open = String(live.sessions || 1);
    }
    return el;
  }

  // "Needs approval · N min", "Needs your answer · N min" and "Working (background task) · N min"
  // (· N h) count up without a reload; built by `liveLabel`, like the first render, so they keep
  // their "· N open".
  function refreshTimedLabels() {
    for (const el of document.querySelectorAll(".live[data-timed-since]")) {
      const label = el.querySelector(".live-label");
      const state = el.dataset.state;
      if (!label || !TIMED_SINCE[state]) continue;
      const live = { state, [TIMED_SINCE[state]]: Number(el.dataset.timedSince), sessions: Number(el.dataset.open) };
      label.textContent = liveLabel(live, now());
    }
  }

  // A line that may start with a recorded session title. The title is set apart as a quotation
  // (quotation marks, italics, named for screen readers and in the tooltip), so it cannot be read
  // as the state of the project.
  function titledLine(tag, cls, tip, title, rest) {
    const line = h(tag, { class: cls, title: tip });
    if (!title) {
      line.textContent = rest;
      return line;
    }
    line.append(
      h("span", { class: "sr-only", text: `${SESSION_TITLE_LABEL}: ` }),
      h("span", { class: "session-title", text: quotedTitle(title) }),
      ` · ${rest}`);
    return line;
  }

  // The session line of a table row (the tooltip: the whole line, then what "recorded" means).
  function sessionLine(p, tag, cls) {
    const { title, rest } = sessionParts(p.sessions, now());
    const tip = p.sessions && p.sessions.count ? `${sessionSummary(p.sessions, now())}\n${RECORDED_TIP}` : sessionSummary(p.sessions, now());
    return titledLine(tag, cls, tip, title, rest);
  }

  // A labeled section of a card ("Files", "Git", "Claude"): two lines at most, and room for two
  // always, so the sections of neighbouring cards line up.
  function section(label, ...lines) {
    return h("section", { class: "sec" }, h("h4", { class: "sec-label", text: label }), ...lines);
  }

  function card(p) {
    const status = p.activity.status;
    const git = p.git;
    const commit = git && git.commit && git.commit.subject;
    const live = liveEl(p.live);
    const file = p.activity.path;
    const s = cardSessionLines(p.sessions, now());
    return h("li", { class: `card${p.missing_since ? " missing" : ""}`, "data-status": status },
      h("div", { class: "head" },
        h("h3", { class: "line", title: p.name, text: p.name }),
        ...activityBadge(p, "small muted activity")),
      // The session's state on a line of its own, away from the activity label ("Today").
      live ? h("p", { class: "line live-line" }, live) : null,
      pathEl(p),
      h("div", { class: "secs" },
        section("Files",
          h("p", { class: "line" }, changeTime(p.activity, now()) ? "Changed " : null, timeEl(p.activity)),
          file ? pathLine(file, file) : null),
        git && git.state === "not_git"
          ? section("Git", h("p", { class: "line muted", text: gitLine(git) }))
          : section("Git",
            h("p", { class: `line${git && git.dirty ? " dirty" : ""}`, title: gitSummary(git), text: gitLine(git) }),
            h("p", { class: "line muted", title: commit ? `Latest commit: ${commit}` : "", text: commit || "No commit recorded" })),
        section("Claude",
          titledLine("p", `line${s.count ? "" : " muted"}`, sessionSummary(p.sessions, now()), s.title, s.first),
          s.count ? h("p", { class: "line muted", title: RECORDED_TIP, text: s.count }) : null)),
      h("div", { class: "foot" }, stateTagsEl(p), copyResumeButton(p), detailsButton(p), ...moreMenu(p)));
  }

  function sortHeader(label, sort, cls) {
    const current = state.sort === sort;
    const arrow = current ? (state.order === "asc" ? " ▲" : " ▼") : "";
    return h("th", { class: cls, scope: "col", "aria-sort": current ? (state.order === "asc" ? "ascending" : "descending") : "none" },
      h("button", { type: "button", "aria-current": current ? "true" : false, text: label + arrow,
        onclick: () => { state = withSort(state, sort); syncToolbar(); reload(); } }));
  }

  function table(rows) {
    return h("div", { class: "table-wrap" },
      h("table", {},
        h("thead", {}, h("tr", {},
          sortHeader("Name", "name", "col-name"),
          h("th", { class: "col-live", scope: "col", text: "Claude" }),
          h("th", { class: "col-path", scope: "col", text: "Path" }),
          sortHeader("Last change", "file", "col-mod"), // the file change: what the column shows
          h("th", { class: "col-status", scope: "col", text: "Activity" }),
          h("th", { class: "col-git", scope: "col", text: "Git" }),
          sortHeader("Latest commit", "commit", "col-commit"),
          sortHeader("Latest session", "session", "col-session"),
          h("th", { class: "col-act", scope: "col" }, h("span", { class: "sr-only", text: "Actions" })))),
        h("tbody", {}, ...rows.map((p) => h("tr", {},
          h("td", {}, h("span", { class: "line", title: p.name, text: p.name })),
          h("td", {}, liveEl(p.live)),
          h("td", {}, pathEl(p, "span")),
          h("td", {}, h("span", { class: "line" }, timeEl(p.activity))),
          h("td", {}, h("span", { class: "line" }, h("span", { class: "dot", "data-status": p.activity.status }),
            ...activityBadge(p, "activity"))),
          h("td", {}, h("span", { class: `line${p.git && p.git.dirty ? " dirty" : ""}`, title: gitSummary(p.git), text: gitSummary(p.git) })),
          h("td", {}, h("span", { class: "line", title: (p.git && p.git.commit && p.git.commit.subject) || "No commit recorded",
            text: commitText(p.git) })),
          h("td", {}, sessionLine(p, "span", "line")),
          h("td", { class: "col-act" }, h("span", { class: "actions" }, stateTagsEl(p), detailsButton(p), copyResumeButton(p), ...moreMenu(p))))))));
  }

  function statsList() {
    if (!stats) return h("ul", { class: "stats" });
    const item = (n, label, title) => h("li", { title }, h("strong", { text: String(n) }), h("span", { class: "muted small", text: label }),
      title ? h("span", { class: "sr-only", text: `. ${title}` }) : null);
    const dirty = uncommittedStat(stats);
    return h("ul", { class: "stats", "aria-label": "Summary" },
      item(stats.total_projects, "projects"),
      item(stats.modified_today, "active today"),
      item(stats.modified_this_week, "this week"),
      item(stats.inactive, "inactive"),
      item(stats.dormant, "dormant"),
      item(dirty.text, "with uncommitted changes", dirty.title),
      item(stats.total_sessions, "recorded sessions in projects", RECORDED_STAT_TIP),
      stats.missing ? item(stats.missing, "missing") : null);
  }

  function buildToolbar() {
    const search = h("input", { type: "search", id: "q", placeholder: priv() ? "Search name or branch" : "Search name, path or branch", "aria-label": "Search projects", value: state.q });
    let searchTimer = null;
    search.addEventListener("input", () => {
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => { state = { ...state, q: search.value, page: 0 }; reload(); }, SEARCH_DEBOUNCE_MS);
    });
    const sort = h("select", { id: "sort", "aria-label": "Sort" },
      ...SORT_OPTIONS.map(([v, t]) => h("option", { value: v, text: t })));
    sort.addEventListener("change", () => {
      const [s, o] = sort.value.split(":");
      state = { ...state, sort: s, order: o, page: 0 };
      reload();
    });
    const activity = h("select", { id: "activity", "aria-label": "Activity" },
      ...ACTIVITY_FILTERS.map(([v, t]) => h("option", { value: v, text: t })));
    activity.addEventListener("change", () => { state = { ...state, activity: activity.value, page: 0 }; reload(); });
    const check = (id, label, key) => {
      const box = h("input", { type: "checkbox", id });
      box.checked = state[key];
      box.addEventListener("change", () => { state = { ...state, [key]: box.checked, page: 0 }; reload(); });
      return h("label", { class: "inline small", for: id }, box, label);
    };
    const viewBtn = (v, label) => h("button", { type: "button", "aria-pressed": state.view === v ? "true" : "false", "data-view": v, text: label,
      onclick: () => {
        state = withView(state, v);
        prefs = { ...prefs, view: state.view }; savePrefs();
        syncToolbar(); renderContent();
      } });
    // The activity indicator's filters: at most one at a time; pressing the active one clears it.
    const liveBtn = (v) => h("button", { type: "button", "data-live": v, "aria-pressed": state.live === v ? "true" : "false",
      text: liveFilterLabel(v, stats),
      onclick: () => { state = { ...state, live: state.live === v ? "" : v, page: 0 }; syncToolbar(); reload(); } });
    const refresh = h("button", { type: "button", id: "refresh", text: "Scan now",
      onclick: async () => {
        refresh.disabled = true;
        try { await api("/refresh", { method: "POST" }); } catch (_) { /* reported by the status line */ }
        setTimeout(() => { refresh.disabled = false; }, 2000);
      } });
    return h("div", { class: "toolbar", role: "search" },
      search, sort, activity,
      check("dirty", "Uncommitted changes", "dirty"),
      check("sessions", "Has sessions", "sessions"),
      check("missing", "Show missing", "missing"),
      check("ignored", "Show hidden", "ignored"),
      h("span", { class: "group", role: "group", "aria-label": "Claude Code sessions" }, ...LIVE_FILTERS.map(([v]) => liveBtn(v))),
      h("span", { class: "group", role: "group", "aria-label": "View" }, viewBtn("cards", "Cards"), viewBtn("table", "Table")),
      refresh);
  }

  function syncToolbar() {
    if (!ui) return;
    const sort = ui.toolbar.querySelector("#sort");
    const key = `${state.sort}:${state.order}`;
    if ([...sort.options].some((o) => o.value === key)) sort.value = key;
    ui.toolbar.querySelector("#activity").value = state.activity;
    for (const b of ui.toolbar.querySelectorAll("[data-view]")) b.setAttribute("aria-pressed", b.dataset.view === state.view ? "true" : "false");
    syncLiveFilters();
  }

  function syncLiveFilters() {
    if (!ui) return;
    for (const b of ui.toolbar.querySelectorAll("[data-live]")) {
      b.setAttribute("aria-pressed", b.dataset.live === state.live ? "true" : "false");
      b.textContent = liveFilterLabel(b.dataset.live, stats);
    }
  }

  function ensureLayout() {
    if (ui) return;
    const toolbar = buildToolbar();
    const summary = h("div", {});
    const content = h("div", { id: "content" });
    main.replaceChildren(summary, toolbar, content);
    ui = { toolbar, summary, content };
    if (typeof ResizeObserver === "function") {
      let frame = 0;
      new ResizeObserver(() => {
        cancelAnimationFrame(frame);
        frame = requestAnimationFrame(() => fitPaths(content));
      }).observe(content);
    }
    syncToolbar();
  }

  function showDiscovery() {
    discoveryEl.textContent = describeDiscovery(status);
    const tip = describeUnreadable(status);
    if (tip) {
      discoveryEl.title = tip;
      discoveryEl.tabIndex = 0; // focusable, so the list is reachable without a mouse
      discoveryEl.setAttribute("aria-description", tip);
    } else {
      discoveryEl.removeAttribute("title");
      discoveryEl.removeAttribute("tabindex");
      discoveryEl.removeAttribute("aria-description");
    }
  }

  function renderStats() {
    if (ui) ui.summary.replaceChildren(statsList());
    syncLiveFilters();
  }

  // An empty list under a live filter with no session open: the "no open session" state.
  function noOpenSessionsShown() {
    return Boolean(state.live && stats && stats.live && stats.live.open === 0);
  }

  function emptyState() {
    const scanning = status && status.phase === "scanning";
    const filtered = (state.q || "").trim() || state.activity !== "all" || state.dirty || state.sessions || state.live;
    if (noOpenSessionsShown()) {
      const hint = noOpenSessionsHint(registryStatus, configDirAccess);
      const section = h("section", { class: "state" }, h("h2", { text: "No open Claude Code session" }),
        h("p", { text: hint.text }));
      if (hint.hooks) {
        section.append(h("p", {}, "Hooks are optional: ", h("code", { text: "ccwm hooks print" }),
          " prints Claude Code hooks that report sessions too (you add them to your Claude Code settings)."));
      }
      return section;
    }
    if (filtered) {
      return h("section", { class: "state" }, h("h2", { text: "No projects match" }),
        h("p", { text: "Change the search or the filters to see more projects." }));
    }
    return h("section", { class: "state", "aria-labelledby": "t" },
      h("h2", { id: "t", text: scanning ? "Looking for projects…" : "No projects found" }),
      h("p", { text: "A folder is a project when a Claude Code session was started in it (or in a folder inside its Git repository), or when it contains a file named exactly CLAUDE.md (a symlink to a file inside the folder counts)." }),
      h("p", { text: "Hidden folders, node_modules, target, build, dist and similar generated folders are skipped, and symlinked folders are not followed." }),
      h("p", { text: `Searching: ${(status && status.roots && status.roots.length && status.roots[0].path ? status.roots.map((r) => r.path) : ["your home folder"]).join(", ")}` }));
  }

  function renderContent() {
    if (page !== "projects") return;
    if (openMenu && openMenu.isConnected) { renderPending = true; return; } // after the menu closes
    hideTip(0); // its badge is about to be replaced
    ensureLayout();
    renderStats();
    if (items.length === 0) {
      ui.content.replaceChildren(emptyState());
      return;
    }
    const count = h("p", { class: "muted small", text: `${items.length} project${items.length === 1 ? "" : "s"}` });
    if (state.view === "table") {
      const pg = paginate(items, state.page, TABLE_PAGE);
      state = { ...state, page: pg.page };
      const pager = pg.pages > 1 ? h("nav", { class: "pager", "aria-label": "Pages" },
        h("button", { type: "button", text: "Previous", disabled: pg.page === 0, onclick: () => { state = { ...state, page: pg.page - 1 }; renderContent(); } }),
        h("span", { class: "small", text: `Page ${pg.page + 1} of ${pg.pages}` }),
        h("button", { type: "button", text: "Next", disabled: pg.page >= pg.pages - 1, onclick: () => { state = { ...state, page: pg.page + 1 }; renderContent(); } })) : null;
      ui.content.replaceChildren(count, table(pg.rows), pager || "");
    } else {
      ui.content.replaceChildren(count, h("ul", { class: "cards" }, ...items.map(card)));
    }
    fitPaths(ui.content);
  }

  function renderBanners() {
    const list = [];
    if (session && !wsConnected) {
      list.push(h("div", { class: "banner", role: "status" },
        h("p", { text: "Live updates are disconnected. Reconnecting…" })));
    }
    if (monitoring && monitoring.degraded) {
      // One line; the advice is behind a native disclosure toggle (keyboard accessible).
      list.push(h("details", { class: "banner" }, // #banners is aria-live already
        h("summary", {}, degradedSummary(monitoring), h("span", { class: "small muted", text: " Details" })),
        ...(monitoring.advice || []).map((a) => h("p", { class: "small", text: a }))));
    }
    const notice = gitNotice(gitStatus);
    if (notice) {
      list.push(h("details", { class: "banner" },
        h("summary", {}, notice.summary, h("span", { class: "small muted", text: " Details" })),
        ...notice.details.map((a) => h("p", { class: "small", text: a }))));
    }
    bannersEl.replaceChildren(...list);
  }

  function showError(title, message) {
    if (page !== "projects") return;
    ensureLayout();
    ui.content.replaceChildren(h("section", { class: "state", role: "alert" },
      h("h2", { text: title }), h("p", { text: message }),
      h("button", { type: "button", text: "Retry", onclick: () => reload() })));
  }

  // ---- data loading ---------------------------------------------------------------------------

  async function reload() {
    const seq = ++loadSeq;
    try {
      const [list, st] = await Promise.all([loadAll(), api("/stats")]);
      if (seq !== loadSeq) return; // a newer request superseded this one
      items = list;
      stats = st;
      renderContent();
    } catch (e) {
      if (e.message === "unauthenticated" || seq !== loadSeq) return;
      showError("Could not load projects", e.message);
    }
  }

  function scheduleRefetch() {
    clearTimeout(refetchTimer);
    refetchTimer = setTimeout(reload, REFETCH_DEBOUNCE_MS);
  }

  async function loadStatus() {
    try {
      status = await api(`/discovery/status${privacySuffix(priv())}`);
      showDiscovery();
      const svc = await api(`/service/status${privacySuffix(priv())}`);
      monitoring = svc.monitoring;
      gitStatus = svc.git;
      registryStatus = svc.registry || null;
      configDirAccess = (svc.sandbox && svc.sandbox.config_dir) || null;
      renderBanners();
      if (page === "projects" && ui && items.length === 0 && noOpenSessionsShown()) renderContent(); // its hint
    } catch (_) { /* the socket or the next reload reports problems */ }
  }

  // ---- live updates ---------------------------------------------------------------------------

  function reconnectSoon(delay) {
    if (!session) return;
    clearTimeout(wsTimer);
    if (ws) { const w = ws; ws = null; w.onclose = null; w.close(); }
    wsConnected = false;
    wsTimer = setTimeout(connect, delay);
  }

  function connect() {
    if (!session) return;
    if (ws) { const w = ws; ws = null; w.onclose = null; w.close(); } // one socket per tab, always
    const sock = new WebSocket(wsUrl(window.location));
    ws = sock;
    sock.onopen = async () => {
      await ensureFreshToken();
      if (ws !== sock || !session) return;
      sock.send(JSON.stringify({ type: "auth", token: session.token, privacy: priv() }));
    };
    sock.onmessage = (ev) => {
      let msg;
      try { msg = JSON.parse(ev.data); } catch (_) { return; }
      switch (msg.type) {
        case "ready":
          wsAttempt = 0;
          wsConnected = true;
          renderBanners();
          reload(); // a fresh snapshot after every (re)connect
          loadStatus();
          break;
        case "project":
        case "project_removed":
        case "resync":
          scheduleRefetch();
          break;
        case "stats":
          stats = msg.stats;
          renderStats();
          break;
        case "discovery":
          status = msg.status;
          showDiscovery();
          break;
        case "monitoring":
          monitoring = msg.monitoring;
          renderBanners();
          break;
        default: break;
      }
    };
    sock.onclose = async (ev) => {
      if (ws !== sock) return;
      ws = null;
      wsConnected = false;
      renderBanners();
      if (ev.code === WS_CLOSE_UNAUTHORIZED) {
        // Rotated out or revoked: an API call tells which (a 401 signs this tab out).
        try { await api("/stats"); } catch (_) { return; }
      }
      wsTimer = setTimeout(connect, reconnectDelay(wsAttempt++));
    };
  }

  // Settings defaults (view, theme, privacy) for choices this browser has not made yet. Fetched
  // in privacy mode, so nothing hidden is requested before the privacy default is known.
  async function applyServerDefaults() {
    let stored = {};
    try { stored = JSON.parse(window.localStorage.getItem(PREFS_KEY) || "{}") || {}; } catch (_) { stored = {}; }
    if (stored.view !== undefined && stored.theme !== undefined && typeof stored.privacy === "boolean") return;
    try {
      const st = await api("/settings?privacy=1");
      prefs = withServerDefaults(prefs, st.config && st.config.ui, stored);
      state = { ...state, view: prefs.view };
    } catch (e) {
      if (e.message === "unauthenticated") throw e;
      if (prefs.privacy === null) prefs = { ...prefs, privacy: true }; // unknown default: hide
    }
    applyTheme();
    applyPrivacy();
  }

  async function start() {
    signoutBtn.hidden = false;
    themeWrap.hidden = false;
    privacyBtn.hidden = false;
    settingsBtn.hidden = false;
    page = "projects";
    show(h("p", { class: "muted", role: "status", text: "Loading…" }));
    try { await applyServerDefaults(); } catch (_) { return; }
    reload();
    loadStatus();
    reconnectSoon(0);
    renderBanners();
    clearInterval(rotationTimer);
    rotationTimer = setInterval(() => { ensureFreshToken(); }, ROTATION_CHECK_MS);
    clearInterval(liveTimer);
    liveTimer = setInterval(refreshTimedLabels, 30 * 1000);
  }

  async function setIgnored(p, ignored) {
    try {
      await api(`/projects/${encodeURIComponent(p.id)}/ignore${privacySuffix(priv())}`, { method: ignored ? "PUT" : "DELETE" });
      if (page === "settings") showSettings(); else reload();
    } catch (e) {
      if (e.message !== "unauthenticated") showError("Could not change the project", e.message);
    }
  }

  // ---- detail panel -------------------------------------------------------------------------

  const when = (t) => (typeof t === "number" ? new Date(t * 1000).toLocaleString() : "unknown");
  const field = (label, value) => h("div", { class: "field" }, h("dt", { text: label }), h("dd", {}, value));

  function fileList(title, files, count) {
    if (!count) return null;
    const shown = files || [];
    return h("details", { class: "files" },
      h("summary", { text: `${title} (${count})` }),
      h("ul", {}, ...shown.map((f) => h("li", { class: "path", text: f }))),
      count > shown.length ? h("p", { class: "small muted", text: `… and ${count - shown.length} more` }) : null);
  }

  function promptBlock(label, p) {
    if (!p) return null;
    if (p.state !== "found") return field(label, h("span", { class: "muted", text: promptStateText(p, label.toLowerCase()) }));
    return field(label, h("div", {},
      h("pre", { class: "prompt", text: p.text }),
      h("p", { class: "small muted", text: `${p.at ? `${when(p.at)}. ` : ""}Read from the session file just now, redacted${p.truncated ? ", shortened to 2,000 characters" : ""}; not stored.` })));
  }

  async function copyText(input, button) {
    const text = input.value;
    try {
      await navigator.clipboard.writeText(text);
      button.textContent = "Copied";
    } catch (_) {
      input.focus();
      input.select();
      button.textContent = "Press Ctrl+C";
    }
    setTimeout(() => { button.textContent = "Copy"; }, 2000);
  }

  function resumeBlock(r) {
    if (!r) return null;
    const parts = [];
    if (r.command) {
      const input = h("input", { type: "text", readonly: true, class: "command", "aria-label": "Resume command", value: r.command });
      const copy = h("button", { type: "button", text: "Copy" });
      copy.addEventListener("click", () => copyText(input, copy));
      parts.push(h("div", { class: "copy-row" }, input, copy));
      parts.push(h("p", { class: "small muted", text: "ccwm only shows this command for you to copy; it never runs it." }));
    } else if (priv()) {
      parts.push(h("p", { class: "muted", text: "Hidden in privacy mode." }));
    } else if (r.cwd) {
      // No command for this folder (see the warnings); its name is shown escaped.
      parts.push(h("p", { class: "muted" }, "No resume command for the working folder ", h("bdi", { class: "path", text: r.cwd }), "."));
    } else {
      parts.push(h("p", { class: "muted", text: "No resume command: the session has no valid id or working folder." }));
    }
    if (r.via_continuation) parts.push(h("p", { class: "small", text: `This session was continued in a later one; the command resumes that session (${r.session_id}).` }));
    if (r.continuation_cwd) parts.push(h("p", { class: "small" }, "The continuation not offered was started in ", h("bdi", { class: "path", text: r.continuation_cwd }), "."));
    if (r.warnings && r.warnings.length) {
      parts.push(h("ul", { class: "warnings" }, ...r.warnings.map((w) => h("li", { text: resumeWarningText(w) }))));
    }
    return field("Resume", h("div", {}, ...parts));
  }

  function detailView(d, s) {
    const g = d.git;
    const gd = d.git_detail || {};
    const head = gd.head;
    const files = gd.files || {};
    const latest = s.items[0];
    const close = h("button", { type: "button", class: "close", "aria-label": "Close details", text: "Close" });
    close.addEventListener("click", () => detailDlg.close());
    const sections = [
      h("header", { class: "detail-head" }, h("h2", { id: "detail-title", text: d.name }), close),
      d.missing_since ? h("div", { class: "banner" },
        h("p", { text: `This project's folder was not found (missing since ${when(d.missing_since)}).` }),
        h("p", { class: "small" }, "Forget it to remove it from ccwm (nothing on disk is touched): ", forgetButton(d))) : null,
      h("section", {}, h("h3", { text: "Project" }), h("dl", {},
        field("Path", h("span", { class: "path", text: d.path || "Hidden in privacy mode" })),
        field("Found from", h("span", { text: foundFrom(d.sources) })),
        watchingText(d.monitoring, d.monitoring_reason) ? field("Watching", h("span", { text: watchingText(d.monitoring, d.monitoring_reason) })) : null,
        d.ignored ? field("Hidden", h("span", { text: "yes — shown in the list only with “Show hidden”" })) : null,
        field("Last change", timeEl(d.activity)),
        d.live ? field("Open sessions", h("span", {}, liveEl(d.live), h("span", { class: "small muted", text: ` ${liveCounts(d.live)}` }))) : null)),
      h("section", {}, h("h3", { text: "Git" }), h("dl", {},
        field("Status", h("span", { class: g && g.dirty ? "dirty" : "", text: gitSummary(g) })),
        gitUnavailableReason(g) ? field("Why", h("span", { class: "small", text: gitUnavailableReason(g) })) : null,
        g && g.upstream ? field("Upstream", h("span", { text: `${g.upstream}${typeof g.ahead === "number" ? `, ${g.ahead} ahead, ${g.behind} behind` : ""}` })) : null,
        head ? field("Latest commit", h("span", { text: `${head.short} ${head.subject || ""} (${head.author ? `${head.author}, ` : ""}${when(head.time)})` })) : null,
        gd.remote_url ? field("Remote", h("span", { class: "path", text: gd.remote_url })) : null),
        fileList("Staged", files.staged, g && g.staged),
        fileList("Modified", files.modified, g && g.modified),
        fileList("Untracked", files.untracked, g && g.untracked)),
    ];
    if (!latest) {
      sections.push(h("section", {}, h("h3", { text: "Claude Code" }), h("p", { class: "muted", text: "No Claude Code session recorded for this project." })));
    } else {
      const title = latest.title
        ? h("span", {}, latest.title, h("span", { class: "small muted", text: " — AI title (recorded by Claude Code)" }))
        : h("span", { class: "muted", text: latest.title_source ? "Hidden in privacy mode" : "Untitled session" });
      sections.push(h("section", {}, h("h3", { text: "Latest session" }), h("dl", {},
        field("Title", title),
        field("Started", h("span", { text: when(latest.started_at) })),
        field("Last activity", h("span", { text: `${when(latest.last_activity_at)}${durationText(latest.duration_s) ? ` (${durationText(latest.duration_s)} after the start)` : ""}` })),
        field("Sessions recorded", h("span", { title: RECORDED_TIP, text: String(s.total) })),
        latest.live ? field("Now", liveEl(sessionLive(latest.live))) : null,
        latest.version ? field("Claude Code", h("span", { text: latest.version })) : null,
        latest.cwd_changed ? field("Note", h("span", { class: "small", text: "The session changed folder after it started; resume uses the first folder." })) : null,
        promptBlock("Last prompt", latest.last_prompt),
        latest.first_prompt ? promptBlock("First prompt", latest.first_prompt) : null,
        resumeBlock(latest.resume))));
    }
    return h("div", { class: "detail" }, ...sections);
  }

  async function openDetail(p) {
    detailFor = p;
    detailDlg.replaceChildren(h("p", { class: "muted", role: "status", text: "Loading…" }));
    if (!detailDlg.open) detailDlg.showModal();
    const id = encodeURIComponent(p.id);
    try {
      const [d, s] = await Promise.all([
        api(`/projects/${id}${privacySuffix(priv())}`),
        api(`/projects/${id}/sessions?limit=1${privacySuffix(priv(), "&")}`),
      ]);
      if (detailFor !== p) return;
      detailDlg.replaceChildren(detailView(d, s));
    } catch (e) {
      if (e.message === "unauthenticated") return;
      const close = h("button", { type: "button", text: "Close", onclick: () => detailDlg.close() });
      detailDlg.replaceChildren(h("p", { role: "alert", text: `Could not load the details: ${e.message}` }), close);
    }
  }
  detailDlg.addEventListener("close", () => { detailFor = null; });
  // An open "⋯" menu stays where it was opened: it closes when anything scrolls or the window resizes.
  window.addEventListener("scroll", () => { closeMenu(); hideTip(0); }, { capture: true, passive: true });
  window.addEventListener("resize", () => { closeMenu(); hideTip(0); });

  // ---- settings page ------------------------------------------------------------------------

  const RESTART_LABELS = {
    "server.port": "port", "discovery.roots": "roots", "discovery.exclude": "exclusions",
    "discovery.max_depth": "depth", "discovery.same_file_system": "same file system",
    "watch.budget": "watch budget", "watch.debounce_ms": "debounce", "activity.events_per_project": "events kept",
    "git.allow_unhardened_status": "unhardened Git status", "sessions.dir": "session folder",
  };

  function input(id, label, value, attrs = {}, restart = false) {
    const el = h("input", { id, ...attrs });
    if (attrs.type === "checkbox") el.checked = Boolean(value); else el.value = value == null ? "" : String(value);
    const text = `${label}${restart ? " (requires restart)" : ""}`;
    return attrs.type === "checkbox"
      ? h("label", { class: "inline", for: id }, el, text)
      : h("label", { class: "stack", for: id }, h("span", { text }), el);
  }

  function area(id, label, lines, hidden, hint) {
    const el = h("textarea", { id, rows: "3", spellcheck: "false", disabled: hidden });
    el.value = hidden ? "" : (lines || []).join("\n");
    if (hidden) el.placeholder = "Hidden in privacy mode";
    return h("label", { class: "stack", for: id }, h("span", { text: `${label} (requires restart)` }), el,
      h("span", { class: "small muted", text: hidden ? "Turn privacy mode off to see or change this." : hint }));
  }

  function settingsView(st) {
    const c = st.config;
    const hidden = priv();
    const msg = h("p", { role: "status", class: "small" });
    msg.textContent = restartNote(st.restart_required, RESTART_LABELS);
    const form = h("form", { class: "settings", novalidate: true },
      h("fieldset", {}, h("legend", { text: "Discovery" }),
        h("ul", { class: "scope" }, ...describeScope(st).map((l) => h("li", { class: "small", text: l }))),
        area("s-roots", "Roots (one folder per line; empty = your home folder)", c.discovery.roots, hidden || c.discovery.roots === undefined,
          "Absolute paths. Folders outside the startup roots become readable only after a restart (sandbox)."),
        area("s-exclude", "Extra exclusions (gitignore syntax, one per line)", c.discovery.exclude, hidden || c.discovery.exclude === undefined, "Relative to each root, e.g. vendor/ or /archive."),
        input("s-full", "Scan entire home at every scan (otherwise only the folders around session projects, after the first scan)", c.discovery.full_scan, { type: "checkbox" }),
        input("s-interval", "Seconds between scans", c.discovery.scan_interval_secs, { type: "number", min: "60", max: "86400" }),
        input("s-retention", "Days before a missing project is forgotten", c.discovery.missing_retention_days, { type: "number", min: "1", max: "3650" }),
        input("s-depth", "Folder levels searched below a root", c.discovery.max_depth, { type: "number", min: "1", max: "64" }, true),
        input("s-samefs", "Stay on the root's file system", c.discovery.same_file_system, { type: "checkbox" }, true)),
      h("fieldset", {}, h("legend", { text: "Monitoring and activity" }),
        input("s-budget", "Watch budget (0 = automatic: 25 % of the kernel limit)", c.watch.budget, { type: "number", min: "0", max: "1048576" }, true),
        input("s-inactive", "Inactive after (calendar days)", c.activity.inactive_after_days, { type: "number", min: "1", max: "3649" }),
        input("s-dormant", "Dormant after (calendar days)", c.activity.dormant_after_days, { type: "number", min: "2", max: "3650" })),
      h("fieldset", {}, h("legend", { text: "Claude Code sessions" }),
        input("s-store", "Store prompt text (the last prompt, redacted, cached in ccwm's database; turning this off deletes it)", c.sessions.store_prompt_text, { type: "checkbox" }),
        input("s-noninteractive", "Show non-interactive sessions (-p, SDK) in the activity indicator", Boolean(c.indicator && c.indicator.show_noninteractive), { type: "checkbox" }),
        input("s-livefirst", "Show live sessions first (needs approval, working, waiting, open; then the chosen sort)", !(c.indicator && c.indicator.live_first === false), { type: "checkbox" }),
        clearIndexButton()),
      h("fieldset", {}, h("legend", { text: "Server and appearance" }),
        input("s-port", "Port on 127.0.0.1", c.server.port, { type: "number", min: "1024", max: "65535" }, true),
        h("label", { class: "stack", for: "s-view" }, h("span", { text: "Default view" }),
          select("s-view", c.ui.default_view, [["cards", "Cards"], ["table", "Table"]])),
        h("label", { class: "stack", for: "s-theme" }, h("span", { text: "Default theme" }),
          select("s-theme", c.ui.theme, [["system", "System"], ["light", "Light"], ["dark", "Dark"]])),
        input("s-privacy", "Privacy mode on by default (for browsers that have not chosen)", c.ui.privacy, { type: "checkbox" })),
      h("div", { class: "form-actions" }, h("button", { type: "submit", text: "Save" }), msg));
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const val = (id) => form.querySelector(`#${id}`);
      const patch = changedSettings(settingsPatch({
        roots: hidden || val("s-roots").disabled ? null : val("s-roots").value,
        exclude: hidden || val("s-exclude").disabled ? null : val("s-exclude").value,
        full_scan: val("s-full").checked, scan_interval_secs: val("s-interval").value,
        missing_retention_days: val("s-retention").value, max_depth: val("s-depth").value,
        same_file_system: val("s-samefs").checked, budget: val("s-budget").value,
        inactive_after_days: val("s-inactive").value, dormant_after_days: val("s-dormant").value,
        store_prompt_text: val("s-store").checked, port: val("s-port").value,
        default_view: val("s-view").value, theme: val("s-theme").value, ui_privacy: val("s-privacy").checked,
        show_noninteractive: val("s-noninteractive").checked,
        live_first: val("s-livefirst").checked,
      }), st.config);
      if (Object.keys(patch).length === 0) { msg.textContent = "Nothing changed."; return; }
      msg.textContent = "Saving…";
      try {
        const r = await rawSettingsPut(patch);
        Object.assign(st, r);
        msg.textContent = restartNote(r.restart_required, RESTART_LABELS) || "Saved.";
      } catch (e) {
        if (e.message !== "unauthenticated") msg.textContent = `Not saved: ${e.message}`;
      }
    });
    const ignored = h("section", {}, h("h3", { text: "Hidden projects" }),
      st.ignored.length
        ? h("ul", { class: "ignored" }, ...st.ignored.map((p) => h("li", {},
          h("span", { text: p.name }), p.display_path ? h("span", { class: "path small", text: ` ${p.display_path}` }) : null, " ",
          h("button", { type: "button", class: "link small", "aria-label": `Unhide ${p.name}`, text: "Unhide", onclick: () => setIgnored({ id: p.id, name: p.name, ignored: true }, false) }))))
        : h("p", { class: "muted small", text: "No project is hidden." }));
    const back = h("button", { type: "button", text: "Back to projects", onclick: () => showProjects() });
    return h("section", { class: "settings-page", "aria-labelledby": "settings-title" },
      h("div", { class: "detail-head" }, h("h2", { id: "settings-title", text: "Settings" }), back),
      h("p", { class: "small muted", text: "Saved to config.toml (comments there are not kept). Changes marked \"requires restart\" take effect after ccwm restarts." }),
      form, ignored);
  }

  function select(id, value, options) {
    const el = h("select", { id }, ...options.map(([v, t]) => h("option", { value: v, text: t })));
    el.value = value;
    return el;
  }

  function clearIndexButton() {
    const note = h("span", { class: "small muted", role: "status" });
    const btn = h("button", { type: "button", text: "Clear session index" });
    let armed = false;
    btn.addEventListener("click", async () => {
      if (!armed) {
        armed = true;
        btn.textContent = "Click again to clear";
        note.textContent = "Deletes ccwm's derived session data only; your Claude Code files are never touched.";
        setTimeout(() => { armed = false; btn.textContent = "Clear session index"; }, 5000);
        return;
      }
      armed = false;
      btn.textContent = "Clear session index";
      try {
        await api("/session-index/clear", { method: "POST" });
        note.textContent = "Cleared. The index is rebuilt from the session files at the next scan.";
      } catch (e) {
        if (e.message !== "unauthenticated") note.textContent = `Not cleared: ${e.message}`;
      }
    });
    return h("div", { class: "inline" }, btn, note);
  }

  // PUT /settings: the server's validation message is shown as is.
  async function rawSettingsPut(patch) {
    await ensureFreshToken();
    const r = await rawFetch(`/settings${privacySuffix(priv())}`, { method: "PUT", body: JSON.stringify(patch) });
    if (r.status === 401) { showUnauthenticated("Your session has expired or was revoked."); throw new Error("unauthenticated"); }
    const body = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error((body.error && body.error.message) || `request failed (${r.status})`);
    return body;
  }

  async function showSettings() {
    page = "settings";
    settingsBtn.setAttribute("aria-current", "page");
    show(h("p", { class: "muted", role: "status", text: "Loading settings…" }));
    try {
      const st = await api(`/settings${privacySuffix(priv())}`);
      if (page !== "settings") return;
      show(settingsView(st));
    } catch (e) {
      if (e.message !== "unauthenticated") show(h("p", { role: "alert", text: `Could not load the settings: ${e.message}` }));
    }
  }

  function showProjects() {
    page = "projects";
    settingsBtn.removeAttribute("aria-current");
    ui = null;
    renderContent();
    reload();
  }

  settingsBtn.addEventListener("click", () => (page === "settings" ? showProjects() : showSettings()));

  signoutBtn.addEventListener("click", async () => {
    try {
      await ensureFreshToken(); // an overdue token is accepted only for rotation
      await rawFetch("/auth/logout", { method: "POST" });
    } catch (_) { /* best effort */ }
    showUnauthenticated("You have signed out.");
  });

  // Keep tabs in step: adopt a token another tab rotated, follow sign-in and sign-out.
  window.addEventListener("storage", (e) => {
    if (e.key === PREFS_KEY) {
      const before = priv();
      prefs = readPrefs(window.localStorage);
      applyTheme();
      if (priv() !== before) privacyChanged();
      return;
    }
    if (e.key !== STORAGE_KEY && e.key !== null) return;
    const stored = readSession(window.localStorage);
    if (!stored) {
      if (session) showUnauthenticated("You were signed out in another tab.");
      return;
    }
    const wasSignedOut = !session;
    const changed = !session || stored.token !== session.token;
    session = preferStored(session, stored);
    if (wasSignedOut) start();
    else if (changed) reconnectSoon(0);
  });

  const bootstrap = parseFragmentToken(window.location.hash);
  if (window.location.hash) {
    // Remove the single-use fragment from the address bar and history before doing anything else.
    window.history.replaceState(null, "", window.location.pathname + window.location.search);
  }
  if (bootstrap) {
    show(h("p", { class: "muted", role: "status", text: "Signing in…" }));
    fetch(`${API}/auth/exchange`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Accept: "application/json" },
      body: JSON.stringify({ bootstrap_token: bootstrap }),
      cache: "no-store",
      credentials: "omit",
    })
      .then(async (r) => {
        if (!r.ok) throw new Error("expired");
        saveSession(await r.json());
        start();
      })
      .catch(() => showUnauthenticated("That sign-in link was invalid, already used, or expired."));
  } else if (session) {
    start();
  } else {
    showUnauthenticated();
  }
}

if (typeof document !== "undefined") {
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", startApp);
  else startApp();
}
