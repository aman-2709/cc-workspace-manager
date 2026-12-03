> **Design record (v0.4.0).** The approved Phase 1 proposal with the stop 1 and stop 2 decisions, as of the spec
> commit (2026-12-03). The specification is REQUIREMENTS.md §23; where this record and the spec differ, the spec wins.
> Six of its screenshots are kept here (`overview-dark.png`, `overview-light.png`, `overview-no-live-dark.png`,
> `projects-1280.png`, `projects-1280-inspector.png`, `cards-dark.png`); the mockup code, `shoot.js`, `contrast.js` and
> the other shots it names stay in the maintainer's scratch copy and are not in the repository. All data shown is synthetic.
> Not shipped in the release archive.

# ccwm v0.4.0 — UI/UX redesign: Phase 1 (re-audit, concept, mockups, recommendation)

Status: **stop 1 approved (maintainer, 2026-12-03)**, after the re-check against §1–21 of the brief (§13) was folded in.
No production code, spec or doc in the repository has changed yet; branch `v0.4-ui` (from `main`, `316a6a4`) has no
commits. Stop 2 starts with the re-read of §13 item 11, then the spec commit. Everything here lives in
`scratch/v0.4-design/` (gitignored by `/scratch/`):

- `PROPOSAL.md` — this file.
- `mockups/` — Concept C over synthetic data, rendered under the shipped CSP from a local origin. `c.html` + `c.js` + `c.css` + `tokens.css` + `data.js`.
- `shots/` — 22 screenshots.
- `shoot.js` — regenerates every shot and **checks each page**: no console error, no horizontal scroll of the document, the table no wider than its box. Run `node shoot.js`.
- `contrast.js` — every text token on every surface, both themes. Run `node contrast.js`.

Starting point: `scratch/v0.3-design/PROPOSAL.md` and its mockups, written against v0.2.x (audited at `516dc9e`). Per
the brief, I reuse its audit, design system and interaction model, re-verify every claim against current `main`,
and drop what v0.3.0 made obsolete. The v0.3 files are untouched; Concepts A and B are not redrawn (their v0.3
shots stand, `scratch/v0.3-design/shots/a-dark.png`, `b-dark.png`).

> The brief's §1–21 arrived after the first draft; §13 records the re-check against them and the maintainer's
> decisions. §22 (the corrections) overrides §1–21 where they conflict: titles only outside Details, the prompt only on
> request (B1); the shipped v0.3.0 hues instead of §9's; local signed-off commits on `v0.4-ui` allowed (no push or tag);
> CSRF reported as not applicable (§10).

---

## 0. Summary

- **Recommendation: Concept C, still.** The re-audit shows it fits better after v0.3.0 than before. Live state
  is now the default for everyone, so the attention-first Overview is the common case, not an edge case. The
  shape is unchanged:
  - a sidebar app shell;
  - a short **Overview**: Waiting for me → Working / Also open → Continue where you left off → Uncommitted changes;
  - a table-first **Projects** page with a **non-modal details panel**;
  - cards as the secondary view.
- **What changed from the v0.3 concept:**
  - (1) The no-hooks default and its opt-in line are gone, and the v0.3 proposal's B2 is dropped (the name is reused, §7).
  - (2) The six v0.3.0 states with their timers, "· N open" and provenance.
  - (3) The degraded cases (registry absent or unreadable; hooks or nothing) are said in **one discreet place**: the
    sidebar status line, with a "Why?" note.
  - (4) The shipped hues, exactly; two surface tokens moved instead so every pair stays ≥ 4.5:1.
  - (5) A measured **width budget**: the table fits 1,280 px with every column and never scrolls horizontally.
  - (6) The UI-footer disclaimer stays on every page. REQUIREMENTS.md §1 requires it; the v0.3 proposal had moved it to Settings.
  - (7) Hash routing must coexist with the `#bt=` sign-in fragment (a real conflict, found in `app.js`).
- **Backend changes (§7):** **B1** approved (default `prompts=0`), its own commit before stop 3. **B2** (which session
  is open, so a row may show its title) and **B3** (a pid in the details panel; it needs a spec change) are proposed,
  not built. Every other element maps to a field that exists today (§6).
- **REQUIREMENTS.md changes are needed**, because §9 and §21.8 pin today's layout. They are listed in §8 for your approval and
  written into the spec at stop 2, before any UI code.

---

## 1. Re-audit of the v0.3 proposal's findings against `main` (`316a6a4`)

Sources read in full: `web/index.html`, `web/app.css` (238 lines), `web/app.js` (1,917), `src/view.rs`; the
service types and `project_sessions`/`session_view` in `src/service.rs`; `RegistryStatus`/`HooksStatus` in
`src/presence/`; `SandboxReport.config_dir`; the WebSocket producer (`service.rs:1152–1177`); REQUIREMENTS.md §1, §9, §10,
§21.8, §22.5, §22.6, §22.9, §22.10; the test names of `tests/ui/app.test.js`.

| # | v0.3 finding | Now | Evidence at `316a6a4` |
|---|---|---|---|
| P1 | No answer to "what needs me?" without scanning | **Still true, and now it matters for everyone:** live states come from the registry by default | live state is one line per card (`app.js:1164`) / one cell per row (`:1204`); the only isolation is a toolbar filter (`:1277`) |
| P2 | Live updates rebuild the list (focus, hover, selection lost; rows move under the pointer) | **Still true** | WS `project` → `scheduleRefetch` (`:1485–1488`) → `reload` → `renderContent` → `replaceChildren` of the whole list (`:1383`, `:1385`); the ⋯ menu still defers renders (`renderPending`, `:1367`) |
| P3 | "Copy resume" in lists reads prompt text from disk | **Still true** (B1, §7) | `copyResumeButton` calls `/projects/{id}/sessions?limit=1` (`:889`); `session_view` reads `last_prompt` (and `first_prompt` for an untitled session) on every call, and caches it when "Store prompt text" is on (`service.rs:578–617`) |
| P4 | The no-hooks default shows dead UI ("Waiting for me (0)…") | **Obsolete** (v0.3.0: the registry is the default source) | dropped (with the v0.3 B2) |
| P4′ | *(new)* The degraded state is invisible until you filter | **True** | `noOpenSessionsHint` is reached only from an empty live filter (`emptyState`, `:1344–1352`); `registryStatus` is loaded (`:1447`) but shown nowhere else |
| P5 | Control overload | **Still true**: 12 toolbar controls (`:1271–1279`) + 7–8 statistics (`:1216–1230`) | — |
| P6 | Details are a modal | **Still true** | `<dialog id="detail">` + `showModal()` (`index.html`, `app.js:1677`); the resume command is still the last field (`:1669`) |
| P7 | Card nesting and repetition | **Still true** | three boxed sections with uppercase labels (`app.css:117–119`) |
| P8 | Table width budget | **Changed.** v0.3.0 made the table fit 1,280 px with `min-width: 76.5rem` (`app.css:133`). It scrolls below about 1,224 px of content; Activity and Last change still say the same thing twice; the actions column takes 17rem (`:154`) | — |
| P9 | Space wasted on wide screens; no structure on narrow ones | **Still true** (`main { max-width: 80rem }`, `app.css:54`) | — |
| P10 | Header hierarchy; sandbox not shown in the UI | **Still true** | header in `index.html`; no `sandbox` in `app.js` |
| P11 | No keyboard workflow beyond Tab | **Still true** | the only global key handler is Escape for the tooltip (`:1009`) |
| P12 | Cards render every project on every event | **Still true** (`:1385`); not measured yet | — |
| P13 | Empty and error states are large boxes | **Still true** (`.state`, `app.css:229`) | — |

