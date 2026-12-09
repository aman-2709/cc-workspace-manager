// Run with: node --test tests/ui   (only the pure helpers are exercised; no DOM)
const test = require("node:test");
const assert = require("node:assert");
const {
  parseFragmentToken, shouldRotate, describeDiscovery, readSession, shouldClearOnUnauthorized, preferStored, STORAGE_KEY,
} = require("../../web/app.js");

const TOKEN = "A".repeat(43);

test("parseFragmentToken accepts only a well-formed bootstrap fragment", () => {
  assert.strictEqual(parseFragmentToken(`#bt=${TOKEN}`), TOKEN);
  for (const bad of ["", "#", "#bt=", "#bt=short", `#bt=${TOKEN}x`, `#x=${TOKEN}`, `bt=${TOKEN}`, `#bt=${TOKEN}&a=b`, `#bt=${"A".repeat(42)}!`, null, undefined]) {
    assert.strictEqual(parseFragmentToken(bad), null, String(bad));
  }
});

test("shouldRotate triggers at and after rotate_after only", () => {
  assert.strictEqual(shouldRotate(null, 5), false);
  assert.strictEqual(shouldRotate({ rotate_after: 100 }, 99), false);
  assert.strictEqual(shouldRotate({ rotate_after: 100 }, 100), true);
  assert.strictEqual(shouldRotate({ rotate_after: "x" }, 100), false);
});

test("describeDiscovery", () => {
  assert.strictEqual(describeDiscovery(null), "");
  assert.match(describeDiscovery({ phase: "scanning", dirs_visited: 12, projects_found: 3 }), /Scanning… 12 folders checked, 3 projects found/);
  assert.strictEqual(describeDiscovery({ phase: "idle", skipped: {}, last_success_at: null }), "No completed scan yet");
  assert.match(describeDiscovery({ phase: "idle", skipped: { permission: 2, vanished: 1 }, last_success_at: 1 }), /3 folders could not be read/);
});

test("readSession tolerates corrupt storage", () => {
  const mk = (v) => ({ getItem: (k) => (k === STORAGE_KEY ? v : null) });
  assert.deepStrictEqual(readSession(mk('{"token":"t"}')), { token: "t" });
  for (const bad of [null, "", "{", "[]", '{"token":1}', "null"]) assert.strictEqual(readSession(mk(bad)), null, String(bad));
});

test("a 401 clears the shared session only if the stored token is the rejected one", () => {
  assert.strictEqual(shouldClearOnUnauthorized(null, "a"), true);
  assert.strictEqual(shouldClearOnUnauthorized({ token: "a" }, "a"), true);
  assert.strictEqual(shouldClearOnUnauthorized({ token: "b" }, "a"), false, "another tab rotated");
  assert.strictEqual(shouldClearOnUnauthorized({ token: "b" }, null), false);
});

test("preferStored adopts a token another tab stored and keeps ours otherwise", () => {
  const ours = { token: "a", rotate_after: 1 };
  assert.strictEqual(preferStored(ours, null), ours);
  assert.strictEqual(preferStored(ours, { token: "a", rotate_after: 1 }), ours);
  assert.deepStrictEqual(preferStored(ours, { token: "b", rotate_after: 2 }), { token: "b", rotate_after: 2 });
  assert.deepStrictEqual(preferStored(null, { token: "c" }), { token: "c" });
  assert.strictEqual(preferStored(null, null), null);
});

test("describeDiscovery counts directories that changed during the walk as problems", () => {
  assert.match(describeDiscovery({ phase: "idle", skipped: { changed: 2 }, last_success_at: 1 }), /2 folders could not be read/);
});

// ---- M2 helpers -----------------------------------------------------------------------------------
const {
  readPrefs, buildQuery, withView, withSort, relativeTime, gitSummary, paginate, reconnectDelay, wsUrl, PREFS_KEY, DEFAULT_QUERY,
  plural, describeUnreadable, degradedSummary, truncatePath, calendarDaysAgo,
} = require("../../web/app.js");

const storage = (v) => ({ getItem: (k) => (k === PREFS_KEY ? v : null) });

test("view and theme preferences are read defensively", () => {
  // v0.2.2: dark until this browser chooses; an explicit "system" (or light) is kept. v0.4: the table
  // until this browser chooses (an explicit "cards" is kept); the sidebar unfolded.
  const d = { view: "table", theme: "dark", privacy: null, folded: false, shortcuts: true, sideWidth: null, panelWidth: null }; // widths: polish round 2
  assert.deepStrictEqual(readPrefs(storage(null)), d);
  assert.deepStrictEqual(readPrefs(storage('{"theme":"system"}')), { ...d, theme: "system" });
  assert.deepStrictEqual(readPrefs(storage('{"theme":"light"}')), { ...d, theme: "light" });
  assert.deepStrictEqual(readPrefs(storage('{"view":"cards","theme":"dark","privacy":true}')), { ...d, view: "cards", privacy: true });
  assert.deepStrictEqual(readPrefs(storage('{"view":"table","folded":true}')), { ...d, folded: true });
  assert.deepStrictEqual(readPrefs(storage('{"view":"<img>","theme":"neon","privacy":"yes","folded":"yes"}')), d);
  assert.deepStrictEqual(readPrefs(storage("{")), d);
});

test("buildQuery encodes search, sort and filters and nothing else", () => {
  assert.strictEqual(buildQuery(DEFAULT_QUERY, 200), "sort=activity&order=desc&limit=200");
  const q = buildQuery({ ...DEFAULT_QUERY, q: "  my app&x=1 ", activity: "week", dirty: true, missing: true, ignored: true, sort: "name", order: "asc" }, 50, "CUR");
  const p = new URLSearchParams(q);
  assert.strictEqual(p.get("q"), "my app&x=1");
  assert.deepStrictEqual(
    [p.get("sort"), p.get("order"), p.get("activity"), p.get("dirty"), p.get("include_missing"), p.get("include_ignored"), p.get("limit"), p.get("cursor")],
    ["name", "asc", "week", "1", "1", "1", "50", "CUR"],
  );
  assert.strictEqual(new URLSearchParams(buildQuery({ ...DEFAULT_QUERY, activity: "all" }, 1)).has("activity"), false);
});

test("switching views preserves search, sort and filters (same query for both views)", () => {
  const s = { ...DEFAULT_QUERY, q: "x", sort: "commit", order: "desc", activity: "dormant", dirty: true, view: "cards", page: 3 };
  const t = withView(s, "table");
  assert.strictEqual(t.view, "table");
  assert.strictEqual(t.page, 0);
  assert.strictEqual(buildQuery(t, 200), buildQuery(s, 200));
  assert.strictEqual(withView(t, "cards").view, "cards");
  assert.strictEqual(withView(t, "bogus").view, "table", "the default view (v0.4)");
});

test("column sorting starts in the natural order and flips on the second click", () => {
  let s = { ...DEFAULT_QUERY, page: 2 };
  s = withSort(s, "name");
  assert.deepStrictEqual([s.sort, s.order, s.page], ["name", "asc", 0]);
  s = withSort(s, "name");
  assert.strictEqual(s.order, "desc");
  s = withSort(s, "commit");
  assert.deepStrictEqual([s.sort, s.order], ["commit", "desc"]);
});

test("relative times count calendar days, like the activity status", () => {
  const now = 1_800_000_000;
  assert.strictEqual(relativeTime(null, now), "unknown");
  assert.strictEqual(relativeTime(now - 5, now, 0), "just now");
  assert.strictEqual(relativeTime(now + 100, now, 0), "just now", "future times are not negative");
  assert.strictEqual(relativeTime(now - 300, now, 0), "5 min ago");
  assert.strictEqual(relativeTime(now - 7200, now, 0), "2 h ago");
  assert.strictEqual(relativeTime(now - 86400, now, 1), "yesterday");
  assert.strictEqual(relativeTime(now - 3 * 86400, now, 3), "3 days ago");
  assert.strictEqual(relativeTime(now - 21 * 86400, now, 21), "3 weeks ago");
  assert.strictEqual(relativeTime(now + 9999, now, -1), "just now", "a negative day count is today");
});

test("the 6/7-day boundary at a non-midnight time agrees with the bucket", () => {
  // The real-home report: 6.46 × 24 h ago is 7 calendar days ago, Inactive, not "6 days ago".
  const now = 1_782_828_000; // 2026-06-30 10:00 EDT
  const at = now - 155 * 3600; // 2026-06-23 23:00 EDT
  assert.strictEqual(relativeTime(at, now, 7), "7 days ago", "the server's calendar days win");
  assert.notStrictEqual(relativeTime(at, now, 7), "6 days ago");
  assert.strictEqual(relativeTime(now - 153 * 3600, now, 6), "6 days ago");
  // A minute after midnight, a change two minutes earlier was yesterday, as its bucket says.
  assert.strictEqual(relativeTime(now - 120, now, 1), "yesterday");
});

test("local calendar days in the browser (fallback without days_ago)", () => {
  const t = (y, m, d, h, min = 0) => new Date(y, m - 1, d, h, min).getTime() / 1000;
  assert.strictEqual(calendarDaysAgo(t(2026, 6, 23, 23), t(2026, 6, 30, 10)), 7);
  assert.strictEqual(calendarDaysAgo(t(2026, 6, 24, 0, 30), t(2026, 6, 30, 10)), 6);
  assert.strictEqual(calendarDaysAgo(t(2026, 6, 29, 23, 59), t(2026, 6, 30, 0, 1)), 1);
  assert.strictEqual(calendarDaysAgo(t(2026, 6, 30, 9), t(2026, 6, 30, 10)), 0);
  assert.strictEqual(calendarDaysAgo(t(2026, 7, 1, 9), t(2026, 6, 30, 10)), 0, "future: today");
  assert.strictEqual(relativeTime(t(2026, 6, 23, 23), t(2026, 6, 30, 10)), "7 days ago");
});

test("paths are shortened at a / boundary, keeping the end", () => {
  const p = "~/dev/clients/acme/services/api";
  assert.strictEqual(truncatePath(p, 100), p);
  assert.strictEqual(truncatePath(p, p.length), p);
  assert.strictEqual(truncatePath(p, p.length - 1), "…/clients/acme/services/api");
  assert.strictEqual(truncatePath(p, 16), "…/services/api");
  assert.strictEqual(truncatePath(p, 15), "…/services/api");
  assert.strictEqual(truncatePath(p, 13), "…/api");
  assert.strictEqual(truncatePath(p, 3), "…/api", "the last component is always whole");
  assert.strictEqual(truncatePath("/srv/code/x", 8), "…/code/x");
  assert.strictEqual(truncatePath("/srv/x", 6), "/srv/x");
  assert.strictEqual(truncatePath("a-very-long-name", 4), "a-very-long-name", "no / to cut at");
  for (const max of [5, 10, 20, 25]) {
    const out = truncatePath(p, max);
    assert.ok(out === p || out.startsWith("…/"), out);
    assert.ok(p.endsWith(out.replace(/^…/, "")), `${out} is a /-aligned tail`);
  }
});

test("folder counts are pluralized and the unreadable folders listed", () => {
  assert.strictEqual(plural(1, "folder"), "1 folder");
  assert.strictEqual(plural(0, "folder"), "0 folders");
  assert.match(describeDiscovery({ phase: "idle", skipped: { permission: 1 }, last_success_at: 1 }), /, 1 folder could not be read$/);
  assert.match(describeDiscovery({ phase: "scanning", dirs_visited: 1, projects_found: 1 }), /1 folder checked, 1 project found/);
  assert.strictEqual(describeUnreadable({ skipped: {} }), "");
  assert.strictEqual(describeUnreadable(null), "");
  const st = { skipped: { permission: 2, vanished: 1 }, unreadable: [{ path: "~/a", reason: "permission" }, { path: "~/b", reason: "vanished" }] };
  assert.strictEqual(describeUnreadable(st), "Could not be read in the last scan:\n~/a (permission)\n~/b (vanished)\n… and 1 more");
});

test("the degraded banner has a one-line summary", () => {
  assert.strictEqual(degradedSummary(null), "");
  assert.strictEqual(degradedSummary({ degraded: false, partial_projects: 3 }), "");
  assert.strictEqual(degradedSummary({ degraded: true, partial_projects: 1, polled_projects: 0 }), "Monitoring is degraded: 1 project partly watched.");
  assert.strictEqual(
    degradedSummary({ degraded: true, watcher: "inotify", partial_projects: 5, polled_projects: 2, recovering_overflow: true }),
    "Monitoring is degraded: 5 projects partly watched, 2 projects checked only at each scan, catching up after lost file events.",
  );
  assert.strictEqual(degradedSummary({ degraded: true, watcher: "unavailable", polled_projects: 1 }), "Monitoring is degraded: no inotify instance, 1 project checked only at each scan.");
  assert.ok(!degradedSummary({ degraded: true, partial_projects: 9 }).includes("\n"));
});

test("git summaries never invent values", () => {
  assert.strictEqual(gitSummary(null), "Git not checked yet");
  assert.strictEqual(gitSummary({ state: "not_git" }), "Not a Git repository");
  assert.strictEqual(gitSummary({ state: "ok", branch: "main", staged: 0, modified: 0, untracked: 0 }), "main: clean");
  assert.strictEqual(gitSummary({ state: "ok", branch: "main", staged: 1, modified: 2, untracked: 3, ahead: 1 }), "main: 1 staged, 2 modified, 3 untracked, 1 ahead");
  assert.strictEqual(gitSummary({ state: "ok", detached: true, staged: 0, modified: 0, untracked: 0 }), "detached HEAD: clean");
  assert.strictEqual(gitSummary({ state: "status_disabled_old_git", branch: "dev" }), "dev: status unavailable");
  assert.match(gitSummary({ state: "unsafe_repository" }), /safe\.directory/);
  assert.strictEqual(gitSummary({ state: "partial_clone", branch: "main" }), "main: Git status unavailable (partial clone)");
  assert.strictEqual(gitSummary({ state: "partial_clone" }), "Git status unavailable (partial clone)");
});

test("table pagination clamps the page", () => {
  const items = Array.from({ length: 250 }, (_, i) => i);
  assert.deepStrictEqual(paginate(items, 0, 100).rows.length, 100);
  assert.deepStrictEqual([paginate(items, 2, 100).rows.length, paginate(items, 2, 100).pages], [50, 3]);
  assert.strictEqual(paginate(items, 9, 100).page, 2);
  assert.deepStrictEqual(paginate([], 0, 100), { rows: [], page: 0, pages: 1 });
});

