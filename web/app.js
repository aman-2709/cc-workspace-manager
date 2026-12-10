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

// The discovery line of the status block (§23.2): "Scanned 4 min ago" (the exact time is in the
// line's tooltip, `discoveryTitle`).
function describeDiscovery(status, now) {
  if (!status) return "";
  if (status.phase === "scanning") {
    return `Scanning… ${plural(status.dirs_visited, "folder")} checked, ${plural(status.projects_found, "project")} found`;
  }
  const problems = unreadableCount(status);
  const last = status.last_success_at ? `Scanned ${relativeTime(status.last_success_at, now)}` : "No completed scan yet";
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

// The discovery line's tooltip: the exact time of the last completed scan, then the unreadable
// folders ("" when there is nothing to add).
function discoveryTitle(status) {
  if (!status) return "";
  const at = status.last_success_at ? `Last completed scan: ${stamp(status.last_success_at)}` : "";
  return [at, describeUnreadable(status)].filter(Boolean).join("\n");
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
// v0.4: the table is the default view (§23.4); `folded` is the sidebar folded to its rail (§23.2);
// `shortcuts` the single-key shortcuts (§23.7, WCAG 2.1.4: on unless this browser turned them off).
// `sideWidth`, `panelWidth`: the widths the user dragged the sidebar and the details panel to (polish round 2), or null
// for the defaults; px, clamped to the window when applied (`fitWidths`).
const DEFAULT_PREFS = { view: "table", theme: "dark", privacy: null, folded: false, shortcuts: true, sideWidth: null, panelWidth: null };
const storedWidth = (v) => (Number.isInteger(v) && v > 0 && v <= 4096 ? v : null);

function readPrefs(storage) {
  try {
    const p = JSON.parse(storage.getItem(PREFS_KEY) || "{}") || {};
    return {
      view: p.view === "cards" || p.view === "table" ? p.view : DEFAULT_PREFS.view,
      theme: ["system", "light", "dark"].includes(p.theme) ? p.theme : DEFAULT_PREFS.theme,
      privacy: typeof p.privacy === "boolean" ? p.privacy : null,
      folded: p.folded === true,
      shortcuts: p.shortcuts !== false,
      sideWidth: storedWidth(p.sideWidth),
      panelWidth: storedWidth(p.panelWidth),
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

// "N min" from the first full minute since `since`, "N h" from the first full hour; null before.
function elapsedText(since, now) {
  const s = typeof since === "number" ? Math.max(0, now - since) : 0;
  return s < 60 ? null : durationText(s, false);
}

// A timed state's label ("Needs approval", "Needs your answer", "Working (background task)"), and
// from the first full minute since `since` "… · N min", from the first full hour "… · N h".
function timedLabel(state, since, now) {
  const t = elapsedText(since, now);
  return t ? `${LIVE_LABEL[state]} · ${t}` : LIVE_LABEL[state];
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
// `asOf`: while disconnected, the time of the last message — the label stops there, says so, and
// is muted (§23.6); `null` while connected.
function liveDescriptor(live, now, asOf = null) {
  if (!live || !LIVE_LABEL[live.state]) return null;
  if (typeof asOf === "number") {
    const d = liveDescriptor(live, asOf);
    return { cls: `${d.cls} live--stale`, label: staleLiveLabel(live, asOf),
      title: `Disconnected: as of ${clockHM(asOf)}, not live. ${d.title}` };
  }
  const label = liveLabel(live, now);
  const clock = (t) => `${sinceWord(live)} ${sinceClock(t, now)}`;
  const since = typeof live.since === "number" ? ` ${clock(live.since)}` : "";
  const timed = live[TIMED_SINCE[live.state]];
  const began = typeof timed === "number" ? `; ${LIVE_WORDS[live.state]} ${clock(timed)}` : "";
  const notes = [live.sessions > 1 ? `${liveCounts(live)}${began}` : `Claude Code session: ${LIVE_WORDS[live.state]}${since}`];
  if (PROVENANCE[live.provenance]) notes.push(PROVENANCE[live.provenance]);
  if (live.state === "needs_approval" && live.provenance === "hook") notes.push(APPROVAL_NOTE);
  return { cls: `live live--${LIVE_CLASS[live.state]}`, label, title: notes.join(". ") };
}

// One session's state (the detail panel) as a one-session aggregate.
function sessionLive(s) {
  if (!s || !LIVE_LABEL[s.state]) return null;
  const live = { state: s.state, sessions: 1, [s.state]: 1, since: s.since, provenance: s.provenance,
    ...(s.since_at_least ? { since_at_least: true } : {}) };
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
// A duration in words, the one format for the labels and the panel (v0.4.1, §24.7): "40 s", "10 min", then hours —
// "1 h 1 min" in the panel (`minutes`), whole hours in the labels — and from 48 hours "N days".
function durationText(seconds, minutes = true) {
  if (typeof seconds !== "number" || seconds < 0) return "";
  if (seconds < 60) return `${seconds} s`;
  const m = Math.floor(seconds / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return minutes && m % 60 ? `${h} h ${m % 60} min` : `${h} h`;
  return `${Math.floor(h / 24)} days`;
}

// Why no prompt text is shown.
function promptStateText(p, kind) {
  if (!p) return "";
  switch (p.state) {
    case "found": return "";
    case "hidden": return `The ${kind} is hidden in privacy mode.`;
    // v0.4 (§23.9 B1): the listing was asked without prompts=1, so the file was not read.
    case "not_requested": return `The ${kind} is read only when you ask for it.`;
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
  return { ...state, view: view === "cards" || view === "table" ? view : DEFAULT_PREFS.view, page: 0 };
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
  return dateText(at);
}

const ESTIMATED_NOTE = "Estimated from file times — not seen live";

// The last change as words, with its tooltip. A time inferred from file times (a scan, not a live
// event) says so in plain words: "about 2 days ago", or "(estimated)" after a phrase that takes no
// "about" ("yesterday", a date). `null` when the time is unknown.
function changeTime(activity, now) {
  if (!activity || typeof activity.at !== "number") return null;
  const rel = relativeTime(activity.at, now, activity.days_ago);
  const exact = stamp(activity.at);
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

// The Git states `gitParts` words itself (no file counts to show).
const GIT_SPECIAL_STATES = new Set(["not_git", "git_missing", "unsafe_repository", "status_disabled_old_git", "status_disabled_local_filters",
  "status_disabled_attributes_file", "partial_clone_no_lazy_fetch", "status_disabled_unsafe_config", "partial_clone", "timeout", "error"]);

// A project's Git state in two parts: the branch (null when there is none to name) and its status.
// `compact`: the file counts as one "N changed" (the fallback when the counts per kind do not fit; round 3).
// In privacy mode the server omits the branch and says so (`names_hidden`, v0.4.1): no stand-in ("no branch",
// "detached HEAD", "?") is shown for it.
function gitParts(git, compact = false) {
  const parts = gitPartsNamed(git, compact);
  return git && git.names_hidden ? { branch: null, status: parts.status } : parts;
}

function gitPartsNamed(git, compact) {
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
  const changed = (git.staged || 0) + (git.modified || 0) + (git.untracked || 0);
  if (compact) {
    if (changed) parts.push(`${changed} changed`);
  } else {
    if (git.staged) parts.push(`${git.staged} staged`);
    if (git.modified) parts.push(`${git.modified} modified`);
    if (git.untracked) parts.push(`${git.untracked} untracked`);
  }
  if (git.ahead) parts.push(`${git.ahead} ahead`);
  if (git.behind) parts.push(`${git.behind} behind`);
  return { branch: where, status: parts.length ? parts.join(", ") : "clean" };
}

// Whether Esc on `target` may close the details panel (§24.6): never from a field you type in or choose from — Esc
// there belongs to the field.
const NOT_TYPED = new Set(["checkbox", "radio", "button", "submit", "reset", "range", "color", "file", "image"]);
function escClosesPanel(target) {
  if (!target) return true;
  if (target.isContentEditable) return false;
  if (target.tagName === "TEXTAREA" || target.tagName === "SELECT") return false;
  return target.tagName !== "INPUT" || NOT_TYPED.has(target.type);
}

// The panel's tracking line: the upstream (local refs) and ahead/behind; in privacy mode (v0.4.1, §24.4) the
// counts without the upstream's name. null when nothing is tracked.
function trackingText(git) {
  if (!git) return null;
  const counts = typeof git.ahead === "number" ? `${git.ahead} ahead, ${git.behind} behind` : null;
  if (git.upstream) return `${git.upstream} (local refs; ccwm never fetches)${counts ? ` · ${counts}` : ""}`;
  return git.names_hidden && counts ? `${counts} (local refs; ccwm never fetches)` : null;
}

// What privacy mode hides, in its switch's tooltip (§10, §24.4), and what search matches with it on or off.
const PRIVACY_TIP = "privacy mode hides paths, user names, remote URLs, branch names, commit subjects, file names, session titles, prompts and resume commands";
function searchPlaceholder(privacy) {
  return privacy ? "Search name" : "Search name, path or branch";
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

// "main · 1 untracked": a card's Git line (built as nodes by `gitLineNodes`, the same parts and separator).
const GIT_SEP = " · ";
function gitLine(git, compact = false) {
  const { branch, status } = gitParts(git, compact);
  return branch ? `${branch}${GIT_SEP}${status}` : status;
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

// ---- v0.4: the app shell (REQUIREMENTS.md §23.2) ------------------------------------------------

// Routes carry the page and at most one filter — the live filter, or a sidebar item's (v0.4.1, §24.2: Uncommitted,
// Missing): never search text, a project id or another filter (they would enter the browser's history). A sign-in
// fragment (`#bt=…`) is never a route.
const PAGES = ["overview", "projects", "settings"];
const ROUTE_FILTERS = ["uncommitted", "missing"];
// The page opens on the Overview (§23.2).
const DEFAULT_ROUTE = { page: "overview", live: "", filter: "" };

// "#/projects?live=waiting" -> { page: "projects", live: "waiting", filter: "" }; null for anything else.
function parseRoute(hash) {
  const m = /^#\/([a-z]+)(?:\?(live|filter)=([a-z]+))?$/.exec(hash || "");
  if (!m || !PAGES.includes(m[1])) return null;
  const route = { page: m[1], live: "", filter: "" };
  if (!m[2]) return route;
  const known = m[2] === "live" ? LIVE_FILTERS.some(([v]) => v === m[3]) : ROUTE_FILTERS.includes(m[3]);
  if (m[1] !== "projects" || !known) return null;
  return { ...route, [m[2]]: m[3] };
}

function routeHash(route) {
  if (route.page !== "projects") return `#/${route.page}`;
  if (route.live) return `#/projects?live=${route.live}`;
  return route.filter ? `#/projects?filter=${route.filter}` : "#/projects";
}

// The address of a Projects list (§24.2): its live filter, else the item filter it holds (Uncommitted, Missing),
// whatever else is on top — the address keeps the item through a search, as it keeps a live filter.
function routeOf(state) {
  if (state.live) return { page: "projects", live: state.live, filter: "" };
  const filter = state.dirty ? "uncommitted" : state.activity === "missing" ? "missing" : "";
  return { page: "projects", live: "", filter };
}

// The sidebar item an address names.
function itemOfRoute(route) {
  if (route.filter) return route.filter;
  return route.live === "waiting" || route.live === "open" ? route.live : "projects";
}

// The list after an address (§24.2). Arriving at Projects (from another page, or an address typed, a reload) starts a
// new visit: no search, activity or Filters-menu filter; moving between Projects addresses (Back, Forward) applies the
// item's filter like a sidebar click. Sort and view are preferences and stay.
function stateForRoute(state, route, arriving) {
  const item = itemOfRoute(route);
  const next = withSideFilter(arriving ? withoutVisit(state) : state, item);
  return route.live && item === "projects" ? { ...next, live: route.live } : next;
}

// A visit's filters gone (leaving Projects, or arriving at it).
function withoutVisit(state) {
  return { ...state, q: "", activity: "all", dirty: false, missing: false, ignored: false, sessions: false, live: "", page: 0 };
}

// The Projects page's heading (round 4): the name of the sidebar item it shows — "Waiting for me", "Open sessions",
// "Uncommitted", "Missing" — or "Projects".
const LIST_HEADINGS = { waiting: "Waiting for me", open: "Open sessions", uncommitted: "Uncommitted", missing: "Missing" };
function listHeading(q) {
  return LIST_HEADINGS[currentNav("projects", q)] || "Projects";
}

// The sidebar item that names where the user is: a page, or on Projects the one filter a sidebar
// item applies (Waiting for me, Uncommitted, Missing) when nothing else narrows the list.
function currentNav(page, q) {
  if (page !== "projects") return page;
  const plain = !(q.q || "").trim() && !q.sessions && !q.ignored && !q.missing;
  if (plain && q.live === "waiting" && !q.dirty && q.activity === "all") return "waiting";
  if (plain && q.live === "open" && !q.dirty && q.activity === "all") return "open";
  if (plain && !q.live && q.dirty && q.activity === "all") return "uncommitted";
  if (plain && !q.live && !q.dirty && q.activity === "missing") return "missing";
  return "projects";
}

// What a sidebar item does to the list (§23.2). Waiting for me, Uncommitted and Missing show their
// filter alone (so the list matches the item's count); Projects drops those filters and keeps the
// rest. Sort and view stay.
function withSideFilter(state, item) {
  if (item === "projects") {
    return { ...state, live: "", dirty: false, activity: state.activity === "missing" ? "all" : state.activity, page: 0 };
  }
  const plain = withoutVisit(state);
  if (item === "waiting") return { ...plain, live: "waiting" };
  if (item === "open") return { ...plain, live: "open" };
  if (item === "uncommitted") return { ...plain, dirty: true };
  if (item === "missing") return { ...plain, activity: "missing" };
  return state;
}

// The activity segment's pressed value: none while a sidebar item's filter names the list (Waiting for me, Open
// sessions, Uncommitted, Missing), where a pressed "All" would claim every project is shown (polish round,
// 2026-12-04); otherwise the activity.
function segmentPressed(state) {
  return currentNav("projects", state) === "projects" ? state.activity : null;
}

// A click on the activity segment: that activity. "All" also leaves a sidebar item's filter, so it shows all the
// projects and is shown pressed (else the click would leave nothing pressed); the other values narrow the list.
function withActivity(state, value) {
  const next = { ...state, activity: value, page: 0 };
  return value === "all" && segmentPressed(next) === null ? withSideFilter(next, "projects") : next;
}

// The sidebar is a 56 px rail below a 1,200 px window, while the user folded it, and (from step 7)
// below 1,600 px while the details panel is open.
function isRail(width, folded, panelOpen) {
  return width < 1200 || Boolean(folded) || (Boolean(panelOpen) && width < 1600);
}

// ---- polish round 2: the resizable sidebar and details panel, and the table's column widths ----------------

// The sidebar's and the panel's widths (px): the default, and the range a drag or the keys may set.
const SIDE_W = { def: 272, min: 184, max: 320, rail: 56 }; // 272 (v0.4.0 final): an 18 px name, 15 px items
const PANEL_W = { def: 384, min: 340, max: 640 }; // 384 (round 3): the longest Claude label fits at 1,280 px beside it
// Each table column's minimum width (px): below it a column's text would no longer say anything. `when` and `acts`
// are fixed (8.5rem and 5rem in app.css; a node test keeps them equal). The list never gets narrower than its
// columns' minimums, so the table fits — never scrolls sideways — whatever the sidebar and the panel are dragged to.
const COL_MIN = { name: 150, live: 144, when: 136, git: 170, session: 144, acts: 80 }; // git: the branch gives way, the counts never clip
const LIST_CHROME = 50; // main's padding (24 px each side) and the table's border
function listMin(cols) {
  return cols.reduce((sum, c) => sum + COL_MIN[c], LIST_CHROME);
}

// The table's column widths (px) for a table `W` px wide showing `cols`, whose Claude column needs `need` px for its
// longest label (polish round 2): Last activity and the actions keep their CSS widths; Claude gets its longest label
// first; Project and Git keep their share (22 % and 19 %; Project 25 % when Git takes the rest) and give way, down to
// their minimums, before the column that takes the remaining width (Latest session, else Git) would go below its
// own; only then does Claude give way (its label ends in "…"). Returns the widths to set: name, live and, when it is
// not the remaining column, git.
const COL_SHARE = { session: { name: 0.22, git: 0.19 }, git: { name: 0.25 } };
function columnWidths(W, cols, need) {
  const rest = cols.includes("session") ? "session" : "git";
  const sum = (o) => Object.values(o).reduce((a, b) => a + b, 0);
  const fixed = cols.filter((c) => c === "when" || c === "acts").reduce((a, c) => a + COL_MIN[c], 0);
  const room = W - fixed - COL_MIN[rest]; // for Claude, Project and (beside Latest session) Git
  const out = {};
  for (const [c, share] of Object.entries(COL_SHARE[rest])) if (cols.includes(c)) out[c] = Math.max(COL_MIN[c], Math.round(W * share));
  const live = cols.includes("live") ? Math.max(COL_MIN.live, Math.ceil(need)) : 0;
  let over = live + sum(out) - room;
  if (over > 0) {
    const spare = Object.entries(out).reduce((a, [c, w]) => a + (w - COL_MIN[c]), 0);
    const k = spare > 0 ? Math.min(1, over / spare) : 0;
    for (const c of Object.keys(out)) out[c] = Math.max(COL_MIN[c], Math.floor(out[c] - (out[c] - COL_MIN[c]) * k));
    over = live + sum(out) - room;
  }
  if (cols.includes("live")) out.live = Math.max(COL_MIN.live, live - Math.max(0, over));
  return out;
}

// The widths to apply for a window `win`: the user's (`want`, null for the default) clamped to their range, then,
// while the list would be narrower than its columns' minimums, the panel gives way down to its minimum, then the
// sidebar. The stored widths stay as chosen, so a wider window gives them back. `sideMax`/`panelMax`: how wide each
// may be dragged now (the separators' aria-valuemax). The rail and an overlaid panel (below 1,200 px) take no list
// width; the overlay keeps its own cap (85 vw, app.css).
function fitWidths(win, want, o) {
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
  const beside = Boolean(o.panelOpen) && win >= 1200;
  const need = listMin(columnSet(win, o.panelOpen, true));
  let side = o.rail ? SIDE_W.rail : clamp(want.side == null ? SIDE_W.def : want.side, SIDE_W.min, SIDE_W.max);
  let panel = clamp(want.panel == null ? PANEL_W.def : want.panel, PANEL_W.min, PANEL_W.max);
  let over = side + (beside ? panel : 0) + need - win;
  if (over > 0 && beside) { const d = Math.min(over, panel - PANEL_W.min); panel -= d; over -= d; }
  if (over > 0 && !o.rail) { const d = Math.min(over, side - SIDE_W.min); side -= d; }
  const room = (others) => win - others - need;
  return {
    side, panel,
    sideMax: o.rail ? side : clamp(room(beside ? panel : 0), side, SIDE_W.max),
    panelMax: beside ? clamp(room(side), panel, PANEL_W.max) : PANEL_W.max,
  };
}

// The live-source line (§23.2, §22.10): where live states come from, whether there are any, and
// the "Why?" text for the degraded cases (`null` when the registry is read).
function liveSource(registry, hooks, configDir, open) {
  const state = registry && registry.state;
  if (state === "recognized") {
    return { text: `Live states from Claude Code · ${typeof open === "number" ? open : 0} open`, available: true, why: null };
  }
  const why = noOpenSessionsHint(registry, configDir);
  if (hooks && hooks.received > 0) return { text: "Live states from hooks only", available: true, why };
  return { text: "Live states unavailable", available: false, why };
}

// The sandbox as the daemon reports it, never in a stronger word: Landlock's status, and the
// socket filter (seccomp) on a line of its own unless it denies new sockets.
const SANDBOX_WORDS = { fully_enforced: "fully enforced", partially_enforced: "partially enforced", not_enforced: "not enforced", unverified: "unverified" };
const SECCOMP_WORDS = { socket_denied: "new sockets denied", unverified: "unverified", not_applied: "not applied" };
function sandboxLines(sb) {
  if (!sb) return [];
  const word = SANDBOX_WORDS[sb.status] || "unverified"; // a word this page does not know claims nothing
  const filter = SECCOMP_WORDS[sb.seccomp] || "unverified";
  const title = `As the daemon reports it. Landlock: ${word}${typeof sb.abi === "number" ? ` (ABI ${sb.abi})` : ""}. Socket filter (seccomp): ${filter}.`;
  const lines = [{ text: `Sandbox ${word}`, ok: sb.status === "fully_enforced", title }];
  if (sb.seccomp !== "socket_denied") lines.push({ text: `Socket filter ${filter}`, ok: false, title });
  return lines;
}

// The connection to the daemon: `connecting` until the first `ready`, then `live`, or `lost`.
const SERVICE_TEXT = { connecting: "Connecting…", live: "Running", lost: "Disconnected" };

// The notices (§23.2), most severe first: disconnected, monitoring degraded, the Git notice. The
// slot shows the first; the others are behind its details toggle.
function noticeList(link, monitoring, git) {
  const list = [];
  if (link === "lost") list.push({ key: "disconnected", summary: "Live updates are disconnected. Reconnecting…", details: [] });
  if (monitoring && monitoring.degraded) list.push({ key: "degraded", summary: degradedSummary(monitoring), details: monitoring.advice || [] });
  const g = gitNotice(git);
  if (g) list.push({ key: "git", ...g });
  return list;
}

// Whether a change of the notice slot waits (§23.2, maintainer 2026-12-03): the disconnected notice never
// waits, arriving or leaving (the slot keeps its height, so it moves nothing); a change of the degraded or
// Git notice waits while the pointer or focus is in the page. `shown`/`next`: the notices' keys.
// Called only when the slot's content changes.
function noticeWaits(shown, next, engaged) {
  if (shown.includes("disconnected") !== next.includes("disconnected")) return false;
  return Boolean(engaged);
}

// The Overview's subtitle (§23.3), with §9's wordings and its "—" while uncommitted is unknown.
function overviewSubtitle(stats) {
  if (!stats) return "";
  return `${plural(stats.total_projects, "project")} · ${uncommittedStat(stats).text} with uncommitted changes · ${recordedCount(stats.total_sessions)} in projects`;
}

// ---- v0.4: keyed rendering and live updates (REQUIREMENTS.md §23.6) ------------------------------

// The ids that keep their place when a list goes from `current` to `next` (ids in both, in the same
// relative order: a longest increasing subsequence of their old positions). Only the other elements
// move, so an element that stays keeps focus, hover and an open menu.
function keepInPlace(current, next) {
  const pos = new Map(current.map((id, i) => [id, i]));
  const seq = next.filter((id) => pos.has(id)).map((id) => pos.get(id));
  const tails = []; // tails[k]: index in `seq` of the smallest last element of a run of length k + 1
  const prev = new Array(seq.length);
  for (let i = 0; i < seq.length; i++) {
    let lo = 0;
    let hi = tails.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (seq[tails[mid]] < seq[i]) lo = mid + 1; else hi = mid;
    }
    prev[i] = lo > 0 ? tails[lo - 1] : -1;
    tails[lo] = i;
  }
  const keep = new Set();
  for (let i = tails.length ? tails[tails.length - 1] : -1; i >= 0; i = prev[i]) keep.add(current[seq[i]]);
  return keep;
}

// Whether two lists name the same projects in the same order.
function sameOrder(a, b) {
  return a.length === b.length && a.every((id, i) => id === b[i]);
}

// Whether a new order, or a project added or removed, is shown now, or waits ("Order updated ·
// Apply") until the pointer and keyboard focus have left the list and no menu is open (§23.6).
function reorderNow(pointerInList, focusInList, menuOpen) {
  return !pointerInList && !focusInList && !menuOpen;
}

// One timestamp format app-wide, never seconds (stop 4 review): a time of day "7:02 PM" (the browser's
// 12/24-hour habit), a date "Dec 3, 2026", and both "Dec 3, 2026, 7:02 PM".
function clockHM(t) {
  return new Date(t * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}
function dateText(t, withYear = true) {
  return new Date(t * 1000).toLocaleDateString([], withYear ? { year: "numeric", month: "short", day: "numeric" } : { month: "short", day: "numeric" });
}
function stamp(t) {
  return `${dateText(t)}, ${clockHM(t)}`;
}

// When a wait began (v0.4.1, §24.7): the time alone today, else with its date ("Dec 2, 5:32 PM"), and with the year
// when it is another year's.
function sinceClock(t, now) {
  if (calendarDaysAgo(t, now) === 0) return clockHM(t);
  const sameYear = new Date(t * 1000).getFullYear() === new Date(now * 1000).getFullYear();
  return `${dateText(t, !sameYear)}, ${clockHM(t)}`;
}

// "started 15:42" for an open session in the details panel (§23.5); with the date when it is not today
// ("started 21 Nov, 06:00"), so an old session is never read as one started this morning.
function startedText(t, now) {
  if (typeof t !== "number") return null;
  if (calendarDaysAgo(t, now) === 0) return `started ${clockHM(t)}`;
  return `started ${stamp(t)}`;
}

// ---- v0.4: the Overview (REQUIREMENTS.md §23.3) --------------------------------------------------

// The Overview's sections from the loaded (present, not hidden) projects. With live states: Waiting
// for me (needs approval, then needs your answer, then waiting for input; the longest waiting first
// within each), Working (working, background task) and Also open (state unknown). Then Continue where
// you left off (up to six projects with a recorded session not shown above, the newest latest session
// first) and Uncommitted changes (up to four present projects with uncommitted changes not in the live
// sections, newest activity first; `dirtyTotal` all of them, for "Show all N").
const ATTENTION = { needs_approval: 0, needs_input: 1, waiting: 2 };
const URGENT = new Set(["needs_approval", "needs_input"]);

// The state a project waits for you in: the most urgent of its sessions that need approval, an answer or
// input — whatever its other sessions do (one Working and one Waiting session wait for you; 2026-12-04:
// the Overview must list every project the sidebar's Waiting for me counts). null when none waits.
function attentionState(live) {
  return live ? Object.keys(ATTENTION).find((s) => live[s] > 0) || null : null;
}

// When that state began: the earliest entry for a timed state; for "waiting", the one session's time
// (the server sends no time for several). null when not known.
function attentionSince(live) {
  const st = attentionState(live);
  if (!st) return null;
  const t = live[TIMED_SINCE[st]];
  if (typeof t === "number") return t;
  return (live.sessions || 1) === 1 && typeof live.since === "number" ? live.since : null;
}

// A label for one of a project's states (`st`, which may not be its most urgent): that state with its time, and how
// many of the open sessions are in it — "Waiting for input · 1 of 2 open", "Needs approval · 4 min · 2 open" (all of
// them), or none with one.
function focusLabel(live, st, now) {
  const since = TIMED_SINCE[st];
  const base = since ? timedLabel(st, live[since], now) : LIVE_LABEL[st];
  const n = live.sessions || 1;
  const k = live[st] || 1;
  if (n <= 1) return base;
  return k >= n ? `${base} · ${n} open` : `${base} · ${k} of ${n} open`;
}

// A Waiting for me row's label: the state it waits for you in (`focusLabel`), or null when none waits.
function attentionLabel(live, now) {
  const st = attentionState(live);
  return st ? focusLabel(live, st, now) : null;
}

// The state a row leads with under a live filter (round 4: a filtered view explains the match): under "Waiting for
// me" the state it waits for you in, under "Working" working (or a background task) — whatever the project's most
// urgent state is; null otherwise (the row shows the project's own state).
function filterFocus(live, filter) {
  if (!live) return null;
  if (filter === "waiting") return attentionState(live);
  if (filter === "working") return live.working > 0 ? "working" : live.working_background > 0 ? "working_background" : null;
  return null;
}

// The other open sessions' states, as the secondary line of a focused row: "also 1 working", "also 1 needs approval,
// 1 waiting for input"; null when every open session is in the focused state.
function otherStates(live, focus) {
  if (!live || !focus) return null;
  const parts = Object.keys(LIVE_LABEL).filter((k) => k !== focus && live[k] > 0)
    .map((k) => (k === "unknown" ? `${live[k]} open, state unknown` : `${live[k]} ${LIVE_WORDS[k]}`));
  return parts.length ? `also ${parts.join(", ")}` : null;
}

// "since 16:00" on a Waiting for me row (restored after real use, 2026-12-04), or null when not known.
// "since at least …" when the server says the time is a lower bound (§24.1: the file was rewritten while ccwm was not
// reading it, or ccwm had just started).
function sinceText(live, now = Date.now() / 1000) {
  const t = attentionSince(live);
  return t === null ? null : `${sinceWord(live)} ${sinceClock(t, now)}`;
}

function sinceWord(live) {
  return live && live.since_at_least ? "since at least" : "since";
}

function overviewSections(list, liveAvailable) {
  const live = liveAvailable ? list.filter((p) => p.live && LIVE_LABEL[p.live.state]) : [];
  const since = (p) => { const t = attentionSince(p.live); return t === null ? Infinity : t; };
  // Every project with a session that waits for you, by its most urgent such session; the others once each.
  const waiting = live.filter((p) => attentionState(p.live))
    .sort((a, b) => ATTENTION[attentionState(a.live)] - ATTENTION[attentionState(b.live)] || since(a) - since(b));
  const rest = live.filter((p) => !attentionState(p.live));
  const working = rest.filter((p) => p.live.working > 0 || p.live.working_background > 0);
  const open = rest.filter((p) => !(p.live.working > 0 || p.live.working_background > 0));
  const shown = new Set(live.map((p) => p.id));
  const sessionAt = (p) => (p.sessions && p.sessions.latest && typeof p.sessions.latest.last_activity_at === "number" ? p.sessions.latest.last_activity_at : -Infinity);
  const cont = list.filter((p) => !shown.has(p.id) && !p.missing_since && p.sessions && p.sessions.count > 0)
    .sort((a, b) => sessionAt(b) - sessionAt(a)).slice(0, 6);
  const lastAt = (p) => { const a = p.activity || {}; const t = typeof a.last_at === "number" ? a.last_at : a.at; return typeof t === "number" ? t : -Infinity; };
  const dirtyAll = list.filter((p) => !p.missing_since && p.git && p.git.dirty);
  const dirty = dirtyAll.filter((p) => !shown.has(p.id)).sort((a, b) => lastAt(b) - lastAt(a)).slice(0, 4);
  return { waiting, working, open, cont, dirty, dirtyTotal: dirtyAll.length };
}

// B2 (§23.9): whether the project's latest recorded session is one of its open ones (the server says
// so by that session's state). Only then does a Waiting for me row show the title, and does the resume
// command — which resumes that session — start a second copy.
function latestIsOpen(p) {
  return Boolean(p && p.sessions && p.sessions.latest && p.sessions.latest.live);
}
// Whether the latest recorded session is open and, given a row's state (`focus`), in that very state — the session
// a Waiting for me row is about.
function latestIn(p, focus = null) {
  return latestIsOpen(p) && (!focus || p.sessions.latest.live.state === focus);
}
// A Waiting for me row's title: the latest recorded session's, only when that session is the row's (`latestIn`) —
// so with two open sessions the title never names the one that is not waiting (polish round, 2026-12-04).
function waitingTitle(p, focus = null) {
  return latestIn(p, focus) && p.sessions.latest.title ? p.sessions.latest.title : null;
}
const SECOND_COPY = "This session is open in another terminal; resuming starts a second copy.";
function secondCopyNote(p) {
  return latestIsOpen(p) ? SECOND_COPY : null;
}

// A chip's text after the name (§23.3): only the timed part of the label — "background task · 3 h";
// plain "Working" and an open session of unknown state have none.
function chipText(live, now) {
  if (!live || live.state !== "working_background") return null;
  const t = elapsedText(live.working_background_since, now);
  return t ? `background task · ${t}` : "background task";
}


// ---- v0.4: keyboard and the command palette (REQUIREMENTS.md §23.7) -------------------------------

// The keys, as the `?` sheet lists them.
const KEYS = [
  ["/", "Search projects"], ["Ctrl K", "Command palette (⌘K on a Mac)"], ["g o", "Go to Overview"], ["g p", "Go to Projects"],
  ["g u", "Go to Uncommitted"], ["↑ ↓  j k", "Move between rows (in the list)"], ["Enter", "Open the details (in the list)"],
  ["c", "Copy the resume command (in the list)"], ["Esc", "Close the details, the palette or a menu"], ["?", "These keys"],
];

// What a key press does (§23.7): `{ action, pending }`. Ctrl/⌘ K opens the palette always; the single-key
// shortcuts only while the user is not typing and the "Keyboard shortcuts" switch is on (WCAG 2.1.4). "g"
// starts a two-key sequence (`pending`), which the next key completes or drops.
function shortcutFor(key, mods, typing, enabled, pending) {
  if ((mods.ctrl || mods.meta) && !mods.alt && (key === "k" || key === "K")) return { action: "palette", pending: null };
  if (mods.ctrl || mods.meta || mods.alt || typing || !enabled) return { action: null, pending: null };
  if (pending === "g") return { action: { o: "overview", p: "projects", u: "uncommitted" }[key] || null, pending: null };
  if (key === "g") return { action: null, pending: "g" };
  if (key === "/") return { action: "search", pending: null };
  if (key === "?") return { action: "help", pending: null };
  return { action: null, pending: null };
}

// The palette's entries from the loaded, privacy-aware projects (§23.7): pages, filters, and per project
// "Open details", "Copy resume command" (with a session, not in privacy mode) and "Copy path" (not in privacy
// mode). It navigates, filters, opens details or copies — nothing else.
// The theme choices of this browser (the heading row's menu, Settings and the palette): value, label, icon.
const THEMES = [["dark", "Dark"], ["light", "Light"], ["system", "System"]];

// The heading row's theme switch (v0.4.0 final): on is dark. With the browser's choice "System" (Settings) it shows the
// system's current theme; flipping it always makes an explicit choice (`dark` or `light`).
function themeSwitchOn(theme, systemDark) {
  return theme === "dark" || (theme === "system" && Boolean(systemDark));
}
function themeAfterFlip(on) {
  return on ? "light" : "dark";
}

function paletteItems(projects, o) {
  const items = [
    { id: "go:overview", label: "Go to Overview", kind: "Page" }, { id: "go:projects", label: "Go to Projects", kind: "Page" },
    o.liveAvailable ? { id: "go:waiting", label: "Waiting for me", kind: "Page" } : null,
    { id: "go:uncommitted", label: "Uncommitted", kind: "Page" }, o.missing ? { id: "go:missing", label: "Missing", kind: "Page" } : null,
    { id: "go:settings", label: "Settings", kind: "Page" },
    ...ACTIVITY_SEGMENT.filter(([v]) => v !== "all").map(([v, l]) => ({ id: `activity:${v}`, label: `Show ${l === "Today" ? "active today" : l.toLowerCase()}`, kind: "Filter" })),
    ...FILTER_ITEMS.map(([k, l]) => ({ id: `filter:${k}`, label: l, kind: "Filter" })),
    ...(o.liveAvailable ? LIVE_FILTERS.map(([v, l]) => ({ id: `live:${v}`, label: `Show ${l === "Open" ? "open sessions" : l.toLowerCase()}`, kind: "Filter" })) : []),
    ...THEMES.map(([v, l]) => ({ id: `theme:${v}`, label: `Theme: ${l}`, kind: "Theme" })),
  ].filter(Boolean);
  // Round 4: two projects with the same name are told apart by a short path (`detail`), when privacy mode allows.
  const named = new Map();
  for (const p of projects) named.set(p.name, (named.get(p.name) || 0) + 1);
  for (const p of projects) {
    const detail = !o.privacy && named.get(p.name) > 1 && p.display_path ? truncatePath(p.display_path, PALETTE_PATH) : null;
    items.push({ id: `details:${p.id}`, label: `${p.name}`, kind: "Open details", detail });
    if (!o.privacy && p.sessions && p.sessions.count) items.push({ id: `copy:${p.id}`, label: `${p.name}`, kind: "Copy resume command", detail });
    if (!o.privacy && p.path) items.push({ id: `path:${p.id}`, label: `${p.name}`, kind: "Copy path", detail });
  }
  return items;
}
const PALETTE_PATH = 40;

// The palette's matches under a heading per kind (round 4: no kind repeated on every row): the groups in the order
// of their best match, the matches in theirs. Keyboard order is this order.
const PALETTE_GROUPS = { Page: "Pages", Filter: "Filters", Theme: "Theme", "Open details": "Projects",
  "Copy resume command": "Copy resume command", "Copy path": "Copy path" };
function paletteGroups(matches) {
  const groups = new Map();
  for (const it of matches) {
    if (!groups.has(it.kind)) groups.set(it.kind, { heading: PALETTE_GROUPS[it.kind] || it.kind, items: [] });
    groups.get(it.kind).items.push(it);
  }
  return [...groups.values()];
} // characters of a duplicate name's path in the palette, cut at a "/" from the start

// The entries that match `query` (every word, in the label, the kind or a duplicate's path), best first: the label
// exactly (round 4: an exact project name first), a label starting with the query, then a word starting with it,
// then anywhere; at most `limit`. Matching happens here, in the page: the query never reaches the server.
function paletteMatch(query, items, limit = 50) {
  const words = (query || "").toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return items.filter((i) => i.kind === "Page").slice(0, limit);
  const q = words.join(" ");
  const scored = [];
  for (const [n, i] of items.entries()) {
    const text = `${i.label} ${i.kind} ${i.detail || ""}`.toLowerCase();
    if (!words.every((w) => text.includes(w))) continue;
    const label = i.label.toLowerCase();
    const rank = label === q ? 0 : label.startsWith(q) ? 1 : label.split(/[\s\-_/.]+/).some((w) => w.startsWith(words[0])) ? 2 : 3;
    scored.push([rank, n, i]);
  }
  return scored.sort((a, b) => a[0] - b[0] || a[1] - b[1]).slice(0, limit).map((x) => x[2]);
}

// Why a project's Copy resume is disabled (2026-12-04, approved at stop 4: disabled with the reason, not left
// out): privacy mode — the command would hold the session's folder — or no recorded session. null: it copies.
function copyResumeBlocked(p, privacy) {
  if (privacy) return "Hidden in privacy mode";
  if (!p || !p.sessions || !p.sessions.count) return "No recorded session to resume";
  return null;
}

// What a list shows for Copy resume (round 3): "copy"; "disabled" with the reason in privacy mode (the command
// would hold the session's folder); "space" — nothing, its place kept — when there is no recorded session.
// Round 4: a Waiting for me row (`focus`: the state it waits for you in) offers it only when the command resumes the
// waiting session — the latest recorded one, open in that state; otherwise it would resume another session.
function copyResumeShown(p, privacy, focus = null) {
  if (privacy) return "disabled";
  if (!(p && p.sessions && p.sessions.count)) return "space";
  return focus && !latestIn(p, focus) ? "space" : "copy";
}

// Why a list's Copy resume copies nothing, for the keyboard's "c" (the button says it otherwise); null: it copies.
function copyResumeWhyNot(p, privacy, focus = null) {
  const shown = copyResumeShown(p, privacy, focus);
  if (shown === "copy") return null;
  if (shown === "disabled" || !(p && p.sessions && p.sessions.count)) return copyResumeBlocked(p, privacy);
  return "The waiting session is not the latest recorded one: open Details";
}

// What a resume command resumes, in words (round 4: every Copy resume names its target). `latest`: the project's
// latest recorded session (`sessions.latest`) or a session from the sessions listing.
function resumeTargetText(latest) {
  if (!latest) return null;
  return latest.title ? `${quotedTitle(latest.title)} (the latest session)` : "the latest session (untitled)";
}

// Copy resume copies only the session its label named (round 4): the listing's latest session must still have the
// title the list showed and, on a Waiting for me row, still be in the row's state. Otherwise a newer session was
// recorded (or the state moved) since the list was drawn, and nothing is copied.
function sameResumeTarget(p, item, focus = null) {
  const latest = p && p.sessions && p.sessions.latest;
  if (!latest || !item) return false;
  if ((latest.title || null) !== (item.title || null)) return false;
  return !focus || Boolean(item.live && item.live.state === focus);
}

// The open sessions of a project the panel's listing does not hold (stop 3 review; from v0.4.1 only those not
// recorded yet, or a second terminal on a listed one): "1 more open session".
function moreOpenText(n) {
  return `${n} more open ${n === 1 ? "session" : "sessions"}`;
}

// A live label while the page is disconnected (§23.6): the label as it was at the last message
// (a timed state counted to then, never further) and "as of HH:MM".
function staleLiveLabel(live, asOf) {
  return `${liveLabel(live, asOf)} · as of ${clockHM(asOf)}`;
}

// ---- v0.4: the Projects table and its toolbar (REQUIREMENTS.md §23.4) ----------------------------

// The table's columns for the window width, the details panel and whether live states are available.
// The renderer builds only these (and gives the group rows their number as `colspan`); CSS never hides
// cells. Panel closed: everything from 1,100 px, without Latest session below. Panel open beside the
// list (1,200 px and up): without Latest session and the actions (both are in the panel). Below
// 1,200 px the panel overlays the list, which keeps its closed set.
const COLUMNS = ["name", "live", "when", "git", "session", "acts"];
function columnSet(width, panelOpen, liveAvailable) {
  const beside = Boolean(panelOpen) && width >= 1200;
  return COLUMNS.filter((c) => {
    if (c === "live") return Boolean(liveAvailable);
    if (c === "session") return !beside && width >= 1100;
    if (c === "acts") return !beside;
    return true;
  });
}

// The Git column shows the counts per kind from a 1,600 px window with the panel closed; else
// "N changed".
function gitWide(width, panelOpen) {
  return width >= 1600 && !panelOpen;
}

// A project's Git cell: the branch (null when there is none to name), the tokens after it (text and
// a class: dirty, clean, muted) and the tooltip (the counts per kind, ahead/behind in words, the
// latest commit's subject). Ahead/behind (↑N ↓M) are never mixed with file counts.
function gitCell(git, wide) {
  const { branch, status } = gitParts(git);
  const commit = git && git.commit && git.commit.subject;
  const tipOf = (lines) => [...lines, commit ? `Latest commit: ${commit}` : null].filter(Boolean).join("\n");
  if (!git || GIT_SPECIAL_STATES.has(git.state)) return { branch, tokens: [{ text: status, cls: "muted" }], tip: tipOf([branch ? `${branch}: ${status}` : status]) };
  const kinds = [["staged", git.staged], ["modified", git.modified], ["untracked", git.untracked]].filter(([, n]) => n > 0);
  const changed = kinds.reduce((a, [, n]) => a + n, 0);
  const tokens = [];
  if (changed === 0) tokens.push({ text: "clean", cls: "clean" });
  else if (wide) for (const [k, n] of kinds) tokens.push({ text: `${n} ${k}`, cls: "dirty" });
  else tokens.push({ text: `${changed} changed`, cls: "dirty" });
  if (git.ahead) tokens.push({ text: `↑${git.ahead}`, cls: "muted", label: `${git.ahead} ahead` });
  if (git.behind) tokens.push({ text: `↓${git.behind}`, cls: "muted", label: `${git.behind} behind` });
  const counts = changed ? kinds.map(([k, n]) => `${n} ${k}`).join(", ") : "clean";
  const track = [git.ahead ? `${git.ahead} ahead` : null, git.behind ? `${git.behind} behind` : null].filter(Boolean).join(", ");
  const line = `${counts}${track ? `; ${track}` : ""}`;
  return { branch, tokens, tip: tipOf([branch ? `${branch}: ${line}` : line]) }; // no branch in privacy mode
}

// The Last activity cell: the newer of the file change and the latest session. Estimated only when
// that is a file time inferred from a scan; then the cell shows the phrase and a faint "estimated" on
// a second line (§9's wording). The tooltip: the exact time, the estimated note, the activity bucket,
// the last changed file and the file time, and the latest session's time.
function lastActivityCell(activity, sessions, now) {
  const a = activity || {};
  const at = typeof a.last_at === "number" ? a.last_at : a.at;
  if (typeof at !== "number") return { text: "Unknown", estimated: false, tip: "Last activity unknown" };
  const estimated = a.kind === "inferred" && at === a.at;
  const text = relativeTime(at, now, typeof a.last_at === "number" ? a.last_days_ago : a.days_ago);
  const [, both] = activityTip(a, sessions, now);
  const tip = [stamp(at), estimated ? ESTIMATED_NOTE : null, `Activity: ${STATUS_LABEL[a.status] || "Unknown"}`,
    a.path ? `Last changed file: ${a.path}` : null, both].filter(Boolean).join("\n");
  return { text, estimated, tip };
}

// The Latest session cell: the title (a quotation), "Untitled session" or "No sessions"; the tooltip
// holds the time and the recorded count.
function latestSessionCell(sessions, now) {
  const f = sessionFacts(sessions, now);
  if (!f) return { title: null, text: "No sessions", tip: "No Claude Code session recorded" };
  const tip = `Latest session ${f.when} · ${f.count}`;
  if (f.title) return { title: f.title, text: quotedTitle(f.title), tip: `${SESSION_TITLE_LABEL}: ${quotedTitle(f.title)}\n${tip}` };
  return { title: null, text: f.hidden ? "Title hidden" : "Untitled session", tip };
}

// The table's rows with the two group rows of "Show live sessions first" (§21.8): "Open sessions · N"
// before the page's first project with an open session and "No open session · N" (round 4; was "Everything
// else") before its first other one, N over the whole list. Only while the list really leads with its open sessions.
function withGroups(pageRows, allRows, liveFirst) {
  const open = allRows.filter((p) => p.live).length;
  const leads = allRows.every((p, i) => i === 0 || !p.live || allRows[i - 1].live);
  if (!liveFirst || open === 0 || !leads) return pageRows.map((p) => ({ project: p }));
  const out = [];
  let last = null;
  for (const p of pageRows) {
    const g = p.live ? "open" : "rest";
    if (g !== last) out.push({ group: g, label: g === "open" ? `Open sessions · ${open}` : `No open session · ${allRows.length - open}` });
    out.push({ project: p });
    last = g;
  }
  return out;
}

// The toolbar (§23.4): the activity segment (the value, its label and its `/stats` count), the
// Filters menu's checkboxes, the sorts.
const ACTIVITY_SEGMENT = [["all", "All", "total_projects"], ["today", "Today", "modified_today"], ["week", "This week", "modified_this_week"],
  ["inactive", "Inactive", "inactive"], ["dormant", "Dormant", "dormant"]];
const FILTER_ITEMS = [
  ["dirty", "Uncommitted changes"], ["sessions", "Has sessions"], ["missing", "Show missing"], ["missing_only", "Missing only"],
  ["unknown", "Unknown activity"], ["ignored", "Show hidden"],
];
const SORTS = [["activity", "Last activity"], ["file", "Last file change"], ["name", "Name"], ["commit", "Latest commit"], ["session", "Latest session"]];

// Whether a Filters item is on; and the state with it switched. "Missing only" and "Unknown activity"
// are activity values (one activity at a time, the segment's included).
function filterOn(state, key) {
  if (key === "missing_only") return state.activity === "missing";
  if (key === "unknown") return state.activity === "unknown";
  return Boolean(state[key]);
}
function withFilter(state, key, on) {
  if (key === "missing_only" || key === "unknown") {
    const value = key === "missing_only" ? "missing" : "unknown";
    return { ...state, activity: on ? value : (state.activity === value ? "all" : state.activity), page: 0 };
  }
  return { ...state, [key]: Boolean(on), page: 0 };
}

// The chips of the applied filters (the segment's own values show in the segment): { key, label }.
function filterChips(state) {
  const chips = FILTER_ITEMS.filter(([k]) => filterOn(state, k)).map(([key, label]) => ({ key, label }));
  const live = LIVE_FILTERS.find(([v]) => v === state.live);
  if (live) chips.push({ key: "live", label: live[1] });
  return chips;
}
function withoutChip(state, key) {
  return key === "live" ? { ...state, live: "", page: 0 } : withFilter(state, key, false);
}
// "Clear filters": every filter and the activity; search, sort and view stay.
function clearFilters(state) {
  return { ...state, activity: "all", dirty: false, missing: false, ignored: false, sessions: false, live: "", page: 0 };
}

// The result count: "25 projects · live sessions first".
function resultCount(n, liveFirst, liveAvailable) {
  return `${plural(n, "project")}${liveFirst && liveAvailable ? " · live sessions first" : ""}`;
}

if (typeof module !== "undefined") {
  module.exports = {
    columnSet, gitWide, gitCell, lastActivityCell, latestSessionCell, withGroups, ACTIVITY_SEGMENT, FILTER_ITEMS, SORTS,
    filterOn, withFilter, filterChips, withoutChip, clearFilters, resultCount,
    keepInPlace, sameOrder, reorderNow, clockHM, dateText, stamp, sinceClock, staleLiveLabel, startedText, moreOpenText,
    copyResumeBlocked, copyResumeShown, copyResumeWhyNot, resumeTargetText, sameResumeTarget, latestIn, overviewSections, chipText, elapsedText, URGENT, attentionState, attentionSince, attentionLabel, focusLabel, filterFocus, otherStates, listHeading, LIST_HEADINGS, sinceText, latestIsOpen, waitingTitle, secondCopyNote, SECOND_COPY,
    KEYS, shortcutFor, paletteItems, paletteMatch, THEMES, themeSwitchOn, themeAfterFlip, PALETTE_PATH, PALETTE_GROUPS, paletteGroups,
    parseFragmentToken, shouldRotate, describeDiscovery, readSession, shouldClearOnUnauthorized, preferStored,
    readPrefs, buildQuery, withView, withSort, relativeTime, gitSummary, paginate, reconnectDelay, wsUrl,
    plural, describeUnreadable, discoveryTitle, degradedSummary, truncatePath, calendarDaysAgo,
    withServerDefaults, privacySuffix, sessionParts, sessionSummary, resumeWarningText, durationText, promptStateText,
    describeScope, settingsPatch, changedSettings, restartNote, commitText,
    timedLabel, liveCounts, liveDescriptor, sessionLive, liveFilterLabel, noOpenSessionsHint, LIVE_FILTERS, APPROVAL_NOTE, PROVENANCE,
    liveLabel, recordedCount, activityTip, SORT_OPTIONS, ACTIVITY_FILTERS, RECORDED_TIP, RECORDED_STAT_TIP,
    changeTime, ESTIMATED_NOTE, escClosesPanel, trackingText, PRIVACY_TIP, searchPlaceholder, gitParts, gitLine, cardSessionLines, gitUnavailableReason, gitNotice, uncommittedStat, menuActions, stateTags, foundFrom, watchingText,
    STORAGE_KEY, PREFS_KEY, DEFAULT_QUERY,
    parseRoute, routeHash, routeOf, stateForRoute, withoutVisit, currentNav, withSideFilter, segmentPressed, withActivity, isRail, SIDE_W, PANEL_W, COL_MIN, LIST_CHROME, listMin, fitWidths, COL_SHARE, columnWidths, liveSource, sandboxLines, noticeList, noticeWaits, overviewSubtitle, DEFAULT_ROUTE, SERVICE_TEXT,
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

// Icons: 24-unit stroke drawings made for ccwm, built as SVG with createElementNS (no markup
// strings, no icon font, nothing fetched). Always decorative: the control's text names it.
const ICON_PATHS = {
  home: ["M3 11l9-7 9 7", "M5 10v10h14V10"],
  list: ["M8 6h13", "M8 12h13", "M8 18h13", "M3 6h.01", "M3 12h.01", "M3 18h.01"],
  bell: ["M6 8a6 6 0 0 1 12 0c0 7 3 8 3 8H3s3-1 3-8", "M10 20a2 2 0 0 0 4 0"],
  diff: ["M12 3v8", "M8 7h8", "M8 17h8", "M4 21h16"],
  folder: ["M3 6h6l2 2h10v11H3z"],
  gear: ["M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z", "M19 12a7 7 0 0 0-.1-1.2l2-1.5-2-3.4-2.3 1a7 7 0 0 0-2-1.2L14 3h-4l-.6 2.7a7 7 0 0 0-2 1.2l-2.3-1-2 3.4 2 1.5A7 7 0 0 0 5 12c0 .4 0 .8.1 1.2l-2 1.5 2 3.4 2.3-1a7 7 0 0 0 2 1.2L10 21h4l.6-2.7a7 7 0 0 0 2-1.2l2.3 1 2-3.4-2-1.5c.1-.4.1-.8.1-1.2z"],
  eye: ["M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12z", "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z"],
  refresh: ["M20 11a8 8 0 1 0-2.3 5.7", "M20 4v7h-7"],
  out: ["M9 4H5v16h4", "M14 8l4 4-4 4", "M18 12H9"],
  fold: ["M4 4h16v16H4z", "M9 4v16"],
  terminal: ["M4 5h16v14H4z", "M7 9l3 3-3 3", "M12 15h5"],
  copy: ["M9 9h11v11H9z", "M5 15H4V4h11v1"],
  search: ["M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14z", "M21 21l-5-5"],
  table: ["M4 6h16", "M4 12h16", "M4 18h16"],
  cards: ["M4 4h7v7H4z", "M13 4h7v7h-7z", "M4 13h7v7H4z", "M13 13h7v7h-7z"],
  up: ["M12 19V5", "M6 11l6-6 6 6"],
  down: ["M12 5v14", "M6 13l6 6 6-6"],
  branch: ["M6 3v12", "M18 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6z", "M6 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6z", "M18 9a9 9 0 0 1-9 9"],
};

function icon(name) {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", "ico");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  for (const d of ICON_PATHS[name]) {
    const path = document.createElementNS(NS, "path");
    path.setAttribute("d", d);
    svg.append(path);
  }
  return svg;
}

function startApp() {
  const appEl = document.getElementById("app");
  const sideEl = document.getElementById("side");
  const headEl = document.getElementById("page-head");
  const pageEl = document.getElementById("page");
  const bannersEl = document.getElementById("banners");
  const panelEl = document.getElementById("panel");
  const mainEl = document.getElementById("main");
  let session = readSession(window.localStorage);
  let prefs = readPrefs(window.localStorage);
  let page = "projects"; // "overview", "projects" or "settings"
  let state = { ...DEFAULT_QUERY, view: prefs.view, page: 0 };
  // The loaded projects, keyed by id (§23.6), and the listed ids in the server's order. A refetch
  // the user did not ask for may change the order while the pointer or focus is in the list: its
  // order then waits in `pendingOrder` ("Order updated · Apply"), while its data applies at once.
  let store = new Map();
  let order = [];
  let pendingOrder = null;
  let liveAsOf = null; // when live data last arrived (the disconnected labels' "as of HH:MM")
  let liveFirst = true; // the server's "Show live sessions first" (indicator.live_first), from Settings
  let selectedId = null; // the project whose details are open (the selected row)
  let rowFocusKey = null; // the table row that takes Tab (roving tabindex)
  // Whether the details panel is open beside or over the list (§23.5); set with the panel below.
  let panelOpen = () => false;
  // Whether live states are available (§23.2): the registry is read or hooks have reported. Until the
  // service status is known, a listed open session says so.
  const liveAvailable = () => (svc ? liveSource(registryStatus, svc.hooks, configDirAccess, stats && stats.live && stats.live.open).available
    : [...store.values()].some((p) => p.live));
  const listed = () => order.map((id) => store.get(id)).filter(Boolean);
  let stats = null;
  let status = null;
  let monitoring = null;
  let svc = null; // the last service status (the sidebar's status block)
  let link = "connecting"; // the WebSocket: `connecting` until the first `ready`, then `live` or `lost`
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
  const show = (...nodes) => { ui = null; pageEl.replaceChildren(...nodes); };

  // The page's heading (an h1) and its subtitle; `sub` is kept to update the subtitle in place.
  let headSub = null;
  function setHead(title, sub) {
    headSub = sub == null ? null : h("p", { class: "sub", text: sub });
    headEl.replaceChildren(...(title ? [h("h1", { text: title })] : []), ...(headSub ? [headSub] : []));
  }

  function savePrefs() { window.localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); }
  const priv = () => prefs.privacy === true;

  // ---- the sidebar (REQUIREMENTS.md §23.2) --------------------------------------------------------
  // Built once and updated in place, so an open theme menu, a focused item or an open "Why?"
  // survives every update.
  const side = buildSide();

  function buildSide() {
    const nav = {};
    const item = (key, ico, label, href) => {
      const count = h("span", { class: "count" });
      const note = h("span", { class: "sr-only" }); // a count's tooltip, for screen readers
      const a = h("a", { href, class: "nav-link", "data-nav": key, title: label },
        icon(ico), h("span", { class: "label", text: label }), count, note);
      a.addEventListener("click", (ev) => {
        if (ev.button !== 0 || ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.altKey) return; // a new tab follows the link
        ev.preventDefault();
        goTo(key);
      });
      nav[key] = { li: h("li", {}, a), a, count, note, label };
      return nav[key].li;
    };
    const row = (mark, ...rest) => h("div", { class: "row" }, mark, ...rest);
    const mark = () => h("span", { class: "mark", "aria-hidden": "true" });

    // Folding: an icon button beside the product name (round 3; on the rail, under "ccwm"), named by what it does.
    const fold = h("button", { type: "button", class: "icon-btn quiet fold" }, icon("fold"));
    fold.addEventListener("click", () => { prefs = { ...prefs, folded: !prefs.folded }; savePrefs(); updateRail(); });
    const serviceMark = mark();
    const service = h("span", { class: "txt", role: "status" });
    const discovery = h("span", { id: "discovery", class: "txt", role: "status" });
    const sandbox = h("div", { class: "rows" });
    const liveMark = mark();
    const live = h("span", { class: "txt" });
    const why = h("button", { type: "button", class: "why", "aria-expanded": "false", "aria-controls": "why-note", text: "Why?" });
    const whyNote = h("div", { id: "why-note", class: "why-note", role: "note", hidden: true });
    why.addEventListener("click", () => {
      const open = whyNote.hidden;
      whyNote.hidden = !open;
      why.setAttribute("aria-expanded", open ? "true" : "false");
    });
    const version = h("span", { class: "txt faint" });

    // "Jump to… Ctrl K" (§23.2): the command palette, by pointer too.
    const jump = h("button", { type: "button", class: "nav-link jump", "aria-keyshortcuts": "Control+K", title: "Jump to… (Ctrl K)",
      onclick: () => openPalette() }, icon("search"), h("span", { class: "label", text: "Jump to…" }), h("kbd", { class: "kbd", text: "Ctrl K" }));
    sideEl.append(
      h("div", { class: "brand" },
        h("span", { class: "brand-name", title: "CC Workspace Manager (ccwm)" },
          h("span", { class: "full", text: "CC Workspace Manager" }), h("span", { class: "short", "aria-hidden": "true", text: "ccwm" })),
        fold),
      jump,
      h("ul", { class: "nav" },
        item("overview", "home", "Overview", "#/overview"),
        item("projects", "list", "Projects", "#/projects"),
        item("waiting", "bell", "Waiting for me", "#/projects?live=waiting"),
        // Projects with at least one open session (2026-12-04; "active" stays file activity).
        item("open", "terminal", "Open sessions", "#/projects?live=open"),
        item("uncommitted", "diff", "Uncommitted", "#/projects?filter=uncommitted"),
        item("missing", "folder", "Missing", "#/projects?filter=missing")),
      // Settings at the foot, above the status card (v0.4.0 final); nothing new in between.
      h("ul", { class: "nav nav-end" }, item("settings", "gear", "Settings", "#/settings")),
      h("div", { class: "svc", "aria-label": "Service" },
        row(serviceMark, service),
        row(h("span", { class: "mark scan", "aria-hidden": "true" }), discovery),
        sandbox,
        row(liveMark, live, why),
        whyNote,
        row(null, version)));
    return { nav, fold, serviceMark, service, discovery, sandbox, liveMark, live, why, whyNote, version, whyKey: "" };
  }

  // ---- the heading row's tools (polish rounds 2 and 3): at the right end of every page's heading row, beside the
  // notice slot (no top bar), in a quiet style: Scan now and the privacy toggle (labelled), then, after a small gap,
  // the theme switch ("Dark", v0.4.0 final; it was a menu) and Sign out (an icon with its name and tooltip). The
  // theme (with System) and Sign out are in Settings too.
  const darkQuery = window.matchMedia("(prefers-color-scheme: dark)");
  const headTools = {
    scan: h("button", { type: "button", id: "refresh", class: "btn quiet", "data-tip": "Scan for projects now", onclick: () => scanNow() },
      icon("refresh"), h("span", { text: "Scan now" })),
    privacy: h("button", { type: "button", id: "privacy", class: "btn quiet privacy-toggle", "aria-pressed": "false",
      onclick: () => { prefs = { ...prefs, privacy: !priv() }; savePrefs(); privacyChanged(); } },
    icon("eye"), h("span", { class: "btn-label" })),
    signout: h("button", { type: "button", id: "signout", class: "icon-btn quiet", "aria-label": "Sign out", "data-tip": "Sign out",
      onclick: () => signOut() }, icon("out")),
    // A button with the switch role: Enter and Space flip it, its name is its label ("Dark"), its state aria-checked.
    theme: h("button", { type: "button", id: "theme", class: "btn quiet switch", role: "switch", "aria-checked": "false",
      onclick: () => setTheme(themeAfterFlip(themeSwitchOn(prefs.theme, darkQuery.matches))) },
    h("span", { class: "track", "aria-hidden": "true" }, h("span", { class: "thumb" })), h("span", { text: "Dark" })),
  };
  headEl.parentElement.append(h("div", { class: "head-tools" }, headTools.scan, headTools.privacy,
    h("span", { class: "head-gap", "aria-hidden": "true" }), headTools.theme, headTools.signout));
  darkQuery.addEventListener("change", () => { if (prefs.theme === "system") applyTheme(); });

  // This browser's theme (Dark, Light, System): from the heading row's switch, Settings or the palette.
  function setTheme(value) {
    prefs = { ...prefs, theme: value };
    savePrefs();
    applyTheme();
  }

  function applyTheme() {
    if (prefs.theme === "system") document.documentElement.removeAttribute("data-theme");
    else document.documentElement.setAttribute("data-theme", prefs.theme);
    const on = themeSwitchOn(prefs.theme, darkQuery.matches);
    headTools.theme.setAttribute("aria-checked", on ? "true" : "false");
    headTools.theme.dataset.tip = prefs.theme === "system"
      ? `Dark theme ${on ? "on" : "off"}, following the system (Settings → Theme); flip it to choose`
      : `Dark theme ${on ? "on" : "off"}`;
    for (const el of document.querySelectorAll('input[name="theme"]')) el.checked = el.value === prefs.theme; // Settings, when shown
  }

  // The privacy toggle says its state in words ("Privacy on", "Privacy off"); on, it takes the warning colours.
  function applyPrivacy() {
    headTools.privacy.setAttribute("aria-pressed", priv() ? "true" : "false");
    headTools.privacy.querySelector(".btn-label").textContent = priv() ? "Privacy on" : "Privacy off";
    headTools.privacy.dataset.tip = `${priv() ? "On" : "Off"}: ${PRIVACY_TIP}`;
    const q = document.getElementById("q");
    if (q) q.placeholder = searchPlaceholder(priv());
  }
  applyTheme();
  applyPrivacy();

  // The rail (§23.2): below 1,200 px, or folded by the user (remembered in this browser).
  function updateRail() {
    const wide = window.innerWidth >= 1200;
    appEl.classList.toggle("rail", isRail(window.innerWidth, prefs.folded, panelOpen()));
    // Below 1,200 px, and below 1,600 px with the panel open, the rail is not a choice.
    side.fold.hidden = !wide || (panelOpen() && window.innerWidth < 1600);
    const label = prefs.folded ? "Unfold the sidebar" : "Fold the sidebar";
    side.fold.setAttribute("aria-label", label);
    side.fold.dataset.tip = label;
    syncStatusMarks();
    applyWidths();
  }

  // ---- the resizable sidebar and details panel (polish round 2) ----------------------------------------
  // A separator on each one's inner edge: drag it, or focus it and press ←/→ (Shift: bigger steps), Home/End;
  // double-click resets. The widths are this browser's (prefs, non-sensitive), clamped to the window by
  // `fitWidths` so the table still fits; the folded rail has no separator.
  const handle = (kind, label, controls) => h("div", { class: `resizer resizer-${kind}`, role: "separator", tabindex: "0",
    "aria-orientation": "vertical", "aria-label": label, "aria-controls": controls,
    "data-tip": `${label}: drag, or ← →; double-click resets` });
  const resizers = { side: handle("side", "Resize the sidebar", "side"), panel: handle("panel", "Resize the details panel", "panel") };
  appEl.append(resizers.side, resizers.panel);
  let fitted = null; // the widths applied last (fitWidths)

  function applyWidths() {
    fitted = fitWidths(window.innerWidth, { side: prefs.sideWidth, panel: prefs.panelWidth },
      { rail: appEl.classList.contains("rail"), panelOpen: panelOpen() });
    appEl.style.setProperty("--side-w", `${fitted.side}px`);
    appEl.style.setProperty("--panel-w", `${fitted.panel}px`);
    for (const [kind, el, min, max] of [["side", resizers.side, SIDE_W.min, fitted.sideMax], ["panel", resizers.panel, PANEL_W.min, fitted.panelMax]]) {
      el.setAttribute("aria-valuenow", String(fitted[kind]));
      el.setAttribute("aria-valuemin", String(min));
      el.setAttribute("aria-valuemax", String(max));
    }
  }

  // Set one width (px), within what fits now; `save` stores it (at the end of a drag, on a key, on reset).
  function setWidth(kind, px, save = true) {
    const range = kind === "side" ? [SIDE_W.min, fitted.sideMax] : [PANEL_W.min, fitted.panelMax];
    const value = px === null ? null : Math.round(Math.max(range[0], Math.min(range[1], px)));
    prefs = { ...prefs, [kind === "side" ? "sideWidth" : "panelWidth"]: value };
    if (save) savePrefs();
    applyWidths();
  }

  for (const [kind, el] of Object.entries(resizers)) {
    // The width a pointer at `x` asks for: the sidebar grows to the right, the panel to the left.
    const widthAt = (x) => (kind === "side" ? x : window.innerWidth - x);
    el.addEventListener("pointerdown", (ev) => {
      if (ev.button !== 0) return;
      ev.preventDefault();
      el.setPointerCapture(ev.pointerId);
      hideTip(0);
      document.body.classList.add("resizing");
    });
    el.addEventListener("pointermove", (ev) => { if (el.hasPointerCapture(ev.pointerId)) setWidth(kind, widthAt(ev.clientX), false); });
    const end = (ev) => {
      if (!el.hasPointerCapture(ev.pointerId)) return;
      el.releasePointerCapture(ev.pointerId);
      document.body.classList.remove("resizing");
      savePrefs();
    };
    el.addEventListener("pointerup", end);
    el.addEventListener("pointercancel", end);
    el.addEventListener("dblclick", () => setWidth(kind, null));
    el.addEventListener("keydown", (ev) => {
      const step = ev.shiftKey ? 64 : 16;
      const grow = kind === "side" ? "ArrowRight" : "ArrowLeft";
      const shrink = kind === "side" ? "ArrowLeft" : "ArrowRight";
      const now = fitted[kind];
      let to = null;
      if (ev.key === grow) to = now + step;
      else if (ev.key === shrink) to = now - step;
      else if (ev.key === "Home") to = kind === "side" ? SIDE_W.min : PANEL_W.min;
      else if (ev.key === "End") to = kind === "side" ? fitted.sideMax : fitted.panelMax;
      else return;
      ev.preventDefault();
      setWidth(kind, to);
    });
  }
  updateRail();
  window.addEventListener("resize", updateRail);

  // Everything the sidebar shows, from the last stats, service status and connection state.
  function updateSide() {
    if (sideEl.hidden) return;
    const src = liveSource(registryStatus, svc && svc.hooks, configDirAccess, stats && stats.live ? stats.live.open : 0);
    const set = (key, value, shown = true, tip = "") => {
      const it = side.nav[key];
      it.li.hidden = !shown;
      it.count.textContent = value == null ? "" : String(value);
      it.count.title = tip;
      it.note.textContent = tip ? `. ${tip}` : "";
    };
    const dirty = stats ? uncommittedStat(stats) : null;
    set("projects", stats ? stats.total_projects : null);
    set("waiting", stats && stats.live ? stats.live.waiting_for_me : null, src.available);
    set("open", stats && stats.live ? stats.live.open : null, src.available);
    set("uncommitted", dirty ? dirty.text : null, true, (dirty && dirty.title) || "");
    set("missing", stats ? stats.missing : null, Boolean(stats && stats.missing > 0));
    // The attention colour whenever something waits for you (round 3; was: only for approval or an answer).
    side.nav.waiting.count.classList.toggle("hot", Boolean(stats && stats.live && stats.live.waiting_for_me > 0));
    const cur = currentNav(page, state);
    for (const [key, it] of Object.entries(side.nav)) {
      if (key === cur) it.a.setAttribute("aria-current", "page"); else it.a.removeAttribute("aria-current");
    }

    side.service.textContent = SERVICE_TEXT[link];
    side.serviceMark.dataset.state = link === "live" ? "ok" : link === "lost" ? "bad" : "wait";
    side.service.parentElement.dataset.tip = SERVICE_TEXT[link];
    side.discovery.textContent = describeDiscovery(status, now());
    const tip = discoveryTitle(status);
    side.discovery.parentElement.dataset.tip = tip || side.discovery.textContent;
    if (describeUnreadable(status)) {
      side.discovery.tabIndex = 0; // focusable, so the list of unreadable folders is reachable without a mouse
      side.discovery.setAttribute("aria-description", tip);
    } else {
      side.discovery.removeAttribute("tabindex");
      side.discovery.removeAttribute("aria-description");
    }
    side.sandbox.replaceChildren(...sandboxLines(svc && svc.sandbox).map((l) => h("div", { class: "row", "data-tip": `${l.text}. ${l.title}` },
      h("span", { class: "mark", "data-state": l.ok ? "ok" : "bad", "aria-hidden": "true" }), h("span", { class: "txt", text: l.text }))));
    side.live.textContent = src.text;
    side.live.parentElement.dataset.tip = src.text;
    side.liveMark.dataset.state = registryStatus && registryStatus.state === "recognized" ? "ok" : src.available ? "wait" : "bad";
    side.why.hidden = !src.why;
    const whyKey = src.why ? `${src.why.text}|${src.why.hooks}` : "";
    if (whyKey !== side.whyKey) {
      side.whyKey = whyKey;
      side.whyNote.replaceChildren(...(src.why ? [h("p", { text: src.why.text }),
        src.why.hooks ? h("p", {}, "Hooks are optional: ", h("code", { text: "ccwm hooks print" }),
          " prints Claude Code hooks that report sessions too (you add them to your Claude Code settings).") : null] : []).filter(Boolean));
      if (!src.why) { side.whyNote.hidden = true; side.why.setAttribute("aria-expanded", "false"); }
    }
    side.version.textContent = svc ? `v${svc.version} · local only, read-only` : "local only, read-only";
    syncStatusMarks();
  }

  // The status rows' dots (stop 4 review): on the rail, where the rows' text is not shown, each dot is an
  // image named by its row's text, focusable, with the row's tooltip; otherwise decorative.
  function syncStatusMarks() {
    const rail = appEl.classList.contains("rail");
    for (const row of sideEl.querySelectorAll(".svc .row")) {
      const mark = row.querySelector(":scope > .mark");
      const txt = row.querySelector(":scope > .txt");
      if (!mark) continue;
      const name = txt ? txt.textContent : "";
      if (rail) {
        mark.setAttribute("role", "img");
        mark.setAttribute("aria-label", name);
        mark.removeAttribute("aria-hidden");
        mark.setAttribute("tabindex", "0");
        mark.dataset.tip = row.dataset.tip || name;
        if (txt) txt.setAttribute("aria-hidden", "true");
      } else {
        for (const a of ["role", "aria-label", "tabindex", "data-tip"]) mark.removeAttribute(a);
        mark.setAttribute("aria-hidden", "true");
        if (txt) txt.removeAttribute("aria-hidden");
      }
    }
  }

  // Privacy mode changed (here or in another tab): every payload is refetched in the new mode.
  function privacyChanged() {
    applyPrivacy();
    renderPage(); // Copy resume and the rest follow at once, before the reload brings the private payloads
    if (ws && wsConnected) ws.send(JSON.stringify({ type: "privacy", on: priv() }));
    if (page === "settings") showSettings();
    else { reload(); }
    loadStatus();
    // Privacy mode changes what the panel may show: a prompt read before is dropped, not just hidden.
    if (panel) { panel = { ...panel, prompts: null }; loadPanel(); }
  }

  function saveSession(s) {
    session = { token: s.session_token, expires_at: s.expires_at, rotate_after: s.rotate_after };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(session));
    // A socket is bound to a token: rebind an open one to the new token. At sign-in there is none
    // yet (start() opens it; reconnecting here too closed the first socket while it connected).
    if (ws) reconnectSoon(0);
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
    closeMenu();
    sideEl.hidden = true;
    appEl.classList.add("signed-out");
    closePanel();
    svc = null;
    clearNotices();
  }

  function showUnauthenticated(message) {
    clearSession();
    setHead("Not signed in");
    show(
      h("section", { class: "state" },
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

  // The Overview reads the plain list (present, not hidden, by last activity), whatever Projects shows.
  const OVERVIEW_QUERY = { ...DEFAULT_QUERY };
  async function loadAll(query) {
    const all = [];
    let cursor = null;
    do {
      const got = await api(`/projects?${buildQuery(query, PAGE_LIMIT, cursor, priv())}`);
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
      datetime: new Date(activity.at * 1000).toISOString(), "data-tip": t.title, tabindex: "0",
      "aria-label": `Last change ${t.exact}, ${t.estimated ? ESTIMATED_NOTE.toLowerCase() : "observed"}`, text: t.text,
    });
  }

  // A path on one line, fitted to the element's width by `fitPaths` (cut at a "/"); `full` in the
  // tooltip.
  // The visible text is cut to fit (`fitPaths`); the whole path is in the tooltip and, as text, for
  // screen readers.
  function pathLine(shown, full, tag = "p", cls = "line path") {
    return h(tag, { class: cls, "data-tip": full, "data-path": shown, "data-fit": "" },
      h("bdi", { "aria-hidden": "true", text: shown }), h("span", { class: "sr-only", text: shown }));
  }

  function pathEl(p, tag = "p", cls = "line path") {
    const shown = p.display_path || p.path;
    if (!shown) return h(tag, { class: cls, text: "Path hidden (privacy mode)" });
    return pathLine(shown, p.path, tag, cls);
  }

  // Text cut short (a path shortened by `fitPaths`, a cell ending in "…") takes keyboard focus, so its
  // tooltip is reachable without a pointer (§23.4); text that fits does not add a tab stop.
  function fitFocus(root) {
    for (const el of root.querySelectorAll("[data-fit]")) {
      // In a table row that is not the current one, out of the Tab order like the row's other controls.
      if (el.closest('tr[data-key][tabindex="-1"]')) { el.setAttribute("tabindex", "-1"); continue; }
      const inner = el.querySelector(":scope > .live-label"); // a live label is cut inside the indicator
      const box = inner || el;
      const cut = el.dataset.path ? el.firstChild.textContent !== el.dataset.path : box.scrollWidth > box.clientWidth + 1;
      if (cut) el.setAttribute("tabindex", "0"); else el.removeAttribute("tabindex");
    }
  }

  // One polite status region for outcomes that have no visible text of their own ("Copied").
  const statusEl = h("div", { class: "sr-only", role: "status", "aria-live": "polite" });
  document.body.append(statusEl);
  function announce(text) {
    statusEl.textContent = "";
    setTimeout(() => { statusEl.textContent = text; }, 50);
  }

  // ---- actions on a project (§23.6) -------------------------------------------------------------
  // Buttons carry `data-act` and the project's `data-id`; one delegated listener reads the project
  // from the store at click time, so an element kept across live updates never acts on stale data.
  // Under the Waiting for me filter, the state a row waits for you in (Copy resume follows it, round 4); else null.
  const waitingFocus = (p) => (state.live === "waiting" ? filterFocus(p.live, "waiting") : null);
  const actionButton = (act, p, attrs, ...children) => h("button", { type: "button", "data-act": act, "data-id": p.id, ...attrs }, ...children);

  // Copy resume as every list shows it (cards, the table, the Overview): enabled, with the second-copy note when
  // the session is open; or disabled with the reason (`copyResumeBlocked`) — never a working copy in privacy mode.
  // `icon`: the table's icon button; else a button with an icon and a label.
  // Round 3: without a recorded session there is nothing to copy, so nothing shows — but the space stays, so every
  // card's and row's controls keep their places (a hidden, inert placeholder: no tab stop, nothing read).
  // Round 4: its tooltip and accessible name say which session it resumes (the latest recorded one); `focus`, on a
  // Waiting for me row, the state the row waits for you in (`copyResumeShown`; kept on the button for the copy).
  function copyResumeControl(p, icon_ = false, focus = null) {
    const shown = copyResumeShown(p, priv(), focus);
    const why = copyResumeBlocked(p, priv());
    const note = secondCopyNote(p);
    const target = resumeTargetText(p.sessions && p.sessions.latest);
    const attrs = shown === "space" ? { "aria-disabled": "true", "aria-hidden": "true", tabindex: "-1", inert: true }
      : why ? { "aria-disabled": "true", "aria-label": `Copy resume: ${why}`, "data-tip": why }
        : { "aria-label": `Copy the resume command of ${p.name}: resumes ${target}${note ? `. ${note}` : ""}`,
          "data-tip": `Copy resume: resumes ${target}${note ? `\n${note}` : ""}`, "data-focus": focus };
    const space = shown === "space" ? " placeholder" : "";
    return icon_ ? actionButton("copy-resume", p, { class: `icon-btn${space}`, ...attrs }, icon("copy"))
      : iconAction("copy-resume", p, `btn${space}`, "copy", "Copy resume", attrs);
  }

  // Copy the latest session's resume command: `{ said, detail, warn }` — "Copied" with the session it resumes and,
  // when that session is open, the second-copy warning; or why not ("No command", "Not copied", "Open details to
  // copy"); null when signed out. No prompt is read (B1). Round 4: only the session the list named is copied
  // (`sameResumeTarget`); `focus` is the Waiting for me row's state.
  async function copyResumeOf(p, focus = null) {
    // Whatever a button looks like (a click in the moment before a re-render), privacy mode copies nothing.
    if (copyResumeBlocked(p, priv())) return { said: copyResumeBlocked(p, priv()) };
    try {
      const s = await api(`/projects/${encodeURIComponent(p.id)}/sessions?limit=1`);
      const item = s.items[0];
      const cmd = item && item.resume && item.resume.command;
      if (!cmd) return { said: "No command" };
      if (!sameResumeTarget(p, item, focus)) {
        scheduleRefetch(); // the list catches up; the next click copies what it then names
        return { said: "Not copied", detail: "Its latest session changed since the list was drawn. Check the list, then copy again." };
      }
      await navigator.clipboard.writeText(cmd);
      const via = item.resume.via_continuation ? " — continued in a later session, which the command resumes" : "";
      return { said: "Copied", detail: `Copied: resumes ${resumeTargetText(item)}${via}`, warn: item.live ? SECOND_COPY : null };
    } catch (e) {
      return e.message === "unauthenticated" ? null : { said: "Open details to copy" };
    }
  }

  async function copyResume(btn, p) {
    const r = await copyResumeOf(p, btn.dataset.focus || null);
    if (r) copyFeedback(btn, r);
  }

  // "Copied" (or why not) for 2 s (§23.7): a text button's label, an icon button's tooltip. Round 4: beside the button,
  // its tooltip names the session copied and, when that session is open, the second-copy warning (4 s then). All of
  // it in the status region too.
  function copyFeedback(btn, r) {
    const tipText = [r.detail || r.said, r.warn].filter(Boolean).join("\n");
    announce(tipText);
    const ms = r.warn ? 4000 : 2000;
    const label = btn.querySelector(":scope > .btn-label"); // a button with an icon and a label
    const text = label ? label.textContent : null;
    if (label) label.textContent = r.said;
    const tip = btn.dataset.tip;
    btn.dataset.tip = tipText;
    showTip(btn);
    tipEl.classList.toggle("warn", Boolean(r.warn));
    setTimeout(() => {
      if (label) label.textContent = text;
      if (tip === undefined) delete btn.dataset.tip; else btn.dataset.tip = tip;
      if (tipFor === btn) hideTip(0);
    }, ms);
  }

  function detailsButton(p) {
    return actionButton("details", p, { class: "link small", "aria-label": `Details of ${p.name}`, text: "Details" });
  }

  document.addEventListener("click", (ev) => {
    const btn = ev.target.closest("[data-act]");
    if (!btn || btn.disabled || btn.getAttribute("aria-disabled") === "true") return;
    const id = btn.dataset.id;
    const p = store.get(id) || (panelProject && panelProject.id === id ? panelProject : null);
    if (!p) return;
    switch (btn.dataset.act) {
      case "copy-resume": copyResume(btn, p); break; // its `data-focus`: a Waiting for me row's state
      case "details": openDetail(p, btn); break;
      case "hide":
      case "unhide": closeMenu(); setIgnored(p, btn.dataset.act === "hide"); break;
      case "forget": forget(btn, p); break;
      default: break;
    }
  });

  // Shorten every path in `root` to what fits, at a "/" boundary. The paths are monospace, so
  // one character width (measured once) gives the number of characters that fit.
  function fitPaths(root) {
    const els = root.querySelectorAll("[data-path]");
    // (the first child is the visible text)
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

  // A Git cell or card line with its counts per kind and, as the fallback, "N changed" (round 3): `full` and `short`
  // are lists of nodes or texts. When both say the same, only one is kept. `fitGit` chooses after layout.
  function gitAlt(el, full, short) {
    const text = (list) => list.map((x) => (typeof x === "string" ? x : x.textContent)).join(" ");
    el.dataset.gitFit = "";
    if (text(full) === text(short)) { el.append(...full); return el; }
    el.dataset.gitAlt = "";
    el.append(h("span", { class: "alt-full" }, ...full), h("span", { class: "alt-short" }, ...short));
    return el;
  }
  // A card's Git line (`gitLine`'s text) as nodes: the branch, then the status as one piece, so a wrapped line breaks
  // between them.
  function gitLineNodes(git, compact) {
    const { branch, status } = gitParts(git, compact);
    const st = h("span", { class: "g-status", text: status });
    return branch ? [h("span", { text: branch }), GIT_SEP, st] : [st];
  }

  // The counts never clip (§23.4): the counts per kind where they fit on one line; else "N changed"; else the line
  // wraps (the branch, then the counts). Measured from the full form every time the width can have changed (each
  // render, the list's resize).
  function fitGit(root) {
    const cut = (el) => el.scrollWidth > el.clientWidth + 1;
    for (const el of root.querySelectorAll("[data-git-fit]")) {
      el.classList.remove("short", "wrap");
      if (cut(el) && el.hasAttribute("data-git-alt")) el.classList.add("short");
      if (cut(el)) el.classList.add("wrap");
    }
  }

  // Paths are fitted to their width when rendered; re-fit them (and which cut text takes focus) whenever `root`
  // changes width — a window resize, the details panel opening beside it. The Projects list and the Overview,
  // whose columns share the free width (polish round, 2026-12-04: a path fitted with the panel closed wrapped once
  // it opened).
  function refitOnResize(root, after = () => {}) {
    if (typeof ResizeObserver !== "function") return;
    let frame = 0;
    new ResizeObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => { fitPaths(root); fitFocus(root); after(); });
    }).observe(root);
  }

  // The table's column widths (`columnWidths`, polish round 2), from the longest Claude label on the page: the dot,
  // the gap and the label's whole text, plus the cell's padding. Set on the <col> elements, only when they change.
  function sizeColumns() {
    const t = ui && ui.content && ui.content.querySelector("table.pt");
    if (!t || !t.clientWidth) return;
    let need = 0;
    const lives = t.querySelectorAll("td.c-live > .live");
    if (lives.length) {
      const td = getComputedStyle(lives[0].parentElement);
      const pad = parseFloat(td.paddingLeft) + parseFloat(td.paddingRight);
      const gap = parseFloat(getComputedStyle(lives[0]).columnGap) || 0;
      for (const live of lives) {
        const dot = live.querySelector(".live-dot");
        const label = live.querySelector(".live-label");
        need = Math.max(need, (dot ? dot.offsetWidth : 0) + gap + (label ? label.scrollWidth : 0) + pad + 2);
      }
    }
    const cols = [...t.querySelectorAll("col")];
    const widths = columnWidths(t.clientWidth, cols.map((c) => c.className.slice(2)), need);
    for (const col of cols) {
      const w = widths[col.className.slice(2)];
      const v = typeof w === "number" ? `${w}px` : "";
      if (col.style.width !== v) col.style.width = v;
    }
  }

  // A missing project can be forgotten (ccwm's database only; its folder is already gone).
  // Two clicks, like "Clear session index": no blocking confirm dialog. `attrs` makes it a menu item.
  function forgetButton(p, attrs = {}) {
    return actionButton("forget", p, { class: "link small", "aria-label": `Forget ${p.name}`, text: "Forget",
      title: "Remove this missing project from ccwm (nothing on disk is touched)", ...attrs });
  }

  async function forget(btn, p) {
    const label = `Forget ${p.name}`;
    if (btn.dataset.armed !== "true") {
      btn.dataset.armed = "true";
      btn.textContent = "Confirm forget";
      btn.setAttribute("aria-label", `Confirm: ${label}`);
      setTimeout(() => { delete btn.dataset.armed; btn.textContent = "Forget"; btn.setAttribute("aria-label", label); }, 4000);
      return;
    }
    btn.disabled = true;
    try {
      await api(`/projects/${encodeURIComponent(p.id)}`, { method: "DELETE" });
      closeMenu();
      store.delete(p.id);
      order = order.filter((id) => id !== p.id);
      if (pendingOrder) pendingOrder = pendingOrder.filter((id) => id !== p.id);
      if (panel && panel.id === p.id) closePanel();
      renderContent();
    } catch (e) {
      if (e.message !== "unauthenticated") { btn.disabled = false; btn.textContent = "Not forgotten"; }
    }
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

  // A popover (fixed, in the top layer) under `anchor`, right-aligned with it (left-aligned with
  // `align` "left": the sidebar's menus); above it when the window has less than `room` px below.
  // The ⋯ menu, the theme menu and the activity tooltip use it.
  function placeUnder(pop, anchor, room, align = "right") {
    const r = anchor.getBoundingClientRect();
    const below = r.bottom + 4 + room <= window.innerHeight;
    if (align === "left") {
      pop.style.left = `${Math.max(4, r.left)}px`;
      pop.style.right = "auto";
    } else {
      pop.style.right = `${Math.max(4, document.documentElement.clientWidth - r.right)}px`;
    }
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

  function showTip(el) {
    if (el.hasAttribute("data-tip-cut") && el.scrollWidth <= el.clientWidth + 1) return; // a name that fits: no tooltip
    clearTimeout(tipTimer);
    tipEl.classList.remove("warn"); // copy feedback sets it after showing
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
  // Delegated (§23.6): an element kept across live updates keeps its tooltip, read from its
  // `data-tip` when shown. Hover, keyboard focus and a click (touch) show it.
  const tipTarget = (ev) => (ev.target instanceof Element ? ev.target.closest("[data-tip]") : null);
  document.addEventListener("mouseover", (ev) => { const el = tipTarget(ev); if (el && el !== tipFor) showTip(el); });
  document.addEventListener("mouseout", (ev) => {
    const el = tipTarget(ev);
    if (el && el === tipFor && !(ev.relatedTarget instanceof Node && el.contains(ev.relatedTarget))) hideTip(150);
  });
  document.addEventListener("focusin", (ev) => { const el = tipTarget(ev); if (el) showTip(el); });
  document.addEventListener("focusout", (ev) => { if (tipTarget(ev) === tipFor) hideTip(0); });
  // A click (a tap) shows the activity badge's tooltip, which has no other use; other buttons act.
  document.addEventListener("click", (ev) => { const el = tipTarget(ev); if (el && el.classList.contains("has-tip") && el.tagName === "BUTTON") showTip(el); });

  // The badge ("Today") and its hidden description, as two nodes to spread into a parent. Ids are
  // derived from the place and the project, so an updated element keeps pointing at its own.
  // `text`: what the badge shows (cards: the last activity's time; else the bucket, "Today").
  function activityBadge(p, cls, place, text) {
    const status = p.activity.status;
    const lines = [...activityTip(p.activity, p.sessions, now()), `Activity: ${STATUS_LABEL[status] || status}`];
    const id = `tip-${place}-${p.id}`;
    const badge = h("button", { type: "button", class: `${cls} has-tip`, "aria-describedby": id, "data-tip": lines.join("\n"),
      text: text || STATUS_LABEL[status] || status });
    return [badge, h("span", { id, hidden: true, text: lines.join(". ") })];
  }
  let openMenu = null;
  let renderPending = false;

  function closeMenu() {
    if (openMenu && openMenu.matches(":popover-open")) openMenu.hidePopover();
  }

  function menuItem(p, action) {
    const attrs = { role: "menuitem", tabindex: "-1", class: "menu-item" };
    if (action === "forget") return forgetButton(p, attrs);
    const hide = action === "hide";
    return actionButton(action, p, { ...attrs, text: hide ? "Hide" : "Unhide",
      title: hide ? "Hide this project and stop tracking it (nothing on disk changes)" : "Show this project in the list again" });
  }

  // `place` keeps ids unique per view ("t" table, "c" cards, …) and stable across updates.
  function moreMenu(p, place) {
    const id = `menu-${place}-${p.id}`;
    const btn = h("button", { type: "button", class: "more", popovertarget: id, "aria-haspopup": "menu", "aria-expanded": "false",
      "aria-controls": id, "aria-label": `More actions for ${p.name}`, title: "More actions", text: "⋯" });
    const menu = h("div", { id, class: "menu", role: "menu", popover: "auto", "aria-label": `Actions for ${p.name}` },
      ...menuActions(p).map((a) => menuItem(p, a)));
    menuKeys(btn, menu, "right");
    return [btn, menu];
  }

  // A button and its popover menu: placement, `aria-expanded`, focus on the first item, and the
  // keys (Up, Down, Home, End; Escape or Tab close it and return to the button; Up or Down on the
  // button opens it). Used by the ⋯ menus and the theme menu.
  function menuKeys(btn, menu, align) {
    const entries = () => [...menu.querySelectorAll('[role^="menuitem"]:not([disabled])')];
    menu.addEventListener("beforetoggle", (ev) => {
      if (ev.newState === "open") placeUnder(menu, btn, MENU_ROOM, align);
    });
    menu.addEventListener("toggle", (ev) => {
      const open = ev.newState === "open";
      btn.setAttribute("aria-expanded", open ? "true" : "false");
      if (open) {
        openMenu = menu;
        const first = menu.querySelector('[aria-checked="true"]') || entries()[0];
        if (first) first.focus();
        return;
      }
      if (openMenu === menu) openMenu = null;
      if (renderPending) { renderPending = false; renderContent(); }
      applyPending();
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
  }

  // The activity indicator of a project or a session: a decorative dot, a text label, and the
  // details in the tooltip and (for screen readers) after the label. Nothing without an open
  // session to show.
  // `focus`: show this state of the project rather than its most urgent one, with focusLabel's "k of n open" (a
  // Waiting for me row: one Working and one Waiting session wait for you). The tooltip still gives every session's
  // state.
  function liveEl(live, focus = null) {
    const stale = link === "lost" && typeof liveAsOf === "number";
    const d = liveDescriptor(focus ? { ...live, state: focus } : live, now(), stale ? liveAsOf : null);
    if (!d) return null;
    if (focus) d.label = stale ? `${focusLabel(live, focus, liveAsOf)} · as of ${clockHM(liveAsOf)}` : focusLabel(live, focus, now());
    // The whole state in the shared tooltip (hover; keyboard focus while the label is cut short) and,
    // after the label, for screen readers.
    const el = h("span", { class: d.cls, "data-tip": d.title, "data-fit": "" },
      h("span", { class: "live-dot", "aria-hidden": "true" }),
      h("span", { class: "live-label", text: d.label }),
      h("span", { class: "sr-only", text: `. ${d.title}` }));
    const since = TIMED_SINCE[live.state];
    if (!stale && !focus && since && typeof live[since] === "number") { // a focused label is re-rendered with its page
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
    if (link === "lost") return; // disconnected labels stand still (§23.6)
    for (const el of document.querySelectorAll(".live[data-timed-since]")) {
      const label = el.querySelector(".live-label");
      const state = el.dataset.state;
      if (!label || !TIMED_SINCE[state]) continue;
      const live = { state, [TIMED_SINCE[state]]: Number(el.dataset.timedSince), sessions: Number(el.dataset.open) };
      label.textContent = liveLabel(live, now());
    }
    if (page === "projects") sizeColumns(); // "· 9 min" became "· 10 min": the Claude column follows
  }

  // A line that may start with a recorded session title. The title is set apart as a quotation
  // (quotation marks, italics, named for screen readers and in the tooltip), so it cannot be read
  // as the state of the project.
  function titledLine(tag, cls, tip, title, rest) {
    const line = h(tag, { class: cls, "data-tip": tip });
    if (!title) {
      line.textContent = rest;
      return line;
    }
    line.append(
      h("span", { class: "sr-only", text: `${SESSION_TITLE_LABEL}: ` }),
      h("span", { class: "session-title", text: quotedTitle(title) }),
      rest ? ` · ${rest}` : "");
    return line;
  }



  // A card (§23.4, the secondary view): no nested boxes, no section labels. The head (name, last
  // activity), the live line under the name, the session lines (round 4: the session context before the
  // repository's), then under a rule the Git line (the latest commit's subject only in its tooltip and the panel:
  // polish round, 2026-12-04) and the path, then the footer — Details first while a session is open — with the
  // state tags and ⋯. The grid gives every card in a row the same height (§9). The card whose details are open is
  // selected (round 4), like the table's row.
  function card(p) {
    const git = p.git;
    // Under a live filter the card leads with the state that matched, the other sessions' states after it (round 4).
    const focus = filterFocus(p.live, state.live);
    const live = liveEl(p.live, focus);
    const more = otherStates(p.live, focus);
    const s = cardSessionLines(p.sessions, now());
    // The same controls in the same places on every card (stop 4 review): Details — filled only while a session waits
    // for the user (needs approval, an answer or input; round 3), outlined for Working and the rest — then Copy
    // resume (`copyResumeControl`), the tags and ⋯.
    const details = actionButton("details", p, { class: `btn${attentionState(p.live) ? " primary" : ""}`, "aria-label": `Details of ${p.name}`, text: "Details" });
    const copy = copyResumeControl(p, false, waitingFocus(p));
    const selected = selectedId === p.id;
    return h("li", { class: `card${p.missing_since ? " missing" : ""}${selected ? " selected" : ""}`, "aria-current": selected ? "true" : null },
      h("div", { class: "head" },
        nameText("", p.name, "h3"),
        ...activityBadge(p, "small muted activity", "c", lastActivityCell(p.activity, p.sessions, now()).text)),
      live ? h("p", { class: "line live-line" }, live, more ? h("span", { class: "live-more faint", text: ` · ${more}` }) : null) : null,
      h("div", { class: "sess" },
        // The title on a line of its own (it may end in "…"; its tooltip has it whole), then "11 min ago · 14
        // sessions", which is never cut ("recorded" is in the tooltip; stop 4 review).
        s.title ? titledLine("p", "line", `${sessionSummary(p.sessions, now())}\n${RECORDED_TIP}`, s.title, null) : null,
        h("p", { class: "line muted", "data-tip": s.count ? RECORDED_TIP : null,
          text: s.count ? `${s.first} · ${plural(p.sessions.count, "session")}` : s.first })),
      h("div", { class: "body" },
        gitAlt(h("p", { class: `line${git && git.dirty ? " dirty" : ""}`, "data-tip": gitCell(git, true).tip }),
          gitLineNodes(git, false), gitLineNodes(git, true)),
        pathEl(p)),
      h("div", { class: "foot" }, details, copy, h("span", { class: "spacer" }), stateTagsEl(p), ...moreMenu(p, "c")));
  }


  // ---- the Projects table (§23.4) ----------------------------------------------------------------
  // The renderer chooses the columns (`columnSet`); each column has its header, its width class and
  // its cell. Rows are keyed (§23.6): one row per project, and the two group rows of "Show live
  // sessions first", whose `colspan` is the number of columns shown.
  const COLUMN_HEAD = {
    name: () => sortHeader("Project", "name"),
    live: () => h("th", { scope: "col", text: "Live session" }), // round 4: says what the column holds (was "Claude")
    when: () => sortHeader("Last activity", "activity"),
    git: () => h("th", { scope: "col", text: "Git" }),
    session: () => sortHeader("Latest session", "session"),
    acts: () => h("th", { scope: "col" }, h("span", { class: "sr-only", text: "Actions" })),
  };

  function sortHeader(label, sort) {
    const current = state.sort === sort;
    const dir = state.order === "asc" ? "ascending" : "descending";
    return h("th", { scope: "col", "aria-sort": current ? dir : "none" },
      h("button", { type: "button", class: "th-sort", text: label,
        onclick: () => { state = withSort(state, sort); syncToolbar(); reload(); } },
        current ? h("span", { class: "arrow", "aria-hidden": "true", text: state.order === "asc" ? " ↑" : " ↓" }) : null));
  }

  // A cell's text that may end in "…": the whole text (or a richer one) in the shared tooltip, and
  // focusable while it is cut short (`fitFocus`), so the keyboard reaches the tooltip too.
  const fitText = (cls, text, tip) => h("span", { class: `cell-text ${cls}`, "data-fit": "", "data-tip": tip || text, text });
  // A project's name: cut with "…" when too long, and only then focusable and with its whole text in the tooltip
  // (`data-tip-cut`, round 3: a name that fits shows no tooltip). `fit` false: never focusable (inside a button).
  const nameText = (cls, name, tag = "span", fit = true) => h(tag, { class: `cell-text ${cls}`, "data-fit": fit ? "" : null, "data-tip": name,
    "data-tip-cut": "", text: name });

  const CELL = {
    name: (p) => h("td", { class: "c-name" }, h("div", { class: "nm" },
      h("span", { class: "nm-1" }, nameText("nm-text", p.name), ...stateTags(p).map((t) => h("span", { class: "tag", text: t }))),
      pathEl(p, "span", "nm-2 path"))),
    // Under a live filter: the state that matched, the other sessions' states on a second line (round 4).
    live: (p) => {
      const focus = filterFocus(p.live, state.live);
      const more = otherStates(p.live, focus);
      return h("td", { class: "c-live" }, liveEl(p.live, focus) || h("span", { class: "faint", "aria-label": "No open session", text: "—" }),
        more ? h("span", { class: "live-more faint", text: more }) : null);
    },
    when: (p) => {
      const c = lastActivityCell(p.activity, p.sessions, now());
      return h("td", { class: "c-when" }, h("span", { class: "when has-tip", tabindex: "0", "data-tip": c.tip },
        h("span", { class: "when-1", text: c.text }), c.estimated ? h("span", { class: "when-2 faint", text: "estimated" }) : null));
    },
    git: (p) => {
      const c = gitCell(p.git, gitWide(window.innerWidth, panelOpen()));
      const tokens = (list) => list.map((t) => h("span", { class: `tok ${t.cls}`, text: t.text, "aria-label": t.label || null }));
      return h("td", { class: "c-git" }, gitAlt(h("span", { class: "git", "data-tip": c.tip },
        c.branch ? h("span", { class: "branch", text: c.branch }) : null), tokens(c.tokens), tokens(gitCell(p.git, false).tokens)));
    },
    session: (p) => {
      const c = latestSessionCell(p.sessions, now());
      return h("td", { class: "c-sess" }, fitText(c.title ? "session-title" : "faint", c.text, c.tip));
    },
    acts: (p) => h("td", { class: "c-acts" }, h("span", { class: "reveal" }, copyResumeControl(p, true, waitingFocus(p)), ...moreMenu(p, "t"))),
  };


  // One row is current (roving tabindex): Tab enters the table there and goes through that row's controls,
  // then leaves; ↑/↓ change the current row. The other rows' controls are out of the Tab order (still
  // reachable: move to the row, then Tab), so a long table is not hundreds of tab stops.
  function row(p, cols, focusKey) {
    const current = p.id === focusKey;
    const tr = h("tr", { tabindex: current ? "0" : "-1", "aria-selected": selectedId === p.id ? "true" : null,
      "data-missing": p.missing_since ? "true" : null }, ...cols.map((c) => CELL[c](p)));
    if (!current) for (const el of tr.querySelectorAll('button, [tabindex="0"]')) el.setAttribute("tabindex", "-1");
    return tr;
  }

  // The header row; morphed on every render, so the sort shown follows the state (its buttons read
  // the state when clicked).
  const headRow = (cols) => h("tr", {}, ...cols.map((c) => COLUMN_HEAD[c]()));

  function groupRow(g, span) {
    return h("tr", { class: "group" }, h("th", { scope: "colgroup", colspan: String(span), text: g.label }));
  }

  function table(cols) {
    const tbody = h("tbody", {});
    // A click on a row (not on one of its controls) opens its details; Up and Down (j, k) move between
    // rows, Enter opens, c copies the resume command — only while a row has focus (§23.7).
    tbody.addEventListener("click", (ev) => {
      if (ev.target.closest("button, a, input, [data-act], .menu")) return;
      const tr = ev.target.closest("tr[data-key]:not(.group)");
      if (tr && store.has(tr.dataset.key)) openDetail(store.get(tr.dataset.key), tr);
    });
    tbody.addEventListener("focusin", (ev) => {
      const tr = ev.target.closest("tr[data-key]");
      if (!tr || tr.classList.contains("group") || tr.dataset.key === rowFocusKey) return;
      rowFocusKey = tr.dataset.key;
      // The rows' Tab order follows (morph keeps the focused element).
      queueMicrotask(() => renderContent());
    });
    tbody.addEventListener("keydown", (ev) => {
      const tr = ev.target;
      if (!(tr instanceof HTMLTableRowElement) || !tr.dataset.key || ev.ctrlKey || ev.metaKey || ev.altKey) return;
      if (!prefs.shortcuts && ["j", "k", "c"].includes(ev.key)) return; // the single-key ones follow the switch (2.1.4)
      const rows = [...tbody.querySelectorAll("tr[data-key]:not(.group)")];
      const i = rows.indexOf(tr);
      const go = (j) => { ev.preventDefault(); if (rows[j]) rows[j].focus(); };
      switch (ev.key) {
        case "ArrowDown": case "j": go(i + 1); break;
        case "ArrowUp": case "k": go(i - 1); break;
        case "Home": go(0); break;
        case "End": go(rows.length - 1); break;
        case "Enter": ev.preventDefault(); openDetail(store.get(tr.dataset.key), tr); break;
        case "c": {
          const btn = tr.querySelector('[data-act="copy-resume"]');
          const p = store.get(tr.dataset.key);
          const why = copyResumeWhyNot(p, priv(), waitingFocus(p));
          if (btn && !why) copyResume(btn, p); else announce(why || "No command");
          break;
        }
        default: break;
      }
    });
    return h("div", { class: "table-wrap" },
      h("table", { class: `pt${cols.includes("session") ? "" : " no-session"}` },
        h("colgroup", {}, ...cols.map((c) => h("col", { class: `w-${c}` }))),
        h("thead", {}, headRow(cols)),
        tbody));
  }



  // ---- the toolbar (§23.4): search, the activity segment, Filters and Sort menus, the view toggle;
  // below it the result count, the chips of the applied filters and "Clear filters" ----------------
  function menuButton(id, label, menu) {
    const btn = h("button", { type: "button", class: "tb-btn", id, popovertarget: menu.id, "aria-haspopup": "menu", "aria-expanded": "false",
      "aria-controls": menu.id }, label, h("span", { class: "caret", "aria-hidden": "true", text: " ▾" }));
    menuKeys(btn, menu, "left");
    return btn;
  }

  function buildToolbar() {
    const search = h("input", { type: "search", id: "q", placeholder: searchPlaceholder(priv()),
      "aria-label": "Search projects", value: state.q });
    let searchTimer = null;
    search.addEventListener("input", () => {
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => { state = { ...state, q: search.value, page: 0 }; reload(); }, SEARCH_DEBOUNCE_MS);
    });
    // Beside the details panel the search box stays a field you can type in (round 4; it was an icon that expanded
    // over the row): the activity segment gives way first, as one Activity menu.
    const searchBox = h("label", { class: "search", for: "q" }, icon("search"), search, h("kbd", { class: "kbd slash", "aria-hidden": "true", text: "/" }));
    const chooseActivity = (v) => {
      const live = state.live;
      state = withActivity(state, v);
      if (state.live !== live) { navigate(routeOf(state)); return; } // the route shows it
      syncToolbar(); reload();
    };
    const segment = h("div", { class: "seg seg-activity", role: "group", "aria-label": "Activity" },
      ...ACTIVITY_SEGMENT.map(([v, label]) => h("button", { type: "button", "data-activity": v, "aria-pressed": "false", onclick: () => chooseActivity(v) },
        h("span", { text: label }), h("span", { class: "n" }))));
    const activityMenu = h("div", { id: "activity-menu", class: "menu", role: "menu", popover: "auto", "aria-label": "Activity" },
      ...ACTIVITY_SEGMENT.map(([v, label]) => h("button", { type: "button", role: "menuitemradio", tabindex: "-1", class: "menu-item act-item",
        "data-activity": v, "aria-checked": "false", onclick: () => { activityMenu.hidePopover(); chooseActivity(v); } },
      h("span", { text: label }), h("span", { class: "n" }))));
    const activityBtn = menuButton("activity", h("span", {}, "Activity", h("span", { class: "act-name" })), activityMenu);
    activityBtn.classList.add("act-menu");

    // Filters: checkboxes that stay open for more than one choice; the live filters (one at a time,
    // part of the route) only while live states are available.
    const filtersMenu = h("div", { id: "filters-menu", class: "menu", role: "menu", popover: "auto", "aria-label": "Filters" },
      ...FILTER_ITEMS.map(([k, label]) => h("button", { type: "button", role: "menuitemcheckbox", tabindex: "-1", class: "menu-item", "data-filter": k,
        "aria-checked": "false", text: label, onclick: () => { state = withFilter(state, k, !filterOn(state, k)); syncToolbar(); reload(); } })),
      h("div", { class: "menu-sep", role: "separator", "data-live-only": "" }),
      ...LIVE_FILTERS.map(([v]) => h("button", { type: "button", role: "menuitemradio", tabindex: "-1", class: "menu-item", "data-live": v,
        "data-live-only": "", "aria-checked": "false", onclick: () => navigate({ page: "projects", live: state.live === v ? "" : v }) })));
    const sortMenu = h("div", { id: "sort-menu", class: "menu", role: "menu", popover: "auto", "aria-label": "Sort" },
      ...SORTS.map(([v, label]) => h("button", { type: "button", role: "menuitemradio", tabindex: "-1", class: "menu-item", "data-sort": v,
        "aria-checked": "false", text: label,
        onclick: () => { state = { ...state, sort: v, order: v === "name" ? "asc" : "desc", page: 0 }; sortMenu.hidePopover(); syncToolbar(); reload(); } })));
    const order = h("button", { type: "button", class: "tb-btn icon-btn", id: "order",
      onclick: () => { state = { ...state, order: state.order === "asc" ? "desc" : "asc", page: 0 }; syncToolbar(); reload(); } });
    const viewBtn = (v, label, glyph) => h("button", { type: "button", "aria-pressed": "false", "data-view": v, "aria-label": `${label} view`,
      "data-tip": `${label} view`, onclick: () => {
        state = withView(state, v);
        prefs = { ...prefs, view: state.view }; savePrefs();
        syncToolbar(); renderContent();
      } }, icon(glyph), h("span", { class: "sr-only", text: label }));
    const bar = h("div", { class: "tb", role: "search" },
      h("span", { class: "search-wrap" }, searchBox),
      segment, activityBtn, activityMenu,
      menuButton("filters", "Filters", filtersMenu), filtersMenu,
      h("span", { class: "sort-group" }, menuButton("sort", h("span", {}, "Sort", h("span", { class: "sort-name" })), sortMenu), order), sortMenu,
      h("span", { class: "spacer" }),
      h("div", { class: "seg", role: "group", "aria-label": "View" }, viewBtn("table", "Table", "table"), viewBtn("cards", "Cards", "cards")));
    const count = h("span", { class: "count-line" });
    const chips = h("ul", { class: "chips-list", "aria-label": "Applied filters" });
    const clear = h("button", { type: "button", class: "link small", text: "Clear filters",
      onclick: () => { state = clearFilters(state); navigate({ page: "projects", live: "" }); syncToolbar(); reload(); } });
    const meta = h("div", { class: "meta" }, count, chips, clear);
    return { bar, meta, count, chips, clear, search, searchBox, segment, activityBtn, activityMenu, filtersMenu, sortMenu, order };
  }

  // Scan now (the sidebar's status block): one request, then the button rests for 2 s.
  async function scanNow() {
    headTools.scan.disabled = true;
    try { await api("/refresh", { method: "POST" }); } catch (_) { /* the discovery line reports problems */ }
    setTimeout(() => { headTools.scan.disabled = false; }, 2000);
  }

  // Bring the toolbar in line with `state`, the counts and live availability.
  function syncToolbar() {
    if (!ui) return;
    const t = ui.tools;
    const pressed = segmentPressed(state);
    for (const b of [...t.segment.querySelectorAll("[data-activity]"), ...t.activityMenu.querySelectorAll("[data-activity]")]) {
      const [, , key] = ACTIVITY_SEGMENT.find(([v]) => v === b.dataset.activity);
      b.setAttribute(b.getAttribute("role") === "menuitemradio" ? "aria-checked" : "aria-pressed", pressed === b.dataset.activity ? "true" : "false");
      b.querySelector(".n").textContent = stats && typeof stats[key] === "number" ? String(stats[key]) : "";
    }
    // The Activity menu (beside the panel) names the activity shown; none under a sidebar item's filter.
    const act = ACTIVITY_SEGMENT.find(([v]) => v === pressed);
    t.activityBtn.querySelector(".act-name").textContent = act ? `: ${act[1]}` : "";
    t.activityBtn.setAttribute("aria-label", act ? `Activity: ${act[1]}` : "Activity");
    for (const b of t.filtersMenu.querySelectorAll("[data-filter]")) b.setAttribute("aria-checked", filterOn(state, b.dataset.filter) ? "true" : "false");
    const live = liveAvailable();
    for (const el of t.filtersMenu.querySelectorAll("[data-live-only]")) el.hidden = !live && !state.live;
    for (const b of t.filtersMenu.querySelectorAll("[data-live]")) {
      b.setAttribute("aria-checked", state.live === b.dataset.live ? "true" : "false");
      b.textContent = liveFilterLabel(b.dataset.live, stats);
    }
    for (const b of t.sortMenu.querySelectorAll("[data-sort]")) b.setAttribute("aria-checked", state.sort === b.dataset.sort ? "true" : "false");
    const sortLabel = (SORTS.find(([v]) => v === state.sort) || SORTS[0])[1];
    // The visible name may be left out beside the panel (CSS); the button's name and tooltip keep it.
    t.bar.querySelector(".sort-name").textContent = `: ${sortLabel}`;
    const sortBtn = document.getElementById("sort");
    sortBtn.setAttribute("aria-label", `Sort: ${sortLabel}`);
    sortBtn.dataset.tip = `Sort: ${sortLabel}`;
    const asc = state.order === "asc";
    const words = state.sort === "name" ? (asc ? "A to Z" : "Z to A") : (asc ? "Oldest first" : "Newest first");
    t.order.replaceChildren(icon(asc ? "up" : "down"), h("span", { class: "sr-only", text: words }));
    t.order.dataset.tip = `${words} (click to reverse)`;
    for (const b of t.bar.querySelectorAll("[data-view]")) b.setAttribute("aria-pressed", b.dataset.view === state.view ? "true" : "false");
    t.bar.querySelector(".slash").hidden = !prefs.shortcuts;
    t.search.setAttribute("aria-keyshortcuts", prefs.shortcuts ? "/" : "");
    const chips = filterChips(state);
    reconcile(t.chips, chips.map((c) => ({ key: c.key, build: () => h("li", { class: "fchip" }, c.label,
      h("button", { type: "button", "aria-label": `Remove the filter ${c.label}`, text: "×", onclick: () => {
        state = withoutChip(state, c.key);
        if (c.key === "live") navigate({ page: "projects", live: "" }); else { syncToolbar(); reload(); }
      } })) })));
    t.clear.hidden = chips.length === 0 && state.activity === "all";
    syncHeading();
    syncCount();
    syncAddress();
  }

  // The heading names what the list shows (round 4): "Waiting for me", "Open sessions", "Uncommitted", "Missing" or
  // "Projects".
  function syncHeading() {
    if (page !== "projects") return;
    const title = listHeading(state);
    const h1 = headEl.querySelector("h1");
    if (!h1 || h1.textContent !== title) setHead(title);
  }

  // "25 projects · live sessions first", and while a new order waits, "Order updated · Apply" (§23.6).
  function syncCount() {
    if (!ui) return;
    const n = listed().length;
    const parts = [{ key: "n", build: () => h("span", { text: resultCount(n, liveFirst, liveAvailable()) }) }];
    if (pendingOrder) {
      parts.push({ key: "order", build: () => h("span", { class: "order-note" }, " · Order updated · ",
        h("button", { type: "button", class: "link small", text: "Apply", onclick: () => applyPending(true) })) });
    }
    reconcile(ui.tools.count, parts);
  }

  function ensureLayout() {
    if (ui) return;
    const tools = buildToolbar();
    const content = h("div", { id: "content" });
    // A waiting order shows once the pointer and focus have left the list (§23.6).
    content.addEventListener("mouseleave", () => applyPending());
    content.addEventListener("focusout", () => setTimeout(() => applyPending(), 0)); // after focus has moved
    // The toolbar's wrapper is a size container: the activity segment gives way to the Activity menu when the row is
    // narrow, not only beside the panel (v0.4.0 final: the wider sidebar).
    pageEl.replaceChildren(h("div", { class: "tb-wrap" }, tools.bar), tools.meta, content);
    ui = { tools, content, frame: null };
    refitOnResize(content, () => { sizeColumns(); fitGit(content); });
    syncToolbar();
  }

  function renderStats() {
    syncToolbar();
    if (page === "overview") renderOverview();
    updateSide();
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
    return howFound(scanning);
  }

  // "How projects are found" (§9 States): no project at all.
  function howFound(scanning) {
    return h("section", { class: "state", "aria-labelledby": "t" },
      h("h2", { id: "t", text: scanning ? "Looking for projects…" : "No projects found" }),
      h("p", { text: "A folder is a project when a Claude Code session was started in it (or in a folder inside its Git repository), or when it contains a file named exactly CLAUDE.md (a symlink to a file inside the folder counts)." }),
      h("p", { text: "Hidden folders, node_modules, target, build, dist and similar generated folders are skipped, and symlinked folders are not followed." }),
      h("p", { text: `Searching: ${(status && status.roots && status.roots.length && status.roots[0].path ? status.roots.map((r) => r.path) : ["your home folder"]).join(", ")}` }));
  }

  // ---- keyed rendering (§23.6) ----------------------------------------------------------------
  // `morph` makes `a` look like the freshly built `b`, touching only what differs, so an element that
  // stays keeps focus, hover and its user state. Attributes the user or a popover owns are left
  // alone: a `<details>`'s `open`, a placed popover's `style`, a menu button's `aria-expanded`.
  const OWN_ATTRS = new Set(["open", "style", "aria-expanded"]);
  function morph(a, b) {
    if (a.isEqualNode(b)) return a;
    if (a.nodeType !== b.nodeType || a.nodeName !== b.nodeName || a.nodeType !== Node.ELEMENT_NODE) {
      if (a.nodeType === Node.TEXT_NODE && b.nodeType === Node.TEXT_NODE) { a.data = b.data; return a; }
      a.replaceWith(b);
      return b;
    }
    // `fitFocus` owns the tabindex of text that may be cut short.
    const own = (name) => OWN_ATTRS.has(name) || (name === "tabindex" && b.hasAttribute("data-fit"));
    for (const { name } of [...a.attributes]) if (!b.hasAttribute(name) && !own(name)) a.removeAttribute(name);
    for (const { name, value } of [...b.attributes]) if (a.getAttribute(name) !== value && !own(name)) a.setAttribute(name, value);
    const ac = [...a.childNodes];
    const bc = [...b.childNodes];
    // Children with keys (`data-key`) are matched by key, so one that appears or leaves (a panel
    // section) does not shift the others onto the wrong elements.
    if (bc.length && bc.every((n) => n.nodeType === Node.ELEMENT_NODE && n.dataset.key)) syncKeyed(a, bc);
    else if (ac.length !== bc.length) a.replaceChildren(...bc);
    else ac.forEach((n, i) => morph(n, bc[i]));
    return a;
  }

  // Make `container`'s children the keyed elements `fresh`, in that order: an element with the same
  // key is updated in place (`morph`), only those outside the longest run that keeps its order are
  // moved (`keepInPlace`), new ones are inserted, every other child removed.
  function syncKeyed(container, fresh) {
    const old = new Map([...container.children].filter((el) => el.dataset.key).map((el) => [el.dataset.key, el]));
    const want = fresh.map((f) => {
      const prev = old.get(f.dataset.key);
      return prev ? morph(prev, f) : f;
    });
    const wanted = new Set(want);
    for (const n of [...container.childNodes]) if (!wanted.has(n)) n.remove();
    const keep = keepInPlace([...container.children].map((el) => el.dataset.key), want.map((el) => el.dataset.key));
    let next = null;
    for (let i = want.length - 1; i >= 0; i--) {
      const el = want[i];
      if (el.parentNode !== container || !keep.has(el.dataset.key)) container.insertBefore(el, next);
      next = el;
    }
  }

  // The same for `entries` ({ key, build }): each built fresh, then synced by key.
  function reconcile(container, entries) {
    syncKeyed(container, entries.map((e) => {
      const el = e.build();
      el.dataset.key = e.key;
      return el;
    }));
  }

  // The list's frame for the current view and column set (the table or the card grid, the pager),
  // built once and kept while they stay, so its rows can be reconciled.
  function listFrame(cols) {
    const kind = state.view === "table" ? "table" : "cards";
    const key = kind === "table" ? `table:${cols.join(",")}` : kind;
    if (ui.frame && ui.frame.key === key && ui.frame.root.parentNode === ui.content) return ui.frame;
    const body = kind === "table" ? table(cols) : h("ul", { class: "cards" });
    const pager = h("nav", { class: "pager", "aria-label": "Pages" });
    const root = h("div", { class: "list" }, body, pager);
    ui.content.replaceChildren(root);
    ui.frame = { key, kind, root, pager, cols, rows: kind === "table" ? body.querySelector("tbody") : body,
      head: kind === "table" ? body.querySelector("thead tr") : null };
    return ui.frame;
  }

  function renderContent() {
    if (page !== "projects") return;
    // A live update waits while a menu in the list is open (it would close it); the toolbar's
    // menus change the list on purpose.
    if (openMenu && ui && ui.content.contains(openMenu)) { renderPending = true; return; }
    ensureLayout();
    renderStats();
    const list = listed();
    if (list.length === 0) {
      ui.frame = null;
      ui.content.replaceChildren(emptyState());
      return;
    }
    const cols = columnSet(window.innerWidth, panelOpen(), liveAvailable());
    const frame = listFrame(cols);
    if (frame.kind === "table") {
      const pg = paginate(list, state.page, TABLE_PAGE);
      state = { ...state, page: pg.page };
      frame.pager.hidden = pg.pages < 2;
      frame.pager.replaceChildren(...(pg.pages < 2 ? [] : [
        h("button", { type: "button", text: "Previous", disabled: pg.page === 0, onclick: () => { state = { ...state, page: pg.page - 1 }; renderContent(); } }),
        h("span", { class: "small", text: `Page ${pg.page + 1} of ${pg.pages}` }),
        h("button", { type: "button", text: "Next", disabled: pg.page >= pg.pages - 1, onclick: () => { state = { ...state, page: pg.page + 1 }; renderContent(); } })]));
      morph(frame.head, headRow(cols));
      const focusKey = pg.rows.some((p) => p.id === rowFocusKey) ? rowFocusKey : pg.rows[0].id;
      reconcile(frame.rows, withGroups(pg.rows, list, liveFirst && liveAvailable()).map((r) => (r.group
        ? { key: `g:${r.group}`, build: () => groupRow(r, cols.length) }
        : { key: r.project.id, build: () => row(r.project, cols, focusKey) })));
    } else {
      frame.pager.hidden = true;
      reconcile(frame.rows, list.map((p) => ({ key: p.id, build: () => card(p) })));
    }
    sizeColumns();
    fitGit(ui.content);
    fitPaths(ui.content);
    fitFocus(ui.content);
    if (tipFor && !document.contains(tipFor)) hideTip(0);
  }

  // Re-render when the window crosses a width that changes the column set or the Git column.
  for (const w of [1100, 1200, 1600]) {
    window.matchMedia(`(min-width: ${w}px)`).addEventListener("change", () => { if (page === "projects" && ui) renderContent(); });
  }

  // Whether a new order may show now (§23.6): not while the pointer is over the list, focus is in it
  // or a menu is open.
  const orderMayChange = () => !ui || !ui.content
    || reorderNow(ui.content.matches(":hover"), ui.content.contains(document.activeElement), Boolean(openMenu));

  // Show the waiting order: on "Apply", or once the pointer and focus have left the list.
  function applyPending(force = false) {
    if (!pendingOrder) return;
    if (!force && !orderMayChange()) return;
    order = pendingOrder;
    pendingOrder = null;
    store = new Map(order.filter((id) => store.has(id)).map((id) => [id, store.get(id)]));
    renderContent();
  }

  // ---- the notice slot (§23.2): one notice, the most severe; the others behind its toggle -------
  // The slot keeps one line's height whether it holds a notice or not, and an opened notice drops over
  // the page (CSS), so nothing below it ever moves. "Disconnected" shows and leaves at once; a change
  // of the degraded or Git notice waits while the pointer or keyboard focus is in the page, and shows
  // as soon as both have left (`noticeWaits`).
  let noticeKey = "";
  let noticeShown = [];
  let noticePending = false;
  const pageEngaged = () => pageEl.matches(":hover") || pageEl.contains(document.activeElement);

  function renderBanners() {
    const list = session ? noticeList(link, monitoring, gitStatus) : [];
    const key = JSON.stringify(list);
    if (key === noticeKey) { noticePending = false; return; }
    const keys = list.map((n) => n.key);
    if (noticeWaits(noticeShown, keys, pageEngaged())) { noticePending = true; return; }
    noticePending = false;
    noticeKey = key;
    noticeShown = keys;
    bannersEl.replaceChildren(...noticeEls(list));
  }

  function noticeEls(list) {
    if (list.length === 0) return [];
    const [first, ...rest] = list;
    if (first.details.length === 0 && rest.length === 0) {
      return [h("div", { class: "banner", role: "status" }, h("p", { text: first.summary }))];
    }
    // One line; the details (and the other notices) are behind a native disclosure toggle.
    const more = rest.length ? ` ${plural(rest.length, "more notice")} · Details` : " Details";
    return [h("details", { class: "banner" }, // #banners is aria-live already
      h("summary", {}, first.summary, h("span", { class: "small muted", text: more })),
      ...first.details.map((a) => h("p", { class: "small", text: a })),
      ...rest.map((n) => h("div", { class: "notice-more" },
        h("p", { class: "notice-title", text: n.summary }),
        ...n.details.map((a) => h("p", { class: "small", text: a })))))];
  }

  function clearNotices() {
    noticeKey = "";
    noticeShown = [];
    noticePending = false;
    bannersEl.replaceChildren();
  }

  const flushNotices = () => { if (noticePending && !pageEngaged()) renderBanners(); };
  pageEl.addEventListener("mouseleave", flushNotices);
  pageEl.addEventListener("focusout", () => setTimeout(flushNotices, 0)); // after focus has moved

  function showError(title, message) {
    if (page !== "projects") return;
    ensureLayout();
    ui.content.replaceChildren(h("section", { class: "state", role: "alert" },
      h("h2", { text: title }), h("p", { text: message }),
      h("button", { type: "button", text: "Retry", onclick: () => reload() })));
  }

  // ---- data loading ---------------------------------------------------------------------------

  // `live`: a refetch the user did not ask for (a live update, a reconnect). Its data applies at
  // once; a change of which projects are listed, or of their order, waits while the list is engaged
  // (§23.6). A search, a filter, a sort or a page the user chose applies at once.
  async function reload(opts = {}) {
    const seq = ++loadSeq;
    try {
      const [list, st] = await Promise.all([loadAll(page === "overview" ? OVERVIEW_QUERY : state), api("/stats")]);
      if (seq !== loadSeq) return; // a newer request superseded this one
      stats = st;
      liveAsOf = now();
      const ids = list.map((p) => p.id);
      const wait = opts.live && page === "projects" && order.length > 0 && !sameOrder(ids, order) && !orderMayChange();
      if (wait) {
        for (const p of list) store.set(p.id, p);
        pendingOrder = ids;
      } else {
        store = new Map(list.map((p) => [p.id, p]));
        order = ids;
        pendingOrder = null;
      }
      if (page === "projects") renderContent();
      else renderStats(); // the Overview and the sidebar's counts
    } catch (e) {
      if (e.message === "unauthenticated" || seq !== loadSeq) return;
      showError("Could not load projects", e.message);
    }
  }

  function scheduleRefetch() {
    clearTimeout(refetchTimer);
    refetchTimer = setTimeout(() => reload({ live: true }), REFETCH_DEBOUNCE_MS);
  }

  // A project message (§23.6): the full, privacy-aware project. A listed one is updated in place at
  // once; whether it still belongs in the list, and where, comes from the refetch.
  function patchProject(p) {
    if (p) schedulePanelRefresh(p.id);
    if (!p || !store.has(p.id)) return;
    store.set(p.id, p);
    liveAsOf = now();
    renderPage();
    updateSide();
  }

  // The current page's list, re-rendered in place (Projects or the Overview).
  function renderPage() {
    if (page === "projects") renderContent();
    else if (page === "overview") renderOverview();
  }

  async function loadStatus() {
    try {
      status = await api(`/discovery/status${privacySuffix(priv())}`);
      updateSide();
      svc = await api(`/service/status${privacySuffix(priv())}`);
      monitoring = svc.monitoring;
      gitStatus = svc.git;
      registryStatus = svc.registry || null;
      configDirAccess = (svc.sandbox && svc.sandbox.config_dir) || null;
      updateSide();
      renderBanners();
      // Live availability decides the Claude column, the live filters and the empty state's hint.
      if (page === "projects" && ui) renderContent();
    } catch (_) { /* the socket or the next reload reports problems */ }
  }

  // ---- live updates ---------------------------------------------------------------------------

  function reconnectSoon(delay) {
    if (!session) return;
    clearTimeout(wsTimer);
    if (ws) { const w = ws; ws = null; w.onclose = null; w.close(); }
    wsConnected = false; // a deliberate reconnect: `link` keeps its state until the socket answers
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
          link = "live";
          updateSide();
          renderBanners();
          reload({ live: true }); // a fresh snapshot after every (re)connect: live states come from it, never from local timers
          loadStatus();
          break;
        case "project":
          patchProject(msg.project);
          scheduleRefetch();
          break;
        case "project_removed":
        case "resync":
          scheduleRefetch();
          break;
        case "stats":
          stats = msg.stats;
          liveAsOf = now();
          renderStats();
          break;
        case "discovery":
          status = msg.status;
          updateSide();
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
      const wasLive = link === "live";
      link = "lost";
      updateSide();
      renderBanners();
      if (wasLive) renderPage(); // the live labels: muted, "as of HH:MM" (§23.6)
      if (ev.code === WS_CLOSE_UNAUTHORIZED) {
        // Rotated out or revoked: an API call tells which (a 401 signs this tab out).
        try { await api("/stats"); } catch (_) { return; }
      }
      wsTimer = setTimeout(connect, reconnectDelay(wsAttempt++));
    };
  }

  // Settings defaults (view, theme, privacy) for choices this browser has not made yet. Fetched
  // in privacy mode, so nothing hidden is requested before the privacy default is known.
  // Also reads "Show live sessions first" (the table's group rows and its count line).
  async function applyServerDefaults() {
    let stored = {};
    try { stored = JSON.parse(window.localStorage.getItem(PREFS_KEY) || "{}") || {}; } catch (_) { stored = {}; }
    let st = null;
    try {
      st = await api("/settings?privacy=1");
    } catch (e) {
      if (e.message === "unauthenticated") throw e;
    }
    if (st) applyIndicatorSettings(st.config);
    if (!(stored.view !== undefined && stored.theme !== undefined && typeof stored.privacy === "boolean")) {
      if (st) {
        prefs = withServerDefaults(prefs, st.config && st.config.ui, stored);
        state = { ...state, view: prefs.view };
      } else if (prefs.privacy === null) {
        prefs = { ...prefs, privacy: true }; // unknown default: hide
      }
    }
    applyTheme();
    applyPrivacy();
  }

  function applyIndicatorSettings(config) {
    liveFirst = !(config && config.indicator && config.indicator.live_first === false);
  }

  async function start() {
    sideEl.hidden = false;
    appEl.classList.remove("signed-out");
    link = "connecting";
    updateRail();
    const route = parseRoute(window.location.hash) || DEFAULT_ROUTE;
    page = route.page;
    if (route.page === "projects") state = stateForRoute(state, route, true);
    updateSide();
    setHead(null);
    show(h("p", { class: "muted", role: "status", text: "Loading…" }));
    try { await applyServerDefaults(); } catch (_) { return; }
    showRoute(route);
    loadStatus();
    reconnectSoon(0);
    renderBanners();
    clearInterval(rotationTimer);
    rotationTimer = setInterval(() => { ensureFreshToken(); }, ROTATION_CHECK_MS);
    clearInterval(liveTimer);
    // One 30 s timer (§23.6): the timed live labels, and the list's relative times (patched in place).
    liveTimer = setInterval(() => { refreshTimedLabels(); if (link !== "lost") renderPage(); }, 30 * 1000);
  }

  // ---- routes (§23.2) ---------------------------------------------------------------------------
  // The hash names the page and at most the live filter; Back and Forward move between them.

  // The hash this page itself is moving to: its hashchange keeps the state the caller set. Any other hashchange (an
  // address typed, Back, Forward) applies the address (§24.2).
  let pendingHash = null;

  function navigate(route) {
    const hash = routeHash(route);
    if (window.location.hash !== hash) { pendingHash = hash; window.location.hash = hash; } // the hashchange shows it
    else showRoute(route);
  }

  // A sidebar item: a page, or Projects with the item's filter (§23.2: not pages).
  function goTo(key) {
    if (key === "overview" || key === "settings") { navigate({ page: key, live: "", filter: "" }); return; }
    state = withSideFilter(state, key);
    ui = null; // the toolbar is rebuilt from the new filters
    navigate(routeOf(state));
  }

  // `external`: an address the page did not move to itself — it names the list (§24.2).
  function showRoute(route, external = false) {
    closeMenu();
    hideTip(0);
    if (route.page !== page) closePanel(true); // the panel belongs to the page it was opened on (§24.6)
    if (page === "projects" && route.page !== "projects") state = withoutVisit(state); // leaving Projects ends the visit
    if (route.page === "settings") { showSettings(); return; }
    if (route.page === "overview") { showOverview(); return; }
    if (external) {
      state = stateForRoute(state, route, page !== "projects");
      ui = null; // the toolbar is rebuilt from the address's filters
    } else {
      state = { ...state, live: route.live, page: state.live === route.live ? state.page : 0 };
    }
    const sameList = page === "projects" && ui;
    if (sameList) { syncToolbar(); updateSide(); reload(); return; }
    showProjects();
  }

  // The address names the list shown (§24.2): a change of filter on Projects updates it in place (no history step).
  // Only while the address is a Projects one and no move is under way (a move names its own address; a sign-in link
  // or another page's address is never rewritten).
  function syncAddress() {
    if (page !== "projects" || pendingHash !== null) return;
    if ((parseRoute(window.location.hash) || {}).page !== "projects") return;
    const hash = routeHash(routeOf(state));
    if (window.location.hash !== hash) window.history.replaceState(null, "", hash);
  }

  window.addEventListener("hashchange", () => {
    if (window.location.hash.startsWith("#bt=")) { // a sign-in link opened in this tab
      const token = parseFragmentToken(window.location.hash);
      if (token) signIn(token);
      else window.history.replaceState(null, "", window.location.pathname + window.location.search);
      return;
    }
    const external = pendingHash !== window.location.hash;
    pendingHash = null;
    if (session) showRoute(parseRoute(window.location.hash) || DEFAULT_ROUTE, external);
  });

  // ---- the Overview (§23.3) --------------------------------------------------------------------
  // A reading column: Waiting for me, Working and Also open (only with live states and something in
  // them), Continue where you left off, Uncommitted changes. Sections and rows are keyed (§23.6); the
  // Overview changes at once (no waiting order). Actions go through the delegated listener.
  let ovEl = null;

  function showOverview() {
    page = "overview";
    ui = null;
    ovEl = h("div", { class: "ov" });
    // The wrapper is the size container the two-column layout asks (round 3): only the Overview is contained.
    pageEl.replaceChildren(h("div", { class: "ov-wrap" }, ovEl));
    refitOnResize(ovEl);
    setHead("Overview", overviewSubtitle(stats));
    renderOverview();
    updateSide();
    reload();
  }

  const secHead = (id, title, count, link) => h("div", { class: "sec-h" }, h("h2", { id, text: title }),
    typeof count === "number" ? h("span", { class: "n", text: String(count) }) : null, h("span", { class: "spacer" }), link || null);
  const sideLink = (text, key) => h("button", { type: "button", class: "link small", text, onclick: () => goTo(key) });

  // A button-styled action with an icon; its label is a span, so copy feedback can replace it.
  const iconAction = (act, p, cls, glyph, label, attrs = {}) => actionButton(act, p, { class: cls, ...attrs }, icon(glyph), h("span", { class: "btn-label", text: label }));
  function attentionRow(p) {
    const focus = attentionState(p.live);
    const urgent = URGENT.has(focus);
    const title = waitingTitle(p, focus);
    const what = [sinceText(p.live, now()), otherStates(p.live, focus)].filter(Boolean).join(" · "); // "since 16:00 · also 1 working"
    // Three columns shared by every row (a subgrid): the name over the title, which takes the free width; the state
    // over "since"; the actions. State, time and actions sit together, never spread across the row.
    return h("div", { class: `attn-row ${urgent ? "urgent" : "waiting"}` },
      h("span", { class: "who" }, nameText("name", p.name),
        // The title only when the latest recorded session is the open one in this state (B2), as a quotation.
        title ? h("span", { class: "cell-text session-title small", "data-fit": "", "data-tip": `${SESSION_TITLE_LABEL}: ${quotedTitle(title)}`, text: quotedTitle(title) }) : null),
      h("span", { class: "attn-state" }, liveEl(p.live, focus),
        what ? h("span", { class: "what faint", text: what }) : null),
      h("span", { class: "acts" },
        actionButton("details", p, { class: "btn primary", "aria-label": `Details of ${p.name}`, text: "Details" }), // every row here waits for you
        copyResumeControl(p, false, focus))); // only when it resumes the waiting session (round 4)
  }

  function chip(p) {
    const stale = link === "lost" && typeof liveAsOf === "number";
    const d = liveDescriptor(p.live, now(), stale ? liveAsOf : null);
    const extra = stale ? `as of ${clockHM(liveAsOf)}` : chipText(p.live, now());
    return actionButton("details", p, { class: "chip", "aria-label": `${p.name}: ${d.label}. Details`, "data-tip": d.title },
      h("span", { class: d.cls }, h("span", { class: "live-dot", "aria-hidden": "true" })),
      h("span", { text: p.name }), extra ? h("span", { class: "muted", text: `· ${extra}` }) : null);
  }

  function gitBrief(git) {
    const c = gitCell(git, true);
    return h("span", { class: "git stack", "data-tip": c.tip },
      c.branch ? h("span", { class: "branch", text: c.branch }) : null,
      h("span", { class: "toks" }, ...c.tokens.map((t) => h("span", { class: `tok ${t.cls}`, text: t.text, "aria-label": t.label || null }))));
  }

  function continueRow(p) {
    const s = latestSessionCell(p.sessions, now());
    const f = sessionFacts(p.sessions, now());
    return h("li", { class: "cont-row" },
      h("div", { class: "who" }, nameText("name", p.name), pathEl(p, "span", "path cell-path")),
      h("div", { class: "story" }, h("span", { class: `cell-text ${s.title ? "session-title" : "faint"}`, "data-fit": "", "data-tip": s.tip, text: s.text }),
        h("span", { class: "when", "data-tip": RECORDED_TIP, text: `Last session ${f.when} · ${p.sessions.count} recorded` })),
      gitBrief(p.git),
      h("span", { class: "acts" },
        copyResumeControl(p),
        actionButton("details", p, { class: "icon-btn", "aria-label": `Details of ${p.name}`, "data-tip": "Details", text: "›" })));
  }

  function dirtyTile(p) {
    const a = lastActivityCell(p.activity, p.sessions, now());
    return actionButton("details", p, { class: "dirty-tile", "aria-label": `${p.name}: uncommitted changes. Details` },
      // One line: only the name gives way ("…", the whole name in the tooltip); the time and the tag never wrap.
      h("span", { class: "tile-1" }, nameText("", p.name, "b", false), h("span", { class: "faint", text: `· ${a.text}` }),
        p.activity && p.activity.status === "dormant" ? h("span", { class: "tag", text: "dormant" }) : null),
      gitBrief(p.git));
  }

  // The subtitle's three statistics keep §9's tooltips, also as screen-reader text (§23.10).
  function overviewSub() {
    if (!stats) return [];
    const dirty = uncommittedStat(stats);
    const part = (text, tip) => (tip ? h("span", { "data-tip": tip }, text, h("span", { class: "sr-only", text: ` (${tip})` })) : h("span", { text }));
    return [part(plural(stats.total_projects, "project")), " · ", part(`${dirty.text} with uncommitted changes`, dirty.title),
      " · ", part(`${recordedCount(stats.total_sessions)} in projects`, RECORDED_STAT_TIP)];
  }

  function renderOverview() {
    if (headSub && page === "overview") {
      const fresh = h("p", { class: "sub" }, ...overviewSub());
      if (!headSub.isEqualNode(fresh)) headSub.replaceChildren(...fresh.childNodes);
    }
    if (page !== "overview" || !ovEl) return;
    const list = listed();
    if (list.length === 0 && stats) {
      ovEl.replaceChildren(howFound(status && status.phase === "scanning"));
      return;
    }
    if (ovEl.firstElementChild && ovEl.firstElementChild.classList.contains("state")) ovEl.replaceChildren();
    const o = overviewSections(list, liveAvailable());
    const blocks = [];
    if (o.waiting.length) {
      blocks.push({ key: "waiting", build: () => h("section", { class: "ov-sec ov-waiting", "aria-labelledby": "ov-waiting" },
        secHead("ov-waiting", "Waiting for me", o.waiting.length),
        keyedBox("div", "attn", o.waiting, attentionRow)) });
    }
    if (o.working.length || o.open.length) {
      blocks.push({ key: "work", build: () => h("section", { class: "ov-sec work ov-work", "aria-label": "Working and other open sessions" },
        o.working.length ? h("div", { class: "working-line" }, h("span", { class: "lead", text: "Working" }), keyedBox("span", "chips", o.working, chip)) : null,
        o.open.length ? h("div", { class: "working-line" }, h("span", { class: "lead", text: "Also open" }), keyedBox("span", "chips", o.open, chip)) : null) });
    }
    if (o.cont.length) {
      blocks.push({ key: "cont", build: () => h("section", { class: "ov-sec ov-cont", "aria-labelledby": "ov-cont" },
        secHead("ov-cont", "Continue where you left off", null, sideLink("All projects", "projects")),
        keyedBox("ul", "cont", o.cont, continueRow)) });
    }
    if (o.dirty.length) {
      blocks.push({ key: "dirty", build: () => h("section", { class: "ov-sec ov-dirty", "aria-labelledby": "ov-dirty" },
        secHead("ov-dirty", "Uncommitted changes", o.dirtyTotal, sideLink(`Show all ${o.dirtyTotal}`, "uncommitted")),
        keyedBox("div", "dirty-list", o.dirty, dirtyTile)) });
    } else if (o.dirtyTotal) {
      // All of them are in the live sections above: one compact line, no tile area (stop 3a review).
      blocks.push({ key: "dirty-line", build: () => h("section", { class: "ov-sec ov-line", "aria-labelledby": "ov-dirty" },
        h("p", {}, h("span", { id: "ov-dirty", class: "ov-line-h", text: "Uncommitted changes" }),
          ` · All ${o.dirtyTotal} shown above · `, sideLink("Show all", "uncommitted"))) });
    }
    reconcile(ovEl, blocks);
    fitPaths(ovEl);
    fitFocus(ovEl);
    if (tipFor && !document.contains(tipFor)) hideTip(0);
  }

  // A container whose children are keyed by project id (morph then matches them by key).
  function keyedBox(tag, cls, items, build) {
    return h(tag, { class: cls }, ...items.map((p) => { const el = build(p); el.dataset.key = p.id; return el; }));
  }

  async function setIgnored(p, ignored) {
    try {
      await api(`/projects/${encodeURIComponent(p.id)}/ignore${privacySuffix(priv())}`, { method: ignored ? "PUT" : "DELETE" });
      if (page === "settings") showSettings(); else reload();
      if (panel && panel.id === p.id) loadPanel();
    } catch (e) {
      if (e.message !== "unauthenticated") showError("Could not change the project", e.message);
    }
  }

  // ---- the details panel (§23.5) --------------------------------------------------------------
  // Non-modal, beside the list (over it below 1,200 px); one project at a time. Opened from a row, a
  // card or Details; Esc or Close closes it and focus returns where it came from. It reads the
  // project and its sessions without prompts; "Show last prompt" asks for them (B1, §23.9).

  const when = (t) => (typeof t === "number" ? stamp(t) : "unknown");
  const field = (label, value) => h("div", { class: "field" }, h("dt", { text: label }), h("dd", {}, value));
  const psection = (title, ...body) => h("section", { class: "psec", "data-key": title }, h("h3", { text: title }), ...body);
  // "Right now" and "Resume" lead the panel (polish round, 2026-12-04): a raised block each; the others follow plain.
  const leadSection = (title, ...body) => { const el = psection(title, ...body); el.classList.add("lead"); return el; };

  // The panel's state: the project, its detail and sessions as last loaded, the prompts once asked
  // for (`prompts`: the sessions listing with `prompts=1`, for the latest session), and where focus
  // returns on close.
  let panel = null; // { id, d, s, prompts, from, loading, error }
  let panelProject = null; // the project as last loaded (actions in the panel read it)
  let panelTimer = null;
  let panelSeq = 0;
  panelOpen = () => panel !== null;

  // `files` is absent in privacy mode (v0.4.1, §24.4): the count stays, the names do not.
  function fileList(title, files, count, namesHidden) {
    if (!count) return null;
    const summary = h("summary", {}, h("span", { text: title }), h("span", { class: "n", text: String(count) }));
    if (namesHidden) return h("details", { class: "files" }, summary, h("p", { class: "small muted", text: "File names are hidden in privacy mode." }));
    const shown = files || [];
    return h("details", { class: "files" }, summary,
      h("ul", {}, ...shown.map((f) => h("li", { class: "path", text: f }))),
      count > shown.length ? h("p", { class: "small muted", text: `… and ${count - shown.length} more` }) : null);
  }

  function promptBlock(label, p) {
    if (!p) return null;
    if (p.state !== "found") return field(label, h("span", { class: "muted", text: promptStateText(p, label.toLowerCase()) }));
    return field(label, h("div", {},
      h("pre", { class: "prompt", text: p.text }),
      h("p", { class: "note", text: `${p.at ? `${when(p.at)}. ` : ""}Read from the session file just now, redacted${p.truncated ? ", shortened to 2,000 characters" : ""}; not stored.` })));
  }

  // Copy in the panel (§23.7): "Copied" for 2 s; when the clipboard is refused, the text is selected
  // and the button reads "Press Ctrl+C".
  // The button's label is its last child (after the icon).
  async function copyText(input, button) {
    const label = button.lastChild;
    const text = label.textContent;
    let said = "Copied";
    try {
      await navigator.clipboard.writeText(input.value);
    } catch (_) {
      input.focus();
      input.select();
      said = "Press Ctrl+C";
    }
    label.textContent = said;
    announce(said);
    setTimeout(() => { label.textContent = text; }, 2000);
  }

  function copyRow(value, label, copyLabel = null) {
    const input = h("input", { type: "text", readonly: true, class: "command", "aria-label": label, value });
    const copy = h("button", { type: "button", class: "copy-btn", "aria-label": copyLabel }, icon("copy"), "Copy");
    copy.addEventListener("click", () => copyText(input, copy));
    return h("div", { class: "copy-row" }, input, copy);
  }

  // The resume command, its warnings and notes, and the second-copy warning when the session it
  // resumes is open. Round 4: the session it resumes is named above it (`target`: that session from the listing,
  // `latest` whether it is the latest recorded one), the warning right under the Copy button.
  function resumeSection(r, open, target, latest) {
    if (!r) return null;
    const parts = [];
    if (r.command) {
      const what = target && target.title ? quotedTitle(target.title) : null;
      const which = latest ? "the latest session" : "the session it was continued in";
      parts.push(h("p", { class: "resume-target" }, "Resumes ",
        what ? h("span", { class: "session-title", text: what }) : null, what ? ` · ${which}` : `${which}${target ? " (untitled)" : ""}`));
      parts.push(copyRow(r.command, "Resume command", `Copy the resume command: resumes ${what ? `${what} (${which})` : which}`));
      if (open) parts.push(h("p", { class: "note warn", text: SECOND_COPY }));
      parts.push(h("p", { class: "note", text: "ccwm shows this command for you to copy; it never runs it." }));
    } else if (priv()) {
      parts.push(h("p", { class: "muted", text: "Hidden in privacy mode." }));
    } else if (r.cwd) {
      parts.push(h("p", { class: "muted" }, "No resume command for the working folder ", h("bdi", { class: "path", text: r.cwd }), "."));
    } else {
      parts.push(h("p", { class: "muted", text: "No resume command: the session has no valid id or working folder." }));
    }
    if (r.via_continuation) parts.push(h("p", { class: "small", text: `This session was continued in a later one; the command resumes that session (${r.session_id}).` }));
    if (r.continuation_cwd) parts.push(h("p", { class: "small" }, "The continuation not offered was started in ", h("bdi", { class: "path", text: r.continuation_cwd }), "."));
    if (r.warnings && r.warnings.length) parts.push(h("ul", { class: "warnings" }, ...r.warnings.map((w) => h("li", { text: resumeWarningText(w) }))));
    return leadSection("Resume", ...parts);
  }

  // Right now (§23.5): the project's state, its counts and where it comes from; one line per open
  // session matched by id in the listing (state, provenance, title, "started HH:MM"); the open
  // sessions the listing does not hold, counted. Never a terminal, never a pid (§21.10).
  function rightNow(d, s) {
    if (!d.live) return null;
    const open = s.items.filter((x) => x.live);
    const notes = [liveCounts(d.live)];
    if (PROVENANCE[d.live.provenance]) notes.push(PROVENANCE[d.live.provenance]);
    if (d.live.state === "needs_approval" && d.live.provenance === "hook") notes.push(APPROVAL_NOTE);
    const unlisted = Math.max(0, (d.live.sessions || 0) - open.length);
    return leadSection("Right now",
      h("p", { class: "now-label" }, liveEl(d.live)),
      h("p", { class: "note", text: notes.join(". ") }),
      open.length ? h("ul", { class: "open-sessions" }, ...open.map((x) => h("li", {},
        liveEl(sessionLive(x.live)),
        x.title ? h("span", { class: "session-title", text: quotedTitle(x.title) }) : null,
        h("span", { class: "note", text: [startedText(x.started_at, now()),
          PROVENANCE[x.live.provenance]].filter(Boolean).join(" · ") })))) : null,
      // The listing holds every recorded open session (`open=1`, v0.4.1): the rest are not recorded yet, or a second
      // terminal on a session listed here (the count is of processes).
      unlisted ? h("p", { class: "note", "data-tip": "Open sessions not listed here: not recorded yet, or a second terminal on a session listed above",
        text: moreOpenText(unlisted) }) : null);
  }

  function latestSection(s) {
    const latest = s.items[0];
    if (!latest) return psection("Latest session", h("p", { class: "muted", text: "No Claude Code session recorded for this project." }));
    const title = latest.title
      ? h("span", {}, h("span", { class: "session-title", text: quotedTitle(latest.title) }), h("span", { class: "note", text: " AI title (recorded by Claude Code)" }))
      : h("span", { class: "muted", text: latest.title_source ? "Hidden in privacy mode" : "Untitled session" });
    const asked = panel.prompts && panel.prompts.items[0] && panel.prompts.items[0].id === latest.id ? panel.prompts.items[0] : null;
    let prompt;
    if (priv()) {
      prompt = h("p", { class: "muted", text: promptStateText({ state: "hidden" }, "last prompt") });
    } else if (asked) {
      prompt = h("dl", { class: "kv" }, promptBlock("Last prompt", asked.last_prompt), asked.first_prompt ? promptBlock("First prompt", asked.first_prompt) : null);
    } else {
      prompt = h("div", { class: "reveal-prompt" },
        h("button", { type: "button", class: "btn", onclick: () => showLastPrompt(latest.id) }, icon("eye"), "Show last prompt"),
        h("p", { class: "note", text: "Read from this one session file when you ask, redacted; not stored unless “Store prompt text” is on." }));
    }
    return psection("Latest session",
      h("dl", { class: "kv" },
        field("Title", title),
        field("Started", h("span", { text: when(latest.started_at) })),
        field("Last activity", h("span", { text: `${when(latest.last_activity_at)}${durationText(latest.duration_s) ? ` · ${durationText(latest.duration_s)} after the start` : ""}` })),
        latest.version ? field("Claude Code", h("span", { text: latest.version })) : null,
        latest.cwd_changed ? field("Note", h("span", { class: "small", text: "The session changed folder after it started; resume uses the first folder." })) : null,
        field("Recorded", h("span", { "data-tip": RECORDED_TIP, text: recordedCount(s.total) }))),
      prompt);
  }

  function gitSection(d) {
    const g = d.git;
    const gd = d.git_detail || {};
    const head = gd.head;
    const files = gd.files || {};
    const hidden = Boolean(g && g.names_hidden);
    const track = trackingText(g);
    return psection("Git",
      h("dl", { class: "kv" },
        field("Status", h("span", { class: g && g.dirty ? "dirty" : "", text: gitSummary(g) })),
        gitUnavailableReason(g) ? field("Why", h("span", { class: "small", text: gitUnavailableReason(g) })) : null,
        track ? field("Tracking", h("span", { text: track })) : null,
        head ? field("Latest commit", h("span", { text: `${[head.short, head.subject].filter(Boolean).join(" ")} (${head.author ? `${head.author}, ` : ""}${when(head.time)})` })) : null,
        gd.remote_url ? field("Remote", h("span", { class: "path", text: gd.remote_url })) : null),
      fileList("Staged", files.staged, g && g.staged, hidden),
      fileList("Modified", files.modified, g && g.modified, hidden),
      fileList("Untracked", files.untracked, g && g.untracked, hidden));
  }

  function projectSection(d) {
    const watching = watchingText(d.monitoring, d.monitoring_reason);
    const file = d.activity && d.activity.path;
    return psection("Project",
      h("dl", { class: "kv" },
        field("Last change", h("span", {}, timeEl(d.activity), file ? h("span", { class: "note" }, " · ", h("bdi", { class: "path", text: file })) : null)),
        field("Found from", h("span", { text: foundFrom(d.sources) })),
        watching ? field("Watching", h("span", { text: watching })) : null,
        d.ignored ? field("Hidden", h("span", { text: "yes — shown in the list only with “Show hidden”" })) : null),
      h("div", { class: "btns" }, ...menuActions(d).map((a) => (a === "forget" ? forgetButton(d) : actionButton(a, d, { class: "btn",
        text: a === "hide" ? "Hide" : "Unhide" })))));
  }

  function panelView() {
    const close = h("button", { type: "button", class: "icon-btn close", "aria-label": "Close details", "data-tip": "Close (Esc)", text: "×",
      onclick: () => closePanel() });
    // The same header in every state (keyed), so the focused heading survives the data arriving. It sticks to the
    // panel's top while the panel scrolls (round 4): the name and Close stay in view. The path, which can wrap over
    // several lines, scrolls with the content, beside Copy path.
    const head = (name) => h("header", { class: "panel-h", "data-key": "head" },
      h("div", { class: "panel-title", "data-key": "title" },
        h("h2", { id: "panel-title", tabindex: "-1", "data-key": "name", text: name || "" })),
      h("span", { "data-key": "close" }, close));
    if (!panel.d) {
      const msg = panel.error ? h("p", { role: "alert", "data-key": "msg", text: `Could not load the details: ${panel.error}` })
        : h("p", { class: "muted", role: "status", "data-key": "msg", text: "Loading…" });
      return h("div", { class: "panel-in" }, head(panel.name), msg);
    }
    const { d, s } = panel;
    const latest = s.items[0];
    const resumed = latest && latest.resume ? s.items.find((x) => x.id === latest.resume.session_id) || null : null;
    return h("div", { class: "panel-in" },
      head(d.name),
      d.path ? h("div", { class: "where", "data-key": "where" }, h("p", { class: "path full-path" }, h("bdi", { text: d.path })),
        h("div", { class: "btns" }, h("button", { type: "button", class: "btn", onclick: (ev) => copyPath(ev.currentTarget, d.path) }, icon("copy"), "Copy path"))) : null,
      d.missing_since ? h("div", { class: "banner", "data-key": "missing" },
        h("p", { text: `This project's folder was not found (missing since ${when(d.missing_since)}).` }),
        h("p", { class: "small" }, "Forget it to remove it from ccwm (nothing on disk is touched): ", forgetButton(d))) : null,
      rightNow(d, s),
      latest ? resumeSection(latest.resume, Boolean((resumed && resumed.live) || (!resumed && latest.live)),
        latest.resume.via_continuation ? resumed : latest, !latest.resume.via_continuation) : null,
      latestSection(s),
      gitSection(d),
      projectSection(d));
  }

  async function copyPath(btn, path) {
    let said = "Copied";
    try { await navigator.clipboard.writeText(path); } catch (_) { said = "Copy failed: select the path above"; }
    const label = btn.lastChild;
    const text = label.textContent;
    label.textContent = said;
    announce(said);
    setTimeout(() => { label.textContent = text; }, 2000);
  }

  // Render the panel in place (`morph`): an update keeps focus, the open file lists and the shown prompt.
  function renderPanel() {
    if (!panel) return;
    const fresh = panelView();
    if (panelEl.firstElementChild) morph(panelEl.firstElementChild, fresh); else panelEl.replaceChildren(fresh);
    fitPaths(panelEl);
  }

  async function loadPanel() {
    if (!panel) return;
    const seq = ++panelSeq;
    const id = encodeURIComponent(panel.id);
    try {
      const [d, s] = await Promise.all([
        api(`/projects/${id}${privacySuffix(priv())}`),
        api(`/projects/${id}/sessions?limit=10&open=1${privacySuffix(priv(), "&")}`),
      ]);
      if (!panel || seq !== panelSeq) return;
      panel = { ...panel, d, s, error: null };
      panelProject = d;
    } catch (e) {
      if (e.message === "unauthenticated" || !panel || seq !== panelSeq) return;
      panel = { ...panel, error: e.message };
    }
    renderPanel();
  }

  // "Show last prompt": the latest session's prompts, read now, for this one session (B1).
  async function showLastPrompt(sessionId) {
    if (!panel) return;
    const forId = panel.id;
    try {
      const got = await api(`/projects/${encodeURIComponent(forId)}/sessions?limit=1&prompts=1${privacySuffix(priv(), "&")}`);
      if (!panel || panel.id !== forId) return;
      if (!got.items[0] || got.items[0].id !== sessionId) { loadPanel(); return; } // a newer session started: show it first
      panel = { ...panel, prompts: got };
      renderPanel();
    } catch (e) {
      if (e.message !== "unauthenticated") announce(`Could not read the prompt: ${e.message}`);
    }
  }

  function openDetail(p, from) {
    if (!p) return;
    const same = panel && panel.id === p.id;
    panel = { id: p.id, name: p.name, d: same ? panel.d : null, s: same ? panel.s : null, prompts: same ? panel.prompts : null,
      from: from || document.activeElement, error: null };
    if (!same) panelProject = p;
    selectedId = p.id;
    panelEl.hidden = false;
    appEl.classList.add("panel-open");
    updateRail();
    renderPanel();
    if (page === "projects") renderContent(); // the selection, and the columns beside the panel
    const heading = panelEl.querySelector("#panel-title");
    if (heading) heading.focus();
    loadPanel();
  }

  // `leaving`: the page is being replaced (§24.6) — it is not rendered again (its render would rewrite the address),
  // and focus that was in the panel goes to the page; focus elsewhere stays where the navigation put it.
  function closePanel(leaving = false) {
    if (!panel) return;
    const inPanel = panelEl.contains(document.activeElement);
    const { from, id } = panel;
    panel = null;
    panelProject = null;
    selectedId = null;
    panelSeq++;
    panelEl.hidden = true;
    panelEl.replaceChildren();
    appEl.classList.remove("panel-open");
    updateRail();
    if (leaving) { if (inPanel) mainEl.focus(); return; }
    if (page === "projects") renderContent();
    // Back to where it came from; else to the project's row; else the page.
    const row = document.querySelector(`tr[data-key="${CSS.escape(id)}"]`);
    const target = from && from.isConnected && from !== document.body ? from : row;
    if (target) target.focus(); else mainEl.focus();
  }

  // A live update of the open project: read it again, shortly (several messages come together).
  function schedulePanelRefresh(id) {
    if (!panel || panel.id !== id) return;
    clearTimeout(panelTimer);
    panelTimer = setTimeout(loadPanel, REFETCH_DEBOUNCE_MS);
  }

  // Esc closes the panel, unless a menu, a tooltip or a field takes it first.
  document.addEventListener("keydown", (ev) => {
    if (ev.key !== "Escape" || !panel || ev.defaultPrevented || paletteDlg.open || helpDlg.open) return;
    if (openMenu || !escClosesPanel(ev.target)) return;
    if (tipFor) return; // the first Esc hides the tooltip
    ev.preventDefault();
    closePanel();
  });

  // An open "⋯" menu stays where it was opened: it closes when anything scrolls or the window resizes.
  window.addEventListener("scroll", () => { closeMenu(); hideTip(0); }, { capture: true, passive: true });
  window.addEventListener("resize", () => { closeMenu(); hideTip(0); });

  // ---- keyboard and the command palette (§23.7) ----------------------------------------------------
  // The palette navigates, applies filters, opens details or copies (a resume command, a path); it matches
  // the loaded, privacy-aware projects in the page — its text never reaches the server and is never run.
  const paletteInput = h("input", { type: "text", class: "pal-in", role: "combobox", "aria-expanded": "true", "aria-controls": "pal-list",
    "aria-autocomplete": "list", "aria-label": "Jump to a page, a filter or a project", placeholder: "Jump to a page, a filter or a project…",
    autocomplete: "off", spellcheck: "false" });
  const paletteList = h("div", { id: "pal-list", class: "pal-list", role: "listbox", "aria-label": "Results" });
  const paletteDlg = h("dialog", { class: "palette", "aria-label": "Command palette" },
    h("div", { class: "pal-h" }, icon("search"), paletteInput),
    paletteList,
    h("p", { class: "pal-ft" }, "↑ ↓ to move · Enter to choose · Esc to close"));
  const helpDlg = h("dialog", { class: "keys-sheet", "aria-labelledby": "keys-title" });
  document.body.append(paletteDlg, helpDlg);
  let paletteFrom = null;
  let paletteShown = [];
  let paletteAt = 0;
  // Round 4: the palette searches every project, whatever the page's filter: the unfiltered list (present, not
  // hidden), read in this tab's privacy mode at each opening. Until it arrives, the loaded list.
  let palettePool = null;
  let paletteLoad = 0;

  function openPalette() {
    if (!session || paletteDlg.open) return;
    paletteFrom = document.activeElement;
    closeMenu();
    hideTip(0);
    paletteInput.value = "";
    palettePool = null;
    paletteDlg.showModal();
    renderPalette();
    paletteInput.focus();
    loadPalettePool();
  }

  async function loadPalettePool() {
    const seq = ++paletteLoad;
    try {
      const all = await loadAll(DEFAULT_QUERY);
      if (seq !== paletteLoad || !paletteDlg.open) return;
      palettePool = new Map(all.map((p) => [p.id, p]));
      renderPalette();
    } catch (_) { /* the loaded list stays; a 401 signs out */ }
  }
  const paletteProject = (id) => (palettePool && palettePool.get(id)) || store.get(id);

  function renderPalette() {
    const items = paletteItems(palettePool ? [...palettePool.values()] : listed(),
      { privacy: priv(), liveAvailable: liveAvailable(), missing: stats ? stats.missing : 0 });
    const was = paletteShown[paletteAt] && paletteShown[paletteAt].id; // the choice stays when the full list arrives
    const groups = paletteGroups(paletteMatch(paletteInput.value, items));
    paletteShown = groups.flatMap((g) => g.items);
    const again = paletteShown.findIndex((it) => it.id === was);
    paletteAt = again >= 0 ? again : Math.min(paletteAt, Math.max(0, paletteShown.length - 1));
    if (paletteInput.value === "") paletteAt = 0;
    let i = 0;
    const option = (it) => {
      const n = i++;
      return h("div", { id: `pal-${n}`, role: "option", class: "pal-opt", "aria-selected": n === paletteAt ? "true" : "false",
        onclick: () => runPalette(it) }, h("span", { class: "pal-label", text: it.label }),
      it.detail ? h("bdi", { class: "pal-detail path", text: it.detail }) : null);
    };
    paletteList.replaceChildren(...(paletteShown.length ? groups.map((g, gi) => h("div", { role: "group", class: "pal-group", "aria-labelledby": `pal-g${gi}` },
      h("div", { id: `pal-g${gi}`, class: "pal-gh", role: "presentation", text: g.heading }), ...g.items.map(option)))
      : [h("div", { class: "pal-none", role: "presentation", text: "Nothing matches." })]));
    paletteInput.setAttribute("aria-activedescendant", paletteShown.length ? `pal-${paletteAt}` : "");
    const active = paletteList.querySelector('[aria-selected="true"]');
    if (active) active.scrollIntoView({ block: "nearest" });
  }

  paletteInput.addEventListener("input", () => { paletteAt = 0; paletteShown = []; renderPalette(); });
  paletteInput.addEventListener("keydown", (ev) => {
    const move = (d) => { ev.preventDefault(); if (paletteShown.length) { paletteAt = (paletteAt + d + paletteShown.length) % paletteShown.length; renderPalette(); } };
    if (ev.key === "ArrowDown") move(1);
    else if (ev.key === "ArrowUp") move(-1);
    else if (ev.key === "Enter") { ev.preventDefault(); if (paletteShown[paletteAt]) runPalette(paletteShown[paletteAt]); }
  });
  // Closed without a choice (Esc, the backdrop): focus goes back to what opened it (round 4) — that element, or, when
  // a live update replaced it, the same row or control; else the page.
  paletteDlg.addEventListener("close", () => {
    const back = paletteFrom;
    paletteFrom = null;
    if (!back) return; // a choice moves focus where it acts
    const row = back.closest && back.closest("[data-key]");
    const again = back.isConnected ? back
      : (back.id && document.getElementById(back.id)) || (row && document.querySelector(`[data-key="${CSS.escape(row.dataset.key)}"]`));
    if (again && again !== document.body) again.focus(); else mainEl.focus();
  });
  // A click outside the box (on the backdrop) closes it.
  paletteDlg.addEventListener("click", (ev) => { if (ev.target === paletteDlg) paletteDlg.close(); });

  async function runPalette(it) {
    const [kind, arg] = it.id.split(/:(.*)/s);
    const p = paletteProject(arg);
    paletteFrom = null; // where focus goes is the choice's business
    paletteDlg.close();
    const toProjects = () => navigate(routeOf(state));
    switch (kind) {
      case "go": goTo(arg); break;
      case "activity": state = { ...state, activity: arg, page: 0 }; ui = null; toProjects(); break;
      case "filter": state = withFilter(state, arg, true); ui = null; toProjects(); break;
      case "live": navigate({ page: "projects", live: arg }); break;
      case "theme": setTheme(arg); announce(`Theme: ${(THEMES.find(([v]) => v === arg) || THEMES[0])[1]}`); break;
      case "details": if (p) openDetail(p, document.activeElement); break;
      case "copy": if (p) { const r = await copyResumeOf(p); if (r) announce([r.said === "Copied" ? `Resume command of ${p.name} copied: resumes ${resumeTargetText(p.sessions.latest)}` : r.detail || r.said, r.warn].filter(Boolean).join(". ")); } break;
      case "path":
        if (p && p.path) {
          try { await navigator.clipboard.writeText(p.path); announce(`Path of ${p.name} copied`); } catch (_) { announce("Copy failed"); }
        }
        break;
      default: break;
    }
  }

  // The `?` sheet: the keys, and the switch for the single-key ones.
  function openHelp() {
    const sw = h("input", { type: "checkbox", id: "shortcuts-sheet" });
    sw.checked = prefs.shortcuts;
    sw.addEventListener("change", () => setShortcuts(sw.checked));
    helpDlg.replaceChildren(
      h("div", { class: "keys-h" }, h("h2", { id: "keys-title", text: "Keyboard shortcuts" }),
        h("button", { type: "button", class: "icon-btn", "aria-label": "Close", text: "×", onclick: () => helpDlg.close() })),
      h("dl", { class: "keys" }, ...KEYS.flatMap(([k, what]) => [h("dt", {}, h("kbd", { class: "kbd", text: k })), h("dd", { text: what })])),
      h("p", {}, h("label", { class: "inline", for: "shortcuts-sheet" }, sw, "Single-key shortcuts"),
        h("span", { class: "small muted", text: " (/, g, ?, j, k, c). Off: only Ctrl K and the arrow keys. Remembered in this browser." })));
    helpDlg.showModal();
  }

  function setShortcuts(on) {
    prefs = { ...prefs, shortcuts: Boolean(on) };
    savePrefs();
    for (const id of ["shortcuts", "shortcuts-sheet"]) { const el = document.getElementById(id); if (el) el.checked = prefs.shortcuts; }
    syncToolbar();
  }

  // Typing: an editable field has focus (single keys are text there, not shortcuts).
  const typingIn = (t) => t instanceof HTMLElement && (t.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName));
  let pendingKey = null;
  let pendingTimer = 0;
  document.addEventListener("keydown", (ev) => {
    if (!session || paletteDlg.open || helpDlg.open || ev.defaultPrevented) return;
    const r = shortcutFor(ev.key, { ctrl: ev.ctrlKey, meta: ev.metaKey, alt: ev.altKey }, typingIn(ev.target), prefs.shortcuts, pendingKey);
    clearTimeout(pendingTimer);
    pendingKey = r.pending;
    if (pendingKey) pendingTimer = setTimeout(() => { pendingKey = null; }, 1500);
    if (!r.action) return;
    ev.preventDefault();
    switch (r.action) {
      case "palette": openPalette(); break;
      case "help": openHelp(); break;
      case "search":
        if (page !== "projects") navigate(routeOf(state));
        setTimeout(() => { const q = document.getElementById("q"); if (q) { q.focus(); q.select(); } }, 0);
        break;
      default: goTo(r.action); break;
    }
  });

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
        applyIndicatorSettings(st.config);
        msg.textContent = restartNote(r.restart_required, RESTART_LABELS) || "Saved.";
      } catch (e) {
        if (e.message !== "unauthenticated") msg.textContent = `Not saved: ${e.message}`;
      }
    });
    const ignored = h("section", {}, h("h2", { class: "settings-h", text: "Hidden projects" }),
      st.ignored.length
        ? h("ul", { class: "ignored" }, ...st.ignored.map((p) => h("li", {},
          h("span", { text: p.name }), p.display_path ? h("span", { class: "path small", text: ` ${p.display_path}` }) : null, " ",
          h("button", { type: "button", class: "link small", "aria-label": `Unhide ${p.name}`, text: "Unhide", onclick: () => setIgnored({ id: p.id, name: p.name, ignored: true }, false) }))))
        : h("p", { class: "muted small", text: "No project is hidden." }));
    const keys = h("input", { type: "checkbox", id: "shortcuts" });
    keys.checked = prefs.shortcuts;
    keys.addEventListener("change", () => setShortcuts(keys.checked));
    const theme = h("fieldset", { class: "theme-choice" }, h("legend", { text: "Theme" }),
      ...THEMES.map(([v, l]) => {
        const radio = h("input", { type: "radio", name: "theme", id: `theme-${v}`, value: v });
        radio.checked = prefs.theme === v;
        radio.addEventListener("change", () => { if (radio.checked) setTheme(v); });
        return h("label", { class: "inline", for: `theme-${v}` }, radio, l);
      }));
    const browser = h("section", {}, h("h2", { class: "settings-h", text: "This browser" }),
      h("p", { class: "small muted", text: "The theme, privacy mode, view, the folded sidebar and the keyboard shortcuts are remembered in this browser; the defaults above apply until it chooses." }),
      theme,
      h("p", {}, h("label", { class: "inline", for: "shortcuts" }, keys, "Keyboard shortcuts"),
        h("span", { class: "small muted", text: " — / search, g o / g p / g u, ?, and j k c in the list. Ctrl K (the palette) and the arrow keys always work." })),
      h("button", { type: "button", id: "settings-signout", class: "btn", onclick: signOut }, icon("out"), h("span", { text: "Sign out" })));
    return h("section", { class: "settings-page", "aria-label": "Settings" },
      h("p", { class: "small muted", text: "Saved to config.toml (comments there are not kept). Changes marked \"requires restart\" take effect after ccwm restarts." }),
      form, ignored, browser);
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
    setHead("Settings");
    updateSide();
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
    setHead(listHeading(state));
    ui = null;
    renderContent();
    updateSide();
    reload();
  }

  async function signOut() {
    try {
      await ensureFreshToken(); // an overdue token is accepted only for rotation
      await rawFetch("/auth/logout", { method: "POST" });
    } catch (_) { /* best effort */ }
    showUnauthenticated("You have signed out.");
  }

  // Keep tabs in step: adopt a token another tab rotated, follow sign-in and sign-out.
  window.addEventListener("storage", (e) => {
    if (e.key === PREFS_KEY) {
      const before = priv();
      prefs = readPrefs(window.localStorage);
      applyTheme();
      updateRail();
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

  // A sign-in link (`#bt=…`, §11): the single-use fragment leaves the address bar and the history
  // before anything else, then is exchanged for a session. Only a `#bt=` fragment is removed; any
  // other fragment is a route (or ignored).
  function signIn(bootstrap) {
    window.history.replaceState(null, "", window.location.pathname + window.location.search);
    setHead(null);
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
  }

  const bootstrap = window.location.hash.startsWith("#bt=") ? parseFragmentToken(window.location.hash) : null;
  if (window.location.hash.startsWith("#bt=") && !bootstrap) {
    // A malformed sign-in fragment is removed too, and never read as a route.
    window.history.replaceState(null, "", window.location.pathname + window.location.search);
  }
  if (bootstrap) signIn(bootstrap);
  else if (session) start();
  else showUnauthenticated();
}

if (typeof document !== "undefined") {
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", startApp);
  else startApp();
}