**New findings (v0.3.0 and this re-audit):**

- **N1 — provenance is hover-only.** A state's source ("Reported by Claude Code"…) is in a native `title` plus
  screen-reader text (`liveEl`, `:1097–1100`). A sighted keyboard user never sees it. The details panel's "Right now" now shows
  it as text; lists keep it in the tooltip (the brief: "tooltips or details, never as clutter").
- **N2 — long live labels.** "Working (background task) · 3 h · 2 open" exceeds the 15rem column and ends in "…" (accepted
  2026-12-02). Unchanged in the redesign; the full state stays in the tooltip and the panel.
- **N3 — the sign-in fragment vs. hash routes.** At start the page removes **any** fragment from the URL (`:1888–1891`), so a
  `#/projects` route would be wiped on load. The router must remove only a fragment that starts with `#bt=`
  and never treat `#bt=…` as a route. Frontend only, with a test.
- **N4 — `colspan` and fixed tables** (found while measuring the mockups). A group row ("Open sessions · 6") that spans more
  columns than are shown makes a fixed-layout table give the leftover width to columns that are not there (68 px at 1,280 px).
  The build should choose the column set in the renderer (`matchMedia`) and set `colspan` from it, rather than hide columns with CSS alone.
- **N5 — WebSocket payloads are complete.** `project` messages carry the full privacy-aware `ProjectView` with `live`
  (`service.rs:1164–1165`, `view()` sets `live`, `:483`). So keyed in-place patches (§4) need no backend change.
- **N6 — the disclaimer.** REQUIREMENTS.md §1: "README, `--help` and the UI footer must say so". The v0.3 proposal moved it
  to Settings → About; v0.4 keeps it as a quiet footer on every page.

## 2. Concepts

**The maintainer waived new A/B mockups at stop 1 (2026-12-03): the v0.3 A and B mockups stand, and C is chosen.** All three v0.3 directions were re-read against v0.3.0:

- **A — attention-first single column.** It becomes *more* attractive now that live state is the default, but it still
  fails inventory work: searching 200 projects, sorting by commit, finding dormant projects with changes.
- **B — three-pane explorer.** Still the best inventory and still fails the 3-second test. With six live states its facet
  panel grows further.
- **C — hybrid command center (recommended).** A's Overview plus B's table, without B's facets, column chooser or permanent
  inspector. v0.3.0 removes C's main weakness: the Overview had a second, "no hooks" shape for most users. Now it
  has one shape, and the degraded cases change only what is in it, not how it is laid out.

### Concept C as revised (screens in `shots/`)

- **Sidebar (216 px; a 56 px rail below 1,200 px, or while the details panel is open below 1,600 px).**
  - Product name, "Jump to… Ctrl K".
  - Overview · Projects (count) · **Waiting for me** (count; shown when live states are available) · Uncommitted (count) · Missing (only when > 0) · Settings.
  - A status block: "Running · scanned 4 min ago", "Sandbox fully enforced" (the reported status, verbatim), the
    **live-source line**, the version and "local only, read-only", and the theme (a Dark/Light/System menu), privacy and scan buttons. **Sign out**
    stays one click away in the status block, and is also in Settings (§16 A2).
- **The live-source line is the one discreet place** for the degraded cases (REQUIREMENTS.md §22.10):
  - registry `recognized` → "Live states from Claude Code · 6 open";
  - `absent`/`unreadable` with hook events → "Live states from hooks only", plus **Why?**;
  - with neither → "Live states unavailable", plus **Why?**.

  "Why?" opens the existing `noOpenSessionsHint` texts, including the narrow-rule "restart ccwm" case, and the optional
  `ccwm hooks print`. Nothing else on the page changes tone; with no live source the Claude column, the "Waiting for me" item and the
  live sections are absent rather than empty (`overview-no-live-dark.png`, `projects-no-live-1280.png`). The empty live
  filter keeps its §22.10 text, because a user who chose that filter asked.
- **Overview** (`overview-dark.png`, `-light`, `-1280`, `-hooks-only-dark`, `-no-live-dark`, `-privacy-dark`):
  - **Waiting for me:** the urgent group first (needs approval, needs your answer: magenta edge), then waiting for input
    (teal edge). One row per project: **name · state label · time only** — no session title: the project's latest recorded
    session may not be the open one, even with one open session (§13.1; B2 would allow it). The row's main action is
    **Details**, which lists the open sessions; Copy resume is secondary, with the second-copy warning (§13.2).
  - **Working** (one line of chips: "kestrel-cli · Working", "wren-dashboard · background task · 3 h") and **Also open**
    ("Session open" chips). No time on plain "Working" (§21.8 gives it none).
  - **Continue where you left off:** six recent projects not already shown above: name, latest session **title** (never
    a prompt; §22), last activity, Git state, Copy resume.
  - **Uncommitted changes:** up to four, plus "Show all N"; projects already shown in the live sections are left out, and a dormant one carries a "dormant" tag next to its
    last activity, so forgotten uncommitted work stands out (§13.14).
  - The footer disclaimer.