test("reconnect back-off doubles up to 30 s and the socket URL is same-origin", () => {
  assert.deepStrictEqual([0, 1, 2, 3, 4, 5, 6, 20].map(reconnectDelay), [1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
  assert.strictEqual(wsUrl({ host: "127.0.0.1:8765" }), "ws://127.0.0.1:8765/api/v1/ws");
});

// ---- M3 helpers -----------------------------------------------------------------------------------
const {
  withServerDefaults, privacySuffix, sessionParts, sessionSummary, resumeWarningText, durationText, promptStateText, describeScope, settingsPatch,
} = require("../../web/app.js");

test("buildQuery adds has_sessions and privacy only when set", () => {
  const p = new URLSearchParams(buildQuery({ ...DEFAULT_QUERY, sessions: true, sort: "session" }, 10, null, true));
  assert.deepStrictEqual([p.get("has_sessions"), p.get("privacy"), p.get("sort")], ["1", "1", "session"]);
  const q = new URLSearchParams(buildQuery(DEFAULT_QUERY, 10, null, false));
  assert.strictEqual(q.has("has_sessions") || q.has("privacy"), false);
  assert.strictEqual(privacySuffix(true), "?privacy=1");
  assert.strictEqual(privacySuffix(true, "&"), "&privacy=1");
  assert.strictEqual(privacySuffix(false), "");
});

test("server defaults apply only to choices the browser has not made", () => {
  const ui = { default_view: "table", theme: "dark", privacy: true };
  assert.deepStrictEqual(withServerDefaults({ view: "cards", theme: "system", privacy: null }, ui, {}), { view: "table", theme: "dark", privacy: true });
  assert.deepStrictEqual(
    withServerDefaults({ view: "cards", theme: "light", privacy: false }, ui, { view: "cards", theme: "light", privacy: false }),
    { view: "cards", theme: "light", privacy: false },
  );
  assert.deepStrictEqual(withServerDefaults({ view: "cards", theme: "system", privacy: null }, { default_view: "<x>", theme: "neon" }, {}), { view: "cards", theme: "system", privacy: null });
  assert.deepStrictEqual(withServerDefaults({ view: "cards", theme: "system", privacy: null }, null, {}), { view: "cards", theme: "system", privacy: null });
});

test("session summaries: title, untitled, hidden title and no session", () => {
  const now = Math.floor(new Date(2027, 0, 15, 12, 0, 0).getTime() / 1000); // local noon: same calendar day
  assert.strictEqual(sessionSummary({ count: 0, latest: null }, now), "No Claude Code session recorded");
  assert.strictEqual(sessionSummary(null, now), "No Claude Code session recorded");
  assert.strictEqual(sessionSummary({ count: 2, latest: { title: "Fix it", title_source: "ai_title", last_activity_at: now - 30 } }, now), "Session title: “Fix it” · just now · 2 recorded sessions");
  assert.strictEqual(sessionSummary({ count: 1, latest: { title_source: null, last_activity_at: null } }, now), "Untitled session · time unknown · 1 recorded session");
  assert.strictEqual(sessionSummary({ count: 1, latest: { title_source: "ai_title", last_activity_at: now - 7200 } }, now), "Latest session 2 h ago · 1 recorded session", "privacy mode: no title");
});

test("a session title is kept apart from ccwm's own words, so it can be shown as a quotation", () => {
  const now = Math.floor(new Date(2027, 0, 15, 12, 0, 0).getTime() / 1000);
  // The case seen in real use: an AI title worded like a status of the project.
  const statusLike = { count: 3, latest: { title: "Resuming the previous session", title_source: "ai_title", last_activity_at: now - 30 } };
  assert.deepStrictEqual(sessionParts(statusLike, now), { title: "Resuming the previous session", rest: "just now · 3 recorded sessions" });
  assert.strictEqual(sessionSummary(statusLike, now), "Session title: “Resuming the previous session” · just now · 3 recorded sessions");
  // ccwm's own words are never in the title part: nothing is quoted without a recorded title.
  for (const [sessions, rest] of [
    [null, "No Claude Code session recorded"],
    [{ count: 0, latest: null }, "No Claude Code session recorded"],
    [{ count: 1, latest: { title_source: null, last_activity_at: null } }, "Untitled session · time unknown · 1 recorded session"],
    [{ count: 1, latest: { title: "", title_source: "ai_title", last_activity_at: now - 7200 } }, "Latest session 2 h ago · 1 recorded session"],
    [{ count: 1, latest: { title_source: "ai_title", last_activity_at: now - 7200 } }, "Latest session 2 h ago · 1 recorded session"],
  ]) {
    assert.deepStrictEqual(sessionParts(sessions, now), { title: null, rest });
    assert.strictEqual(sessionSummary(sessions, now), rest, "the tooltip of a line without a title is the line");
  }
  // A title that itself contains quotation marks or the separator stays one part.
  const odd = { count: 1, latest: { title: "Say “done” · really", title_source: "ai_title", last_activity_at: now - 30 } };
  assert.strictEqual(sessionParts(odd, now).title, "Say “done” · really");
});

test("resume warnings, durations and prompt states read as sentences", () => {
  assert.match(resumeWarningText("cwd_missing"), /no longer exists/);
  assert.strictEqual(resumeWarningText("future_code"), "future_code");
  assert.deepStrictEqual([durationText(40), durationText(600), durationText(3600), durationText(3660), durationText(200000), durationText(-1), durationText(null)],
    ["40 s", "10 min", "1 h", "1 h 1 min", "2 days", "", ""]);
  assert.strictEqual(promptStateText({ state: "found" }, "last prompt"), "");
  assert.match(promptStateText({ state: "hidden" }, "last prompt"), /hidden in privacy mode/);
  assert.match(promptStateText({ state: "none", whole_file: false }, "last prompt"), /4 MiB/);
  assert.match(promptStateText({ state: "none", whole_file: true }, "first prompt"), /No first prompt recorded/);
  assert.match(promptStateText({ state: "unreadable" }, "last prompt"), /could not be read/);
  // v0.4, B1: never "No last prompt recorded" for a prompt that was not read.
  assert.strictEqual(promptStateText({ state: "not_requested" }, "last prompt"), "The last prompt is read only when you ask for it.");
  assert.strictEqual(promptStateText({ state: "not_requested", whole_file: null }, "first prompt"), "The first prompt is read only when you ask for it.");
});

test("the discovery scope is explained in plain language, without hidden paths", () => {
  const st = {
    config: { discovery: { exclude: ["vendor/"], full_scan: false } },
    effective: { roots: ["~"], default_exclusions: ["node_modules", "_build"], home_only_exclusions: ["snap"], max_depth: 10, same_file_system: true },
  };
  const text = describeScope(st).join("\n");
  assert.match(text, /looks in: ~, up to 10 levels deep/);
  assert.match(text, /node_modules, _build, snap \(directly in home\)/);
  assert.match(text, /your exclusions\): vendor\//);
  assert.match(text, /only in the parent folders of projects found from sessions/);
  const priv = describeScope({ config: { discovery: { full_scan: true } }, effective: { default_exclusions: [], home_only_exclusions: [], max_depth: 3 } }).join("\n");
  assert.match(priv, /hidden in privacy mode/);
  assert.match(priv, /every root at every scan/);
  assert.deepStrictEqual(describeScope(null), []);
});

test("the settings form becomes a partial patch: numbers parsed, path lists split, hidden ones left out", () => {
  const p = settingsPatch({
    roots: " /a \n\n/b c\n", exclude: null, full_scan: true, scan_interval_secs: "120", missing_retention_days: "",
    max_depth: "4", same_file_system: false, budget: "0", inactive_after_days: "7", dormant_after_days: "30",
    store_prompt_text: false, port: "8765", default_view: "table", theme: "dark", ui_privacy: true,
  });
  assert.deepStrictEqual(p.discovery, { roots: ["/a", "/b c"], scan_interval_secs: 120, max_depth: 4, full_scan: true, same_file_system: false });
  assert.deepStrictEqual(p.watch, { budget: 0 });
  assert.deepStrictEqual(p.server, { port: 8765 });
  assert.deepStrictEqual(p.ui, { default_view: "table", theme: "dark", privacy: true });
  assert.deepStrictEqual(p.sessions, { store_prompt_text: false });
  assert.strictEqual("exclude" in p.discovery, false, "hidden in privacy mode: not sent");
});

// ---- M3.1 helpers -------------------------------------------------------------------------------
const { changedSettings, restartNote, commitText } = require("../../web/app.js");

test("a settings save sends only the fields that differ from the saved configuration", () => {
  const saved = {
    server: { port: 8765 },
    discovery: { roots: ["/a"], scan_interval_secs: 600, full_scan: false },
    sessions: { store_prompt_text: true },
    ui: { theme: "system", default_view: "cards", privacy: false },
  };
  // A form rendered while storage was on; meanwhile another tab turned it off (saved now says
  // false). Only the theme was changed in this form.
  const form = settingsPatch({
    roots: "/a", exclude: null, full_scan: false, scan_interval_secs: "600", max_depth: "",
    store_prompt_text: false, port: "8765", default_view: "cards", theme: "dark", ui_privacy: false,
  });
  assert.deepStrictEqual(changedSettings(form, saved), { sessions: { store_prompt_text: false }, ui: { theme: "dark" } });
  const fresh = { ...saved, sessions: { store_prompt_text: false } };
  assert.deepStrictEqual(changedSettings(form, fresh), { ui: { theme: "dark" } },
    "a stale checkbox that matches the current value is not sent");
  assert.deepStrictEqual(changedSettings(settingsPatch({ roots: "/a\n/b" }), saved), { discovery: { roots: ["/a", "/b"] } });
  assert.deepStrictEqual(changedSettings(settingsPatch({ roots: "/a" }), saved), {}, "nothing changed");
  assert.deepStrictEqual(changedSettings({ ui: { theme: "dark" } }, null), { ui: { theme: "dark" } });
});

test("restart notes say the change takes effect after a ccwm restart", () => {
  assert.strictEqual(restartNote([], {}), "");
  assert.strictEqual(restartNote(undefined, {}), "");
  assert.strictEqual(restartNote(["server.port", "x.y"], { "server.port": "port" }), "Saved; takes effect after ccwm restart: port, x.y.");
});

test("Missing only is its own server flag; the commit column shows a dash when there is none", () => {
  const p = new URLSearchParams(buildQuery({ ...DEFAULT_QUERY, activity: "missing", missing: true }, 10, null, false));
  assert.deepStrictEqual([p.get("missing_only"), p.has("activity"), p.has("include_missing")], ["1", false, false]);
  const q = new URLSearchParams(buildQuery({ ...DEFAULT_QUERY, activity: "week", missing: true }, 10, null, false));
  assert.deepStrictEqual([q.get("activity"), q.get("include_missing"), q.has("missing_only")], ["week", "1", false]);
  assert.strictEqual(commitText(null), "—");
  assert.strictEqual(commitText({ state: "not_git", commit: null }), "—");
  assert.strictEqual(commitText({ commit: { subject: "" } }), "—");
  assert.strictEqual(commitText({ commit: { subject: "Fix it" } }), "Fix it");
  assert.match(resumeWarningText("cwd_unsafe_characters"), /control or text-direction characters/);
  assert.match(resumeWarningText("continuation_other_project"), /another project/);
  assert.match(resumeWarningText("continuation_unassigned"), /outside every project/);
});

// ---- v0.2: the session activity indicator (REQUIREMENTS.md §21.8) ------------------------------
const {
  timedLabel, liveCounts, liveDescriptor, sessionLive, liveFilterLabel, LIVE_FILTERS, APPROVAL_NOTE, PROVENANCE,
} = require("../../web/app.js");
const fs = require("node:fs");
const path = require("node:path");

const one = (state, extra = {}) => ({
  state, sessions: 1, needs_approval: 0, needs_input: 0, working: 0, working_background: 0, waiting: 0, unknown: 0, [state]: 1,
  since: 1000, needs_approval_since: state === "needs_approval" ? 1000 : null, needs_input_since: state === "needs_input" ? 1000 : null,
  working_background_since: state === "working_background" ? 1000 : null,
  provenance: "hook", ...extra,
});

test("each state has its class, its label and a tooltip that names it", () => {
  const want = {
    needs_approval: ["live live--needs-approval", "Needs approval", /needs approval since .*Claude Code does not report an approval/],
    needs_input: ["live live--needs-input", "Needs your answer", /^Claude Code session: needs your answer since /],
    working: ["live live--working", "Working", /^Claude Code session: working since /],
    working_background: ["live live--working-background", "Working (background task)", /^Claude Code session: working on a background task since /],
    waiting: ["live live--waiting", "Waiting for input", /^Claude Code session: waiting for input since /],
    unknown: ["live live--unknown", "Session open", /^Claude Code session: state unknown since /],
  };
  for (const [state, [cls, label, title]] of Object.entries(want)) {
    const d = liveDescriptor(one(state), 1030);
    assert.strictEqual(d.cls, cls, state);
    assert.strictEqual(d.label, label, state);
    assert.match(d.title, title, state);
  }
  // No open session, or a state this page does not know: nothing.
  assert.strictEqual(liveDescriptor(null, 0), null);
  assert.strictEqual(liveDescriptor({ state: "dancing", sessions: 1 }, 0), null);
  // Without a time, no "since"; without a known source, none named.
  assert.strictEqual(liveDescriptor(one("working", { since: null, provenance: undefined }), 0).title, "Claude Code session: working");
});

test("the tooltip names where the state comes from; the approval note only with a hook's state", () => {
  assert.deepStrictEqual(PROVENANCE, {
    reported: "Reported by Claude Code", hook: "From Claude Code hooks", recorded: "From the session file",
    process: "The process runs; its state is not known",
  });
  for (const [provenance, words] of Object.entries(PROVENANCE)) {
    const title = liveDescriptor(one("working", { since: null, provenance }), 0).title;
    assert.strictEqual(title, `Claude Code session: working. ${words}`, provenance);
  }
  const approval = (provenance) => liveDescriptor(one("needs_approval", { since: null, provenance }), 1000).title;
  assert.strictEqual(approval("hook"), `Claude Code session: needs approval. From Claude Code hooks. ${APPROVAL_NOTE}`);
  assert.strictEqual(approval("reported"), "Claude Code session: needs approval. Reported by Claude Code",
    "the registry reports an approval: no note");
  assert.doesNotMatch(liveDescriptor(one("needs_input"), 1000).title, /does not report/, "only needs approval has the note");
  assert.strictEqual(liveDescriptor(one("waiting", { provenance: "bogus", since: null }), 0).title, "Claude Code session: waiting for input",
    "an unknown source is not named");
});

test("Needs approval and Needs your answer count whole minutes, then whole hours, from entering the state", () => {
  for (const [state, label] of [["needs_approval", "Needs approval"], ["needs_input", "Needs your answer"]]) {
    assert.strictEqual(timedLabel(state, 1000, 1000), label);
    assert.strictEqual(timedLabel(state, 1000, 1059), label);
    assert.strictEqual(timedLabel(state, 1000, 1060), `${label} · 1 min`);
    assert.strictEqual(timedLabel(state, 1000, 1000 + 59 * 60 + 59), `${label} · 59 min`);
    assert.strictEqual(timedLabel(state, 1000, 900), label, "a clock behind the server's");
    assert.strictEqual(timedLabel(state, null, 5000), label);
    assert.strictEqual(liveDescriptor(one(state), 1000 + 180).label, `${label} · 3 min`);
    assert.strictEqual(timedLabel(state, 1000, 1000 + 60 * 60 - 1), `${label} · 59 min`);
    assert.strictEqual(timedLabel(state, 1000, 1000 + 75 * 60), `${label} · 1 h`, "hours from the first full hour");
    assert.strictEqual(timedLabel(state, 1000, 1000 + 3 * 3600 + 59 * 60), `${label} · 3 h`, "whole hours");
  }
  // Each counts from its own time: an answer due since 1000 with an approval field set elsewhere.
  assert.strictEqual(liveDescriptor(one("needs_input", { needs_approval_since: 0 }), 1000 + 120).label, "Needs your answer · 2 min");
  assert.strictEqual(liveDescriptor(one("working"), 1000 + 600).label, "Working", "working on a turn: no minutes");
  assert.match(APPROVAL_NOTE, /approved that is still running shows here until it finishes/);
});

test("several sessions: the counts per state in the tooltip and the accessible name", () => {
  const live = { state: "needs_approval", sessions: 3, needs_approval: 1, working: 1, waiting: 1, unknown: 0, since: null, needs_approval_since: 500, provenance: "hook" };
  assert.strictEqual(liveCounts(live), "3 open sessions: 1 needs approval, 1 working, 1 waiting for input");
  const d = liveDescriptor(live, 500 + 120);
  assert.strictEqual(d.label, "Needs approval · 2 min · 3 open");
  assert.match(d.title, /^3 open sessions: 1 needs approval, 1 working, 1 waiting for input; needs approval since \S.*\. From Claude Code hooks\. Claude Code does not report/,
    "with several sessions, when the timed state began (the label's minutes may be cut short)");
  assert.strictEqual(
    liveCounts({ sessions: 6, needs_approval: 1, needs_input: 1, working: 1, working_background: 1, waiting: 1, unknown: 1 }),
    "6 open sessions: 1 needs approval, 1 needs your answer, 1 working, 1 working on a background task, 1 waiting for input, 1 state unknown",
    "most urgent first");
  assert.strictEqual(liveDescriptor({ state: "needs_input", sessions: 2, needs_input: 2, needs_input_since: 0, provenance: "reported" }, 300).label,
    "Needs your answer · 5 min · 2 open");
  assert.strictEqual(liveCounts({ sessions: 2, waiting: 1, unknown: 1 }), "2 open sessions: 1 waiting for input, 1 state unknown");
  assert.doesNotMatch(liveDescriptor({ ...live, state: "working", needs_approval: 0, working: 2 }, 0).title, /does not report/);
});

test("a session's state in the detail panel is a one-session aggregate", () => {
  assert.deepStrictEqual(sessionLive({ state: "working", since: 7, provenance: "reported" }),
    { state: "working", sessions: 1, working: 1, since: 7, provenance: "reported", needs_approval_since: null, needs_input_since: null, working_background_since: null });
  assert.strictEqual(sessionLive({ state: "needs_approval", since: 9 }).needs_approval_since, 9);
  assert.strictEqual(sessionLive({ state: "needs_input", since: 9 }).needs_input_since, 9);
  assert.strictEqual(sessionLive({ state: "needs_input", since: 9 }).needs_approval_since, null);
  assert.match(liveDescriptor(sessionLive({ state: "working_background", since: null, provenance: "reported" }), 0).title,
    /working on a background task\. Reported by Claude Code$/);
  assert.strictEqual(sessionLive(null), null);
  assert.strictEqual(sessionLive({ state: "?" }), null);
});

test("the three filters: their query value, their label with the count, the same in both views", () => {
  assert.deepStrictEqual(LIVE_FILTERS.map(([v]) => v), ["waiting", "working", "open"]);
  const stats = { live: { waiting_for_me: 2, working: 1, open: 3 } };
  assert.strictEqual(liveFilterLabel("waiting", stats), "Waiting for me (2)");
  assert.strictEqual(liveFilterLabel("working", stats), "Working (1)");
  assert.strictEqual(liveFilterLabel("open", stats), "Open (3)");
  assert.strictEqual(liveFilterLabel("open", null), "Open", "no count before the summary arrived");
  assert.strictEqual(liveFilterLabel("bogus", stats), "");
  for (const view of ["cards", "table"]) {
    for (const [v] of LIVE_FILTERS) {
      const q = new URLSearchParams(buildQuery(withView({ ...DEFAULT_QUERY, live: v }, view), 10, null, false));
      assert.strictEqual(q.get("live"), v, `${v} in ${view}`);
    }
  }
  assert.strictEqual(new URLSearchParams(buildQuery(DEFAULT_QUERY, 10)).has("live"), false);
  assert.strictEqual(new URLSearchParams(buildQuery({ ...DEFAULT_QUERY, live: "<x>" }, 10)).has("live"), false, "only known values");
});

test("the Settings toggle for non-interactive sessions is sent only when it changed", () => {
  const saved = { indicator: { show_noninteractive: false } };
  assert.deepStrictEqual(changedSettings(settingsPatch({ show_noninteractive: true }), saved), { indicator: { show_noninteractive: true } });
  assert.deepStrictEqual(changedSettings(settingsPatch({ show_noninteractive: false }), saved), {});
  assert.deepStrictEqual(settingsPatch({}).indicator, {});
});

test("the Settings toggle for live sessions first is sent only when it changed", () => {
  const saved = { indicator: { show_noninteractive: false, live_first: true } };
  assert.deepStrictEqual(changedSettings(settingsPatch({ live_first: false }), saved), { indicator: { live_first: false } });
  assert.deepStrictEqual(changedSettings(settingsPatch({ live_first: true, show_noninteractive: false }), saved), {});
});

// WCAG relative luminance and contrast of #rrggbb colours, and the hue in degrees.
function luminance(hex) {
  const c = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((x) => (x <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4));
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
}
function contrast(a, b) {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}
function hueAndSaturation(hex) {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
  const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min;
  if (d === 0) return { hue: 0, saturation: 0 };
  const hue = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
  return { hue: (hue * 60 + 360) % 360, saturation: d / (1 - Math.abs(max + min - 1)) };
}

// The custom properties of each theme block of the stylesheet: the light defaults, then the
// dark ones (system preference and the explicit choice) on top.
function themes(css) {
  const vars = (block) => Object.fromEntries([...block.matchAll(/--([a-z-]+):\s*(#[0-9a-f]{6})/g)].map((m) => [m[1], m[2]]));
  const light = vars(css.match(/^:root \{([^}]*)\}/m)[1]);
  const system = vars(css.match(/@media \(prefers-color-scheme: dark\) \{\s*:root:not\(\[data-theme="light"\]\) \{([^}]*)\}/)[1]);
  const chosen = vars(css.match(/:root\[data-theme="dark"\] \{([^}]*)\}/)[1]);
  return { light, dark: { ...light, ...system }, chosen: { ...light, ...chosen } };
}

// v0.4 (REQUIREMENTS.md §23.8): every surface text may sit on, and every colour used as text.
const SURFACES = ["bg", "panel", "raised", "sel", "hover"];
const TEXT = ["fg", "muted", "faint", "accent", "dirty", "clean", "missing", "live-approval", "live-working", "live-waiting", "live-idle"];

test("each indicator colour has 4.5:1 contrast; needs approval is far from the dirty orange; waiting is a cyan teal, far from the Today green", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  for (const [name, t] of Object.entries(themes(css))) {
    for (const v of ["live-approval", "live-working", "live-waiting", "live-idle"]) {
      for (const bg of SURFACES) {
        const ratio = contrast(t[v], t[bg]);
        assert.ok(ratio >= 4.5, `${name}: --${v} ${t[v]} on --${bg} ${t[bg]} is ${ratio.toFixed(2)}:1`);
      }
    }
    const apart = (a, b) => {
      const d = Math.abs(hueAndSaturation(t[a]).hue - hueAndSaturation(t[b]).hue);
      return Math.min(d, 360 - d);
    };
    const fromDirty = apart("live-approval", "dirty");
    assert.ok(fromDirty >= 45, `${name}: needs approval ${t["live-approval"]} is ${fromDirty.toFixed(0)}° from the dirty orange ${t.dirty}`);
    const waiting = hueAndSaturation(t["live-waiting"]);
    assert.ok(waiting.saturation >= 0.4 && waiting.hue >= 175 && waiting.hue <= 200, `${name}: waiting is a cyan teal, not a gray: ${t["live-waiting"]} (hue ${waiting.hue.toFixed(0)}°)`);
    const fromToday = apart("live-waiting", "today");
    assert.ok(fromToday >= 30, `${name}: waiting ${t["live-waiting"]} is ${fromToday.toFixed(0)}° from the Today green ${t.today}`);
  }
  const t = themes(css);
  assert.deepStrictEqual(
    ["live-approval", "live-working", "live-waiting", "live-idle"].map((v) => t.dark[v]),
    ["live-approval", "live-working", "live-waiting", "live-idle"].map((v) => t.chosen[v]),
    "both ways to the dark theme use the same colours");
  assert.match(css, /\.live--waiting \.live-dot \{ background: var\(--live-waiting\); \}/);
  assert.match(css, /\.live--needs-approval \.live-label, \.live--needs-input \.live-label \{ color: var\(--live-approval\); font-weight: 600; \}/,
    "needs your answer is the magenta of needs approval");
  assert.match(css, /\.live--needs-approval \.live-dot, \.live--needs-input \.live-dot \{ background: var\(--live-approval\); \}/);
  assert.match(css, /\.live--working-background \.live-dot \{ background: var\(--live-working\); \}/,
    "a background task is the purple of working");
});

test("the stylesheet pulses only `working`, stops it under reduced motion, and the dot is decorative", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  assert.match(css, /\.live--working \.live-dot \{[^}]*animation: live-pulse 2s ease-in-out infinite/);
  assert.match(css, /@media \(prefers-reduced-motion: reduce\) \{\s*\.live--working \.live-dot \{ animation: none; \}/);
  assert.doesNotMatch(css.replace(/\.live--working \.live-dot \{[^}]*\}/, ""), /live-pulse 2s/, "nothing else pulses");
  assert.doesNotMatch(css.match(/\.live--working-background \.live-dot \{[^}]*\}/)[0], /animation/, "a background task is steady");
  assert.match(css, /\.live--unknown \.live-dot \{[^}]*border: 2px solid/, "unknown is a hollow ring");
  assert.match(css, /\.pt \.w-live \{ width: [0-9.]+rem; \}/, "the Claude column has a width in rem");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /h\("span", \{ class: "live-dot", "aria-hidden": "true" \}\)/);
});

// ---- v0.2.1: the card sections, the "⋯" menu and the detail panel's wording ------------------------
const {
  changeTime, ESTIMATED_NOTE, gitParts, gitLine, cardSessionLines, menuActions, stateTags, foundFrom, watchingText,
} = require("../../web/app.js");

test("an inferred last change is said in plain words, with a tooltip saying it was estimated", () => {
  const now = Math.floor(new Date(2027, 0, 15, 12, 0, 0).getTime() / 1000); // local noon
  const at = (s) => now - s;
  // Observed: the relative time as it is.
  const seen = changeTime({ at: at(120), kind: "observed", days_ago: 0 }, now);
  assert.deepStrictEqual([seen.text, seen.estimated], ["2 min ago", false]);
  assert.match(seen.title, /\(observed\)$/);
  // Inferred: "about …" before every "… ago", "(estimated)" after the rest.
  const cases = [
    [{ at: at(120), days_ago: 0 }, "about 2 min ago"],
    [{ at: at(3 * 3600), days_ago: 0 }, "about 3 h ago"],
    [{ at: at(2 * 86400), days_ago: 2 }, "about 2 days ago"],
    [{ at: at(21 * 86400), days_ago: 21 }, "about 3 weeks ago"],
    [{ at: at(86400), days_ago: 1 }, "yesterday (estimated)"],
    [{ at: at(10), days_ago: 0 }, "just now (estimated)"],
  ];
  for (const [a, text] of cases) {
    const t = changeTime({ ...a, kind: "inferred" }, now);
    assert.strictEqual(t.text, text);
    assert.strictEqual(t.estimated, true);
    assert.ok(t.title.endsWith(`\n${ESTIMATED_NOTE}`), t.title);
  }
  const old = changeTime({ at: at(400 * 86400), days_ago: 400, kind: "inferred" }, now);
  assert.match(old.text, / \(estimated\)$/, "a date takes no \"about\"");
  assert.strictEqual(ESTIMATED_NOTE, "Estimated from file times — not seen live");
  assert.doesNotMatch(cases.map(([a]) => changeTime({ ...a, kind: "inferred" }, now).text).join(" "), /≈/, "no bare marker");
  // Unknown stays unknown.
  assert.strictEqual(changeTime({ at: null, kind: null }, now), null);
  assert.strictEqual(changeTime(null, now), null);
});

test("git line in privacy mode shows the status only (v0.4.1, §24.4)", () => {
  // The server omits the branch and marks the view: no "no branch", "detached HEAD" or "?" stands in for it.
  const hidden = { state: "ok", names_hidden: true, staged: 0, modified: 2, untracked: 0 };
  assert.deepStrictEqual(gitParts(hidden), { branch: null, status: "2 modified" });
  assert.strictEqual(gitLine(hidden), "2 modified");
  assert.strictEqual(gitSummary(hidden), "2 modified");
  assert.strictEqual(gitLine({ ...hidden, modified: 0 }), "clean");
  assert.strictEqual(gitLine({ ...hidden, detached: true, modified: 0 }), "clean");
  assert.strictEqual(gitLine({ state: "status_disabled_old_git", names_hidden: true }), "status unavailable");
  assert.strictEqual(gitLine({ state: "partial_clone", names_hidden: true }), "Git status unavailable (partial clone)");
  // Final review, important 2: the table cell's tooltip names no branch, and never "null".
  const { gitCell: cell } = require("../../web/app.js");
  const tip = cell({ ...hidden, ahead: 1, commit: { time: 1 } }, true).tip;
  assert.doesNotMatch(tip, /null|undefined/, tip);
  assert.match(tip, /^2 modified/, tip);
  assert.doesNotMatch(cell({ state: "status_disabled_old_git", names_hidden: true }, true).tip, /null|undefined/);
});

test("privacy mode's words match what it hides (v0.4.1 review minors)", () => {
  const { searchPlaceholder, PRIVACY_TIP, trackingText } = require("../../web/app.js");
  assert.strictEqual(searchPlaceholder(true), "Search name", "§24.4: no branch search in privacy mode");
  assert.strictEqual(searchPlaceholder(false), "Search name, path or branch");
  for (const word of ["paths", "user names", "remote URLs", "branch names", "commit subjects", "file names", "session titles", "prompts", "resume commands"]) {
    assert.ok(PRIVACY_TIP.includes(word), `${word} in "${PRIVACY_TIP}"`);
  }
  // The panel's tracking line: the counts stay when the upstream's name is hidden.
  assert.strictEqual(trackingText({ upstream: "origin/main", ahead: 2, behind: 1 }), "origin/main (local refs; ccwm never fetches) · 2 ahead, 1 behind");
  assert.strictEqual(trackingText({ names_hidden: true, ahead: 2, behind: 1 }), "2 ahead, 1 behind (local refs; ccwm never fetches)");
  assert.strictEqual(trackingText({ names_hidden: true }), null, "nothing tracked: no line");
  assert.strictEqual(trackingText({ upstream: "origin/main" }), "origin/main (local refs; ccwm never fetches)");
  assert.strictEqual(trackingText(null), null);
});