- **Projects** (`projects-1280.png`, `-1440-dark`, `-1920`, `-1100`, `-900`, `-hooks-only-1280`, `-no-live-1280`):
  - Search (`/`), the activity segment (All · This week · Inactive · Dormant, which can carry the counts the statistics bar shows
    today), a **Filters** menu (uncommitted, has sessions, missing, hidden, and the three live filters with their counts),
    Sort, Table/Cards; applied filters as removable chips with "Clear filters".
  - Table columns: **Project** (name over the `~/` path) · **Claude** · **Last activity** · **Git** · **Latest session** ·
    actions shown on hover or focus (Copy resume, ⋯). **Sortable headers:** Project, Last activity and Latest session
    (the server's `name`, `activity`, `session` sorts, `aria-sort`); Claude and Git are not sortable (live-first grouping
    covers Claude). The recorded session count is in the Latest session cell's tooltip and the panel, not a column.
    **One row density** (48 px); the v0.3 compact option is dropped until asked for (§13.13).
  - With "Show live sessions first" on, two group rows, "Open sessions · N" and "Everything else · N" (the server's `live_rank` order made visible).
- **Details panel** (`projects-1280-inspector.png`, `-1440-inspector-dark/-light`, `-1920-inspector`, `-1100-inspector`,
  `-1024-inspector`, `projects-privacy-1280.png`). A non-modal `<aside>`; Esc closes it and focus returns to the row. Its sections, in order:
  - **Right now:** label, the per-state counts and the **provenance in words**; the hook approval note only for a hook state.
    Then **one line per open session**, matched by session (`SessionView.live` from the prompt-free sessions read, B1):
    its state and provenance, its title when recorded, and "started 10:42" (`SessionView.started_at`). With B3, "(pid
    12345)" is added outside privacy mode. Never "which terminal": the registry has no TTY. Open sessions not yet in the
    recorded list are counted ("1 open session not recorded yet": `live.sessions` minus the matched ones).
  - **Resume:** the command, Copy, and the "never runs it" note; for a session that is open, the second-copy warning.
  - **Latest session:** title, last activity, recorded count, and **"Show last prompt"**, which reads the prompt only on that click (B1).
  - **Git:** branch, tracking "(local refs; ccwm never fetches)", latest commit, and the Staged/Modified/Untracked lists.
  - **Project:** last change, found from, watching, Copy path, Hide.
- **Cards** (`cards-dark.png`): secondary, without nested boxes. Name and time, path, live line, Git line, session line,
  Copy resume · Details · ⋯ (Details first when a session is open, §13.2); live sessions first, like the table.
- **Command palette** (`palette-dark.png`): navigation and copy only; no free-text command.

## 3. Width budget (your layout rule, measured)

Measured by `shoot.js` in Chromium (Playwright). **Every page: document scroll width = client width, and the table no
wider than its box.** Column widths in px:

| Window | Panel | Project | Claude | Last activity | Git | Latest session | Actions |
|---|---|---|---|---|---|---|---|
| 1,920 | closed | 364 | 240 | 136 | 314 | 528 | 72 |
| 1,920 | open | 326 | 240 | 136 | 552 | — | — (in the panel) |
| 1,440 | closed | 258 | 240 | 136 | 223 | 245 | 72 |
| **1,280** | **closed** | **223** | **240** | **136** | **193** | **150** | **72** |
| 1,280 | open | 201 | 240 | 136 | 197 | — | — (in the panel) |
| 1,100 | closed, or open as an overlay | 219 | 240 | 136 | 189 | 138 | 72 |
| 1,024 | open (overlay) | 230 | 240 | 136 | 241 | — | 72 |
| 900 | closed | 199 | 240 | 136 | 148 | — | 72 |

- **1,280 px, panel closed: every column, no horizontal scroll.** The content is 1,280 − 216 − 48 = 1,016 px.
  - Claude keeps the shipped **15rem**, so "Needs approval · 4 min · 2 open" fits.
  - Last activity is **8.5rem**, so "about 2 days ago" (the §9 wording of an estimated time) fits.
  - The Git cell shows the branch and **"N changed"**, with the per-kind counts in its tooltip and in the panel. Per-kind counts
    appear from 1,600 px. **The branch gives way first; the count never clips.**
- **Panel open, 1,200–1,599 px:** the sidebar folds to a rail; the table drops **Latest session** and the **actions column**
  (both are in the panel); Git takes the rest.
- **Below 1,200 px** the panel overlays the list (85 vw at most); **below 1,100 px** the table drops Latest session (at 1,024 px it would have 94 px).
- **No `min-width`** on the table, `table-layout: fixed`, every body cell ellipsizes; **headers may wrap** (the 2026-12-02
  decision, kept; §16 A5). Long names, paths, branches
  and titles are in the synthetic data (`a-project-with-a-rather-long-descriptive-name`).

## 4. Interaction model (v0.3's, re-verified; changes marked)

- **Stable live updates (P2, frontend only, confirmed possible by N5):**
  - a `Map` of projects keyed by id; each WS `project` payload patches its row or card in place (`replaceWith`);
  - membership changes still come from the debounced refetch, reconciled by key, so unchanged nodes survive with
    focus and hover;
  - **reordering waits while the pointer or focus is in the list**, and a quiet "Order updated · Apply" note appears;
  - the sidebar count and the Overview update at once.
- **Timers:** one 30 s timer, as today (`refreshTimedLabels`), using the shipped `liveLabel` (minutes, then hours).
- **Keyboard:** `/` search; Ctrl/⌘ K palette; ↑/↓ (j/k) rows; Enter opens the panel; `c` copies the resume command; Esc
  closes; `g o` / `g p` / `g u`. Single-letter keys are off while typing; `c`, j/k and Enter act only while focus is in the
  list; and a **"Keyboard shortcuts" switch** (browser preference, Settings and the `?` sheet) turns the single-key ones off
  (WCAG 2.1.4; §16 A6). Ctrl/⌘ K and Esc are not single-character shortcuts. A `?` sheet lists them. Every action is still reachable by pointer and Tab.
- **Copy feedback:** "Copied" for 2 s plus one shared polite `status` region. Today's outcomes are kept: in lists "No command"
  (a resume without one) and "Open details to copy" (clipboard refused); in the panel the command is selected and the label
  reads "Press Ctrl+C" (§16 A4).
- **Copy resume on an open session (§13.2):** the result reads "Copied. This session is open in another terminal; resuming
  starts a second copy." (decided from the sessions read's `live`, no backend change). Where a session is open, Details is the
  row's main action and Copy resume secondary.
- **Truncated text (§13.4):** every ellipsized cell (name, path, branch, title, live label) gets the shipped tooltip popover
  (the activity badge's mechanism), shown on hover **and keyboard focus**, its text also in the cell's accessible name; no
  native `title` for content. The panel always shows the full text.
- **Routing — changed (N3):**
  - hash routes `#/overview`, `#/projects`, `#/projects?live=waiting`;
  - the start-up code removes a fragment only when it starts with `#bt=`;
  - the router ignores `#bt=…`;
  - no search text and no project id in the URL.
- **Preferences** (localStorage, as today): view, theme, privacy; plus sidebar folded, table sort and the shortcuts switch.
  Not stored: search, selection. Filters live in memory, except that a route may carry the page and the live filter
  (`#/projects?live=waiting`), which therefore enters browser history; nothing else does (§16 A7).
- **States:** skeleton rows while loading; one-sentence empty states (the discovery rules behind "How projects are found");
  inline errors with Retry; "Live updates paused — reconnecting…" under the page heading, with the sidebar dot turning amber;
  **while disconnected every live label is muted, stops counting and reads "as of 10:42"** (the time of the last message),
  so nothing stale passes for live (§13.3; this also fixes v0.3.0). **On reconnect the state comes from the server's
  resync** (the refetch the `resync` message triggers), never from resumed local timers; the labels return only then;
  missing = the "Missing" tag + dashed card, Forget in ⋯ and the panel (two-step, as today).
- **Motion:** the working pulse (not for a background task) and a 120 ms panel slide; both off under reduced motion.

## 5. Design system

- **Tokens:** `mockups/tokens.css`. The shipped version replaces the variables in `web/app.css`; the node tests that read
  `--live-*` and the card variables are updated in the same step.
- **Live hues: the shipped v0.3.0 values, exactly.**

  | State | Light | Dark |
  |---|---|---|
  | Approval and answer (magenta) | `#bf3989` | `#f778ba` |
  | Working (purple) | `#8250df` | `#a371f7` |
  | Waiting (teal) | `#0b7285` | `#2bb3c0` |

  The §21.8 hue rules are therefore untouched. **Two of the v0.3 proposal's surfaces failed with these hues**, so the surfaces
  move, not the hues:

  | Surface | Was | Now | Failed | Now |
  |---|---|---|---|---|
  | dark `--sel` | `#1f2a3d` | `#1b2538` | working 4.30 | 4.58 |
  | light `--raised` | `#eef1f5` | `#f3f5f8` | approval 4.45 | 4.62 |
  | light `--sel` | `#e6edfb` | `#f0f4fc` | approval 4.29 | 4.58 |

  **`node contrast.js`: every text and state token is ≥ 4.5:1 on bg, panel, raised, selection and hover in both themes.**
  Primary-button text is 7.24:1 (dark) and 5.72:1 (light). The light selection tint is subtle, so the selected row also
  carries the 3 px accent edge.
- **Everything else as in v0.3:**
  - one accent (focus, selection, primary action); colour only for state;
  - system fonts (no `font-src` in the CSP);
  - type 12/13/14/16/20 px, 12 px floor, sentence case, tabular numbers;
  - 4 px spacing grid; radii by role;
  - 48 px two-line rows in the table (name over path);
  - stroke icons built with `createElementNS`, **drawn for ccwm** (not copied from an icon set). If a set is ever used,
    its licence goes into the third-party list (`about.toml`) first (§13.15).
- **Status language — independent dimensions, never merged:**
  - **Live state:** dot + label, with the provenance in the tooltip and the panel.
  - **Activity recency:** a relative time, "about …" when estimated.
  - **Git:** the branch in mono; "clean" / "N changed" or per-kind counts — **"staged", "modified", "untracked"
    everywhere** (no "new"; §13.5); ↑/↓ for tracking commits, never mixed with file counts; the existing
    "status unavailable" wording and the Git notice.
  - **Sandbox (sidebar, §13.6):** the reported `sandbox.status` and `seccomp` in words, verbatim: fully enforced (neutral,
    shield), partially enforced (amber), not enforced (red), unverified (amber, "unverified"); never a stronger word than
    the report's.
  - **Availability:** the "Missing" and "Hidden" tags.

## 6. UI element → API mapping

Legend: **E** exists and is used today · **F** exists, frontend work only · **B** needs a backend change.

| UI element | Source | |
|---|---|---|
| Sidebar counts: Projects, Uncommitted, Missing | `/stats` `total_projects`, `uncommitted_changes` (+ `uncommitted_unknown` → "—"), `missing` | E |
| "Waiting for me" count | `/stats.live.waiting_for_me` | E |
| Its magenta-when-urgent emphasis | the loaded list: any `live.state` in needs_approval / needs_input | F |
| Activity segment counts (optional) | `/stats` `modified_this_week`, `inactive`, `dormant` | E |
| Status: last scan | `/discovery/status.last_success_at` (also `/service/status.discovery`) | E |
| Status: sandbox | `/service/status.sandbox.status` + `.seccomp`, verbatim in words | F |
| **Live-source line + "Why?"** | `/service/status.registry.state`, `.sandbox.config_dir.rule` (`noOpenSessionsHint`, already shipped), `.hooks.received` | F |
| Live available at all | `registry.state === "recognized"` or `hooks.received > 0` | F |
| Running / disconnected | the WebSocket state | E |
| Version | `/service/status.version` | F |
| Waiting for me / Working / Also open sections | the loaded list's `live` (`state`, `sessions`, the `*_since` fields), or `GET /projects?live=waiting\|working\|open` | E/F |
| Labels, timers, "· N open", tooltip | `live.*` through the shipped `liveLabel` / `liveDescriptor` | E |
| Provenance in words (panel) | `live.provenance` (+ per-session `SessionLive.provenance`) | F |
| Continue where you left off | the loaded list by `sessions.latest.last_activity_at`; title `sessions.latest.title` | F |
| Uncommitted section | the loaded list's `git.dirty`, or `GET /projects?dirty=1` | E |
| Table columns | `ProjectView`: `name`, `display_path`, `live`, `activity.{last_at,last_days_ago,kind}`, `git.{branch,detached,staged,modified,untracked,ahead,behind,dirty,state}`, `sessions.latest.{title,title_source}` | E |
| Sort, search, filters | `GET /projects` `sort`, `order`, `q`, `activity`, `dirty`, `has_sessions`, `include_missing`, `missing_only`, `include_ignored`, `live` | E |
| Live-first group rows | the server order (`indicator.live_first`, the `live_rank` keyset key); the boundary is the first row without `live` | F |
| Keyed in-place patches | WS `project` payload = the full `ProjectView` with `live` (N5) | F |
| Panel: Project, Git, files (≤ 200), commit, remote | `GET /projects/{id}` (`ProjectDetail.git_detail`) | E |
| Panel: Resume (command + warnings) | `GET /projects/{id}/sessions?limit=1` `.resume` | E (prompt read → **B1**) |
| Panel: "Show last prompt" on click only | the same endpoint reads it on every call today | **B1** |
| **Copy resume in any list or Overview row** | today it reads prompts | **B1** |
| Panel: open sessions, each with state, provenance, title, "started …" | `GET /projects/{id}/sessions?limit=…` (prompt-free, B1): `SessionView.{live, title, started_at}`; unmatched = `live.sessions` − matched | F (after B1) |
| Panel: the session's pid | not exposed; §21.10 forbids a pid in any payload | **B3** |
| Attention row: the open session's title | `LatestSessionView` does not say whether it is open | **B2** |
| Second-copy warning on Copy resume | `SessionView.live` of the session the command resumes | F |
| Disconnected: "as of 10:42", muted labels | the WebSocket state + the time of the last message; `resync` → refetch | F |
| Sandbox line in every state | `/service/status.sandbox.{status, seccomp}` | F |
| Command palette | the loaded, privacy-stripped list + static actions | F |
| Theme / privacy / view defaults | `/settings?privacy=1` `config.ui` | E |
| `pr-link`, session history, commit history | not stored | out of scope (§18) |

## 7. Backend change B1 — approved at stop 1 (2026-12-03), default `prompts=0`; not built yet

**B1 — a sessions read without prompt text, opt-in and fail-closed.**

- **The flag:** `GET /projects/{id}/sessions` gains `prompts=0|1`, **default `0`**. Without `prompts=1` the handler skips
  `claude::prompt::{last_prompt, first_prompt}` and the cache write (`service.rs:585–616`), and returns
  `last_prompt.state = "not_requested"` (and `first_prompt` likewise when it applies). An invalid value is a 400, as for `limit`.
- **The callers:** list Copy resume and the panel's open send no flag (or `prompts=0`). "Show last prompt" sends `prompts=1` once,
  for one session. The shipped detail panel is changed in the same commit to ask for `prompts=1`, so v0.3.0's behaviour holds until
  the new panel replaces it.
- **The effect:** no disk read of prompt text except one explicit request (REQUIREMENTS.md §7.3).
- **Tests** (all required by the maintainer or following from them):
  - **canary:** a session file whose prompts hold a canary; no response without `prompts=1` (absent flag, `prompts=0`, either
    with `limit` > 1) contains it, and the `prompts=1` response does;
  - **nothing stored:** with "Store prompt text" on, requests without `prompts=1` leave the cached prompt column unchanged (empty
    before, empty after); `prompts=1` then stores it, as today;
  - **no read:** without `prompts=1` the session file is not opened (a FIFO as the session file: the request returns, no hang;
    a removed file: no "unreadable" state);
  - `prompts=2`, `prompts=yes`: 400; privacy mode: still `hidden`, whatever the flag; `deny_unknown_fields` accepts the new key only.
- **Docs:** ARCHITECTURE.md's REST contract; REQUIREMENTS.md §7.3 and §9; CHANGELOG (an API default change: a client that
  relied on the prompt being read must now ask for it).