test("Git in two parts: branch · status on cards, branch: status elsewhere (unchanged)", () => {
  const clean = { state: "ok", branch: "main", staged: 0, modified: 0, untracked: 0 };
  assert.deepStrictEqual(gitParts(clean), { branch: "main", status: "clean" });
  assert.strictEqual(gitLine(clean), "main · clean");
  assert.strictEqual(gitSummary(clean), "main: clean");
  assert.strictEqual(gitLine({ ...clean, untracked: 1, behind: 2 }), "main · 1 untracked, 2 behind");
  assert.strictEqual(gitLine({ state: "ok", detached: true }), "detached HEAD · clean");
  assert.strictEqual(gitLine({ state: "not_git" }), "Not a Git repository");
  assert.strictEqual(gitLine(null), "Git not checked yet");
  assert.strictEqual(gitLine({ state: "partial_clone" }), "Git status unavailable (partial clone)");
  assert.strictEqual(gitLine({ state: "partial_clone", branch: "dev" }), "dev · Git status unavailable (partial clone)");
  for (const state of ["status_disabled_old_git", "status_disabled_local_filters", "status_disabled_attributes_file"]) {
    assert.strictEqual(gitLine({ state }), "? · status unavailable", state);
    assert.strictEqual(gitLine({ state, branch: "main" }), "main · status unavailable", state);
  }
  for (const state of ["git_missing", "unsafe_repository", "timeout", "error"]) {
    assert.strictEqual(gitLine({ state, branch: "main" }), gitSummary({ state, branch: "main" }), `${state} names no branch`);
  }
});

test("the card's Claude section: the latest session and when, then the count; none says so", () => {
  const now = Math.floor(new Date(2027, 0, 15, 12, 0, 0).getTime() / 1000);
  assert.deepStrictEqual(cardSessionLines({ count: 0, latest: null }, now), { title: null, first: "No Claude Code sessions yet", count: null });
  assert.deepStrictEqual(cardSessionLines(null, now), { title: null, first: "No Claude Code sessions yet", count: null });
  assert.deepStrictEqual(
    cardSessionLines({ count: 3, latest: { title: "Fix it", title_source: "ai_title", last_activity_at: now - 120 } }, now),
    { title: "Fix it", first: "2 min ago", count: "3 recorded sessions" });
  assert.deepStrictEqual(
    cardSessionLines({ count: 1, latest: { title_source: null, last_activity_at: null } }, now),
    { title: null, first: "Untitled session · time unknown", count: "1 recorded session" });
  assert.deepStrictEqual(
    cardSessionLines({ count: 2, latest: { title_source: "ai_title", last_activity_at: now - 7200 } }, now),
    { title: null, first: "Latest session · 2 h ago", count: "2 recorded sessions" }, "privacy mode: the title is hidden");
  // The table's one line is unchanged.
  assert.strictEqual(sessionSummary({ count: 1, latest: { title_source: "ai_title", last_activity_at: now - 7200 } }, now), "Latest session 2 h ago · 1 recorded session");
});

test("the ⋯ menu: Hide or Unhide for a present project, Forget for a missing one; the state in words", () => {
  assert.deepStrictEqual(menuActions({ missing_since: null, ignored: false }), ["hide"]);
  assert.deepStrictEqual(menuActions({ missing_since: null, ignored: true }), ["unhide"]);
  assert.deepStrictEqual(menuActions({ missing_since: 5, ignored: false }), ["forget"]);
  assert.deepStrictEqual(menuActions({ missing_since: 5, ignored: true }), ["forget"]);
  assert.deepStrictEqual(stateTags({ missing_since: null, ignored: false }), []);
  assert.deepStrictEqual(stateTags({ missing_since: 5, ignored: true }), ["Missing", "Hidden"]);
});

test("the detail panel says where a project was found and how it is watched, in plain words", () => {
  assert.strictEqual(foundFrom(["marker", "session"]), "CLAUDE.md and Claude Code sessions");
  assert.strictEqual(foundFrom(["session", "marker"]), "CLAUDE.md and Claude Code sessions", "a fixed order");
  assert.strictEqual(foundFrom(["session"]), "Claude Code sessions");
  assert.strictEqual(foundFrom(["marker", "future"]), "CLAUDE.md and future", "an unknown source is named as sent");
  assert.strictEqual(foundFrom([]), "unknown");
  assert.strictEqual(watchingText("partial", null), "partly — some folders are checked at each scan");
  assert.strictEqual(watchingText("partial", "budget"), "partly — some folders are checked at each scan (the watch budget is used up)");
  assert.strictEqual(watchingText("polled", "watcher_unavailable"), "no — the project is checked at each scan (no inotify instance)");
  assert.strictEqual(watchingText("watched", null), "yes — changes are seen live");
  assert.strictEqual(watchingText("polled", "something_new"), "no — the project is checked at each scan", "an unknown reason is left out");
  assert.strictEqual(watchingText(null, null), null);
});

test("every text colour keeps 4.5:1 on every surface, in every theme (v0.4 tokens)", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  for (const [name, t] of Object.entries(themes(css))) {
    for (const v of [...SURFACES, ...TEXT]) assert.ok(t[v], `${name}: --${v} is defined`);
    for (const fg of TEXT) {
      for (const bg of SURFACES) {
        const ratio = contrast(t[fg], t[bg]);
        assert.ok(ratio >= 4.5, `${name}: --${fg} ${t[fg]} on --${bg} ${t[bg]} is ${ratio.toFixed(2)}:1`);
      }
    }
    // Text on a filled background: the primary button, the pressed toolbar buttons, the warnings.
    for (const [fg, bg] of [["accent-fg", "accent"], ["badge-fg", "badge-bg"], ["warn-fg", "warn-bg"]]) {
      const ratio = contrast(t[fg], t[bg]);
      assert.ok(ratio >= 4.5, `${name}: --${fg} on --${bg} is ${ratio.toFixed(2)}:1`);
    }
    // The surfaces step: a raised area and a selected row are visible, however subtly.
    assert.notStrictEqual(t.raised, t.panel, `${name}: raised differs from panel`);
    assert.notStrictEqual(t.sel, t.panel, `${name}: the selection differs from panel`);
  }
  const t = themes(css);
  assert.deepStrictEqual(t.dark, t.chosen, "both ways to the dark theme use the same colours");
});

test("the type scale: every font size is a token, and none is below 13 px", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  const sizes = [...css.matchAll(/font-size:\s*([^;}]+)/g)].map((m) => m[1].trim());
  assert.ok(sizes.length > 10);
  for (const size of sizes) assert.match(size, /^var\(--t-(xs|sm|nav|base|md|lg)\)$/, `font-size: ${size}`);
  const scale = Object.fromEntries([...css.matchAll(/--t-([a-z]+):\s*([0-9.]+)rem/g)].map((m) => [m[1], Number(m[2]) * 16]));
  assert.deepStrictEqual(scale, { xs: 13, sm: 14, nav: 15, base: 16, md: 18, lg: 22 }, "one step up after real use, the body to 16 px in the polish round (2026-12-04); 15 px for the sidebar's items (v0.4.0 final)");
  assert.ok(Object.values(scale).every((px) => px >= 13), "nothing below 13 px");
  assert.match(css, /^body \{[^}]*font-size: var\(--t-base\)/m, "the body is 16 px");
  assert.match(css, /^\.svc \{[^}]*font-size: var\(--t-xs\)/m, "the sidebar's status block: one compact card at 13 px (v0.4.0 final; 14 px in polish round 2)");
});

test("the card markup: no nested boxes or section labels (v0.4), no source or monitoring tags, the ⋯ menu as an accessible popover", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  for (const label of ["Files", "Git", "Claude"]) assert.doesNotMatch(js, new RegExp(`(?<!p)section\\("${label}"`), `${label}: no section labels on cards (§23.4; the panel's psection is not one)`);
  const card = js.match(/  function card\(p\) \{[\s\S]*?\n  \}\n/)[0];
  // Stop 4 review: the same controls in the same places on every card; only emphasis changes.
  assert.match(card, /h\("div", \{ class: "foot" \}, details, copy, h\("span", \{ class: "spacer" \}\), stateTagsEl\(p\), \.\.\.moreMenu\(p, "c"\)\)/, "one footer for every card");
  assert.match(card, /class: `btn\$\{attentionState\(p\.live\) \? " primary" : ""\}`/, "Details filled only while a session waits for the user (round 3), never a link");
  assert.match(card, /const copy = copyResumeControl\(p, false, waitingFocus\(p\)\);/, "Copy resume stays in place, disabled with its reason (copyResumeControl), when there is nothing to copy");
  assert.match(js, /: why \? \{ "aria-disabled": "true", "aria-label": `Copy resume: \$\{why\}`, "data-tip": why \}/, "disabled with the reason (privacy mode)");
  assert.doesNotMatch(js, /text: "partly watched"|text: "polled"|"badge", text: s\b/, "no monitoring or source tags on cards");
  assert.doesNotMatch(js, /text: "≈"/, "no bare ≈ marker");
  assert.match(js, /"aria-haspopup": "menu", "aria-expanded": "false"/);
  assert.match(js, /role: "menu", popover: "auto"/);
  assert.match(js, /role: "menuitem", tabindex: "-1"/);
  for (const key of ["ArrowDown", "ArrowUp", "Home", "End", "Escape", "Tab"]) assert.match(js, new RegExp(`case "${key}"`), key);
  assert.match(js, /\["ignored", "Show hidden"\]/, "the Filters menu says Show hidden (the query keeps include_ignored)");
  assert.doesNotMatch(js, /Show ignored|Un-ignore|"Ignore"/, "no Ignore wording left in the page");
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  assert.doesNotMatch(css, /\.card \.sec\b|text-transform: uppercase/, "no boxed or uppercase sections");
  assert.match(css, /\.cards \{[^}]*grid-auto-rows: 1fr/, "uniform card heights");
  assert.doesNotMatch(css.replace(/@keyframes[^}]*\}[^}]*\}/g, "").replace(/\.live--working \.live-dot \{[^}]*\}/, ""), /opacity:\s*0?\.\d/,
    "no dimmed text: an opacity below 1 would take it under 4.5:1 (only the working dot's pulse animates opacity)");
});

// ---- v0.2.1: "recorded" session counts and "· N open" ---------------------------------------------
const { liveLabel, recordedCount, RECORDED_TIP, RECORDED_STAT_TIP } = require("../../web/app.js");

test("the live label: the most urgent state, its minutes, and \"· N open\" only with several open sessions", () => {
  const at = 10000;
  assert.strictEqual(liveLabel({ state: "working", sessions: 1 }, at), "Working", "one session: no count");
  assert.strictEqual(liveLabel({ state: "working" }, at), "Working", "no count known: none shown");
  assert.strictEqual(liveLabel({ state: "working", sessions: 2 }, at), "Working · 2 open");
  assert.strictEqual(liveLabel({ state: "waiting", sessions: 3 }, at), "Waiting for input · 3 open");
  assert.strictEqual(liveLabel({ state: "unknown", sessions: 2 }, at), "2 sessions open", "unknown: the count is the label");
  assert.strictEqual(liveLabel({ state: "unknown", sessions: 1 }, at), "Session open");
  assert.strictEqual(liveLabel({ state: "needs_approval", sessions: 1, needs_approval_since: at - 30 }, at), "Needs approval");
  assert.strictEqual(liveLabel({ state: "needs_approval", sessions: 2, needs_approval_since: at - 30 }, at), "Needs approval · 2 open");
  assert.strictEqual(liveLabel({ state: "needs_approval", sessions: 2, needs_approval_since: at - 12 * 60 }, at), "Needs approval · 12 min · 2 open",
    "the minutes, then the count");
  // The descriptor shows exactly this label; a one-session aggregate (the detail panel) has no count.
  const two = { state: "working", sessions: 2, working: 1, waiting: 1, since: null, needs_approval_since: null };
  assert.strictEqual(liveDescriptor(two, at).label, liveLabel(two, at));
  assert.strictEqual(liveDescriptor(sessionLive({ state: "working", since: 1 }), at).label, "Working");
});

test("the minute counter rebuilds the label with liveLabel, so the count survives it", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const refresh = js.match(/function refreshTimedLabels\(\) \{[\s\S]*?\n  \}/)[0];
  assert.match(refresh, /liveLabel\(/, "the counter uses the shared function");
  assert.doesNotMatch(refresh, /timedLabel\(/, "not the minutes alone (that would drop \"· N open\")");
  assert.match(refresh, /\[TIMED_SINCE\[state\]\]: Number\(el\.dataset\.timedSince\)/, "every timed state, each with its own time");
  assert.match(js, /setInterval\(\(\) => \{ refreshTimedLabels\(\);/, "one 30 s timer (§23.6)");
  assert.match(refresh, /sessions: Number\(el\.dataset\.open\)/, "with the open count kept on the element");
  assert.match(js, /el\.dataset\.open = String\(live\.sessions \|\| 1\)/);
  // Simulate what the counter computes three minutes later for a project with two open sessions.
  assert.strictEqual(liveLabel({ state: "needs_approval", needs_approval_since: 1000, sessions: Number("2") }, 1000 + 180), "Needs approval · 3 min · 2 open");
});

test("session counts say \"recorded\", never \"open\", with the tooltip explaining Claude Code's cleanup", () => {
  assert.strictEqual(recordedCount(1), "1 recorded session");
  assert.strictEqual(recordedCount(24), "24 recorded sessions");
  assert.match(RECORDED_TIP, /^Claude Code conversations recorded for this project \(their transcripts on disk\)\. /);
  assert.match(RECORDED_TIP, /after 30 days without activity by default \(cleanupPeriodDays\)\.$/);
  assert.match(RECORDED_STAT_TIP, /sessions outside every project are not counted/);
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  // v0.4: the statistic is in the Overview's subtitle, with its tooltip and as screen-reader text.
  assert.match(js, /part\(`\$\{recordedCount\(stats\.total_sessions\)\} in projects`, RECORDED_STAT_TIP\)/, "the Overview's statistic");
  assert.match(js, /field\("Recorded", h\("span", \{ "data-tip": RECORDED_TIP, text: recordedCount\(s\.total\) \}\)\)/, "the details panel (v0.4), with the tooltip");
  // Stop 4: the title on its own line; "11 min ago · 14 sessions" below it, short enough never to be cut.
  assert.match(js, /text: s\.count \? `\$\{s\.first\} · \$\{plural\(p\.sessions\.count, "session"\)\}` : s\.first/, "the card's count line");
  assert.match(js, /"data-tip": s\.count \? RECORDED_TIP : null/, "its tooltip explains recorded sessions");
  assert.doesNotMatch(js, /"sessions in projects"|field\("Sessions", /, "the old wording is gone");
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  assert.match(css, /\.pt \.w-live \{ width: 15rem; \}/, "the Claude column holds \"Needs approval · 3 min · 2 open\"; longer labels end in an ellipsis");
});

// ---- v0.2.1: last activity (REQUIREMENTS.md §5.3/§5.4) ------------------------------------------
const { activityTip, SORT_OPTIONS, ACTIVITY_FILTERS } = require("../../web/app.js");

test("the activity tooltip: the last activity, then the file change and the latest session", () => {
  const now = Math.floor(new Date(2027, 0, 15, 12, 0, 0).getTime() / 1000);
  const H = 3600, D = 86400;
  const sess = (at) => ({ count: 2, latest: { title: "t", title_source: "ai_title", last_activity_at: at } });
  // The session is newer: the last activity is the session's time.
  assert.deepStrictEqual(
    activityTip({ at: now - 2 * D, days_ago: 2, kind: "inferred", last_at: now - 3 * H, last_days_ago: 0 }, sess(now - 3 * H), now),
    ["Last activity: 3 h ago", "Files: about 2 days ago · Claude: 3 h ago"]);
  // The file change is newer: said as the Files section says it ("about" when estimated).
  assert.deepStrictEqual(
    activityTip({ at: now - 2 * D, days_ago: 2, kind: "inferred", last_at: now - 2 * D, last_days_ago: 2 }, sess(now - 9 * D), now),
    ["Last activity: about 2 days ago", "Files: about 2 days ago · Claude: 9 days ago"]);
  assert.deepStrictEqual(
    activityTip({ at: now - 120, days_ago: 0, kind: "observed", last_at: now - 120, last_days_ago: 0 }, sess(now - 9 * D), now),
    ["Last activity: 2 min ago", "Files: 2 min ago · Claude: 9 days ago"]);
  // No session: the file time is the last activity (the fallback).
  assert.deepStrictEqual(
    activityTip({ at: now - 2 * D, days_ago: 2, kind: "inferred", last_at: now - 2 * D, last_days_ago: 2 }, { count: 0, latest: null }, now),
    ["Last activity: about 2 days ago", "Files: about 2 days ago · Claude: no sessions"]);
  // No file time: the session alone; a session without a time; nothing at all.
  assert.deepStrictEqual(
    activityTip({ at: null, days_ago: null, kind: null, last_at: now - 3 * H, last_days_ago: 0 }, sess(now - 3 * H), now),
    ["Last activity: 3 h ago", "Files: unknown · Claude: 3 h ago"]);
  assert.deepStrictEqual(
    activityTip({ at: now - 120, days_ago: 0, kind: "observed", last_at: now - 120, last_days_ago: 0 }, { count: 1, latest: { last_activity_at: null } }, now),
    ["Last activity: 2 min ago", "Files: 2 min ago · Claude: time unknown"]);
  assert.deepStrictEqual(activityTip({ at: null, last_at: null }, null, now), ["Last activity: unknown", "Files: unknown · Claude: no sessions"]);
  // The server's calendar days win over the browser's for the time the badge is computed from.
  assert.match(activityTip({ at: null, last_at: now - 3 * H, last_days_ago: 1 }, sess(now - 3 * H), now)[0], /yesterday$/);
});

test("sorts: last activity is the default, the file change its own option; the filter says \"Active today\"", () => {
  assert.deepStrictEqual(SORT_OPTIONS[0], ["activity:desc", "Last activity, newest first"]);
  assert.strictEqual(`${DEFAULT_QUERY.sort}:${DEFAULT_QUERY.order}`, SORT_OPTIONS[0][0], "the default query is the first option");
  assert.ok(SORT_OPTIONS.some(([v, t]) => v === "file:desc" && t === "Last file change, newest first"));
  assert.strictEqual(new Set(SORT_OPTIONS.map(([v]) => v)).size, SORT_OPTIONS.length);
  assert.strictEqual(new URLSearchParams(buildQuery({ ...DEFAULT_QUERY, sort: "file" }, 10)).get("sort"), "file");
  assert.deepStrictEqual(ACTIVITY_FILTERS.find(([v]) => v === "today"), ["today", "Active today"]);
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  // v0.4: the column shows the last activity and sorts by it; the file change alone is in the Sort menu.
  assert.match(js, /sortHeader\("Last activity", "activity"\)/, "the table's Last activity column sorts by what it shows");
  // v0.4: "Today" on the activity segment, its count from modified_today (the bucket of last activity).
  assert.match(js, /\["today", "Today", "modified_today"\]/);
  assert.doesNotMatch(js, /"changed today"|"Changed today"|Last change, newest/);
});

test("the activity badge: an underlined button, its tooltip on hover, keyboard focus and click, and described for screen readers", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const badge = js.match(/function activityBadge\(p, cls, place, text\) \{[\s\S]*?\n  \}/)[0];
  assert.match(badge, /h\("button", \{ type: "button", class: `\$\{cls\} has-tip`, "aria-describedby": id/, "a button: focusable and announced");
  assert.match(badge, /const id = `tip-\$\{place\}-\$\{p\.id\}`/, "a stable id: an element kept by a live update keeps its description");
  // v0.4: delegated, so an element kept across live updates keeps its tooltip (§23.6).
  for (const ev of ["click", "mouseover", "mouseout", "focusin", "focusout"]) assert.match(js, new RegExp(`document\\.addEventListener\\("${ev}", \\(ev\\) => \\{ const el = tipTarget|document\\.addEventListener\\("${ev}", \\(ev\\) => \\{\\n    const el = tipTarget|document\\.addEventListener\\("${ev}", \\(ev\\) => \\{ if \\(tipTarget`), ev);
  assert.match(badge, /h\("span", \{ id, hidden: true, text: lines\.join\("\. "\) \}\)/, "the description screen readers get");
  assert.doesNotMatch(badge, /title:/, "no native title (keyboard focus never shows it)");
  assert.match(js, /class: "tip", popover: "manual", "aria-hidden": "true"/, "the visible tooltip is not read twice");
  assert.match(js, /ev\.key === "Escape" && tipFor/, "Escape hides it");
  assert.match(js, /\.\.\.activityBadge\(p, "small muted activity", "c", lastActivityCell\(/, "on cards (v0.4: the time, the bucket in the tooltip)");
  // v0.4: the table's Last activity cell carries the same tooltip, focusable (§23.4).
  assert.match(js, /h\("span", \{ class: "when has-tip", tabindex: "0", "data-tip": c\.tip \}/, "in the table");
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  // No dotted underline on relative times (polish round, 2026-12-04); the tooltip stays on hover and focus.
  assert.doesNotMatch(css, /dotted var\(--muted\)/, "no dotted underline");
  assert.match(css, /^\.has-tip \{ cursor: help; \}/m);
  assert.match(css, /button\.has-tip \{ background: none; border: none;/, "the button keeps the text's look");
  assert.match(css, /\.tip \{[^}]*white-space: pre-line/, "two lines");
});

// ---- v0.2.2: Git older than 2.41 -----------------------------------------------------------------
const {
  gitUnavailableReason, gitNotice, uncommittedStat, gitLine: gitLine22,
} = require("../../web/app.js");

test("the old-Git limitation is said once: short card text, the reason only in the details", () => {
  for (const state of ["status_disabled_old_git", "status_disabled_local_filters", "status_disabled_attributes_file", "partial_clone_no_lazy_fetch"]) {
    const line = gitLine22({ state, branch: "main" });
    assert.ok(line.length <= "main · status unavailable".length, `${state}: the card line stays short`);
    assert.ok(!/2\.4|too old|filter|attributes/i.test(line), `${state}: no explanation on the card`);
    assert.ok(gitUnavailableReason({ state }), `${state}: the details say why`);
  }
  assert.match(gitUnavailableReason({ state: "status_disabled_attributes_file" }), /^Attributes file too large for safe mode/);
  assert.match(gitUnavailableReason({ state: "status_disabled_local_filters" }), /own Git configuration defines filter drivers/);
  for (const g of [null, { state: "ok" }, { state: "partial_clone" }, { state: "status_disabled_unsafe_config" }, { state: "not_git" }]) {
    assert.strictEqual(gitUnavailableReason(g), null, JSON.stringify(g));
  }
});

test("the Git notice names the version and the mode, and says nothing for hardened Git", () => {
  const safe = gitNotice({ version: "2.34.1", status_mode: "safe" });
  assert.match(safe.summary, /Git 2\.34\.1 is older than 2\.41: Git status runs in safe mode/);
  assert.ok(safe.details.some((d) => /keep your distribution's Git updated/.test(d)));
  assert.ok(safe.details.some((d) => /2\.41 or later/.test(d)));
  assert.match(gitNotice({ version: "2.25.1", status_mode: "disabled" }).summary, /unavailable for every project/);
  assert.match(gitNotice({ version: "2.39.0", status_mode: "unhardened" }).summary, /unhardened/);
  assert.strictEqual(gitNotice({ version: "2.43.0", status_mode: "hardened" }), null);
  assert.strictEqual(gitNotice({ version: null, status_mode: "disabled" }), null, "no Git: the cards say so");
  assert.strictEqual(gitNotice(null), null);
});

test("a Git that ignores GIT_NO_LAZY_FETCH is named once, in every mode", () => {
  const line = /Partial clones: status unavailable on this Git \(it ignores GIT_NO_LAZY_FETCH/;
  const hardened = gitNotice({ version: "2.44.0", status_mode: "hardened", honors_no_lazy_fetch: false });
  assert.match(hardened.summary, /Git 2\.44\.0 ignores GIT_NO_LAZY_FETCH/);
  assert.ok(hardened.details.some((d) => line.test(d)));
  const safe = gitNotice({ version: "2.34.1", status_mode: "safe", honors_no_lazy_fetch: false });
  assert.match(safe.summary, /safe mode/);
  assert.strictEqual(safe.details.filter((d) => line.test(d)).length, 1);
  const honoring = gitNotice({ version: "2.40.2", status_mode: "safe", honors_no_lazy_fetch: true });
  assert.ok(!honoring.details.some((d) => line.test(d)));
  assert.strictEqual(gitNotice({ version: "2.45.0", status_mode: "hardened", honors_no_lazy_fetch: true }), null);
  assert.strictEqual(gitNotice({ version: "2.43.0", status_mode: "hardened" }), null, "an older daemon: no guess");
  assert.match(gitUnavailableReason({ state: "partial_clone_no_lazy_fetch" }), /^Partial clone on a Git that ignores GIT_NO_LAZY_FETCH/);
});

test("uncommitted changes show '—' while any status is unknown, never a misleading count", () => {
  assert.deepStrictEqual(uncommittedStat({ uncommitted_changes: 0, uncommitted_unknown: 0 }), { text: "0", title: undefined });
  assert.deepStrictEqual(uncommittedStat({ uncommitted_changes: 3 }), { text: "3", title: undefined }, "an older daemon");
  const none = uncommittedStat({ uncommitted_changes: 0, uncommitted_unknown: 97 });
  assert.strictEqual(none.text, "—");
  assert.strictEqual(none.title, "Not known: Git status is unavailable for 97 projects.");
  const some = uncommittedStat({ uncommitted_changes: 2, uncommitted_unknown: 1 });
  assert.strictEqual(some.text, "—");
  assert.strictEqual(some.title, "Not known exactly: at least 2; Git status is unavailable for 1 project.");
});

test("noOpenSessionsHint: none open with the registry read, else why not and the optional hooks", () => {
  const { noOpenSessionsHint } = require("../../web/app.js");
  const narrow = { rule: "narrow" };
  assert.deepStrictEqual(noOpenSessionsHint({ state: "recognized" }, narrow),
    { text: "No open Claude Code sessions.", hooks: false });
  const absent = noOpenSessionsHint({ state: "absent" }, null);
  assert.match(absent.text, /sessions folder does not exist yet/);
  assert.strictEqual(absent.hooks, true);
  // Unreadable: a restart only under the narrow rule (§22.9); otherwise `ccwm status`.
  const missed = noOpenSessionsHint({ state: "unreadable" }, narrow);
  assert.match(missed.text, /created again after ccwm started/);
  assert.match(missed.text, /ccwm restart/);
  assert.strictEqual(missed.hooks, true);
  for (const other of [{ rule: "broad" }, { rule: "covered" }, null, undefined]) {
    const u = noOpenSessionsHint({ state: "unreadable" }, other);
    assert.match(u.text, /cannot be read \(ccwm status says more\)/, JSON.stringify(other));
    assert.doesNotMatch(u.text, /restart/);
    assert.strictEqual(u.hooks, true);
  }
  // Not read (no config directory, an older daemon, the status not loaded yet).
  for (const r of [null, undefined, {}, { state: null }]) {
    const n = noOpenSessionsHint(r, null);
    assert.match(n.text, /has not read/, JSON.stringify(r));
    assert.strictEqual(n.hooks, true);
  }
  // Never the old "no session reports yet" wording: hooks are no longer the only source.
  for (const st of ["recognized", "absent", "unreadable", null]) {
    assert.doesNotMatch(noOpenSessionsHint({ state: st }, narrow).text, /session reports/i);
  }
});

// ---- v0.3.0: table headers never run into each other ------------------------------------------------
test("table headers wrap within their column instead of overflowing into the next", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  const th = css.match(/^\.pt thead th \{([^}]*)\}/m);
  assert.ok(th, "a rule for the header cells");
  assert.doesNotMatch(th[1], /white-space: nowrap/, "a long header wraps");
  assert.match(th[1], /overflow-wrap: break-word/, "even a single long word stays in its column");
  assert.match(th[1], /vertical-align: bottom/, "one- and two-line headers share their last line");
  assert.match(css, /^\.pt \.th-sort \{[^}]*text-align: left;/m, "a wrapped sort header stays left-aligned (buttons center)");
  // v0.4 (§23.4): the table never scrolls sideways: no min-width, a fixed layout, a clipping box.
  const table = css.match(/^table\.pt \{([^}]*)\}/m)[1];
  assert.match(table, /table-layout: fixed;/);
  assert.doesNotMatch(css, /min-width: 76\.5rem/);
  assert.match(css, /^\.table-wrap \{[^}]*overflow: clip;/m, "the wrapper never scrolls (and the header sticks to the window)");
});


const LIVE_WORDS_RE = { needs_approval: "needs approval", needs_input: "needs your answer", working_background: "working on a background task" };

// ---- v0.3.0: how long a background task has been running ---------------------------------------
test("Working (background task) counts minutes, then whole hours, from the earliest entry", () => {
  const label = "Working (background task)";
  const at = 1000;
  for (const [after, want] of [
    [0, label], [59, label], [60, `${label} · 1 min`], [59 * 60 + 59, `${label} · 59 min`],
    [60 * 60, `${label} · 1 h`], [2 * 3600 - 1, `${label} · 1 h`], [5 * 3600 + 59 * 60, `${label} · 5 h`],
    [-100, label],
  ]) assert.strictEqual(timedLabel("working_background", at, at + after), want, `after ${after} s`);
  assert.strictEqual(timedLabel("working_background", null, at + 7200), label, "no time: no duration");
  // One session, and with the count (the earliest background task's time, whatever leads).
  assert.strictEqual(liveDescriptor(one("working_background"), 1000 + 3 * 3600).label, `${label} · 3 h`);
  assert.strictEqual(liveLabel({ state: "working_background", sessions: 2, working_background_since: at }, at + 90 * 60),
    `${label} · 1 h · 2 open`);
  // The detail panel's one-session aggregate carries it too.
  assert.strictEqual(sessionLive({ state: "working_background", since: 9 }).working_background_since, 9);
  assert.strictEqual(liveDescriptor(sessionLive({ state: "working_background", since: at }), at + 120).label, `${label} · 2 min`);
  // Working on a turn is not timed, even with a since.
  assert.strictEqual(liveLabel({ state: "working", sessions: 1, since: at, working_background_since: at }, at + 7200), "Working");
  // The counter on the page refreshes it like the urgent states.
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /working_background: "working_background_since"/, "a timed state");
  assert.strictEqual(liveLabel({ state: "working_background", working_background_since: at, sessions: Number("1") }, at + 3700),
    `${label} · 1 h`, "what the counter computes from the element's data");
});

test("a long live label wraps (never cut, round 3) in the table cell, on cards and Waiting rows; the tooltip holds the whole state", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  // v0.4: the table fits at 1,280 px with the panel closed (the Playwright script checks it at every stop).
  assert.match(css, /^\.pt \.w-name \{ width: 22%; \} \.pt \.w-live \{ width: 15rem; \}/m);
  assert.match(css, /^\.live-line \.live, td > \.live, \.attn-row \.live \{ max-width: 100%; min-width: 0; \}/m, "the indicator never runs past its card, cell or row");
  assert.match(css, /^\.live-line \.live-label, td > \.live \.live-label, \.attn-row \.live-label \{ min-width: 0; white-space: normal; \}/m, "it wraps instead");
  assert.match(css, /^\.live-line \{ white-space: normal; overflow: visible; \}/m, "the card's live line may take two lines");
  assert.doesNotMatch(css, /live-label[^{]*\{[^}]*text-overflow: ellipsis/, "no live label ends in an ellipsis");
  assert.match(css, /^\.live-dot \{[^}]*margin-top: calc\(\(1lh - 0\.6rem\) \/ 2\);/m, "the dot beside the first line");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /h\("p", \{ class: "line live-line" \}, live, more \?/, "the card's live line has the class (round 4: and the other states)");
  assert.match(js, /h\("td", \{ class: "c-live" \}, liveEl\(p\.live, focus\) \|\|/, "the table's indicator is a direct child of its cell");
  assert.match(js, /const el = h\("span", \{ class: d\.cls, "data-tip": d\.title, "data-fit": "" \}/, "the tooltip is on the indicator (the shared one: keyboard focus too)");
  // Whatever the label says, the tooltip says too: the state, the count, and when a timed state began.
  for (const [state, key] of [["needs_approval", "needs_approval_since"], ["needs_input", "needs_input_since"], ["working_background", "working_background_since"]]) {
    const at = 10_000;
    const one = liveDescriptor({ state, sessions: 1, [state]: 1, since: at, [key]: at, provenance: "reported" }, at + 2 * 3600);
    assert.match(one.label, / · 2 h$/);
    assert.match(one.title, new RegExp(`^Claude Code session: ${LIVE_WORDS_RE[state]} since \\S`), state);
    const two = liveDescriptor({ state, sessions: 2, [state]: 1, waiting: 1, since: null, [key]: at, provenance: "reported" }, at + 59 * 60);
    assert.match(two.label, / · 59 min · 2 open$/);
    assert.match(two.title, new RegExp(`^2 open sessions: .*; ${LIVE_WORDS_RE[state]} since \\S`), state);
  }
  assert.doesNotMatch(liveDescriptor({ state: "working", sessions: 2, working: 2, since: null, provenance: "reported" }, 0).title, /since/,
    "an untimed state with several sessions has no start");
});

// ---- v0.4: the app shell (REQUIREMENTS.md §23.2) ---------------------------------------------------
const {
  parseRoute, routeHash, currentNav, withSideFilter, isRail, liveSource, sandboxLines, noticeList, overviewSubtitle,
  discoveryTitle, DEFAULT_ROUTE, SERVICE_TEXT, noOpenSessionsHint: hint,
} = require("../../web/app.js");

test("routes carry the page and at most the live filter; a sign-in fragment is never a route", () => {
  assert.deepStrictEqual(parseRoute("#/overview"), { page: "overview", live: "", filter: "" });
  assert.deepStrictEqual(parseRoute("#/projects"), { page: "projects", live: "", filter: "" });
  assert.deepStrictEqual(parseRoute("#/settings"), { page: "settings", live: "", filter: "" });
  for (const live of ["waiting", "working", "open"]) {
    assert.deepStrictEqual(parseRoute(`#/projects?live=${live}`), { page: "projects", live, filter: "" });
    assert.strictEqual(routeHash(parseRoute(`#/projects?live=${live}`)), `#/projects?live=${live}`, "round trip");
  }
  for (const bad of [`#bt=${TOKEN}`, "#bt=", "", null, undefined, "#", "#/", "#/nope", "#projects", "/projects",
    "#/projects?live=", "#/projects?live=bogus", "#/overview?live=waiting", "#/settings?live=open",
    "#/projects?q=secret", "#/projects?live=waiting&q=secret", "#/projects/abc123", "#/PROJECTS", "#/projects ", " #/projects"]) {
    assert.strictEqual(parseRoute(bad), null, String(bad));
  }
  assert.strictEqual(routeHash({ page: "projects", live: "" }), "#/projects");
  assert.strictEqual(routeHash({ page: "settings", live: "waiting" }), "#/settings", "the live filter belongs to Projects only");
  assert.deepStrictEqual(DEFAULT_ROUTE, { page: "overview", live: "", filter: "" });
});

test("Esc leaves editable fields alone (v0.4.1, §24.6)", () => {
  const { escClosesPanel } = require("../../web/app.js");
  const el = (tagName, extra = {}) => ({ tagName, ...extra });
  for (const type of ["text", "search", "number", "email", "url", "password", ""]) {
    assert.strictEqual(escClosesPanel(el("INPUT", { type })), false, `input ${type}`);
  }
  assert.strictEqual(escClosesPanel(el("TEXTAREA")), false);
  assert.strictEqual(escClosesPanel(el("SELECT")), false);
  assert.strictEqual(escClosesPanel(el("DIV", { isContentEditable: true })), false);
  for (const type of ["checkbox", "radio", "button", "range"]) {
    assert.strictEqual(escClosesPanel(el("INPUT", { type })), true, `input ${type}`);
  }
  assert.strictEqual(escClosesPanel(el("BUTTON")), true);
  assert.strictEqual(escClosesPanel(el("TR")), true);
  assert.strictEqual(escClosesPanel(null), true);
});

test("parseRoute accepts the filter routes and refuses unknown values or two parameters (v0.4.1, §24.2)", () => {
  for (const filter of ["uncommitted", "missing"]) {
    assert.deepStrictEqual(parseRoute(`#/projects?filter=${filter}`), { page: "projects", live: "", filter });
    assert.strictEqual(routeHash(parseRoute(`#/projects?filter=${filter}`)), `#/projects?filter=${filter}`);
  }
  for (const bad of ["#/projects?filter=foo", "#/projects?filter=", "#/projects?filter=uncommitted&live=waiting",
    "#/projects?live=waiting&filter=missing", "#/overview?filter=uncommitted", "#/settings?filter=missing",
    "#/projects?filter=uncommitted&q=x", "#/projects?other=uncommitted"]) {
    assert.strictEqual(parseRoute(bad), null, bad);
  }
  assert.strictEqual(routeHash({ page: "overview", live: "", filter: "missing" }), "#/overview", "filters belong to Projects only");
});

test("routeHash round-trips every sidebar item (v0.4.1, §24.2)", () => {
  const { routeOf, stateForRoute } = require("../../web/app.js");
  const want = { projects: "#/projects", waiting: "#/projects?live=waiting", open: "#/projects?live=open",
    uncommitted: "#/projects?filter=uncommitted", missing: "#/projects?filter=missing" };
  for (const [item, hash] of Object.entries(want)) {
    const st = withSideFilter(DEFAULT_QUERY, item);
    assert.strictEqual(routeHash(routeOf(st)), hash, item);
    const back = stateForRoute(DEFAULT_QUERY, parseRoute(hash), true);
    assert.strictEqual(currentNav("projects", back), item, `${hash} shows ${item}`);
  }
  // A list is named by its live filter, else by an item's filter it holds — also with a search or another filter on
  // top, so a reload keeps the item (second review, finding 3) — else plain Projects.
  assert.strictEqual(routeHash(routeOf({ ...DEFAULT_QUERY, live: "working" })), "#/projects?live=working");
  assert.strictEqual(routeHash(routeOf({ ...DEFAULT_QUERY, dirty: true, sessions: true })), "#/projects?filter=uncommitted");
  assert.strictEqual(routeHash(routeOf({ ...DEFAULT_QUERY, dirty: true, q: "a" })), "#/projects?filter=uncommitted");
  assert.strictEqual(routeHash(routeOf({ ...DEFAULT_QUERY, activity: "missing", q: "a" })), "#/projects?filter=missing");
  assert.strictEqual(routeHash(routeOf({ ...DEFAULT_QUERY, live: "waiting", dirty: true })), "#/projects?live=waiting", "live first");
  assert.strictEqual(routeHash(routeOf({ ...DEFAULT_QUERY, sessions: true, q: "a", activity: "today" })), "#/projects");
});

test("arriving at Projects clears the visit's filters but keeps sort and view (v0.4.1, §24.2)", () => {
  const { stateForRoute, withoutVisit } = require("../../web/app.js");
  const busy = { ...DEFAULT_QUERY, q: "api", activity: "today", dirty: true, sessions: true, ignored: true, live: "working",
    sort: "name", order: "asc", view: "cards", page: 3 };
  const fresh = stateForRoute(busy, parseRoute("#/projects"), true);
  assert.deepStrictEqual(fresh, { ...DEFAULT_QUERY, sort: "name", order: "asc", view: "cards", page: 0 }, "every filter of the visit gone");
  assert.deepStrictEqual(withoutVisit(busy), fresh, "leaving Projects ends the visit the same way");
  assert.strictEqual(currentNav("projects", stateForRoute(busy, parseRoute("#/projects?filter=uncommitted"), true)), "uncommitted");
  // Moving between Projects addresses (Back, Forward) applies the item's filter and keeps the rest, like the sidebar.
  const moved = stateForRoute(busy, parseRoute("#/projects"), false);
  assert.deepStrictEqual(moved, withSideFilter(busy, "projects"));
  assert.strictEqual(stateForRoute(busy, parseRoute("#/projects?live=working"), false).live, "working");
});

test("a sidebar item shows its filter alone; Projects drops the sidebar's filters and keeps the rest", () => {
  const busy = { ...DEFAULT_QUERY, q: "api", activity: "today", dirty: true, missing: true, ignored: true, sessions: true, live: "working",
    sort: "name", order: "asc", view: "cards", page: 4 };
  const plain = { q: "", activity: "all", dirty: false, missing: false, ignored: false, sessions: false, page: 0, sort: "name", order: "asc", view: "cards" };
  assert.deepStrictEqual(withSideFilter(busy, "waiting"), { ...busy, ...plain, live: "waiting" });
  assert.deepStrictEqual(withSideFilter(busy, "open"), { ...busy, ...plain, live: "open" }, "Open sessions: its filter alone (2026-12-04)");
  assert.deepStrictEqual(withSideFilter(busy, "uncommitted"), { ...busy, ...plain, live: "", dirty: true });
  assert.deepStrictEqual(withSideFilter(busy, "missing"), { ...busy, ...plain, live: "", activity: "missing" });
  assert.deepStrictEqual(withSideFilter(busy, "projects"), { ...busy, live: "", dirty: false, page: 0 }, "search and other filters stay");
  assert.strictEqual(withSideFilter({ ...busy, activity: "missing" }, "projects").activity, "all", "Missing's filter goes");
  // Each item is then the one the sidebar marks as current.
  for (const item of ["waiting", "open", "uncommitted", "missing"]) assert.strictEqual(currentNav("projects", withSideFilter(busy, item)), item);
  assert.strictEqual(currentNav("projects", withSideFilter(busy, "projects")), "projects");
});

test("the current sidebar item", () => {
  const q = { ...DEFAULT_QUERY };
  assert.strictEqual(currentNav("overview", q), "overview");
  assert.strictEqual(currentNav("settings", { ...q, dirty: true }), "settings");
  assert.strictEqual(currentNav("projects", q), "projects");
  assert.strictEqual(currentNav("projects", { ...q, live: "waiting" }), "waiting");
  assert.strictEqual(currentNav("projects", { ...q, live: "working" }), "projects", "no sidebar item for Working");
  assert.strictEqual(currentNav("projects", { ...q, dirty: true }), "uncommitted");
  assert.strictEqual(currentNav("projects", { ...q, activity: "missing" }), "missing");
  // Anything else narrowing the list: the list is no longer the item's.
  for (const extra of [{ q: "x" }, { q: "  x " }, { sessions: true }, { ignored: true }, { missing: true }, { activity: "today" }, { dirty: true }]) {
    assert.strictEqual(currentNav("projects", { ...q, live: "waiting", ...extra }), "projects", JSON.stringify(extra));
  }
  assert.strictEqual(currentNav("projects", { ...q, dirty: true, live: "open" }), "projects");
  assert.strictEqual(currentNav("projects", { ...q, dirty: true, activity: "week" }), "projects");
  assert.strictEqual(currentNav("projects", { ...q, q: "   " }), "projects");
});

test("the sidebar is a rail below 1,200 px, when folded, and below 1,600 px with the panel open", () => {
  assert.strictEqual(isRail(1199, false, false), true);
  assert.strictEqual(isRail(1200, false, false), false);
  assert.strictEqual(isRail(3440, true, false), true, "folded by the user");
  assert.strictEqual(isRail(1599, false, true), true);
  assert.strictEqual(isRail(1600, false, true), false);
  assert.strictEqual(isRail(900, false, true), true);
});

test("the live-source line names where live states come from; Why? only for the degraded cases", () => {
  const recognized = liveSource({ state: "recognized" }, { received: 0 }, null, 3);
  assert.deepStrictEqual(recognized, { text: "Live states from Claude Code · 3 open", available: true, why: null });
  assert.strictEqual(liveSource({ state: "recognized" }, { received: 9 }, null, 0).text, "Live states from Claude Code · 0 open");
  assert.strictEqual(liveSource({ state: "recognized" }, null, null, undefined).text, "Live states from Claude Code · 0 open");
  for (const state of ["absent", "unreadable", null]) {
    const hooks = liveSource({ state }, { received: 2 }, null, 1);
    assert.strictEqual(hooks.text, "Live states from hooks only", String(state));
    assert.strictEqual(hooks.available, true);
    assert.deepStrictEqual(hooks.why, hint({ state }, null), "§22.10's text, unchanged");
    const none = liveSource({ state }, { received: 0 }, null, 0);
    assert.strictEqual(none.text, "Live states unavailable");
    assert.strictEqual(none.available, false, "the live column, item and sections are absent");
    assert.strictEqual(none.why.hooks, true, "hooks named as optional");
  }
  assert.strictEqual(liveSource(null, null, null, 0).available, false, "nothing read yet");
  // Under the narrow rule an unreadable registry asks for a restart.
  assert.match(liveSource({ state: "unreadable" }, { received: 0 }, { rule: "narrow" }, 0).why.text, /until ccwm restarts/);
});

test("the sandbox is said in the daemon's words, never stronger", () => {
  assert.deepStrictEqual(sandboxLines(null), []);
  const full = sandboxLines({ status: "fully_enforced", seccomp: "socket_denied", abi: 8 });
  assert.deepStrictEqual(full.map((l) => [l.text, l.ok]), [["Sandbox fully enforced", true]]);
  assert.match(full[0].title, /Landlock: fully enforced \(ABI 8\)\. Socket filter \(seccomp\): new sockets denied\./);
  for (const [status, word] of [["partially_enforced", "partially enforced"], ["not_enforced", "not enforced"], ["unverified", "unverified"], ["brand_new", "unverified"], [undefined, "unverified"]]) {
    const lines = sandboxLines({ status, seccomp: "socket_denied", abi: null });
    assert.deepStrictEqual(lines.map((l) => [l.text, l.ok]), [[`Sandbox ${word}`, false]], String(status));
    assert.doesNotMatch(lines[0].title, /ABI/, "no ABI claimed without one");
  }
  for (const [seccomp, word] of [["unverified", "unverified"], ["not_applied", "not applied"], ["other", "unverified"]]) {
    const lines = sandboxLines({ status: "fully_enforced", seccomp, abi: 8 });
    assert.deepStrictEqual(lines.map((l) => [l.text, l.ok]), [["Sandbox fully enforced", true], [`Socket filter ${word}`, false]], seccomp);
  }
});

test("one notice at a time, most severe first: disconnected > monitoring degraded > Git", () => {
  const degraded = { degraded: true, polled_projects: 2, advice: ["Raise the watch budget."] };
  const git = { version: "2.30.0", status_mode: "safe", honors_no_lazy_fetch: true };
  assert.deepStrictEqual(noticeList("live", null, null), []);
  assert.deepStrictEqual(noticeList("connecting", { degraded: false }, { version: "2.43.0", status_mode: "hardened" }), [],
    "connecting is not disconnected; a hardened Git says nothing");
  assert.deepStrictEqual(noticeList("lost", degraded, git).map((n) => n.key), ["disconnected", "degraded", "git"]);
  assert.deepStrictEqual(noticeList("live", degraded, git).map((n) => n.key), ["degraded", "git"]);
  assert.deepStrictEqual(noticeList("lost", null, git).map((n) => n.key), ["disconnected", "git"]);
  const [d, m, g] = noticeList("lost", degraded, git);
  assert.deepStrictEqual(d.details, [], "disconnected has no details of its own");
  assert.strictEqual(m.summary, degradedSummary(degraded));
  assert.deepStrictEqual(m.details, ["Raise the watch budget."]);
  assert.match(g.summary, /safe mode/);
  assert.ok(g.details.length > 0, "each keeps its own details, as in v0.3.0");
});

test("the Overview's subtitle uses §9's wordings and its dash", () => {
  assert.strictEqual(overviewSubtitle(null), "");
  assert.strictEqual(overviewSubtitle({ total_projects: 25, uncommitted_changes: 4, uncommitted_unknown: 0, total_sessions: 112 }),
    "25 projects · 4 with uncommitted changes · 112 recorded sessions in projects");
  assert.strictEqual(overviewSubtitle({ total_projects: 1, uncommitted_changes: 1, uncommitted_unknown: 2, total_sessions: 1 }),
    "1 project · — with uncommitted changes · 1 recorded session in projects");
});

test("the discovery line says when the last scan finished; its tooltip has the exact time and the unreadable folders", () => {
  const now = new Date(2027, 0, 15, 12).getTime() / 1000; // local noon: "4 min ago" stays on one calendar day
  assert.strictEqual(describeDiscovery({ phase: "idle", skipped: {}, last_success_at: now - 4 * 60 }, now), "Scanned 4 min ago");
  assert.strictEqual(describeDiscovery({ phase: "idle", skipped: {}, last_success_at: now - 5 }, now), "Scanned just now");
  assert.strictEqual(describeDiscovery({ phase: "idle", skipped: { permission: 1 }, last_success_at: now - 5 }, now), "Scanned just now, 1 folder could not be read");
  assert.strictEqual(discoveryTitle(null), "");
  assert.strictEqual(discoveryTitle({ phase: "idle", skipped: {}, last_success_at: null }), "");
  assert.match(discoveryTitle({ phase: "idle", skipped: {}, last_success_at: now }), /^Last completed scan: \S/);
  const t = discoveryTitle({ phase: "idle", skipped: { permission: 1 }, unreadable: [{ path: "~/x", reason: "permission" }], last_success_at: now });
  assert.match(t, /^Last completed scan: .*\nCould not be read in the last scan:\n~\/x \(permission\)$/s);
  assert.deepStrictEqual(Object.keys(SERVICE_TEXT).sort(), ["connecting", "live", "lost"]);
});

test("the disconnected notice never waits; a degraded or Git change waits while the page is engaged", () => {
  const { noticeWaits } = require("../../web/app.js");
  for (const engaged of [true, false]) {
    assert.strictEqual(noticeWaits([], ["disconnected"], engaged), false, "disconnect shows at once");
    assert.strictEqual(noticeWaits(["git"], ["disconnected", "git"], engaged), false);
    assert.strictEqual(noticeWaits(["disconnected", "degraded"], ["degraded"], engaged), false, "reconnect clears at once");
    assert.strictEqual(noticeWaits(["disconnected"], [], engaged), false);
  }
  assert.strictEqual(noticeWaits([], ["degraded"], true), true);
  assert.strictEqual(noticeWaits(["git"], [], true), true);
  assert.strictEqual(noticeWaits(["degraded"], ["degraded"], true), true, "the degraded notice's text changed");
  assert.strictEqual(noticeWaits(["disconnected"], ["disconnected", "degraded"], true), true, "a degraded change behind it waits");
  assert.strictEqual(noticeWaits([], ["degraded", "git"], false), false, "nothing engaged: at once");
});

test("the notice slot keeps its height and an opened notice drops over the page", () => {
  const css = fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");
  assert.match(css, /^\.notice-slot \{ position: relative; height: 2rem; \}/m, "a fixed height, never :empty-collapsed");
  // Stop 4 review: in the heading row (no band of its own), its column there with or without a notice.
  assert.match(css, /^\.head-row \{ display: grid; grid-template-columns: minmax\(0, auto\) minmax\(14rem, 1fr\) auto;/m, "heading, notice slot, tools (polish round 2)");
  const html = fs.readFileSync(path.join(__dirname, "../../web/index.html"), "utf8");
  assert.match(html, /<div class="head-row">\s*<header id="page-head" class="page-head"><\/header>\s*<div id="banners" class="notice-slot"/);
  assert.doesNotMatch(css, /\.notice-slot:empty/);
  assert.match(css, /^\.notice-slot > \.banner \{ position: absolute;/m);
});

// ---- v0.4 step 5: keyed rendering and live updates ----------------------------------------------
const { keepInPlace, sameOrder, reorderNow, staleLiveLabel, liveDescriptor: describeLive } = require("../../web/app.js");

// Apply what a reconciliation does (keep the kept ones, move the others before their successor) to
// an array and return the result: it must equal `next` whatever `keepInPlace` chose.
function reconcileArray(current, next) {
  const keep = keepInPlace(current, next);
  const dom = current.filter((id) => next.includes(id)); // removed ones leave first
  let moves = 0;
  let after = null;
  for (let i = next.length - 1; i >= 0; i--) {
    const id = next[i];
    if (!keep.has(id) || !dom.includes(id)) {
      const at = dom.indexOf(id);
      if (at >= 0) dom.splice(at, 1);
      dom.splice(after === null ? dom.length : dom.indexOf(after), 0, id);
      moves++;
    }
    after = id;
  }
  return { dom, moves, keep };
}

test("keepInPlace keeps the longest run in order and a reconciliation reaches the new order", () => {
  const cases = [
    [[], [], 0],
    [["a", "b", "c"], ["a", "b", "c"], 0],
    [["a", "b", "c"], ["c", "a", "b"], 1], // one moves, the other two keep focus
    [["a", "b", "c", "d"], ["d", "c", "b", "a"], 3],
    [["a", "b", "c"], ["a", "x", "c"], 1], // b removed, x added
    [["a", "b"], [], 0],
    [[], ["a", "b"], 2],
    [["a", "b", "c", "d", "e"], ["b", "c", "d", "e", "a"], 1],
  ];
  for (const [cur, next, moves] of cases) {
    const r = reconcileArray(cur, next);
    assert.deepStrictEqual(r.dom, next, `${cur} -> ${next}`);
    assert.strictEqual(r.moves, moves, `${cur} -> ${next}: moves`);
    for (const id of r.keep) assert.ok(cur.includes(id) && next.includes(id));
  }
  // Random lists: always the right order, and nothing kept that is not in both.
  let seed = 7;
  const rnd = (n) => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed % n; };
  for (let k = 0; k < 300; k++) {
    const pool = "abcdefghijkl".split("");
    const pick = () => pool.filter(() => rnd(3) > 0).sort(() => rnd(3) - 1);
    const cur = pick();
    const next = pick();
    assert.deepStrictEqual(reconcileArray(cur, next).dom, next, `${cur} -> ${next}`);
  }
});

test("sameOrder and reorderNow", () => {
  assert.strictEqual(sameOrder(["a", "b"], ["a", "b"]), true);
  assert.strictEqual(sameOrder(["a", "b"], ["b", "a"]), false);
  assert.strictEqual(sameOrder(["a"], ["a", "b"]), false);
  assert.strictEqual(reorderNow(false, false, false), true);
  for (const engaged of [[true, false, false], [false, true, false], [false, false, true]]) {
    assert.strictEqual(reorderNow(...engaged), false, String(engaged));
  }
});

test("a live label while disconnected stops at the last message and says so", () => {
  const since = 1_700_000_000;
  const asOf = since + 4 * 60 + 30;
  const live = { state: "needs_approval", sessions: 1, needs_approval: 1, needs_approval_since: since, since, provenance: "reported" };
  const label = staleLiveLabel(live, asOf);
  assert.match(label, /^Needs approval · 4 min · as of \S+/);
  const d = describeLive(live, asOf + 3600, asOf);
  assert.strictEqual(d.label, label, "an hour later it still reads 4 min");
  assert.match(d.cls, /\blive--stale\b/);
  assert.match(d.title, /^Disconnected: as of .*, not live\. Claude Code session: needs approval/);
  const fresh = describeLive(live, asOf + 3600);
  assert.doesNotMatch(fresh.cls, /stale/);
  assert.strictEqual(fresh.label, "Needs approval · 1 h");
  assert.strictEqual(describeLive(null, 0, asOf), null);
});

// ---- v0.4 step 6: the Projects table --------------------------------------------------------------
const {
  columnSet, gitWide, gitCell, lastActivityCell, latestSessionCell, withGroups, filterOn, withFilter, filterChips, withoutChip,
  clearFilters, resultCount, ACTIVITY_SEGMENT, FILTER_ITEMS, SORTS, buildQuery: query6, DEFAULT_QUERY: Q0,
} = require("../../web/app.js");

test("the column set: chosen in code for the width, the panel and live availability", () => {
  const all = ["name", "live", "when", "git", "session", "acts"];
  assert.deepStrictEqual(columnSet(1280, false, true), all, "1,280 px, panel closed: everything");
  assert.deepStrictEqual(columnSet(1100, false, true), all);
  assert.deepStrictEqual(columnSet(1099, false, true), ["name", "live", "when", "git", "acts"], "below 1,100: no Latest session");
  assert.deepStrictEqual(columnSet(1200, true, true), ["name", "live", "when", "git"], "panel beside: no session, no actions");
  assert.deepStrictEqual(columnSet(3440, true, true), ["name", "live", "when", "git"]);
  assert.deepStrictEqual(columnSet(1199, true, true), all, "below 1,200 the panel overlays: the closed set");
  assert.deepStrictEqual(columnSet(1000, true, true), ["name", "live", "when", "git", "acts"]);
  assert.deepStrictEqual(columnSet(1280, false, false), ["name", "when", "git", "session", "acts"], "no live states: no Claude column");
  assert.strictEqual(gitWide(1600, false), true);
  assert.strictEqual(gitWide(1599, false), false);
  assert.strictEqual(gitWide(2560, true), false, "never with the panel open");
});

test("the Git cell: the branch, then clean / N changed / counts per kind, ahead and behind apart", () => {
  const git = { state: "ok", branch: "main", staged: 1, modified: 4, untracked: 2, ahead: 3, behind: 1, commit: { subject: "Fix it" } };
  const narrow = gitCell(git, false);
  assert.strictEqual(narrow.branch, "main");
  assert.deepStrictEqual(narrow.tokens.map((t) => t.text), ["7 changed", "↑3", "↓1"]);
  assert.deepStrictEqual(narrow.tokens.map((t) => t.cls), ["dirty", "muted", "muted"]);
  assert.strictEqual(narrow.tokens[1].label, "3 ahead");
  assert.deepStrictEqual(gitCell(git, true).tokens.map((t) => t.text), ["1 staged", "4 modified", "2 untracked", "↑3", "↓1"]);
  assert.strictEqual(narrow.tip, "main: 1 staged, 4 modified, 2 untracked; 3 ahead, 1 behind\nLatest commit: Fix it");
  const clean = gitCell({ state: "ok", branch: "dev", staged: 0, modified: 0, untracked: 0 }, true);
  assert.deepStrictEqual(clean.tokens, [{ text: "clean", cls: "clean" }]);
  assert.strictEqual(clean.tip, "dev: clean");
  assert.deepStrictEqual(gitCell({ state: "not_git" }, true), { branch: null, tokens: [{ text: "Not a Git repository", cls: "muted" }], tip: "Not a Git repository" });
  const off = gitCell({ state: "status_disabled_old_git", branch: "main" }, true);
  assert.deepStrictEqual([off.branch, off.tokens[0].text], ["main", "status unavailable"]);
  assert.strictEqual(gitCell(null, false).tokens[0].text, "Git not checked yet");
  assert.strictEqual(gitCell({ state: "ok", detached: true, staged: 0, modified: 1, untracked: 0 }, false).branch, "detached HEAD");
});

test("the Last activity cell: estimated only for an inferred file time, with everything in the tooltip", () => {
  const now = 1_700_000_000;
  const est = lastActivityCell({ at: now - 7200, last_at: now - 7200, kind: "inferred", status: "today", path: "src/a.rs", days_ago: 0, last_days_ago: 0 }, null, now);
  assert.deepStrictEqual([est.text, est.estimated], ["2 h ago", true]);
  assert.match(est.tip, /Estimated from file times — not seen live\nActivity: Today\nLast changed file: src\/a\.rs\nFiles: about 2 h ago · Claude: no sessions$/);
  const sess = lastActivityCell({ at: now - 7200, last_at: now - 60, kind: "inferred", status: "today", days_ago: 0, last_days_ago: 0 },
    { count: 1, latest: { last_activity_at: now - 60 } }, now);
  assert.deepStrictEqual([sess.text, sess.estimated], ["1 min ago", false], "a session is newer: observed");
  assert.deepStrictEqual(lastActivityCell({}, null, now), { text: "Unknown", estimated: false, tip: "Last activity unknown" });
  assert.strictEqual(lastActivityCell({ at: now - 30, kind: "observed", status: "today", days_ago: 0 }, null, now).estimated, false);
});

test("the Latest session cell", () => {
  const now = 1_700_000_000;
  const t = latestSessionCell({ count: 3, latest: { title: "Fix CI", last_activity_at: now - 120 } }, now);
  assert.deepStrictEqual([t.title, t.text], ["Fix CI", "“Fix CI”"]);
  assert.strictEqual(t.tip, "Session title: “Fix CI”\nLatest session 2 min ago · 3 recorded sessions");
  assert.strictEqual(latestSessionCell({ count: 1, latest: { last_activity_at: now } }, now).text, "Untitled session");
  assert.strictEqual(latestSessionCell({ count: 1, latest: { title_source: "ai_title", last_activity_at: now } }, now).text, "Title hidden");
  assert.strictEqual(latestSessionCell({ count: 0 }, now).text, "No sessions");
});

test("group rows: only while the list leads with its open sessions, counts over the whole list", () => {
  const L = (id) => ({ id, live: { state: "working" } });
  const N = (id) => ({ id, live: null });
  const all = [L("a"), L("b"), N("c"), N("d"), N("e")];
  const shape = (rows) => rows.map((r) => r.group ? `[${r.label}]` : r.project.id).join(" ");
  assert.strictEqual(shape(withGroups(all, all, true)), "[Open sessions · 2] a b [No open session · 3] c d e");
  assert.strictEqual(shape(withGroups(all.slice(3), all, true)), "[No open session · 3] d e", "a later page");
  assert.strictEqual(shape(withGroups(all, all, false)), "a b c d e", "setting off");
  const mixed = [N("c"), L("a"), N("d")];
  assert.strictEqual(shape(withGroups(mixed, mixed, true)), "c a d", "not led by open sessions: no groups");
  const none = [N("c"), N("d")];
  assert.strictEqual(shape(withGroups(none, none, true)), "c d");
});

test("the toolbar's query mapping: filters, chips, clearing", () => {
  assert.deepStrictEqual(ACTIVITY_SEGMENT.map(([v]) => v), ["all", "today", "week", "inactive", "dormant"], "Today kept (stop 2)");
  assert.deepStrictEqual(SORTS.map(([v]) => v), ["activity", "file", "name", "commit", "session"]);
  let s = { ...Q0 };
  s = withFilter(s, "dirty", true);
  s = withFilter(s, "missing_only", true);
  assert.strictEqual(s.activity, "missing");
  assert.strictEqual(filterOn(s, "missing_only"), true);
  s = withFilter(s, "unknown", true);
  assert.strictEqual(s.activity, "unknown", "one activity at a time");
  assert.strictEqual(filterOn(s, "missing_only"), false);
  s = { ...s, live: "waiting" };
  assert.deepStrictEqual(filterChips(s), [{ key: "dirty", label: "Uncommitted changes" }, { key: "unknown", label: "Unknown activity" }, { key: "live", label: "Waiting for me" }]);
  const q = new URLSearchParams(query6(s, 200, null, false));
  assert.deepStrictEqual([q.get("dirty"), q.get("activity"), q.get("live")], ["1", "unknown", "waiting"]);
  assert.strictEqual(withoutChip(s, "live").live, "");
  assert.strictEqual(withoutChip(s, "unknown").activity, "all");
  assert.strictEqual(withFilter({ ...Q0, activity: "today" }, "unknown", false).activity, "today", "switching off an activity filter that is not on keeps the segment");
  const cleared = clearFilters({ ...s, q: "api", sort: "name", order: "asc", view: "table" });
  assert.deepStrictEqual(filterChips(cleared), []);
  assert.deepStrictEqual([cleared.q, cleared.sort, cleared.order, cleared.view, cleared.activity], ["api", "name", "asc", "table", "all"]);
  assert.strictEqual(FILTER_ITEMS.length, 6);
  assert.strictEqual(resultCount(25, true, true), "25 projects · live sessions first");
  assert.strictEqual(resultCount(1, true, false), "1 project");
});

// ---- v0.4 step 7: the details panel ---------------------------------------------------------------
const { startedText, clockHM: hm } = require("../../web/app.js");

test("started HH:MM, with the date when it is not today; never a pid", () => {
  const noon = new Date(2026, 11, 3, 12, 0, 0).getTime() / 1000; // local noon
  assert.strictEqual(startedText(noon - 3600, noon), `started ${hm(noon - 3600)}`);
  const old = startedText(noon - 3 * 86400, noon);
  assert.match(old, /^started .+, /);
  assert.ok(old.endsWith(hm(noon - 3 * 86400)));
  assert.strictEqual(startedText(null, noon), null);
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const panel = js.slice(js.indexOf("// ---- the details panel"), js.indexOf("// ---- settings page"));
  assert.doesNotMatch(panel, /\.pid\b/, "§21.10: no pid in the panel (B3 undecided)");
  assert.match(panel, /sessions\?limit=10&open=1\$\{privacySuffix/, "opened without prompts (B1), with every open session (v0.4.1)");
  assert.match(panel, /sessions\?limit=1&prompts=1\$\{privacySuffix/, "Show last prompt: one session, with prompts");
  assert.match(panel, /h\("p", \{ class: "note warn", text: SECOND_COPY \}\)/, "the second-copy note (one wording, B2)");
});

test("open sessions outside the panel's listing are 'more', never 'not recorded' (stop 3 review)", () => {
  const { moreOpenText } = require("../../web/app.js");
  assert.strictEqual(moreOpenText(1), "1 more open session");
  assert.strictEqual(moreOpenText(3), "3 more open sessions");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.doesNotMatch(js, /not recorded yet` \}/, "the old wording claimed something the listing cannot know");
});

// ---- v0.4 step 8: the Overview ---------------------------------------------------------------------
const { overviewSections, chipText, elapsedText, DEFAULT_ROUTE: route8, clockHM: hm8 } = require("../../web/app.js");

test("the Overview's sections: what goes where, in which order, and what is left out", () => {
  const T = 1_700_000_000;
  let n = 0;
  const P = (o = {}) => ({ id: `p${++n}`, name: `p${n}`, activity: { at: T - n * 60, last_at: T - n * 60 }, git: null, sessions: { count: 0 }, live: null, ...o });
  const L = (state, extra = {}) => ({ state, sessions: 1, [state]: 1, provenance: "reported", ...extra });
  const wait = P({ live: L("waiting", { since: T - 50 }) });
  const appr = P({ live: L("needs_approval", { needs_approval_since: T - 300 }) });
  const appr2 = P({ live: L("needs_approval", { needs_approval_since: T - 900 }) });
  const input = P({ live: L("needs_input", { needs_input_since: T - 100 }) });
  const work = P({ live: L("working") });
  const bg = P({ live: L("working_background", { working_background_since: T - 7200 }) });
  const unk = P({ live: L("unknown") });
  const ses = (at, extra = {}) => P({ sessions: { count: 3, latest: { title: "t", last_activity_at: at } }, ...extra });
  const s1 = ses(T - 10);
  const s2 = ses(T - 5);
  const sMissing = ses(T, { missing_since: T - 99 });
  const liveWithSession = P({ live: L("waiting"), sessions: { count: 2, latest: { last_activity_at: T } } });
  const dirty = (at, extra = {}) => P({ git: { dirty: true }, activity: { at, last_at: at, status: "dormant" }, ...extra });
  const d = [dirty(T - 1), dirty(T - 2), dirty(T - 3), dirty(T - 4), dirty(T - 5)];
  const dLive = dirty(T, { live: L("working") });
  const list = [wait, appr, appr2, input, work, bg, unk, s1, s2, sMissing, liveWithSession, ...d, dLive, ...Array.from({ length: 8 }, (_, i) => ses(T - 100 - i))];
  const o = overviewSections(list, true);
  assert.deepStrictEqual(o.waiting.map((p) => p.id), [appr2.id, appr.id, input.id, wait.id, liveWithSession.id],
    "approval (longest first), then your answer, then waiting (unknown time last)");
  assert.deepStrictEqual(o.working.map((p) => p.id), [work.id, bg.id, dLive.id]);
  assert.deepStrictEqual(o.open.map((p) => p.id), [unk.id]);
  assert.deepStrictEqual(o.cont.map((p) => p.id).slice(0, 2), [s2.id, s1.id], "newest latest session first");
  assert.strictEqual(o.cont.length, 6, "at most six");
  assert.ok(!o.cont.includes(liveWithSession) && !o.cont.includes(sMissing), "not shown above, not missing");
  assert.deepStrictEqual(o.dirty.map((p) => p.id), d.slice(0, 4).map((p) => p.id), "four, newest activity first, none from the live sections");
  assert.strictEqual(o.dirtyTotal, 6, "Show all counts every present project with changes");
  const none = overviewSections(list, false);
  assert.deepStrictEqual([none.waiting.length, none.working.length, none.open.length], [0, 0, 0], "no live states: the live sections are absent");
  assert.ok(none.cont.includes(liveWithSession), "then a project with an open session may continue");
  assert.deepStrictEqual(overviewSections([], true), { waiting: [], working: [], open: [], cont: [], dirty: [], dirtyTotal: 0 });
});

test("chips carry only the timed part (one live-time convention: the label's own time)", () => {
  const T = 1_700_000_000;
  assert.strictEqual(chipText({ state: "working_background", working_background_since: T - 3 * 3600 }, T), "background task · 3 h");
  assert.strictEqual(chipText({ state: "working_background", working_background_since: T - 10 }, T), "background task");
  assert.strictEqual(chipText({ state: "working" }, T), null, "plain Working has no time (§21.8)");
  assert.strictEqual(chipText({ state: "unknown" }, T), null);
  assert.strictEqual(elapsedText(T - 59, T), null);
  assert.strictEqual(elapsedText(T - 600, T), "10 min");
  assert.deepStrictEqual(route8, { page: "overview", live: "", filter: "" }, "the page opens on the Overview");
});

test("an action button keeps its children (the table's copy icon, the Overview's chips)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /const actionButton = \(act, p, attrs, \.\.\.children\) => h\("button", \{ type: "button", "data-act": act, "data-id": p\.id, \.\.\.attrs \}, \.\.\.children\);/);
});

test("B2: a Waiting row's title and the second-copy note only when the open session is the latest recorded one", () => {
  const { latestIsOpen, waitingTitle, secondCopyNote, SECOND_COPY } = require("../../web/app.js");
  const open = { sessions: { count: 2, latest: { title: "Fix CI", live: { state: "waiting", since: 1, provenance: "reported" } } } };
  const other = { sessions: { count: 2, latest: { title: "Fix CI", live: null } } };
  const hidden = { sessions: { count: 2, latest: { title_source: "ai_title", live: { state: "waiting" } } } };
  assert.strictEqual(latestIsOpen(open), true);
  assert.strictEqual(waitingTitle(open), "Fix CI");
  assert.strictEqual(waitingTitle(other), null, "another session is the open one: no title (it could mislead)");
  assert.strictEqual(waitingTitle(hidden), null, "privacy mode: no title to show");
  assert.strictEqual(secondCopyNote(open), SECOND_COPY);
  assert.strictEqual(secondCopyNote(other), null, "the command resumes a closed session");
  assert.strictEqual(SECOND_COPY, "This session is open in another terminal; resuming starts a second copy.", "definite, not conditional");
  assert.strictEqual(latestIsOpen({ sessions: { count: 0, latest: null } }), false);
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.doesNotMatch(js, /If this project's open session is its latest one/, "the conditional wording is gone");
});

// ---- v0.4 step 10: keyboard and the command palette ------------------------------------------------
const { shortcutFor, paletteItems, paletteMatch, KEYS, readPrefs: readPrefs10 } = require("../../web/app.js");

test("shortcuts: Ctrl K always; single keys only while not typing and switched on; g o / g p / g u", () => {
  const none = {};
  assert.deepStrictEqual(shortcutFor("k", { ctrl: true }, true, false, null), { action: "palette", pending: null }, "even while typing, even switched off");
  assert.strictEqual(shortcutFor("K", { meta: true }, false, true, null).action, "palette", "⌘K");
  assert.strictEqual(shortcutFor("k", { ctrl: true, alt: true }, false, true, null).action, null);
  assert.strictEqual(shortcutFor("/", none, false, true, null).action, "search");
  assert.strictEqual(shortcutFor("?", none, false, true, null).action, "help");
  assert.strictEqual(shortcutFor("/", none, true, true, null).action, null, "typing: off (2.1.4)");
  assert.strictEqual(shortcutFor("/", none, false, false, null).action, null, "switched off (2.1.4)");
  assert.deepStrictEqual(shortcutFor("g", none, false, true, null), { action: null, pending: "g" });
  for (const [k, a] of [["o", "overview"], ["p", "projects"], ["u", "uncommitted"], ["x", null]]) {
    assert.deepStrictEqual(shortcutFor(k, none, false, true, "g"), { action: a, pending: null }, `g ${k}`);
  }
  assert.strictEqual(shortcutFor("o", none, false, true, null).action, null, "o alone does nothing");
  assert.strictEqual(shortcutFor("g", { ctrl: true }, false, true, null).pending, null);
  assert.ok(KEYS.some(([k]) => k === "?") && KEYS.some(([k]) => k === "Ctrl K"));
  assert.strictEqual(readPrefs10({ getItem: () => '{"shortcuts":false}' }).shortcuts, false);
  assert.strictEqual(readPrefs10({ getItem: () => "{}" }).shortcuts, true, "on by default");
});

test("the palette: pages, filters and project actions from loaded data; privacy mode copies nothing", () => {
  const projects = [
    { id: "a", name: "harbor-api", path: "/h/harbor-api", sessions: { count: 2 } },
    { id: "b", name: "atlas-docs", path: "/h/atlas-docs", sessions: { count: 0 } },
  ];
  const items = paletteItems(projects, { privacy: false, liveAvailable: true, missing: 0 });
  const ids = items.map((i) => i.id);
  for (const id of ["go:overview", "go:projects", "go:waiting", "go:uncommitted", "go:settings", "activity:today", "filter:dirty", "live:waiting",
    "details:a", "copy:a", "path:a", "details:b", "path:b"]) assert.ok(ids.includes(id), id);
  assert.ok(!ids.includes("copy:b"), "no session: nothing to resume");
  assert.ok(!ids.includes("go:missing"), "Missing only when there are missing projects");
  const priv = paletteItems(projects, { privacy: true, liveAvailable: false, missing: 1 }).map((i) => i.id);
  assert.ok(!priv.some((i) => /^(copy|path):/.test(i)), "privacy mode: no copies");
  assert.ok(!priv.includes("go:waiting") && !priv.some((i) => i.startsWith("live:")), "no live states: no live entries");
  assert.ok(priv.includes("go:missing"));
  assert.deepStrictEqual(paletteMatch("", items).map((i) => i.kind), items.filter((i) => i.kind === "Page").map(() => "Page"), "empty: the pages");
  assert.deepStrictEqual(paletteMatch("harb", items).map((i) => i.id), ["details:a", "copy:a", "path:a"]);
  assert.deepStrictEqual(paletteMatch("harbor copy path", items).map((i) => i.id), ["path:a"], "every word, label or kind");
  assert.strictEqual(paletteMatch("docs", items)[0].id, "details:b", "a word start");
  assert.deepStrictEqual(paletteMatch("zzz", items), []);
  assert.strictEqual(paletteMatch("a", items, 3).length, 3, "limited");
});

test("the table is one tab stop plus the current row's controls (roving tabindex)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /if \(!current\) for \(const el of tr\.querySelectorAll\('button, \[tabindex="0"\]'\)\) el\.setAttribute\("tabindex", "-1"\);/);
  assert.match(js, /if \(el\.closest\('tr\[data-key\]\[tabindex="-1"\]'\)\) \{ el\.setAttribute\("tabindex", "-1"\); continue; \}/, "cut text too");
});

test("one timestamp format app-wide, never seconds (stop 4 review)", () => {
  const { clockHM: c, dateText: d, stamp: st, startedText: started } = require("../../web/app.js");
  const t = new Date(2026, 11, 3, 19, 2, 37).getTime() / 1000;
  for (const s of [c(t), d(t), st(t), started(t, t + 60), started(t, t + 5 * 86400)]) assert.doesNotMatch(s, /\d:\d\d:\d\d/, s);
  assert.strictEqual(st(t), `${d(t)}, ${c(t)}`);
  assert.strictEqual(started(t, t + 5 * 86400), `started ${st(t)}`, "another day: the full timestamp");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const calls = js.match(/toLocale\w+\(/g) || [];
  assert.strictEqual(calls.length, 2, `only clockHM and dateText format: ${calls}`);
});

test("long waits read in days (v0.4.1, §24.7)", () => {
  const { timedLabel: tl, elapsedText: et, durationText: dt } = require("../../web/app.js");
  const T = 1_800_000_000;
  assert.strictEqual(tl("needs_input", T - Math.floor(6.7 * 86400), T), "Needs your answer · 6 days");
  assert.strictEqual(tl("needs_input", T - 47 * 3600, T), "Needs your answer · 47 h", "hours below 48");
  assert.strictEqual(tl("needs_input", T - 48 * 3600, T), "Needs your answer · 2 days");
  assert.strictEqual(et(T - 3 * 86400, T), "3 days");
  assert.strictEqual(et(T - 59, T), null, "nothing below a minute");
  // One formatter: the panel keeps its minutes below 48 hours, the labels whole hours.
  assert.strictEqual(dt(3660), "1 h 1 min");
  assert.strictEqual(dt(3660, false), "1 h");
  assert.strictEqual(dt(3 * 86400, false), dt(3 * 86400));
});

test("since shows a date when the wait began on another day (v0.4.1, §24.7)", () => {
  const { sinceClock, sinceText: st, clockHM: c, liveDescriptor: ld } = require("../../web/app.js");
  const noon = new Date(2026, 11, 3, 12, 0, 0).getTime() / 1000; // local noon
  const day = (t) => new Date(t * 1000).toLocaleDateString([], { month: "short", day: "numeric" });
  assert.strictEqual(sinceClock(noon - 3600, noon), c(noon - 3600), "today: the time alone");
  const two = noon - 2 * 86400;
  assert.strictEqual(sinceClock(two, noon), `${day(two)}, ${c(two)}`, "another day: its date");
  assert.doesNotMatch(sinceClock(two, noon), /2026/, "this year: no year");
  const lastYear = new Date(2025, 11, 3, 12, 0, 0).getTime() / 1000;
  assert.match(sinceClock(lastYear, noon), /2025/, "another year: with it");
  const waiting = { state: "needs_input", sessions: 1, needs_input: 1, needs_input_since: two, since: two };
  assert.strictEqual(st(waiting, noon), `since ${day(two)}, ${c(two)}`);
  assert.match(ld(waiting, noon).title, new RegExp(`since ${day(two)}, `), "the tooltip too");
});

test("a lower bound says at least (v0.4.1, §24.1)", () => {
  const { sinceText: st, sinceClock, liveDescriptor: ld, timedLabel: tl } = require("../../web/app.js");
  const noon = new Date(2026, 11, 3, 12, 0, 0).getTime() / 1000;
  const two = noon - 2 * 86400;
  const live = { state: "needs_input", sessions: 1, needs_input: 1, needs_input_since: two, since: two, since_at_least: true };
  assert.strictEqual(st(live, noon), `since at least ${sinceClock(two, noon)}`);
  assert.match(ld(live, noon).title, /since at least /, "the tooltip too");
  assert.strictEqual(ld(live, noon).label, tl("needs_input", two, noon), "the label keeps a plain duration");
  const exact = { ...live, since_at_least: undefined };
  assert.strictEqual(st(exact, noon), `since ${sinceClock(two, noon)}`);
  assert.doesNotMatch(ld(exact, noon).title, /at least/);
  // One session's state in the panel carries it too.
  const { sessionLive: sl } = require("../../web/app.js");
  const one = sl({ state: "needs_input", since: two, provenance: "reported", since_at_least: true });
  assert.match(ld(one, noon).title, /since at least /);
});

test("Waiting for me lists every project with a session that waits, by that session (2026-12-04)", () => {
  const { attentionState, attentionLabel, sinceText: since, overviewSections: sections, clockHM: c } = require("../../web/app.js");
  const T = 1_700_000_000;
  // One Working and one Waiting session: the aggregate is "working", but the project waits for you.
  const mixed = { state: "working", sessions: 2, working: 1, waiting: 1, since: null, provenance: "reported" };
  assert.strictEqual(attentionState(mixed), "waiting");
  assert.strictEqual(attentionLabel(mixed, T), "Waiting for input · 1 of 2 open");
  assert.strictEqual(since(mixed, T), null, "several sessions: the server sends no waiting time");
  const appr = { state: "needs_approval", sessions: 3, needs_approval: 1, waiting: 1, working: 1, needs_approval_since: T - 240 };
  assert.strictEqual(attentionLabel(appr, T), "Needs approval · 4 min · 1 of 3 open");
  assert.strictEqual(since(appr, T), `since ${c(T - 240)}`);
  assert.strictEqual(attentionLabel({ state: "waiting", sessions: 2, waiting: 2 }, T), "Waiting for input · 2 open", "all of them");
  assert.strictEqual(attentionLabel({ state: "waiting", sessions: 1, waiting: 1, since: T - 60 }, T), "Waiting for input");
  assert.strictEqual(since({ state: "waiting", sessions: 1, waiting: 1, since: T - 60 }, T), `since ${c(T - 60)}`, "restored");
  assert.strictEqual(attentionState({ state: "working", sessions: 1, working: 1 }), null);
  // The Overview counts what the sidebar counts (projects with a waiting session), each project once.
  const P = (id, live) => ({ id, name: id, activity: {}, sessions: { count: 0 }, live });
  const list = [P("w", { state: "working", sessions: 1, working: 1 }), P("m", mixed), P("u", { state: "unknown", sessions: 1, unknown: 1 })];
  const o = sections(list, true);
  assert.deepStrictEqual(o.waiting.map((p) => p.id), ["m"]);
  assert.deepStrictEqual(o.working.map((p) => p.id), ["w"], "the mixed project is not in Working too");
  assert.deepStrictEqual(o.open.map((p) => p.id), ["u"]);
});

test("Copy resume: disabled with the reason in privacy mode and without a session; privacy never copies (2026-12-04)", () => {
  const { copyResumeBlocked } = require("../../web/app.js");
  const p = { sessions: { count: 2 } };
  assert.strictEqual(copyResumeBlocked(p, false), null);
  assert.strictEqual(copyResumeBlocked(p, true), "Hidden in privacy mode");
  assert.strictEqual(copyResumeBlocked({ sessions: { count: 0 } }, false), "No recorded session to resume");
  assert.strictEqual(copyResumeBlocked(null, true), "Hidden in privacy mode");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /async function copyResumeOf\(p, focus = null\) \{\n[^\n]*\n    if \(copyResumeBlocked\(p, priv\(\)\)\) return \{ said: copyResumeBlocked\(p, priv\(\)\) \};/, "the copy itself refuses in privacy mode");
  assert.strictEqual((js.match(/iconAction\("copy-resume"|actionButton\("copy-resume"/g) || []).length, 2, "one control for every list (copyResumeControl)");
});

// ---- the polish round after the maintainer's real-data review of 4fb04b8 (2026-12-04) ----------------
const polishCss = () => fs.readFileSync(path.join(__dirname, "../../web/app.css"), "utf8");

test("wide screens: no width cap on the page column; cards reflow; the Overview fills up to the panel", () => {
  const css = polishCss();
  const main = css.match(/^main \{([^}]*)\}/m)[1];
  assert.doesNotMatch(main, /max-width/, "the table and the cards use the width up to the panel (no dead band)");
  assert.doesNotMatch(css, /main:has\(/, "no view-specific cap left");
  assert.match(css, /^\.cards \{[^}]*grid-template-columns: repeat\(auto-fill, minmax\([0-9.]+rem, 1fr\)\)/m, "more columns when wider");
  assert.match(css, /^\.ov \{ max-width: 100rem;/m, "panel closed: the Overview may widen, to 1,600 px (rows wider than that spread out)");
  assert.match(css, /^\.app\.panel-open \.ov \{ max-width: none; \}/m, "panel open: up to the panel at any width");
  assert.match(css, /^\.dirty-list \{[^}]*repeat\(auto-fill/m, "the Uncommitted tiles reflow");
});

test("a disabled Copy resume looks disabled in every list: faint, dashed, no fill, no hover, not-allowed", () => {
  const css = polishCss();
  const rule = css.match(/^button\[aria-disabled="true"\], button\[aria-disabled="true"\]:hover \{([^}]*)\}/m);
  assert.ok(rule, "one rule for buttons of any class (the table's icon button too), hover included");
  for (const decl of ["color: var(--faint)", "background: transparent", "border-style: dashed", "cursor: not-allowed"]) assert.ok(rule[1].includes(decl), decl);
  assert.doesNotMatch(css, /^\.btn\[aria-disabled/m, "not only .btn");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /"aria-disabled": "true", "aria-label": `Copy resume: \$\{why\}`, "data-tip": why/, "the reason in the tooltip and the name");
});

test("an Uncommitted tile keeps name, date and the dormant tag on one line; only the name is cut", () => {
  const css = polishCss();
  assert.match(css, /^\.dirty-tile \.tile-1 \{[^}]*display: flex;[^}]*white-space: nowrap;/m, "nothing inside wraps");
  assert.match(css, /^\.dirty-tile \.tile-1 > b \{ flex: 0 1 auto; min-width: 0; \}/m, "the name shrinks");
  assert.match(css, /^\.dirty-tile \.tile-1 > :not\(b\) \{ flex: none; \}/m, "the date and the tag do not");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /nameText\("", p\.name, "b", false\)/, "a cut name has its whole text in the tooltip (round 3: only when cut; not focusable inside the tile's button)");
});

test("Waiting rows: state, time and actions side by side (a subgrid); the title only for the session in the row's state", () => {
  const { waitingTitle } = require("../../web/app.js");
  const P = (latestState) => ({ sessions: { count: 2, latest: { title: "Fix CI", live: latestState ? { state: latestState, since: 1, provenance: "reported" } : null } } });
  assert.strictEqual(waitingTitle(P("needs_approval"), "needs_approval"), "Fix CI", "the latest session is the one that waits in this state");
  assert.strictEqual(waitingTitle(P("working"), "waiting"), null, "the latest is open but working; another session waits: no title");
  assert.strictEqual(waitingTitle(P("needs_input"), "needs_approval"), null, "another state than the row's: no title");
  assert.strictEqual(waitingTitle(P(null), "waiting"), null, "the latest is not open");
  assert.strictEqual(waitingTitle(P("working")), "Fix CI", "without a state to match, B2's rule alone");
  const css = polishCss();
  assert.match(css, /^\.attn \{ display: grid; grid-template-columns: minmax\(0, 1fr\) minmax\(0, auto\) auto;/m, "name and title take the free width");
  assert.match(css, /^\.attn-row \{ grid-column: 1 \/ -1; display: grid; grid-template-columns: subgrid;/m, "columns aligned from row to row");
  assert.doesNotMatch(css, /minmax\(0, 13rem\) minmax\(0, 18rem\)/, "no fixed columns that spread state, time and actions");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /const title = waitingTitle\(p, focus\);/);
  assert.match(js, /h\("span", \{ class: "attn-state" \}, liveEl\(p\.live, focus\),\n\s*what \? h\("span", \{ class: "what faint"/, "the time under the state");
  assert.match(js, /const what = \[sinceText\(p\.live, now\(\)\), otherStates\(p\.live, focus\)\]\.filter\(Boolean\)\.join\(" · "\);/, "round 4: and the other states after it");
});

test("the activity segment: nothing pressed under a sidebar item's filter; All then shows every project", () => {
  const { segmentPressed, withActivity, withSideFilter: side, currentNav: nav, DEFAULT_QUERY: Q } = require("../../web/app.js");
  const base = { ...Q, view: "table", page: 0 };
  assert.strictEqual(segmentPressed(base), "all", "plain Projects: All");
  for (const item of ["waiting", "open", "uncommitted", "missing"]) {
    const s = side(base, item);
    assert.strictEqual(segmentPressed(s), null, `${item}: All must not look selected`);
    const all = withActivity(s, "all");
    assert.strictEqual(nav("projects", all), "projects", `${item}: All leaves the sidebar filter`);
    assert.strictEqual(segmentPressed(all), "all", `${item}: and is pressed`);
    assert.ok(!all.live && !all.dirty && all.activity === "all");
  }
  const today = withActivity(side(base, "uncommitted"), "today");
  assert.ok(today.dirty && today.activity === "today", "the other values narrow the filtered list");
  assert.strictEqual(segmentPressed(today), "today");
  assert.strictEqual(segmentPressed({ ...base, dirty: true, q: "api" }), "all", "with a search the list is not the sidebar item's");
  assert.strictEqual(withActivity({ ...base, q: "api", sort: "name" }, "all").sort, "name", "sort and search stay");
  assert.strictEqual(withActivity({ ...base, q: "api", sort: "name" }, "all").q, "api");
});

test("details panel: stronger section headings; Right now and Resume lead as raised blocks", () => {
  const css = polishCss();
  assert.match(css, /^\.psec h3 \{ margin: 0; font-size: var\(--t-md\); font-weight: 650; color: var\(--fg\); \}/m, "headings a step above the body, not muted");
  assert.match(css, /^\.psec\.lead \{[^}]*background: var\(--raised\);[^}]*border: 1px solid var\(--line\);/m);
  assert.match(css, /^\.psec:not\(\.lead\) \{[^}]*border-top: 1px solid var\(--line\);/m, "the other sections under a rule");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /return leadSection\("Right now",/);
  assert.match(js, /return leadSection\("Resume", \.\.\.parts\);/);
  for (const t of ["Latest session", "Git", "Project"]) assert.match(js, new RegExp(`psection\\("${t}",`), `${t} stays plain`);
});

test("cards: no commit subject line; the subject is in the Git line's tooltip (and the panel)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const card = js.match(/  function card\(p\) \{[\s\S]*?\n  \}\n/)[0];
  assert.doesNotMatch(card, /commit/, "no commit line on the card");
  assert.match(card, /"data-tip": gitCell\(git, true\)\.tip \}\),\s*gitLineNodes\(git, false\), gitLineNodes\(git, true\)\)/, "the Git line's tooltip is the table's Git tooltip (round 3: with its short form)");
  const { gitCell: cell } = require("../../web/app.js");
  const tip = cell({ state: "ok", branch: "main", modified: 1, staged: 0, untracked: 0, commit: { subject: "Fix the flaky test" } }, true).tip;
  assert.match(tip, /Latest commit: Fix the flaky test/);
});

test("the product name 18 px bold in a 272 px sidebar (v0.4.0 final; was 14 px in 216 px)", () => {
  const css = polishCss();
  assert.match(css, /^\.brand \{[^}]*font-size: var\(--t-md\); font-weight: 700;/m);
  assert.match(css, /^\.app \{ display: grid; grid-template-columns: var\(--side-w, 272px\) minmax\(0, 1fr\);/m, "272 px by default (resizable since polish round 2, clamped so the table fits)");
});

test("a cut path's screen-reader copy never widens the page: the one-line box is its containing block", () => {
  const css = polishCss();
  assert.match(css, /^\.line \{ position: relative; display: block; overflow: hidden;/m);
  assert.match(css, /^\.sr-only \{ position: absolute;/m, "the copy is absolutely positioned");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /function pathEl\(p, tag = "p", cls = "line path"\)/, "card paths are .line boxes");
});

test("paths are re-fitted when their list changes width (the panel opening), on Projects and the Overview", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /function refitOnResize\(root, after = \(\) => \{\}\) \{[\s\S]*?new ResizeObserver\([\s\S]*?fitPaths\(root\); fitFocus\(root\);[\s\S]*?\.observe\(root\);/);
  assert.match(js, /refitOnResize\(content, \(\) => \{ sizeColumns\(\); fitGit\(content\); \}\);/, "the Projects list (and its column widths and Git cells, polish rounds 2 and 3)");
  assert.match(js, /pageEl\.replaceChildren\(h\("div", \{ class: "ov-wrap" \}, ovEl\)\);\n    refitOnResize\(ovEl\);/, "the Overview");
  assert.strictEqual((js.match(/new ResizeObserver/g) || []).length, 1, "one place observes");
  const css = polishCss();
  assert.match(css, /^\.cell-path \{ position: relative; display: block; overflow: hidden; white-space: nowrap;/m, "never wraps meanwhile");
});

// ---- polish round 2 (the maintainer's real-data use, 2026-12-04) -------------------------------------------
test("tools leave the sidebar: Scan now, the privacy toggle · theme menu, Sign out in the heading row (round 3); theme and Sign out in Settings too", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const side = js.match(/  function buildSide\(\) \{[\s\S]*?\n  \}\n/)[0];
  assert.doesNotMatch(side, /privacy|scanNow|signOut|theme/i, "the sidebar keeps status lines only");
  assert.match(js, /headEl\.parentElement\.append\(h\("div", \{ class: "head-tools" \}, headTools\.scan, headTools\.privacy,\n\s*h\("span", \{ class: "head-gap", "aria-hidden": "true" \}\), headTools\.theme, headTools\.signout\)\);/,
    "in the heading row, beside the notice slot: Scan now, Privacy, a gap, the theme switch, Sign out");
  assert.match(js, /id: "theme", class: "btn quiet switch", role: "switch", "aria-checked": "false"/, "the theme switch (v0.4.0 final; was a menu)");
  assert.match(js, /id: "signout", class: "icon-btn quiet", "aria-label": "Sign out", "data-tip": "Sign out"/, "Sign out, named");
  assert.match(js, /icon\("refresh"\), h\("span", \{ text: "Scan now" \}\)/, "Scan now: icon and label");
  assert.match(js, /textContent = priv\(\) \? "Privacy on" : "Privacy off";/, "the state in words");
  assert.match(js, /id: "privacy", class: "btn quiet privacy-toggle", "aria-pressed": "false"/, "a toggle button");
  assert.match(js, /h\("input", \{ type: "radio", name: "theme", id: `theme-\$\{v\}`, value: v \}\)/, "Settings: the theme radios");
  assert.match(js, /id: "settings-signout", class: "btn", onclick: signOut/, "Settings: Sign out too (its own id)");
  const css = polishCss();
  assert.match(css, /^#privacy\[aria-pressed="true"\], #privacy\[aria-pressed="true"\]:hover \{ background: var\(--warn-bg\); color: var\(--warn-fg\); border-color: var\(--warn-fg\); \}/m, "on is unmistakable");
  assert.doesNotMatch(css, /^\.tools? \{/m, "no sidebar tool rules left");
  assert.match(css, /^\.quiet \{ background: transparent; border-color: transparent; color: var\(--muted\); \}/m, "quiet until hovered");
  assert.match(css, /^\.head-gap \{ width: var\(--s3\); \}/m, "a small gap before Theme and Sign out");
  const { paletteItems: items, THEMES: themes } = require("../../web/app.js");
  const ids = items([], { privacy: true, liveAvailable: false, missing: 0 }).map((i) => i.id);
  for (const [v] of themes) assert.ok(ids.includes(`theme:${v}`), `the palette sets the theme: ${v}`);
  assert.match(js, /case "theme": setTheme\(arg\);/);
});

test("resizable sidebar and panel: clamped so the table fits (1,280 px with the panel open too), remembered per browser", () => {
  const { fitWidths: fit, listMin: lmin, columnSet: cs, SIDE_W: S, PANEL_W: P, COL_MIN: C, readPrefs: rp, PREFS_KEY: KEY } = require("../../web/app.js");
  const none = { side: null, panel: null };
  // Defaults where everything fits.
  assert.deepStrictEqual(fit(1844, none, { rail: false, panelOpen: true }), { side: 272, panel: 384, sideMax: 320, panelMax: 640 });
  // 1,280 px with the panel open (the sidebar is the rail there): the panel may grow only while the list keeps
  // its columns' minimums.
  const at1280 = fit(1280, { side: null, panel: 2000 }, { rail: true, panelOpen: true });
  assert.strictEqual(at1280.side, S.rail);
  assert.strictEqual(1280 - at1280.side - at1280.panel, lmin(cs(1280, true, true)), "exactly the list's minimum, no less");
  assert.strictEqual(at1280.panelMax, at1280.panel);
  // 1,280 px, panel closed: the sidebar may widen while Latest session and the actions still fit.
  const closed = fit(1280, { side: 9999, panel: null }, { rail: false, panelOpen: false });
  assert.ok(closed.side <= S.max && 1280 - closed.side >= lmin(cs(1280, false, true)));
  // Too narrow for the wanted widths: the panel gives way first, then the sidebar, never below their minimums.
  const tight = fit(1200, { side: 320, panel: 640 }, { rail: false, panelOpen: true });
  assert.ok(tight.panel >= P.min && tight.side >= S.min);
  assert.ok(tight.panel < 640, "the panel gave way");
  for (const w of [1200, 1280, 1440, 1600, 1844, 2560]) {
    for (const open of [false, true]) {
      const f = fit(w, { side: 9999, panel: 9999 }, { rail: false, panelOpen: open });
      const list = w - f.side - (open && w >= 1200 ? f.panel : 0);
      assert.ok(list >= lmin(cs(w, open, true)) || (f.side === S.min && f.panel === P.min), `${w} ${open}: the list keeps its minimum`);
    }
  }
  // Below 1,200 px the panel overlays the list: it takes no list width.
  assert.strictEqual(fit(1100, { side: null, panel: 600 }, { rail: true, panelOpen: true }).panel, 600);
  assert.strictEqual(lmin(["name", "live", "when", "git"]), C.name + C.live + C.when + C.git + 50);
  // The fixed columns' minimums are their CSS widths.
  const css = polishCss();
  assert.match(css, new RegExp(`\\.pt \\.w-when \\{ width: ${C.when / 16}rem; \\}`));
  assert.match(css, new RegExp(`\\.pt \\.w-acts \\{ width: ${C.acts / 16}rem; \\}`));
  // Stored per browser, sanity-checked.
  const store = (v) => ({ getItem: (k) => (k === KEY ? JSON.stringify(v) : null) });
  assert.deepStrictEqual([rp(store({ sideWidth: 260, panelWidth: 480 })).sideWidth, rp(store({ sideWidth: 260, panelWidth: 480 })).panelWidth], [260, 480]);
  for (const bad of [-1, 0, 1.5, "300", 99999, null]) assert.strictEqual(rp(store({ sideWidth: bad })).sideWidth, null, String(bad));
  // The separators: role, values, keys, double-click; no handle for the rail or a closed panel.
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /class: `resizer resizer-\$\{kind\}`, role: "separator", tabindex: "0",\s*"aria-orientation": "vertical"/);
  for (const a of ["aria-valuenow", "aria-valuemin", "aria-valuemax"]) assert.match(js, new RegExp(`el\\.setAttribute\\("${a}"`), a);
  assert.match(js, /const grow = kind === "side" \? "ArrowRight" : "ArrowLeft";/, "← → resize, towards the list grows");
  assert.match(js, /el\.addEventListener\("dblclick", \(\) => setWidth\(kind, null\)\);/, "double-click resets");
  assert.match(css, /^\.app\.rail \.resizer-side, \.app:not\(\.panel-open\) \.resizer-panel, \.app\.signed-out \.resizer \{ display: none; \}/m);
  assert.match(css, /^\.resizer:focus-visible::after \{ left: 2px; width: 4px; \}/m, "a visible focus");
});

test("table columns: Claude fits its longest label before Latest session takes the rest; Project and Git give way first", () => {
  const { columnWidths: cw, COL_MIN: C, COL_SHARE: SH } = require("../../web/app.js");
  const full = ["name", "live", "when", "git", "session", "acts"];
  const beside = ["name", "live", "when", "git"];
  const rest = (W, cols, w) => W - Object.values(w).reduce((a, b) => a + b, 0) - C.when - (cols.includes("acts") ? C.acts : 0);
  // Wide: Claude its label, Project and Git their share, Latest session the rest.
  let w = cw(1578, full, 324);
  assert.deepStrictEqual(w, { name: Math.round(1578 * 0.22), git: Math.round(1578 * 0.19), live: 324 });
  assert.ok(rest(1578, full, w) > 300);
  // 1,280 px, panel closed (a 1,014 px table): Project and Git give way so Claude fits; Latest session keeps its minimum.
  w = cw(1014, full, 324);
  assert.strictEqual(w.live, 324, "the longest label fits at 1,280");
  assert.ok(w.name >= C.name && w.git >= C.git && rest(1014, full, w) >= C.session);
  // 1,280 px with the panel open (rail, 400 px panel: a 774 px table): Git takes the rest and keeps its minimum (its
  // counts never clip), Project is at its minimum, and the very longest label gets what is left: 318 of 324 px.
  w = cw(774, beside, 324);
  assert.deepStrictEqual(w, { name: C.name, live: 774 - C.when - C.git - C.name });
  assert.strictEqual(w.live, 318);
  assert.ok(rest(774, beside, w) >= C.git && w.git === undefined, "Git is the remaining column here");
  assert.strictEqual(cw(790, beside, 324).live, 324, "16 px more list (the panel one ← narrower) and it fits");
  // Round 3: the panel opens at 384 px, so at 1,280 px beside it the list is 1,280 − 56 − 384 = 840 px: the table
  // (840 − 50 = 790 px) holds the longest label by default.
  const { PANEL_W: PW, SIDE_W: SW, LIST_CHROME: LC } = require("../../web/app.js");
  assert.strictEqual(PW.def, 384);
  assert.strictEqual(cw(1280 - SW.rail - PW.def - LC, beside, 324).live, 324, "the longest label fits at 1,280 px with the panel open");
  // Too narrow even at the minimums: only then does Claude give way, never below its own minimum.
  w = cw(700, beside, 324);
  assert.ok(w.live < 324 && w.live >= C.live && w.name === C.name);
  // No open session on the page: Claude at its minimum, the rest to Latest session.
  assert.strictEqual(cw(1014, full, 0).live, C.live);
  // No Claude column (live states unavailable).
  assert.strictEqual(cw(1014, ["name", "when", "git", "session", "acts"], 0).live, undefined);
  // The shares are the CSS fallbacks (before the first measurement).
  const css = polishCss();
  assert.match(css, new RegExp(`\\.pt \\.w-name \\{ width: ${SH.session.name * 100}%; \\}`));
  assert.match(css, new RegExp(`\\.pt \\.w-git \\{ width: ${SH.session.git * 100}%; \\}`));
  assert.match(css, new RegExp(`\\.pt\\.no-session \\.w-git \\{ width: auto; \\} \\.pt\\.no-session \\.w-name \\{ width: ${SH.git.name * 100}%; \\}`));
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /    sizeColumns\(\);\n    fitGit\(ui\.content\);\n    fitPaths\(ui\.content\);/, "after every render");
  assert.match(js, /if \(page === "projects"\) sizeColumns\(\); \/\/ "· 9 min" became "· 10 min"/, "when a timed label grows");
  assert.match(js, /need = Math\.max\(need, \(dot \? dot\.offsetWidth : 0\) \+ gap \+ \(label \? label\.scrollWidth : 0\) \+ pad \+ 2\);/, "the label's whole text");
});

test("surfaces one step apart (the page darker than cards, panels and rows), 18 px icons, 32 px controls", () => {
  const css = polishCss();
  for (const [name, t] of Object.entries(themes(css))) {
    const sep = contrast(t.panel, t.bg);
    assert.ok(sep >= 1.1, `${name}: the page and the panels are ${sep.toFixed(3)}:1 apart (was 1.06–1.07)`);
    assert.ok(contrast(t.line, t.panel) >= 1.5, `${name}: borders a step stronger`);
  }
  assert.match(css, /^\.ico \{ width: 18px; height: 18px;/m);
  assert.match(css, /^button, select \{ min-height: 32px;/m, "controls are 32 px tall");
  assert.match(css, /^button\.link, button\.has-tip, \.pt \.th-sort, button\.why \{ min-height: 0; \}/m, "text that is a button keeps its text's height");
  for (const sel of ["\\.icon-btn", "\\.btn, \\.copy-btn", "\\.chip"]) assert.match(css, new RegExp(`^${sel} \\{[^}]*min-height: 32px;`, "m"), sel);
  assert.match(css, /^\.seg button \{[^}]*min-height: 30px;/m, "30 inside the segment's 1 px border: 32");
});

// ---- polish round 3 (the maintainer's answers and eight items, 2026-12-04) ----------------------------------
test("Git: the counts per kind, or \"N changed\" where they do not fit — cards and table", () => {
  const { gitLine: gl, gitParts: gp } = require("../../web/app.js");
  const g = { state: "ok", branch: "feat/x", staged: 1, modified: 4, untracked: 2, ahead: 3, behind: 1 };
  assert.strictEqual(gl(g), "feat/x · 1 staged, 4 modified, 2 untracked, 3 ahead, 1 behind");
  assert.strictEqual(gl(g, true), "feat/x · 7 changed, 3 ahead, 1 behind", "tracking stays, never mixed into the count");
  assert.strictEqual(gl({ state: "ok", branch: "main" }, true), "main · clean");
  assert.strictEqual(gp({ state: "not_git" }, true).status, "Not a Git repository", "special states unchanged");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /if \(text\(full\) === text\(short\)\) \{ el\.append\(\.\.\.full\); return el; \}/, "one form when both say the same");
  assert.match(js, /el\.classList\.remove\("short", "wrap"\);\n      if \(cut\(el\) && el\.hasAttribute\("data-git-alt"\)\) el\.classList\.add\("short"\);\n      if \(cut\(el\)\) el\.classList\.add\("wrap"\);/, "measured with the full form; then N changed; then wrapped");
  assert.match(js, /    sizeColumns\(\);\n    fitGit\(ui\.content\);/, "after the columns are sized");
  assert.match(js, /refitOnResize\(content, \(\) => \{ sizeColumns\(\); fitGit\(content\); \}\);/, "and on resize");
  assert.match(js, /tokens\(c\.tokens\), tokens\(gitCell\(p\.git, false\)\.tokens\)/, "the table: per kind, then N changed");
  const css = polishCss();
  assert.match(css, /^\[data-git-alt\]:not\(\.short\) > \.alt-short, \[data-git-alt\]\.short > \.alt-full \{ display: none; \}/m);
  assert.match(css, /^\.pt \.git\.wrap \{ flex-wrap: wrap;/m, "the table cell wraps rather than clip");
  assert.match(css, /^\.card p\.line\.wrap \{ white-space: normal; \}/m, "so does the card line");
});

test("names: cut with an ellipsis, and only then a tooltip and a tab stop (round 3)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /const nameText = \(cls, name, tag = "span", fit = true\) => h\(tag, \{ class: `cell-text \$\{cls\}`, "data-fit": fit \? "" : null, "data-tip": name,\s*"data-tip-cut": "", text: name \}\);/);
  assert.match(js, /if \(el\.hasAttribute\("data-tip-cut"\) && el\.scrollWidth <= el\.clientWidth \+ 1\) return; \/\/ a name that fits: no tooltip/);
  for (const use of ['nameText("nm-text", p.name)', 'nameText("", p.name, "h3")', 'nameText("name", p.name)', 'nameText("", p.name, "b", false)']) {
    assert.ok(js.includes(use), use);
  }
  assert.doesNotMatch(js, /"data-tip": p\.name, text: p\.name/, "every name goes through nameText");
});

test("cards: at least 20rem wide (fewer, readable columns beside the panel; round 3)", () => {
  assert.match(polishCss(), /^\.cards \{[^}]*grid-template-columns: repeat\(auto-fill, minmax\(20rem, 1fr\)\);/m);
});

test("filled Details only where a session waits for the user (approval, answer, input); Working and the rest outlined (round 3)", () => {
  const { attentionState: att } = require("../../web/app.js");
  for (const [live, filled] of [
    [{ state: "needs_approval", sessions: 1, needs_approval: 1 }, true], [{ state: "needs_input", sessions: 1, needs_input: 1 }, true],
    [{ state: "waiting", sessions: 1, waiting: 1 }, true], [{ state: "working", sessions: 2, working: 1, waiting: 1 }, true],
    [{ state: "working", sessions: 1, working: 1 }, false], [{ state: "working_background", sessions: 1, working_background: 1 }, false],
    [{ state: "unknown", sessions: 1, unknown: 1 }, false], [null, false]]) {
    assert.strictEqual(Boolean(att(live)), filled, JSON.stringify(live));
  }
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /actionButton\("details", p, \{ class: "btn primary", "aria-label": `Details of \$\{p\.name\}`, text: "Details" \}\), \/\/ every row here waits for you/, "Waiting for me rows");
  assert.strictEqual((js.match(/" primary"|btn primary/g) || []).length, 2, "nowhere else");
});

test("Copy resume without a recorded session: nothing shows, the space stays; privacy mode: disabled with the reason (round 3)", () => {
  const { copyResumeShown: shown } = require("../../web/app.js");
  assert.strictEqual(shown({ sessions: { count: 2 } }, false), "copy");
  assert.strictEqual(shown({ sessions: { count: 0 } }, false), "space");
  assert.strictEqual(shown({ sessions: null }, false), "space");
  assert.strictEqual(shown({ sessions: { count: 0 } }, true), "disabled", "privacy wins: the reason is shown");
  assert.strictEqual(shown({ sessions: { count: 2 } }, true), "disabled");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /const attrs = shown === "space" \? \{ "aria-disabled": "true", "aria-hidden": "true", tabindex: "-1", inert: true \}/, "hidden, inert, not read");
  assert.match(polishCss(), /^\.placeholder \{ visibility: hidden; \}/m, "its space kept");
});

test("sidebar: the fold control beside the product name; the Waiting for me count in the attention colour when above 0 (round 3)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /const fold = h\("button", \{ type: "button", class: "icon-btn quiet fold" \}, icon\("fold"\)\);/);
  assert.match(js, /h\("div", \{ class: "brand" \},\s*h\("span", \{ class: "brand-name"[\s\S]*?\),\s*fold\),/, "beside the name");
  assert.match(js, /side\.fold\.setAttribute\("aria-label", label\);\n    side\.fold\.dataset\.tip = label;/, "named by what it does, with a tooltip");
  assert.doesNotMatch(js, /nav-link fold/, "no longer a nav item");
  assert.match(js, /side\.nav\.waiting\.count\.classList\.toggle\("hot", Boolean\(stats && stats\.live && stats\.live\.waiting_for_me > 0\)\);/);
  assert.match(polishCss(), /^\.nav-link \.count\.hot \{[^}]*background: var\(--live-approval\); color: var\(--accent-fg\);/m, "a pill (v0.4.0 final)");
});

test("Continue rows: the › (Details) button is at least a 24 × 24 target (round 3: 32 × 32)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /actionButton\("details", p, \{ class: "icon-btn", "aria-label": `Details of \$\{p\.name\}`, "data-tip": "Details", text: "›" \}\)/);
  assert.match(polishCss(), /^\.icon-btn \{[^}]*min-width: 32px; min-height: 32px;/m);
});

test("the product name wraps beside the fold button instead of being cut (round 3)", () => {
  assert.match(polishCss(), /^\.brand \.full \{ flex: 1; min-width: 0; white-space: normal; line-height: 1\.25; \}/m);
});

test("Overview: two columns where it has room (≥ 1,280 px of its own width; 1,336 in round 3), only with both sides filled; one column below", () => {
  const css = polishCss();
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /pageEl\.replaceChildren\(h\("div", \{ class: "ov-wrap" \}, ovEl\)\);/, "a wrapper is the size container");
  assert.match(css, /^\.ov-wrap \{ container-type: inline-size; \}/m, "only the Overview is contained");
  assert.strictEqual(1600 - 272 - 48, 1280, "1,280 px: a 1,600 px window with v0.4.0's 272 px default sidebar, main's padding, the panel closed");
  assert.strictEqual(1600 - 216 - 48, 1336, "round 3's 1,336 px was the same window with the 216 px sidebar");
  const block = css.match(/@container \(min-width: 1280px\) \{([\s\S]*?)\n\}/)[1];
  assert.match(block, /\.ov:has\(> \.ov-dirty\):has\(> \.ov-waiting, > \.ov-work\) \{ grid-template-columns: minmax\(0, 3fr\) minmax\(0, 2fr\);/, "both sides filled");
  assert.match(block, /> \.ov-waiting, [^{]*> \.ov-work \{ grid-column: 1; \}/, "left: Waiting for me and Working");
  assert.match(block, /> \.ov-dirty \{ grid-column: 2; grid-row: 1; \}/, "right: Uncommitted");
  assert.match(block, /:has\(> \.ov-waiting\):has\(> \.ov-work\):has\(> \.ov-dirty\) > \.ov-dirty \{ grid-row: 1 \/ span 2; \}/);
  assert.match(block, /> \.ov-cont \{ grid-column: 1 \/ -1; \}/, "Continue across both, below");
  assert.match(block, /\.ov-dirty \.dirty-list \{ grid-template-columns: minmax\(0, 1fr\); gap: 0; border: 1px solid var\(--line\);/, "Uncommitted as a list");
  for (const c of ["ov-waiting", "ov-work", "ov-cont", "ov-dirty"]) assert.ok(js.includes(` ${c}"`), c);
});

// ---- round 4: the external review (2026-12-04) --------------------------------------------------------
test("a filtered view leads with the state that matched; the other sessions' states are secondary (round 4)", () => {
  const { filterFocus, focusLabel, otherStates, attentionLabel: al, liveLabel: ll } = require("../../web/app.js");
  const T = 1_000_000;
  // One session waits for input, one works: the project's own state is Working.
  const mixed = { state: "working", sessions: 2, working: 1, waiting: 1, since: T - 600 };
  assert.strictEqual(ll(mixed, T), "Working · 2 open", "the project's own label (what the filtered row showed)");
  assert.strictEqual(filterFocus(mixed, "waiting"), "waiting");
  assert.strictEqual(focusLabel(mixed, "waiting", T), "Waiting for input · 1 of 2 open");
  assert.strictEqual(otherStates(mixed, "waiting"), "also 1 working");
  assert.strictEqual(filterFocus(mixed, "working"), "working", "the Working filter leads with working");
  assert.strictEqual(otherStates(mixed, "working"), "also 1 waiting for input");
  // Needs approval and working: Waiting for me leads with the approval, Working with the work.
  const appr = { state: "needs_approval", sessions: 2, needs_approval: 1, working: 1, needs_approval_since: T - 240 };
  assert.strictEqual(focusLabel(appr, filterFocus(appr, "waiting"), T), "Needs approval · 4 min · 1 of 2 open");
  assert.strictEqual(focusLabel(appr, filterFocus(appr, "working"), T), "Working · 1 of 2 open");
  assert.strictEqual(otherStates(appr, "working"), "also 1 needs approval");
  // A background task under Working; an unknown state named as such.
  assert.strictEqual(filterFocus({ state: "working_background", sessions: 1, working_background: 1 }, "working"), "working_background");
  assert.strictEqual(otherStates({ state: "waiting", sessions: 2, waiting: 1, unknown: 1 }, "waiting"), "also 1 open, state unknown");
  // Nothing else open, no filter, no live: nothing secondary, the project's own state.
  assert.strictEqual(otherStates({ state: "waiting", sessions: 2, waiting: 2 }, "waiting"), null);
  assert.strictEqual(filterFocus(mixed, ""), null);
  assert.strictEqual(filterFocus(mixed, "open"), null, "Open sessions: the project's own state");
  assert.strictEqual(filterFocus(null, "waiting"), null);
  assert.strictEqual(otherStates(mixed, null), null);
  assert.strictEqual(al(mixed, T), focusLabel(mixed, "waiting", T), "attentionLabel is focusLabel on the waiting state");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  for (const where of [/const focus = filterFocus\(p\.live, state\.live\);\n    const live = liveEl\(p\.live, focus\);/, /liveEl\(p\.live, focus\) \|\| h\("span"/]) {
    assert.match(js, where, "cards and the table use the filter's focus");
  }
});

test("the Projects page is headed by what it shows: Waiting for me, Open sessions, Uncommitted, Missing (round 4)", () => {
  const { listHeading, withSideFilter: side, DEFAULT_QUERY: q0 } = require("../../web/app.js");
  const base = { ...q0, view: "table", page: 0 };
  assert.strictEqual(listHeading(base), "Projects");
  assert.strictEqual(listHeading(side(base, "waiting")), "Waiting for me");
  assert.strictEqual(listHeading(side(base, "open")), "Open sessions");
  assert.strictEqual(listHeading(side(base, "uncommitted")), "Uncommitted");
  assert.strictEqual(listHeading(side(base, "missing")), "Missing");
  assert.strictEqual(listHeading({ ...side(base, "waiting"), q: "harbor" }), "Projects", "narrowed further: the chips say what applies");
  assert.strictEqual(listHeading({ ...base, live: "working" }), "Projects", "a Filters-menu filter: a chip, not a heading");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /syncHeading\(\);\n    syncCount\(\);/, "the heading follows every filter change");
  assert.match(js, /page = "projects";\n    setHead\(listHeading\(state\)\);/);
});

test("Copy resume names its target and copies only that session; a Waiting row offers it only for the waiting session (round 4)", () => {
  const { copyResumeShown: shown, copyResumeWhyNot: whyNot, resumeTargetText: target, sameResumeTarget: same, latestIn, waitingTitle: wt } = require("../../web/app.js");
  const live = (state) => ({ state, since: 1, provenance: "reported" });
  // The latest recorded session is the waiting one.
  const mine = { sessions: { count: 5, latest: { title: "Dead-letter replay", last_activity_at: 9, live: live("waiting") } } };
  // The waiting session is an older one; the latest recorded session is closed.
  const other = { sessions: { count: 6, latest: { title: "Quarterly export", last_activity_at: 9, live: null } } };
  // The latest is open but working, while another session waits.
  const busy = { sessions: { count: 2, latest: { title: "Refactor", live: live("working") } } };
  assert.strictEqual(target(mine.sessions.latest), "“Dead-letter replay” (the latest session)");
  assert.strictEqual(target({ title: null, title_source: null }), "the latest session (untitled)");
  assert.strictEqual(target(null), null);
  // Waiting rows (focus = the row's state).
  assert.strictEqual(shown(mine, false, "waiting"), "copy");
  assert.strictEqual(shown(other, false, "waiting"), "space", "it would resume a session that is not the waiting one");
  assert.strictEqual(shown(busy, false, "waiting"), "space", "the latest is open but not waiting");
  assert.strictEqual(shown(busy, false, "needs_approval"), "space");
  assert.strictEqual(shown(other, true, "waiting"), "disabled", "privacy unchanged: disabled with its reason");
  assert.strictEqual(shown({ sessions: { count: 0 } }, false, "waiting"), "space");
  // Elsewhere (no focus) every project with a recorded session offers it, open or not.
  assert.strictEqual(shown(other, false), "copy");
  assert.strictEqual(shown(busy, false), "copy");
  assert.strictEqual(latestIn(mine, "waiting"), true);
  assert.strictEqual(latestIn(busy, "waiting"), false);
  assert.strictEqual(wt(busy, "waiting"), null, "the title follows the same rule");
  assert.strictEqual(wt(mine, "waiting"), "Dead-letter replay");
  // The keyboard's c says why not.
  assert.strictEqual(whyNot(mine, false, "waiting"), null);
  assert.strictEqual(whyNot(other, false, "waiting"), "The waiting session is not the latest recorded one: open Details");
  assert.strictEqual(whyNot(other, true, "waiting"), "Hidden in privacy mode");
  assert.strictEqual(whyNot({ sessions: { count: 0 } }, false), "No recorded session to resume");
  // The copy checks the listing's latest session against what the label named.
  assert.strictEqual(same(other, { title: "Quarterly export", live: null }), true);
  assert.strictEqual(same(other, { title: "A newer session", live: null }), false, "a newer session was recorded: nothing copied");
  assert.strictEqual(same({ sessions: { count: 1, latest: { title: null } } }, { title: null }), true, "untitled names 'the latest session'");
  assert.strictEqual(same(mine, { title: "Dead-letter replay", live: live("waiting") }, "waiting"), true);
  assert.strictEqual(same(mine, { title: "Dead-letter replay", live: live("working") }, "waiting"), false, "no longer waiting");
  assert.strictEqual(same(mine, { title: "Dead-letter replay", live: null }, "waiting"), false);
  assert.strictEqual(same(mine, null), false);
  assert.strictEqual(same({ sessions: { count: 0, latest: null } }, { title: null }), false);
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /if \(!sameResumeTarget\(p, item, focus\)\) \{/, "the copy is checked before the clipboard is written");
  assert.ok(js.indexOf("if (!sameResumeTarget(p, item, focus))") < js.indexOf("await navigator.clipboard.writeText(cmd);"), "checked first");
  assert.match(js, /"aria-label": `Copy the resume command of \$\{p\.name\}: resumes \$\{target\}/, "the accessible name names the session");
  assert.match(js, /"data-tip": `Copy resume: resumes \$\{target\}/, "so does the tooltip");
  assert.match(js, /copyResumeControl\(p, false, focus\)\)\); \/\/ only when it resumes the waiting session/, "Overview Waiting rows");
  assert.match(js, /copyResumeControl\(p, true, waitingFocus\(p\)\)/, "table rows under the filter");
  assert.match(js, /const waitingFocus = \(p\) => \(state\.live === "waiting" \? filterFocus\(p\.live, "waiting"\) : null\);/);
  assert.match(js, /parts\.push\(h\("p", \{ class: "resume-target" \}, "Resumes "/, "the panel names the session above the command");
  assert.doesNotMatch(js, /resume[^\n]*open-sessions|open\.map\(\(x\) => [^\n]*resume/, "no resume for open sessions");
});

test("the palette: every project whatever the filter; an exact name first; a short path for duplicate names unless private (round 4)", () => {
  const { paletteItems: items, paletteMatch: match, PALETTE_PATH: max } = require("../../web/app.js");
  const projects = [
    { id: "a", name: "api-gateway", display_path: "~/dev/api-gateway", path: "/h/dev/api-gateway", sessions: { count: 1 } },
    { id: "b", name: "api", display_path: "~/work/clients/acme/services/backend/src/api", path: "/h/work/clients/acme/services/backend/src/api", sessions: { count: 1 } },
    { id: "c", name: "api", display_path: "~/dev/api", path: "/h/dev/api", sessions: { count: 0 } },
  ];
  const all = items(projects, { privacy: false, liveAvailable: false, missing: 0 });
  // "api": the two exact names before "api-gateway", which only starts with it.
  const got = match("api", all).filter((i) => i.kind === "Open details").map((i) => i.id);
  assert.deepStrictEqual(got, ["details:b", "details:c", "details:a"]);
  assert.strictEqual(match("api", all)[0].id, "details:b", "Enter opens the details of the first exact match");
  // Duplicates carry a short path; a unique name none.
  const detail = Object.fromEntries(all.filter((i) => i.kind === "Open details").map((i) => [i.id, i.detail]));
  assert.strictEqual(detail["details:a"], null);
  assert.strictEqual(detail["details:c"], "~/dev/api");
  assert.ok(detail["details:b"].length <= max && detail["details:b"].endsWith("/backend/src/api") && detail["details:b"].startsWith("…"), detail["details:b"]);
  assert.deepStrictEqual(match("api backend", all).map((i) => i.id), ["details:b", "copy:b", "path:b"], "the shown path's words match too");
  // Privacy mode: no path at all (the server sends none; the palette adds none).
  const priv = items(projects.map((p) => ({ ...p, display_path: "~/x/api", path: undefined })), { privacy: true, liveAvailable: false, missing: 0 });
  assert.ok(priv.every((i) => !i.detail), "no paths in privacy mode");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /const all = await loadAll\(DEFAULT_QUERY\);/, "the unfiltered list, whatever the page shows");
  assert.match(js, /async function loadAll\(query\) \{[\s\S]*?buildQuery\(query, PAGE_LIMIT, cursor, priv\(\)\)/, "in this tab's privacy mode");
  assert.match(js, /const p = paletteProject\(arg\);/, "a choice acts on the project from that list");
});

test("the palette: a heading per kind instead of the kind on every row; the active row in the accent; Esc back to the invoker (round 4)", () => {
  const { paletteItems: items, paletteMatch: match, paletteGroups: groups } = require("../../web/app.js");
  const projects = [{ id: "a", name: "harbor-api", path: "/h/harbor-api", sessions: { count: 2 } }, { id: "b", name: "uncommitted-tools", path: "/h/u", sessions: { count: 0 } }];
  const all = items(projects, { privacy: false, liveAvailable: true, missing: 0 });
  const g = groups(match("", all));
  assert.deepStrictEqual(g.map((x) => x.heading), ["Pages"], "empty: the pages under one heading");
  const h = groups(match("harbor", all));
  assert.deepStrictEqual(h.map((x) => [x.heading, x.items.map((i) => i.id)]), [["Projects", ["details:a"]], ["Copy resume command", ["copy:a"]], ["Copy path", ["path:a"]]]);
  // Groups in the order of their best match: the Uncommitted page (an exact label) before the project that starts with it.
  const u = groups(match("uncommitted", all));
  assert.strictEqual(u[0].heading, "Pages");
  assert.ok(u.flatMap((x) => x.items).length === match("uncommitted", all).length, "nothing lost");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.doesNotMatch(js, /pal-kind/, "no kind on the rows");
  assert.match(js, /paletteShown = groups\.flatMap\(\(g\) => g\.items\);/, "the keyboard follows the shown order");
  assert.match(js, /h\("div", \{ role: "group", class: "pal-group", "aria-labelledby": `pal-g\$\{gi\}` \}/, "a labelled group in the listbox");
  assert.match(polishCss(), /^\.pal-opt\[aria-selected="true"\], \.pal-opt\[aria-selected="true"\] \.path \{ background: var\(--accent\); color: var\(--accent-fg\); \}/m);
  assert.match(js, /if \(!back\) return; \/\/ a choice moves focus where it acts/);
  assert.match(js, /if \(again && again !== document\.body\) again\.focus\(\); else mainEl\.focus\(\);/, "Esc: focus back to the invoker, or its row");
});

test("the table says what its columns and groups hold: Live session, No open session; a focused row shows its actions (round 4)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /live: \(\) => h\("th", \{ scope: "col", text: "Live session" \}\)/);
  assert.doesNotMatch(js, /text: "Claude" \}|Everything else ·/, "the old labels are gone");
  // Hover, focus (the row itself or a control in it) and selection show the actions; otherwise clipped, never hidden,
  // so Tab still reaches them.
  assert.match(polishCss(), /^\.pt tr:not\(:hover\):not\(:focus-within\):not\(\[aria-selected="true"\]\) \.reveal \{ clip-path: inset\(50%\); \}/m);
});

test("cards: the session context above Git and the path; the card in the panel is selected (round 4)", () => {
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const card = js.slice(js.indexOf("  function card(p) {"), js.indexOf("// ---- the Projects table (§23.4)"));
  const at = (re) => { const m = re.exec(card); assert.ok(m, String(re)); return m.index; };
  const live = at(/class: "line live-line"/), sess = at(/h\("div", \{ class: "sess" \}/), git = at(/gitAlt\(h\("p"/), where = at(/pathEl\(p\)\),/);
  assert.ok(live < sess && sess < git && git < where, "live, sessions, then Git and the path");
  assert.match(card, /const selected = selectedId === p\.id;/);
  assert.match(card, /"aria-current": selected \? "true" : null/, "said to screen readers too");
  assert.match(polishCss(), /^\.card\.selected, \.card\.selected:hover \{ background: var\(--sel\); border-color: var\(--accent\); box-shadow: inset 3px 0 0 var\(--accent\); \}/m,
    "the table's selected row: the tint and the accent edge");
});

test("the panel's header stays in view while it scrolls; beside the panel the search stays a field and the activity segment becomes a menu (round 4)", () => {
  const css = polishCss();
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(css, /^\.panel-h \{ position: sticky; top: 0; z-index: 2;[^}]*background: var\(--panel\); \}/m, "sticky and opaque");
  assert.match(css, /^\.panel \{[^}]*overflow-y: auto; scroll-padding-top: 4\.5rem;/m, "focus is never hidden under it (WCAG 2.4.11)");
  assert.match(js, /const head = \(name\) => h\("header", \{ class: "panel-h", "data-key": "head" \},\n\s*h\("div", \{ class: "panel-title", "data-key": "title" \},\n\s*h\("h2"[^\n]*\)\),\n\s*h\("span", \{ "data-key": "close" \}, close\)\);/,
    "the header holds the name and Close only (the path scrolls, beside Copy path)");
  // The toolbar beside the panel.
  const block = css.match(/@media \(min-width: 1200px\) \{\n  \.app\.panel-open \.seg-activity[\s\S]*?\n\}/)[0];
  assert.match(block, /\.app\.panel-open \.seg-activity \{ display: none; \}/);
  assert.match(block, /\.app\.panel-open \.act-menu \{ display: inline-flex; \}/);
  assert.match(block, /\.app\.panel-open \.search-wrap \{ min-width: 9rem; \}/, "the search keeps a usable width");
  assert.doesNotMatch(css + js, /\.expanded|"expanded"|has-q/, "no icon that expands over the row any more");
  assert.match(css, /^\.act-menu \{ display: none; \}/m, "the menu only beside the panel");
  assert.match(js, /const activityBtn = menuButton\("activity", /, "a menu button with the shared keyboard model");
  assert.match(js, /onclick: \(\) => \{ activityMenu\.hidePopover\(\); chooseActivity\(v\); \}/, "the same action as the segment");
});

test("the sidebar (v0.4.0 final): 15 px items in 40 px rows ~3 px apart, the current page's accent edge, the Waiting pill, Settings at the foot, one status card", () => {
  const css = polishCss();
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  const { SIDE_W: S } = require("../../web/app.js");
  assert.strictEqual(S.def, 272);
  assert.ok(S.min < S.def && S.def < S.max, "still resizable both ways");
  assert.match(css, /^\.nav \{[^}]*gap: 3px; \}/m);
  assert.match(css, /^\.nav-link \{[^}]*min-height: 40px;[^}]*font-size: var\(--t-nav\);/m, "15 px, 40 px rows");
  assert.match(css, /^\.ico \{ width: 18px; height: 18px;/m, "18 px icons");
  assert.match(css, /^\.nav-link\[aria-current="page"\] \{[^}]*box-shadow: inset 3px 0 0 var\(--accent\); \}/m, "the accent edge");
  assert.match(css, /^\.nav-end \{ margin-top: auto; \}/m, "Settings at the foot");
  assert.doesNotMatch(css, /^\.svc \{[^}]*margin-top: auto/m, "the status card follows Settings");
  assert.match(css, /^\.svc \{[^}]*background: var\(--raised\); border: 1px solid var\(--line\); border-radius: var\(--r-panel\);/m, "one card");
  const side = js.match(/  function buildSide\(\) \{[\s\S]*?\n  \}\n/)[0];
  assert.ok(side.indexOf('item("settings"') > side.indexOf('item("missing"') && side.indexOf('item("settings"') < side.indexOf('class: "svc"'), "Settings between the items and the status card, nothing new between");
  // The pill's text on the attention colour, both themes (≥ 4.5:1).
  const tok = (theme) => {
    const block = theme === "light" ? css.match(/^:root \{([\s\S]*?)\n\}/m)[1] : css.match(/^:root\[data-theme="dark"\] \{([\s\S]*?)\n\}/m)[1];
    const v = (n) => block.match(new RegExp(`--${n}: (#[0-9a-f]{6})`))[1];
    return [v("accent-fg"), v("live-approval")];
  };
  for (const theme of ["light", "dark"]) {
    const [fg, bg] = tok(theme);
    assert.ok(contrast(fg, bg) >= 4.5, `${theme}: ${fg} on ${bg} = ${contrast(fg, bg).toFixed(2)}`);
  }
});

test("the toolbar keeps one line beside the wider sidebar: the activity segment gives way to its menu below 1,024 px of toolbar (v0.4.0 final)", () => {
  const css = polishCss();
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /pageEl\.replaceChildren\(h\("div", \{ class: "tb-wrap" \}, tools\.bar\), tools\.meta, content\);/);
  assert.match(css, /^\.tb-wrap \{ container-type: inline-size; \}/m);
  assert.match(css, /@container \(max-width: 1023px\) \{\n  \.seg-activity \{ display: none; \}\n  \.act-menu \{ display: inline-flex; \}\n\}/);
  assert.ok(1280 - 272 - 48 < 1024 && 1344 - 272 - 48 >= 1024, "up to a 1,343 px window with the default sidebar: the menu (search keeps room); from 1,344 px: the segment");
});

test("the theme switch: \"Dark\", on = dark; a flip is an explicit choice; under System it shows the system's theme (v0.4.0 final)", () => {
  const { themeSwitchOn: on, themeAfterFlip: flip, THEMES: themes } = require("../../web/app.js");
  assert.strictEqual(on("dark", false), true);
  assert.strictEqual(on("light", true), false);
  assert.strictEqual(on("system", true), true, "System on a dark desktop: on");
  assert.strictEqual(on("system", false), false, "System on a light desktop: off");
  assert.strictEqual(flip(true), "light");
  assert.strictEqual(flip(false), "dark");
  assert.strictEqual(flip(on("system", true)), "light", "flipping under System chooses explicitly");
  assert.deepStrictEqual(themes.map(([v]) => v), ["dark", "light", "system"], "System stays (Settings, the palette)");
  const js = fs.readFileSync(path.join(__dirname, "../../web/app.js"), "utf8");
  assert.match(js, /onclick: \(\) => setTheme\(themeAfterFlip\(themeSwitchOn\(prefs\.theme, darkQuery\.matches\)\)\) \},\n\s*h\("span", \{ class: "track", "aria-hidden": "true" \}, h\("span", \{ class: "thumb" \}\)\), h\("span", \{ text: "Dark" \}\)\),/,
    "a native button (Enter and Space), named by its visible label");
  assert.match(js, /headTools\.theme\.setAttribute\("aria-checked", on \? "true" : "false"\);/);
  assert.match(js, /darkQuery\.addEventListener\("change", \(\) => \{ if \(prefs\.theme === "system"\) applyTheme\(\); \}\);/, "follows the system while System is chosen");
  assert.doesNotMatch(js, /theme-menu|themeControl/, "no theme menu left");
  assert.match(js, /h\("input", \{ type: "radio", name: "theme", id: `theme-\$\{v\}`, value: v \}\)/, "Settings keeps Dark, Light, System");
  const css = polishCss();
  assert.match(css, /^\.switch \.track \{[^}]*border: 1\.5px solid var\(--muted\);/m, "a visible boundary off");
  assert.match(css, /^\.switch\[aria-checked="true"\] \.track \{ background: var\(--accent\); border-color: var\(--accent\); \}/m);
});