- **Its own commit, before stop 3** (step 4 of §9).

*B2 of the v0.3 proposal ("hooks configured" across a restart) is **dropped**: the registry is read before the API
serves (REQUIREMENTS.md §22.7), so there is no restart gap to cover. The name B2 is reused below for a new proposal.*

### B2 — which session is open (proposed at stop 1 by the maintainer; not built)

- **The field:** `ProjectView.sessions.latest.live` — the latest recorded session's `SessionLive` (state, since,
  provenance) when it is open and shown, else `null`; the same rule and type as `SessionView.live` today.
- **The use:** an attention row, a Working chip or a card shows the latest session's title **only when `latest.live` is
  set**, i.e. the titled session is the open one. Otherwise state and time only, as decided.
- **Cost:** one lookup per project view from the presence store's open sessions by id (the store already answers
  `SessionView.live`); no new state, no migration. Privacy: a state, no text (§21.10 holds).
- **Tests:** the title appears only for an open latest session; a second open session that is not the latest leaves it
  `null`; privacy mode keeps the field (it holds no text) and hides the title as today; a session closing republishes the
  project.
- **Spec:** REQUIREMENTS.md §21.8/§22.10 (the field) and §9 (the row rule). Own commit, only after approval.

### B3 — the pid of an open session in the details panel (needs a spec change; not built)

- **The conflict:** your stop 1 note asks for "started 10:42 (pid 12345)". The start time exists
  (`SessionView.started_at`). **The pid does not, and REQUIREMENTS.md §21.10 forbids it**: "its payload is states, counts and
  times only — no path, no pid, no text from sessions" (approved, §14 proposal 3; §22.10 repeats it for the registry).
- **Proposal:** `SessionView.live.pid` on `GET /projects/{id}/sessions` only (never on project lists or the WebSocket),
  **omitted in privacy mode** like paths (`view::Privacy`), with §21.10 amended to say so; the canary test of
  `tests/sessions_api.rs` extended to privacy mode.
- **Alternative (no spec change):** "started 10:42" alone. It tells two open sessions apart in most cases; the pid
  helps only to find the process with `ps`.
- **My recommendation:** the alternative, unless you use the pid; decide before stop 3 (the panel is step 7).

## 8. REQUIREMENTS.md changes this needs (for approval; written at stop 2, before UI code)

- **§9 Header** → the sidebar: name, status (service, discovery, sandbox as reported, live source), privacy, theme,
  settings; **Sign out** in Settings and the sidebar's menu.
- **§9 Summary stats** → sidebar counts, the Overview subtitle (projects, uncommitted, recorded sessions in projects) and
  the activity segment's counts; "—" for uncommitted while unknown, unchanged.
- **§9 Toolbar** → search, the activity segment, a Filters menu (uncommitted, has sessions, show missing, show hidden,
  the live filters with counts), sort, view toggle; scan now in the sidebar; applied filters as chips.
- **§9 Card view (default)** → **table is the default view; cards are secondary** (your decision). The card layout changes:
  no three labeled boxes; the same facts in plain lines, the live line kept under the name, equal heights kept.
- **§9 Table** → the six columns of §2, the 1,280 px rule of §3 (replacing `min-width: 76.5rem`), row actions on
  hover/focus plus the keyboard, "Latest commit" moved to the panel, "Activity" (bucket) folded into Last activity's tooltip,
  pagination at 100 rows kept.
- **§9 Detail panel** → the non-modal details panel, in the section order of §2; the prompt read on click (B1).
- **§9 new:** the Overview page; routing (N3); stable live updates (deferred reordering); keyboard shortcuts and the palette.
- **§9 footer** stays (§1).
- **§21.8 Table** → the Claude column stays 15rem; the label rules are unchanged.
- **§21.8 Filters** → in the Filters menu and the sidebar's "Waiting for me".
- **§22.10** → the empty live filter is unchanged, plus the sidebar's live-source line as the always-visible place.
- **Appendix A** rows for each superseded clause.

## 9. Implementation plan — one commit per reviewable step, on `v0.4-ui`

**Before stop 2**
0. **Re-read (§13.11), before the spec commit:** README.md, ARCHITECTURE.md (UI, REST contract), SECURITY.md,
   docs/user-guide.md, docs/live-sessions.md, docs/how-it-works.md, `tests/ui.rs`, `tests/ui/app.test.js` in full, and the
   README images; findings go into the spec commit.
1. **Spec:** REQUIREMENTS.md (§8 above), ARCHITECTURE.md (UI module notes, routing, keyed rendering), ROADMAP.md
   "v0.4.0", `docs/plans/v0.4.0.md`, and `docs/design/v0.4/` (this PROPOSAL.md and at most six screenshots).
2. **Tokens and primitives** — the variables in `app.css`, the type scale, buttons, live/Git/tag components, the icon builder;
   the node contrast and hue tests moved to the new tokens. No layout change.
3. **App shell** — sidebar, status block (including the live-source line and "Why?"), hash router (N3, tested), Settings in the
   shell, Sign out moved, footer kept.

**→ Review stop 2: design system + app shell.**

4. **B1 — its own commit** (approved, default `prompts=0`; §7). **B2** and **B3**, each its own commit, only if approved.
5. **Keyed rendering** — the id-keyed store, per-row patches from WS payloads, reconciled refetch, deferred reordering; tests
   with a fake socket for focus and scroll preservation.
6. **Projects table** — toolbar, Filters menu, chips, the renderer-chosen column sets (N4), the row keyboard model, the width tests.
7. **Details panel** — replaces the modal; Show last prompt (B1).
8. **Overview.**
9. **Cards** (secondary view, shared row/card model).

**→ Review stop 3: overview, cards, table, details panel.**

10. **Palette and shortcuts.**
11. **Validation and docs:**
    - `cargo test` (incl. `tests/ui.rs`, hygiene grep, CSP), new node tests, `CCWM_REQUIRE_* cargo test`;
    - Playwright on `ccwm-synth` at 0/10/100/500 projects, with every live state through fake registry files, and with the registry absent or
      unreadable, hooks only, privacy on, disconnected (labels muted, "as of"; reconnect takes the resync), and long strings;
    - the width checks of §3 against the real UI, at 1,280 × 800, 1,440 × 900, 1,920 × 1,080, **2,560 × 1,440, 3,440 × 1,440**
      (ultrawide) and the narrow sizes;
    - a keyboard-only script; reduced motion; **WCAG 2.2:** text at 200 % (browser zoom and root font size), focus never
      hidden by the sticky header or the overlay panel (2.4.11, `scroll-padding`), targets ≥ 24 px (2.5.8);
    - **authentication** under the new shell and routes: sign-in with `#bt=` (the fragment removed, the route kept), token
      rotation, sign-out, a 401 → the signed-out state, the WebSocket's 4401;
    - **stability:** the selected row, the open panel and its expanded file lists survive live updates and reorders;
    - **daemon regression:** `scripts/bench.py` (B1 touches the backend), compared with the v0.3.0 figures;
    - frontend timings (first render; a 500-project live patch);
    - README/user-guide screenshots regenerated synthetically, CHANGELOG 0.4.0, version 0.4.0.

**→ Review stop 4: final, with before/after screenshots** (v0.3.0 and v0.4 from the same synthetic environment).

## 10. Security and performance

- **Brief §14 controls, verified at `316a6a4`, all kept** (the redesign touches `web/*`, plus B1–B3 if approved):
  Landlock ✓ · seccomp socket denial ✓ · Unix-socket `SO_PEERCRED` and TCP peer-UID check ✓ · token auth, 24 h rotation
  (`ROTATE_AFTER_SECS`) with a 60 s grace (`ROTATION_GRACE_SECS`) ✓ · Host and Origin validation ✓ · CSP ✓ · WebSocket
  auth, closed with 4401 on expiry or rotation (`http/ws.rs`) ✓ · server-enforced privacy ✓ · trusted-path and permission
  checks ✓ · data retention (`missing_retention_days`, Clear session index, `secure_delete`) ✓ · hardened Git ✓ · loopback
  only ✓. **CSRF protections: not applicable as a separate control.** No cookies; REST uses `Authorization: Bearer`, which
  browsers never attach, and state-changing requests also need an allowed `Origin` (REQUIREMENTS.md §11, line 256).
- **Unchanged and kept in the UI:**
  - the CSP, byte-identical: inline SVG via `createElementNS` and CSSOM placement need no change;
  - no `innerHTML` (grep test); untrusted text via `textContent` only; `<bdi>` for paths;
  - server-side privacy only: the palette, grouping and chips see only the payload sent for the current mode;
    a privacy toggle drops every cache (list map, panel, palette) and refetches;
  - "Copy resume" and the **new** "Copy path" (brief §8; not in v0.3.0) are absent when their field is (`projects-privacy-1280.png`);
  - the sidebar's sandbox and live-source lines carry words only, no paths (the server already strips them in privacy mode).
- **Routing:** no search text or project id in history; the `#bt=` token is still removed before anything else runs.
- **Performance:** no new polling; per-row patches instead of full rebuilds; `loadAll` paging unchanged; the panel fetches on
  open; card pagination only if 500 cards miss the budget (first render < 100 ms, live patch < 8 ms). JS/CSS growth target:
  ≤ +35 % over 1,917 + 238 lines; the embedded size delta is reported at stop 4.

## 10a. Scorecard evidence and acceptance gates (no numeric scores at any stop)

The score comes from the maintainer's separate review. Per category: the evidence so far and what is still weak.

| Category (weight) | Evidence | Remaining weakness |
|---|---|---|
| Visual design (15 %) | one accent, colour only for state, no nested boxes or uppercase labels, equal-care light theme (`overview-light.png`, `projects-1440-inspector-light.png`) | system fonts differ per distribution; only this host's stack seen |
| Information architecture (15 %) | the Overview answers the five questions of brief §5 in order; inventory on its own page; brief §6's Needs Attention / Open Sessions / Git Changes pages are filters of one list | "Uncommitted" and "Missing" are filters some users will expect as pages |
| Hierarchy and readability (15 %) | one emphasised group (Waiting for me); 12 px floor; tabular numbers; titles only where they are known to be right (§13.1) | attention rows without a title are less specific until B2 |
| Intuitiveness (15 %) | live UI absent rather than empty when there is no source; the degraded case said once; filters as chips | shortcuts need discovery (palette, `?`) |
| Workflow efficiency (15 %) | Copy resume ≤ 1 click from Continue and any row; Details first for open sessions; `/`, ↑↓, `c`, Esc | the open session's terminal cannot be named (no TTY in the registry) |
| Interaction quality (10 %) | keyed patches, deferred reordering, focus return, disconnected labels muted | not built: the mockups are static |
| Accessibility and responsiveness (10 %) | contrast script passes every pair; native table and landmarks; reduced motion; no horizontal scroll from 900 to 1,920 px | no screen-reader pass, 200 % zoom or 2,560 px run yet |
| Frontend performance (5 %) | fewer DOM rebuilds per event by design | nothing measured yet |

**Pass/fail gates**, each with its check:

- **Security:** CSP header byte-identical (test of the served header); no `innerHTML`-class sink (`tests/hygiene.rs` grep);
  no external request (Playwright request log: only the page's origin); the §10 controls unchanged (the existing
  `tests/http.rs`, `tests/ipc.rs`, `tests/sandbox.rs` green with `CCWM_REQUIRE_*`).
- **Privacy:** a canary in every synthetic path, title, branch and prompt; with privacy on, none appears in the DOM, the
  accessible names, the clipboard, localStorage or the palette (Playwright + the extended `tests/sessions_api.rs`); B1's
  canary and nothing-stored tests.
- **Existing functionality:** every v0.3.0 action and fact in the inventory of §16 F still reachable (a checklist walked
  at stop 3 and stop 4);
  `cargo test` and the node tests green; `bench.py` without regression.

## 11. Risks and trade-offs

- **Deferred reordering vs. truth:** a row that should move up waits while you use the list. The sidebar count and the
  Overview update at once, and the "Order updated · Apply" note says so.
- **The panel at 1,280 px:** four columns and the rail. That is tighter than today's modal for a quick glance, but the list stays visible.
- **"N changed" below 1,600 px** hides the per-kind counts (tooltip and panel keep them).
- **The spec rewrite of §9** is large. The behaviour rules it holds (privacy, recorded/open wording, quotation titles,
  estimated times, "—" for unknown) are carried over word for word.
- **Tests that pin today's markup** (`tests/ui/app.test.js`: card sections, `.col-*` widths, the table-header test) are rewritten
  in the steps that change them. The README images and the demo GIF are regenerated at stop 4 (you said: after the UI work).

## 12. Stop 1 decisions (maintainer, 2026-12-03)

1. **Concept C as revised:** approved; the re-check against §1–21 of the brief is folded in (§13).
2. **B1:** approved with the default `prompts=0` (opt-in, fail-closed), its own commit before stop 3, with the canary and
   nothing-stored tests (§7).
3. **Table as the default view**, cards secondary: approved.
4. **"Waiting for me"** as the sidebar item and Overview heading: approved.
5. **The live-source line** as the one discreet place, the §22.10 empty-filter text kept: approved.
6. **Latest commit** leaves the table (panel and Sort keep it): approved.
7. **`docs/design/v0.4/`** gets only this PROPOSAL.md and at most six representative screenshots; the mockup code, `shoot.js`,
   `contrast.js` and the other shots stay in `scratch/`.
- **Accepted:** the footer disclaimer on every page; only a `#bt=` fragment is removed at start; rendered columns are chosen
  in code, not CSS. The spec changes (§8) land at stop 2, before UI code.
- **Concepts:** new A/B mockups waived; the v0.3 ones stand.

## 13. Re-check against §1–21 of the brief (maintainer's decisions, 2026-12-03)

Only what §22 did not already settle.

1. **Attention rows show project, state and time only.** Even with one open session, the latest recorded session can be
   another one. Titles appear in the details panel, matched per session. **B2** (§7) proposes a field saying whether the
   latest session is the open one, so a row can show its title only then. Not built.
2. **Details is the main action where a session is open**; Copy resume stays, with "This session is open in another
   terminal; resuming starts a second copy." The panel shows "started 10:42" per open session, never "which terminal" (the
   registry has no TTY). The pid needs **B3** and a §21.10 change (§7).
3. **Disconnected:** live labels muted, not counting, "as of 10:42"; on reconnect the state comes from the server's
   resync, not from resumed local timers.
4. **Accessible tooltips** for truncated text: the shipped popover, on hover and keyboard focus; the panel shows full text.
5. **"untracked"** everywhere; no "new".
6. **Sandbox line** defined for every reported state, verbatim (§5).
7. **Security controls** listed and verified (§10); CSRF not applicable as a separate control.
8. **Scorecard:** evidence and weaknesses per category, **no numeric score at any stop**; gates pass/fail with their
   check (§10a).
9. **Competitive notes** carried forward (§14), not re-fetched.
10. **Reusable components** listed (§15).
11. **Re-read** of README, ARCHITECTURE.md, SECURITY.md, the docs, `tests/ui.rs` and the screenshots: deferred to stop 2,
    **done before the spec commit** (§9 step 0).
12. **Validation additions:** 2,560 × 1,440 and ultrawide; 200 % text, focus not obscured, 24 px targets; authentication
    under the new shell; `bench.py`; selection and panel stable across live updates (§9 step 11).
13. **Table:** sortable headers named; one density; recorded count in tooltip and panel (§2).
14. **Forgotten projects:** a "dormant" tag on the Overview's uncommitted rows, which leave out projects already shown in the live sections (§2).
15. **Icons** drawn for ccwm; a licence entry if a set is ever used (§5).

## 14. Competitive notes (carried from the v0.3 proposal; public READMEs only, not re-fetched for v0.4)

- *project-minder*: Needs Approval / Working / Waiting lanes and a Ctrl+K palette — supports the Overview order and the
  palette; it also runs dev servers, spawns `claude -p` and checks for updates, which ccwm deliberately does not.
- *switchboard*: "opening a session doesn't move it" — the same stability rule as §4's deferred reordering.
- *mission-control*: "needs me" cards float to the top; loopback-only with a Disconnected banner.
- *claude-control*, *claude-session-manager*, *claude-command-center*, *claude-code-dashboard*: terminal control,
  approval keys, cost and token meters — outside ccwm's scope (no execution, no cost dashboard; brief §17), which the
  sidebar's "local only, read-only" line makes explicit.

## 15. Reusable parts of today's `web/app.js`

Kept, moved into the new shell rather than rewritten:

- **Auth:** the `#bt=` sign-in exchange (changed only to strip that fragment alone, N3), token storage and rotation, the
  signed-out state, Sign out.
- **Transport:** the authenticated `fetch` wrapper, `buildQuery`, `loadAll` paging, the WebSocket client with 4401
  handling and `resync`.
- **Live:** `LIVE`/`liveLabel`/`liveDescriptor`/`liveEl`, `timedLabel` (minutes, then hours), `refreshTimedLabels` (the
  30 s timer), `noOpenSessionsHint`.
- **Wording:** the relative-time and estimated-time helpers (`changeTime`, `ESTIMATED_NOTE`), `gitUnavailableReason`,
  `gitNotice`, `uncommittedStat`, `recordedCount`, `foundFrom`, `watchingText`, `stateTags`.
- **Widgets:** path fitting, the `⋯` menu (`moreMenu`, popover + CSSOM placement, `renderPending`), the shared tooltip
  popover, the copy button with its "Press Ctrl+C" fallback, the two-step Forget.
- **Settings:** the form and `changedSettings` (the diff against the saved config).

## 16. Stop 2 step 0: the re-read (2026-12-03)

README, ARCHITECTURE.md, SECURITY.md, every file in `docs/`, `tests/ui.rs` and `tests/ui/app.test.js` were read in full
(by a subagent, its key claims re-checked against the code). The per-file list of passages to rewrite goes into the spec
commit. What changes this proposal:

**A. Corrections (applied above)**
1. **Copy path is new**, not a v0.3.0 action (`app.js` has only the resume copies). It stays (brief §8), marked new.
2. **Sign out:** status block + Settings (§2 said Settings only, §8 both).
3. **Last activity width:** the shipped estimated wordings include "yesterday (estimated)" and "<date> (estimated)"
   (`app.js:456`), which 8.5rem does not hold; v0.2.1 widened `.col-mod` to 11rem for them.
   **Measured:** at 11rem "Latest session" shrinks to 110 px at 1,280 and 98 px at 1,100, too narrow for a title.
   **Recommendation:** keep 8.5rem and put the qualifier on the cell's second line ("yesterday" over a faint "estimated"),
   like the name cell's path line; the wording and the tooltip are unchanged. (An absolute date, `toLocaleDateString`,
   fits on the first line.)
4. **Copy feedback:** today's list outcomes ("No command", "Open details to copy") added.
5. **Headers may wrap** (the 2026-12-02 decision and its test); only body cells ellipsize.
6. **WCAG 2.1.4:** "off while typing" is not enough for single-key shortcuts; a switch, and list keys only with focus in the list.
7. **Routes and history:** the route carries the page and the live filter, nothing else.
8. **`ui.default_view`:** the server default (`config.rs:164`, `config.example.toml`, docs/configuration.md:39) changes to
   `table`; an explicit `default_view = "cards"` and a browser that chose a view keep theirs; CHANGELOG note; three node
   tests pin `cards` as the fallback.
9. **`docs/design/v0.4/` would ship in the release archive** (`git ls-files -- docs` minus `docs/plans`), with every relative
   link checked (`tests/service.rs`).
10. **No DOM test harness exists**: the node tests are pure helpers; jsdom would be a new dependency (ARCHITECTURE.md §4).
11. `tests/ui.rs` runs only `tests/ui/app.test.js`; `tests/http.rs` reads every entry of `web/` as a file (a subdirectory
    panics) and the assets are three `include_str!` files: tokens merge into `app.css`, icons stay in `app.js`.
12. `tests/service.rs` pins `docs/images/demo.gif` and `cards-dark.png`; renaming them at stop 4 updates the test.

**D. v0.3.0 features the proposal did not place** (recommendation in each; nothing is dropped):
1. **Banners:** the monitoring DEGRADED banner, the Git notice and the disconnected banner → one notice slot under the page
   heading, each a one-line summary with its details toggle, as today. The discovery line ("Scanning… N folders checked",
   "No completed scan yet", "N folders could not be read" with its list) → the sidebar status block.
2. **"Active today" and "Unknown":** the segment becomes All · Today · This week · Inactive · Dormant; Unknown and Missing
   only in the Filters menu.
3. **Sorts:** the Sort menu lists all five (Last activity, Last file change, Name, Latest commit, Latest session) with a
   direction toggle, since the "Last change" header that gave file-oldest-first goes away.
4. **Facts leaving the lists:** the last changed file and the file time → Last activity's tooltip and the panel; the latest
   commit subject → the Git cell's tooltip, cards' Git line, and the panel.
5. **Panel fields** carried over in full: the full path as text, Started, duration, Claude Code version, the cwd-changed
   note, the title source label, First prompt for untitled sessions (B1 gates it too), every resume warning and continuation
   note, the remote, the Git "Why" line, Watching only when monitored.
6. **Settings** carried over in full: every field, the plain-language scope, hidden projects with Unhide, the restart note
   and "Nothing changed.", the two-click Clear session index.
7. **Theme** has three values: a menu, not a toggle.
8. **Disconnected muting** without `opacity` (the node test forbids it below 1): `--muted` text at ≥ 4.5:1 and a hollow dot.
9. **Hue rules:** the dirty orange and the activity green stay tokens, so the tested distances (waiting ≥ 30° from green,
   approval ≥ 45° from orange) still hold and are restated in the spec.
10. **B1's `not_requested`** gets its text ("Not read. Show last prompt") in `promptStateText`.
11. **Kept and listed in the spec:** table pagination at 100, privacy hiding list Copy resume, quoted italic titles, `<bdi>`
    and `/`-aligned path truncation, `loadAll`, the 30 s timer, the ⋯ menu keys, deferring a live update while a menu is
    open, two-click Forget and Clear, the `ccwm.session` storage key (docs/two-user-verification.md).

**Also found:** ARCHITECTURE.md:315 (`ui.theme` default) and :549 (the sort list) are stale and get fixed in the spec
commit; docs/user-guide.md:512 links `#turn-it-off`, which no heading produces (unrelated; reported, not fixed unless asked).

## 17. Stop 2 decisions (maintainer, 2026-12-03)

- §16 recommendations 1–10 **approved as recommended**, with two conditions:
  - **Notices (2):** one notice at a time, by severity — **disconnected > degraded > Git**; the others behind its details
    toggle. A notice appearing must not shift the table under the pointer (the slot keeps its height, or the change waits
    like a reorder).
  - **Playwright (8):** the script stays in `scratch/` and is **re-run at every stop** (2, 3 and 4), its results reported.
- Fix docs/user-guide.md:512's `#turn-it-off` anchor in the spec commit.
- Restate the B3 pid question at stop 3.
- Go ahead: the spec commit, then tokens and the app shell.
