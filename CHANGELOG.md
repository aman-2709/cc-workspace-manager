# Changelog

All notable changes are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/),
and versions follow [Semantic Versioning](https://semver.org/).

## [0.4.1] — unreleased

Fixes from a colleague's use of 0.4.0 on a real home, and from the audit that followed (REQUIREMENTS.md §24).
Tested on the same environment as 0.4.0 (Linux x86_64, Ubuntu 24.04, systemd 255, Git 2.43.0, and Git status with
2.26.0, 2.34.1 and 2.40.1) with synthetic data in a real Chromium.

### Fixed
- **A wait's time survives a ccwm restart.** A state's start is now when Claude Code wrote the session file that
  first showed it, not when ccwm read it, and ccwm keeps it: a session waiting for six days no longer shows "Needs
  your answer · 1 min" after a restart. When ccwm cannot be sure (the file changed while ccwm was not running, or
  ccwm reads it for the first time), the page says **"since at least …"**.
- **Long waits read in days** ("· 6 days"), and "since" shows the date when the wait began on another day.
- **Submodules:** a submodule checked out at another commit than the one recorded counts as modified. Git still
  never looks inside a submodule, so nothing of the submodule's own configuration runs.
- **Uncommitted and Missing have their own addresses** (`#/projects?filter=uncommitted`, `?filter=missing`): Back,
  Forward and a reload keep them (also with a search on top), and opening `#/projects` from another page shows every
  project. Search, the activity buttons and
  the Filters menu last for one visit to Projects.
- **The details panel lists every open session**, also one older than the ten newest recorded sessions.
- **The details panel closes when you go to another page** (focus that was in it goes to the page), and Esc in a
  field you are typing in no longer closes it.

### Changed
- **Privacy mode hides more:** branch and upstream names, commit subjects and file names (their counts stay), and
  search no longer matches branches. Project names stay visible.

### API
- `GET /projects/{id}/sessions`: `open=0|1` (default `0`): with `1`, the project's other recorded open sessions
  follow the newest `limit`; another value is a 400.
- Project and session `live` objects: `since_at_least` (present and `true` when a time they report is only a lower
  bound).
- Privacy mode: `git.branch`, `git.upstream`, `git.commit.subject`, `git_detail.head.subject`, `git_detail.files`,
  `activity.path` and each session's `git_branch` are omitted; `git.names_hidden` is `true`.

### Security
- SECURITY.md names GitHub's private vulnerability reporting as the way to report a problem.
- **serde_json 1.0.157** (was 1.0.154), for RUSTSEC-2026-0649, -0650 and -0659 (a `RawValue` read from a map, a
  stack overflow through a crafted `RawValue` key, a non-UTF-8 error message). ccwm parses untyped JSON only from
  its own Unix socket and the signed-in settings request, both from your user after the peer check; Claude Code's
  files and hook input are read into typed records. Not reproduced against ccwm.

### Upgrading and going back
- **Migration 9** adds `registry_states` (when each open process's state began: process, state, times; no path or
  text). 0.4.0 refuses the upgraded database: "database schema version 9 is newer than this ccwm supports (8)",
  exit 12, and systemd does not restart it. To go back, restore a copy of the database from before the upgrade, or
  start with a fresh data directory.
- The first start of 0.4.1 has no stored times yet: open sessions show "since at least <when their file last
  changed>" until their state next changes.

### Not run
- The fresh-account install and the two-user check (install scripts, systemd unit, authentication and sandbox
  unchanged since 0.4.0). The maintainer's check on real data.

## [0.4.0] — 2026-12-06

A redesigned dashboard (REQUIREMENTS.md §23): it opens on an Overview of what needs you and where you left off,
Projects is a table that fits the window, and a project's details open beside the list instead of over it. The
backend changes only where the dashboard needs it: prompts are read only when asked for, and a project says
whether its latest session is the open one. Tested on the same environment as 0.3.0 (Linux x86_64, Ubuntu 24.04,
systemd 255, Git 2.43.0) with synthetic data in a real Chromium; the maintainer checks it on real data.

### Added
- **The Overview** is the start page: **Waiting for me** (needs approval, needs your answer, then waiting for input,
  each with its state and "since HH:MM" beside Details, and the session's title and Copy resume when the latest
  recorded session is the one waiting), **Working** and **Also open** as chips, **Continue where you
  left off** (up to six projects with their latest session's title), **Uncommitted changes** (up to four, "Show all
  N"). The live sections show only while ccwm has live states.
- **A sidebar** with Overview, Projects, Waiting for me, Uncommitted, Missing and Settings and their counts, folding
  to an icon rail (below 1,200 px, or by choice); at its foot what the daemon reports — the connection, the last
  scan, the sandbox in the daemon's own words, where live states come from (with **Why?** when they are degraded),
  the version, in one compact card under Settings. **Scan now**, a **Privacy on/off** switch, a **Dark** switch
  (on: dark, off: light; System is in Settings and the palette) and **Sign out** sit at the right of every page's
  heading (Sign out is in Settings too).
  On a wide screen the Overview has two columns: what needs you and what is working, beside the uncommitted
  changes. The sidebar and the details panel can
  be resized (drag their edge, or ← → on it; double-click resets), remembered in this browser. Each page has its own address
  (`#/overview`, `#/projects`, `#/projects?live=waiting`, `#/settings`): Back, Forward and reload keep it.
- **The details panel**, beside the list (over it on a narrow window): Right now (each open session with its title
  and when it started), Resume (with "resuming starts a second copy" when the session is open), Latest session,
  Git, Project, and Copy path; its name and Close stay at the top while it scrolls. **Show last prompt** reads the
  prompt only when you ask.
- **The command palette** (Ctrl K / ⌘K, or **Jump to…**): pages, filters, a project's details, copying its resume
  command or path; it searches every project whatever the page is filtered to (an exact name first, a short path
  for projects that share a name), groups the results by kind, returns focus on Esc, and sends nothing. **Keyboard shortcuts**: `/`, `g o`,
  `g p`, `g u`, `?`, and in the table ↑ ↓ (j k), Enter and `c`; a switch (Settings, or the `?` list) turns the
  single-key ones off.
- **Open sessions** in the sidebar, below Waiting for me: the projects with at least one open session, and the
  Projects list filtered to them.
- **API:** `GET /projects/{id}/sessions?prompts=0|1` and `sessions.latest.live` on projects (below).

### Changed
- **Projects is a table by default** (`ui.default_view` now defaults to `table`; an explicit `cards` in
  `config.toml`, or a browser that chose cards, keeps them). The table never scrolls sideways: the columns it
  shows depend on the window and on the details panel. Columns: Project (the name over its path), Live session, Last
  activity (an estimated time says "estimated" under it), Git ("clean" or "N changed"; the counts per kind on a
  wide window, where they fit), Latest session. The Live session column is as wide as its longest state; Latest session
  takes the rest. Live states and Git counts are never cut off: they wrap instead. Open sessions come first under "Open sessions · N",
  the rest under "No open session · N". Under a live filter a row leads with the state that matched ("Waiting for
  input · 1 of 2 open", "also 1 working" under it), and the page is headed by the filter (Waiting for me, Open
  sessions, Uncommitted, Missing).
- **The toolbar**: search; All · Today · This week · Inactive · Dormant with their counts (one Activity menu beside the
  details panel, where search stays a field); **Filters** and **Sort** menus; applied filters as removable chips with
  "Clear filters".
- **Cards** are flat: name and last activity, the session's state, the session line, the Git line (the latest
  commit in its tooltip), the path, and Details first while a session is open; the card in the details panel is
  marked. They fill the width up to the details
  panel, in as many columns as fit.
- **Prompts are read only on request.** `GET /projects/{id}/sessions` takes `prompts=0|1`, **default `0`**:
  without `prompts=1` no session file is opened and nothing is cached; `last_prompt` (and `first_prompt`) say
  `not_requested`. Copying a resume command reads no session file any more.
- **Live updates change the page in place**: focus, hover, open menus, the selection and the open panel survive. A
  new order waits while the pointer or keyboard focus is in the list ("Order updated · Apply"). While disconnected,
  live states are muted and read "as of HH:MM"; they come back from the daemon on reconnect.
- **One notice at a time** above the page (disconnected, then monitoring degraded, then the Git notice), in a space
  that keeps its height; "disconnected" shows at once, the others wait while you work in the list.
- Tooltips (times, live states, cut-off text) use one shared tooltip that keyboard focus shows too; text cut with
  "…" can be focused for it.
- **Larger text:** the body is 16 px, nothing is smaller than 13 px.
- **Copy resume** shows only where there is a session to resume; in privacy mode it stays in place, disabled
  (greyed, with a dashed border), and says why. It names the session it resumes (the latest recorded one), copies
  only that one, and a Waiting for me row offers it only when that session is the one waiting; "Copied" names the
  session and, when it is open, warns that resuming starts a second copy. **Details** is filled only where a session waits for you.
- One timestamp format everywhere ("Dec 4, 2026, 2:43 AM"), without seconds.

### API
- `GET /projects/{id}/sessions`: `prompts=0|1` (default `0`); another value is a 400; privacy mode still hides the
  prompts whatever the flag.
- Projects: `sessions.latest.live` — the latest recorded session's state (`state`, `since`, `provenance`) when it
  is open, else `null`; the same in privacy mode; never a session id or pid.

### Security
- **Privacy mode could leak a resume command to the clipboard.** Affected: **0.1.0 to 0.3.0**. After privacy mode was
  turned on, the lists kept their Copy resume buttons until the page had reloaded its projects, and a click on one
  fetched the resume command without asking for the privacy variant: the command, with the session's working folder
  (which privacy mode hides), went to the clipboard. Reproduced on 0.3.0 against a synthetic environment in Chromium:
  a click in the same moment privacy mode turned on, and one 50 ms later, both copied
  `cd -- '<folder>' && claude --resume <id>`. 0.1.0, 0.1.1, 0.2.0, 0.2.1 and 0.2.2 have the same code (from their
  source; not run). Fixed in 0.4.0: the copy refuses in privacy mode whatever a button looks like, the lists update
  at once, and Copy resume is disabled with the reason in privacy mode; the same steps on 0.4.0 copy nothing. Only
  the clipboard of the person at the screen was affected; nothing left the machine.

### Fixed
- The sign-in opened the WebSocket twice; the browser's icon request got a 404; screen-reader text in the table
  widened the page where the table scrolled.

### Upgrading and going back
- **No database change.** 0.3.0 opens a database that 0.4.0 has used.
- A browser that has never chosen a view now gets the table (the new default).
- Scripts that read prompts from `GET /projects/{id}/sessions` must add `prompts=1`.

### Not run
- The fresh-account install and the two-user check (install scripts, systemd unit, authentication, peer checks
  and sandbox unchanged since 0.3.0). Screen readers were not run; the accessibility checks are what a browser can
  verify (`docs/design/v0.4/`, ARCHITECTURE.md §17). CI, the release workflow and the maintainer's check on real
  data ran before the release (this list said otherwise in the 0.4.0 archive, written before them).

## [0.3.0] — 2026-12-02

The live session indicator reads Claude Code's own session registry first (REQUIREMENTS.md §22): it needs no
setup, and hooks become an optional fallback. Tested on the same environment as 0.2.2 (Linux x86_64, Ubuntu
24.04, kernel 7.0, systemd 255, Git 2.43.0); the registry's format was verified with Claude Code 2.1.332 on the
maintainer's machine with a structure-only inspector (unchanged in 2.1.334), and the tests use synthetic registry
files and fake Claude Code processes. **Verified on 2.1.335** on the maintainer's machine, without hooks: an
approval turns to Working at once, Needs your answer, Esc, a ccwm restart restoring every state, "· 2 open",
suspend and resume.

### Added
- **Live session states without hooks.** Each running Claude Code process keeps
  `<config folder>/sessions/<pid>.json` with its current state; ccwm watches that folder (100 ms of quiet, at
  most 500 ms while it keeps changing; also read every 5 s) and shows each state as Claude Code reports it.
  After a ccwm restart every open session shows its state at once. Only an allowlist of fields is read (pid,
  session id, working folder, start times, kind, entry point, status, what it waits for); names, paths and
  identifiers are skipped undecoded, other entries of the folder are never opened, and a file counts only when
  its process runs, is yours, is Claude Code and is the process that wrote it (the start time it records must
  match; a file left by a crash or naming a reused pid shows nothing). ([docs/live-sessions.md](docs/live-sessions.md))
- **Two new states:** **Needs your answer** (magenta, with minutes, in "Waiting for me": Claude asked you
  something) and **Working (background task)** (purple, steady, in "Working": the turn ended, a background task
  still runs), with how long it has run: "· N min", from the first hour "· N h".
- **Hours after the first hour** on "Needs approval" and "Needs your answer" too ("Needs approval · 2 h"; was
  "· 120 min"). With several open sessions the tooltip also says when the state began.
- **Where a state comes from**, in its tooltip: "Reported by Claude Code" (the registry), "From Claude Code
  hooks", "From the session file", or "The process runs; its state is not known". The API's `live` objects
  carry it as `provenance`, with the new counts `needs_input` and `working_background` and, on projects,
  `working_background_since`.
- **`ccwm status`** has a registry line (recognized / absent / unreadable, files accepted and refused by reason,
  values this ccwm does not know, other entries) and a "claude config folder" line (which read rule applies);
  the hooks line is now "hooks (fallback)", and with no hook event it says hooks are optional and, by the
  registry's state, where live state comes from (`ccwm doctor` the same; it no longer calls the indicator
  opt-in). `/api/v1/service/status` has a `registry` object.
- **`ccwm doctor`** reports the registry and the config folder's read rule (a warning, with `ccwm restart` as the
  fix, when the sessions folder was created again after the start).
- **`ccwm doctor --cross-check`** (opt-in): runs your own `claude agents --json` once, from the command line
  and outside the daemon's sandbox (10 s, 4 MiB), and compares it with what the daemon read; it prints counts and
  the names of the fields that differ per pid, never a folder, a name or a session id. Whether
  `claude agents --json`: verified on 2.1.334: writes nothing under the config directory.
- When the "Open" filter shows nothing, the page says why: no open session ("No open Claude Code sessions."), or
  the registry is absent or unreadable (with the restart hint where it applies), and names the hooks as optional.

### Changed
- **The registry wins over hooks** for a process that has a registry file; hooks (and the session-file facts)
  apply only to processes without one. Without either, a running Claude Code process shows "Session open".
  Nothing times out.
- **Open sessions are tracked per Claude Code process** (database migration 8): a second terminal on the same
  session is a record of its own ("· 2 open"), each ends only its own, and an event of another session from the
  same process moves the process to it. "· N open" counts processes. Only processes known from hooks are kept
  in the database; the registry is read again at start.
- **Limits by kind:** 256 interactive and, apart from them, 64 non-interactive Claude Code processes (was 256
  sessions of either kind), so a fan-out of `claude -p` runs never keeps an interactive session out; the
  overflow is counted by kind in `ccwm status` and `ccwm doctor`.
- **Claude Code's config folder outside the discovery roots** (a `CLAUDE_CONFIG_DIR` elsewhere, or other
  roots) is no longer readable in full: the daemon reads only its `projects` and `sessions` folders when both
  exist at start ("narrow"), the whole folder otherwise ("broad"); under the default home root nothing changes
  ("covered"). A `sessions` folder deleted and created again while ccwm runs is then unreadable until a restart (Claude Code keeps the folder when no session runs: verified on 2.1.335),
  and `ccwm status`, `ccwm doctor` and the dashboard say so.
- **Session files rewritten in place are read again from the start** (database migration 7): each checkpoint
  keeps a hash of the bytes before its offset, and a file replaced or truncated during a read is read again.
- The live session docs moved to [docs/live-sessions.md](docs/live-sessions.md) (`docs/session-hooks.md` points
  there). The release archive no longer ships `docs/plans/` (development plans).

### Fixed
- **Table headers no longer run into each other** ("Latest commit" over "Latest session" in a window about
  1,400 px wide): a header longer than its column wraps onto a second line, and below about 1,220 px the table
  scrolls sideways instead of squeezing its columns until not even one word of a header fits.
- **Long live labels no longer run out of their place**: in the table's Claude column ("Needs your answer ·
  59 min · 2 open" ran into the Path column) and on the narrowest cards a long label ends in "…"; the tooltip
  holds the whole state.

### Known limits
- A Claude Code in another PID namespace (a container) is not found; a registry file from one is stopped only by
  the user, process-name and start-time checks.
- A start time recorded without `procStart` is checked against the wall clock (2 s margin; counted in
  `ccwm doctor`): a clock step forward of more than 2 s after a session started would refuse that session.
- In the default "covered" case the daemon can read everything in Claude Code's config folder, credentials
  included; what keeps it there is that the daemon cannot send anything anywhere (SECURITY.md).
- Sessions known from hooks only keep the limits of 0.2 (an approval is not reported, nor one inside a
  subagent).

### Upgrading and going back
- **The database schema changes** (migrations 7 and 8: a hash in each session checkpoint; open sessions kept
  per Claude Code process). A 0.2.x ccwm started on a database that 0.3.0 has opened **refuses to start**:
  it exits with status 1 and `database schema version 8 is newer than this ccwm supports (6); refusing to
  open it`, and changes nothing in the database (verified with a 0.2.2 build). As a systemd service it is
  restarted until the start limit (10 starts in 10 minutes) and then shows as `failed` in
  `ccwm status` and `systemctl --user status ccwm`. To go back to 0.2.x, restore a copy of
  `~/.local/share/ccwm/ccwm.db` taken before the upgrade, or move that file away and let 0.2.x start with a
  fresh database (projects are found again; hidden projects and settings in `config.toml` are kept).
- **A future downgrade fails once.** From 0.3.0 on, ccwm exits with code **12** when its database comes from a
  newer ccwm, and the systemd unit lists 12 in `RestartPreventExitStatus=` next to 10 and 11, so the service is
  not restarted over and over. `scripts/install.sh` writes the new unit; after upgrading another way, run
  `ccwm service install`.

### Not run
- CI on the last steps, a release build, the release workflow, and the check on the maintainer's machine with a
  real Claude Code (the step 0 sequence against ccwm, and a suspend and resume) — the maintainer's steps. The
  real `claude` was not run by the tests: `claude agents --json` (the cross-check) and Claude Code's handling of
  an empty `sessions` folder were not traced.

## [0.2.2] — 2026-11-29

Fixes found testing 0.2.1 on a second machine with an older Git (Ubuntu 22.04, Git 2.34.1), where every
project said "status disabled, Git too old to harden". Tested on the same environment as 0.2.1 (Linux
x86_64, Ubuntu 24.04, kernel 7.0, systemd 255, Git 2.43.0); the Git tests also ran against upstream Git
2.26.0, 2.34.1 and 2.40.1 built from source. Ubuntu 22.04's own Git package was not run.

### Added
- **Git status with Git 2.26 to 2.40 ("safe mode").** Without Git 2.41's `--attr-source`, ccwm now runs Git
  status where neutralizing filter drivers is enough: in every repository whose own configuration (local or
  worktree scope, or a file either includes) defines no `filter.*` key, with every filter driver of your
  global configuration neutralized and all other hardening as before. It is not run where a repository
  defines filters of its own (e.g. `git lfs install --local`), or where an attributes file Git would read
  (`.git/info/attributes`, the top-level `.gitattributes`, any tracked `.gitattributes`) is 100 MiB or
  larger or not a regular file, the known trigger of CVE-2022-23521 in unpatched Git. Proven with the whole
  Git test suite, security acceptance test 4 included, against Git 2.26.0, 2.34.1 and 2.40.1 (CI runs it
  against 2.34.1). The residual risks are in [SECURITY.md](SECURITY.md); keep your distribution's Git
  updated. Git older than 2.26: status stays disabled (`git.allow_unhardened_status` still opts in).
- `scripts/build-old-git.sh <version> <prefix>` builds one of the pinned older Git versions (checksum
  verified) for `CCWM_TEST_GIT=<path> cargo test --test git`.
- `/stats` reports `uncommitted_unknown`: present projects whose uncommitted changes are not known.
- `scripts/install.sh` and `scripts/uninstall.sh` answer `-h`/`--help` with what they do, their options, where
  the binary is looked for and where your data is kept. An unknown option prints the usage on stderr and exits
  with status 2 (`install.sh` never takes it for the path of a binary). `install.sh` without a binary says to run
  it from the unpacked release folder or pass the path.

### Changed
- **The old-Git limitation is said once**: a notice at the top of the dashboard names the Git version and the
  mode (details behind a toggle), and `ccwm doctor` says "safe mode"; `ccwm status` shows the mode
  (`status: hardened`, `safe mode`, `disabled`, `UNHARDENED`). Cards say only "status unavailable" where status
  did not run; the detail panel says why for that project.
- **"with uncommitted changes" never shows a misleading 0**: while the status of any project is unknown (not
  run, Git missing, not checked yet) it shows "—", with a tooltip saying for how many projects (and "at least
  N" when some are known).
- **Downloads, Desktop and the other XDG user folders are never projects themselves**: a `CLAUDE.md` saved into
  `~/Downloads` is a download, not a project. Only the folder itself: repositories and project folders inside
  it are found as before. The names come from `~/.config/user-dirs.dirs` (renamed or localized folders), read
  at start, with the English names as the fallback. Sessions started in such a folder are counted as
  `user_folder`.
- **A project that can no longer be a project is dropped**: at the first scan after a start, a registered
  project whose folder is a user folder itself, or lies in or below an exclusion added since it was found, is
  removed from ccwm's index like **Forget** (nothing on disk changes; the log names it once, by folder name). So
  the `~/Downloads` project of an older version disappears after the update, and a new exclusion removes the
  projects below it after the restart it needs.
- **Partial clones on a Git that ignores `GIT_NO_LAZY_FETCH`** (upstream before 2.45.0, except the May 2024
  maintenance releases 2.39.4, 2.40.2, 2.41.1, 2.42.2, 2.43.4 and 2.44.1) show "status unavailable": ccwm runs
  neither `git status` nor `git log` there, because either would make Git start a `git fetch` (which the
  transport blocks stopped, but which is a program outside the allowlist). Whether Git honors the variable is
  probed once at start, offline and inside the sandbox (distribution builds such as Ubuntu 24.04's 2.43.0 carry
  the fix under their old version number); `ccwm doctor` says "partial clones: status unavailable on this Git",
  and `/service/status` reports `git.honors_no_lazy_fetch`. Security acceptance test 5 now passes with no
  exception against the system Git 2.43.0 and upstream 2.26.0, 2.34.1 and 2.40.1.
- **Dark mode is the default**: a browser that has not chosen a theme gets dark (`ui.theme` now defaults to
  `dark`), and the page is dark from its first paint. **Theme** in the header (Dark, Light, System) switches
  it and is remembered. A browser that already saved its preferences (any view or theme choice) keeps them,
  "System" included; a `ui.theme` set in `config.toml` still applies.
- `-c core.fsmonitor=` (empty) instead of `-c core.fsmonitor=false`: Git before 2.36 took `false` as a hook
  path and ran a program named `false` (harmless, but a program outside the allowlist; seen with `strace` on
  2.34.1).

- **`~/.local/state/ccwm` is no longer created**: nothing was ever written there. It is still created when
  `$XDG_RUNTIME_DIR` is unset (the runtime files then go to `~/.local/state/ccwm/run`), and `--purge` still
  removes one left by an older version. The daemon's sandbox no longer grants write access to it.
- **`--purge` lists exactly the folders it found** before asking (and says so when there is nothing to delete);
  the plain uninstall names only the folders it keeps.

### Fixed
- The `include.path`/`includeIf` acceptance test never exercised the `includeIf` driver (an `info/attributes`
  rule outranked it, and no file used it); it now has a control of its own.

## [0.2.1] — 2026-11-28

A clearer card, plain wording for hiding projects, and a release archive whose documentation links work.
Tested on the same environment as 0.2.0 (Linux x86_64, Ubuntu 24.04, kernel 7.0, systemd 255, Git 2.43.0).

### Changed
- **Cards are grouped into three labeled sections** on a subtle background: **Files** (when the project last
  changed, and the file), **Git** (branch · status, then the latest commit's subject; "Not a Git repository"
  otherwise), **Claude** (the latest session's title and when, then the number of sessions; "No Claude Code
  sessions yet" otherwise). Every section has room for two lines, so neighbouring cards line up, and all cards
  keep the same height. The live session state keeps its own line under the name, only while a session is
  open.
- **An estimated time says so in words**: "about 2 days ago" (or "yesterday (estimated)"), with the tooltip
  "Estimated from file times — not seen live", instead of a bare "≈". Cards, table and detail panel alike.
- **Fewer tags on cards**: the "marker", "session", "polled" and "partly watched" tags are gone from cards.
  The detail panel says the same in plain words: "Found from: CLAUDE.md and Claude Code sessions",
  "Watching: partly — some folders are checked at each scan" (with the reason when there is one), and whether
  the project is hidden. A card keeps a "Missing" or "Hidden" tag.
- **Card footer**: **Copy resume** (when there is a session to resume and privacy mode is off), **Details**,
  and a **⋯** menu with **Hide** / **Unhide**, or **Forget** for a missing project. The table's actions use the
  same menu. The menu works from the keyboard (Enter, Space or ↓ opens it; ↑/↓, Home, End move; Escape or Tab
  closes it and returns to its button) and is not clipped by a card or the table. A live update waits while a
  menu is open, so it does not close under the pointer.
- **Activity means last activity**: the badge (Today, Recent, Inactive, Dormant), the default sort, the activity
  filter and the counts at the top use the newer of the latest meaningful file change and the latest Claude
  Code session (from its session file; not hook events); a project without sessions uses its file time. The
  sort is now "Last activity, newest first", with "Last file change, newest first" as its own option (API:
  `sort=activity` is the last activity, the new `sort=file` the file change alone; the table's "Last change"
  column sorts by the file change it shows). "changed today" is now "active today". The badge is underlined and
  has a two-line tooltip ("Last activity: 3 h ago", "Files: about 2 days ago · Claude: 3 h ago") on hover and on
  keyboard focus, read by screen readers as the badge's description. The card's Files section keeps the file
  time.
- **Session counts say "recorded"**: "24 recorded sessions" on cards and table rows (tooltip: the Claude Code
  conversations whose transcripts are on disk, which Claude Code deletes after 30 days without activity by
  default, `cleanupPeriodDays`), "Sessions recorded" in the detail panel, "45 recorded sessions in projects" in the
  header. The count read like "open sessions"; it includes open ones, so it does not say "past" either. The live
  line stays the only sign of an open session.
- **Several open sessions show their number**: "Working · 2 open", "Needs approval · 3 min · 2 open", "2 sessions
  open" while their state is unknown (one session: no count), on cards and in the table, whose Claude column is wider (15rem) to hold it. The minute counter keeps
  the count.
- **"Ignore" is now "Hide"**, "Un-ignore" is "Unhide", and "Show ignored" is **Show hidden**, in the page,
  Settings ("Hidden projects") and the documentation. Same behaviour. The API (`/projects/{id}/ignore`,
  `include_ignored`, `ignored`) and `config.toml` keep their names.
- The README's screenshots and demo show the new cards (synthetic data).

### Fixed
- **The release archive ships the documentation**: every file of `docs/` that Git tracks (images included),
  plus `CONTRIBUTING.md`, `REQUIREMENTS.md` and `ARCHITECTURE.md`, so every link of the README (and of the
  other documents) resolves inside the extracted archive (a test follows them). An untracked file in `docs/`
  never ships; a tracked symbolic link or an unusual file name there stops the packaging.
- **Forget** in the detail panel now closes the panel (it compared the project with its id and never matched).

## [0.2.0] — 2026-11-28

The session activity indicator. Tested on the same environment as 0.1.1 (Linux x86_64, Ubuntu 24.04, kernel
7.0, systemd 255, Git 2.43.0) with Claude Code 2.1.332; the interactive behaviour of Claude Code it relies on was
checked on the maintainer's machine (REQUIREMENTS.md §21.12, O11).

### Added
- **Which projects have an open Claude Code session, and what it is doing** — opt-in, from Claude Code hooks
  you add to your Claude Code settings ([docs/session-hooks.md](docs/session-hooks.md)). Cards and table rows
  show a dot and a label: **Needs approval** (magenta; from the first minute "Needs approval · N min"),
  **Working** (purple; the dot pulses, except with reduced motion), **Waiting for input** (teal), **Session
  open** (a gray ring: state unknown, after a ccwm restart). Every colour has at least 4.5:1 contrast in both
  themes, and the label is always there. On cards the state has its own line under the project name. Several
  sessions in one project: the most urgent state, with the counts in the tooltip. The table has a "Claude"
  column, the detail panel lists the open sessions and the latest session's state. Three
  toolbar filters with counts: **Waiting for me**, **Working**, **Open**. Changes appear live. Privacy mode
  keeps the indicator (states, counts and times only).
- **Projects with an open session come first** (on by default): needs approval, then working, then waiting,
  then open; within each group, and after them, the chosen sort. Settings → "Show live sessions first"
  (`[indicator] live_first`) turns it off at once. The order also holds across `GET /api/v1/projects` pages.
- **`ccwm hooks print`** prints the hooks to add: one per event, each a guarded command
  (`command -v '<ccwm>' >/dev/null 2>&1 && '<ccwm>' hook <Event> >/dev/null; exit 0`) that does nothing when
  ccwm is missing, discards anything a foreign binary at that path would print, and never fails a Claude Code
  hook. It warns when the binary is not `~/.local/bin/ccwm`, or when that is a symbolic link (the hooks then
  name its target). ccwm never reads or edits Claude Code's settings.
- **`ccwm hook <Event>`**, run by those hooks: reads the event's JSON (at most 16 MiB; the prompt, Claude's reply
  and the tool fields are skipped unread), sends the event name, session id, working folder and prompt id over
  ccwm's Unix socket within 100 ms, never prints on stdout, always exits 0, and ends after 1 s whatever it waits
  for.
- **`ccwm hooks events [--follow]`**: the last 256 hook events the daemon received — time, event, session id,
  what the daemon did with it — for checking the hooks (in memory only). `--follow` waits for the daemon through
  a restart.
- **Turn ends Claude Code reports to no hook** — Esc during a reply, "No" or Esc in a permission dialog, Esc
  while an approved tool runs — are taken from the session file: the session shows "Waiting for input" about
  2 seconds later. Only structural fields of those records are read, never their text.
- **Settings → "Show non-interactive sessions"** (`[indicator] show_noninteractive`, off by default, applies at
  once): `claude -p` runs and SDK hosts that start Claude Code non-interactively are tracked but hidden unless
  it is on.
- **`ccwm status`** has a "hooks" line (open sessions by state, hidden ones, those in no project, events
  received, stale and refused events, facts from session files); **`ccwm doctor`** an informational line;
  `/api/v1/service/status` a `hooks` object; `/api/v1/stats` the filter counts; `GET /api/v1/projects` a `live`
  field and a `live=waiting|working|open` filter; session items a `live` field.

### Changed
- The daemon decides which Claude Code process an event comes from itself (the nearest Claude Code process
  above the hook, at most 8 levels, of your user; `CLAUDE_PID` must name the same one) and closes a session when
  that process exits (checked every 5 s). Only that process ends the session: resuming the same session in a
  second terminal and leaving the first does not close it. One process holds one session: when `/clear` or
  `/resume` starts the next one, the previous one closes even if its end event was lost. An event whose
  `ccwm hook` process was already gone when the daemon handled it is refused as `client_gone`. Open sessions
  survive a ccwm restart as "Session open" while their process runs (database migration 6); a reboot or "Clear
  session index" forgets them.
- Unix-socket requests may be up to 32 KiB (was 4 KiB), and the CLI reads responses up to 256 KiB (was 64 KiB).
- The socket's trace log names the request type only (it printed the whole request).
- `ccwm` (every command, `ccwm hook` included) looks up the passwd entry only when `$HOME` does not qualify, and
  the user's private group only when a directory on the runtime path is group-writable: no NSS, LDAP or sssd
  round trip on a normal setup.

### Known limits (documented in docs/session-hooks.md)
- After you approve a tool, "Needs approval" stays until the tool finishes; inside a subagent, until the whole
  subagent finishes.
- A Stop hook of your own that keeps Claude working leaves the session "Waiting for input" until the continued
  turn ends.
- Hidden non-interactive sessions count toward the limit of 256 open sessions.

### Not run
- A release build of 0.2.0, CI, the release workflow, and the fresh-account install (the maintainer's steps,
  docs/release-checklist.md). The real `claude` was run only in the maintainer-approved O11 checks; the tests
  use a fake one.

## [0.1.1] — 2026-11-26

A maintenance release: no new features. Tested on the same environment as 0.1.0 (Linux x86_64, Ubuntu
24.04, kernel 7.0, systemd 255, Git 2.43.0).

### Changed
- **Session titles are shown as quotations.** On cards and in table rows the latest session's title is
  now in quotation marks and italics, and its tooltip (and the text for screen readers) says "Session
  title". The title is text Claude Code recorded: one worded like a status ("Resuming the session…") could
  be read as the state of the project.
- **The systemd unit has a memory limit**: `MemoryMax=2G` with `MemorySwapMax=0`, for the daemon and its
  `git` and `claude` children together. ccwm normally needs 20–30 MiB; at the limit the kernel kills the
  largest process. A `git` or `claude` child killed that way fails like any failed command and the daemon
  goes on (`OOMPolicy=continue`); a killed daemon is started again, and after 10 starts in 10 minutes the
  service stays `failed` (`StartLimitIntervalSec=10min`, `StartLimitBurst=10`) instead of restarting for
  ever. `MemorySwapMax=0` is part of it because, with swap, `MemoryMax=` alone only moves the excess to
  swap. Run `scripts/install.sh` (or `ccwm service install`) to get the new unit; change the limit with a
  drop-in (`systemctl --user edit ccwm`, see docs/service.md).
- **Ignore rules are limited across projects too**: 20,000 rules for all projects together, next to the
  limits per file and per project. Beyond it ignore files are skipped and counted, as before
  (`ccwm status`). The limit goes to the **most recently active projects**: when the rules do not fit
  all, the least recently active projects are the ones without, whatever order they were found in, and
  a project that becomes active again gets its rules back soon after (when the next project is walked,
  added or removed, or a session file changes; at the latest at the next scan). A project that is
  without its rules for that reason is still **scanned with all of them**, compiled for that scan alone
  and dropped, one project at a time: its "last change" is a real one, also for a project without
  watches. Changes ccwm sees live in it are judged with the rules it keeps. `ccwm status` names such
  projects ("ignore rules limited").
- **Compiled ignore rules are kept and reused.** The rules of a `.gitignore` are compiled again only
  when the file changed (its device, inode, size, modification time or change time), or when it had
  changed less than 2 s before it was read. Before, every scan of a project without watches compiled all
  its rules again.
- **A `.gitignore` in a new directory applies at once.** When a directory with ignore files appears in a
  watched project (a checkout, a move), the project is walked again and the new rules apply to what
  happens in it; before, only after the project's next full walk.
- **The Settings page refuses more.** A discovery root that is `/` or a folder containing your home
  folder, and your home folder itself as the session directory, can no longer be saved from the browser
  (symlinks are resolved first). Edit `config.toml` if you really want such a root.

### Fixed
- A WebSocket client that stopped reading could keep its session, and the check of its token, blocked
  for as long as it liked; and one event could still be sent after a sign-out was signalled. A
  revocation now comes first, and a client that does not take a message within 5 s is disconnected.
- The truncation of the write-ahead log after session data is deleted could fail silently when a reader
  was using the log. The result is now checked, logged, and the truncation repeated after the next
  write until it succeeds.
- With more than 100,000 session files, the sessions beyond that number were removed from the index as
  if their files were gone. A listing that was cut off no longer removes anything from the folders it
  cut off; folders it listed completely still lose the sessions whose files are gone. The state is
  logged once (not at every session change) and shown in `ccwm status`.
- Directories created in or moved into a watched project could take the daemon's memory past 2 GiB:
  each was walked on a thread of its own with room to compile a project's worth of ignore rules (24
  directories of 4,900 expensive rules: 2.1–2.5 GiB). Such walks now compile no rules (peak 99–108 MiB
  in the same case).
- Two full walks of one project at once could let all projects together hold more ignore rules than the
  limit, and a project enrolled during a walk could be forgotten while its rules were still in use. One
  walk per project at a time now, and projects are forgotten only when a list read after the walk says
  they left.
- While another program held a read transaction on ccwm's database, every write waited 5 s for the WAL
  truncation it still owed. Retries no longer wait, the warning is logged once, and a truncation owed when
  ccwm stopped is done at the next start.
- A shutdown could start one more reconciliation, which re-indexed the sessions right after "Clear
  session index" (and made an acceptance test fail now and then).
- The settings error for a path no longer claims that `.` is refused (it is accepted: `/a/./b` is `/a/b`).

### Tests
- Purge with ccwm's directories inside the home folder next to other applications' data; purge refused
  while a daemon holds the lock; canaries for privacy fields that no test could fail on; every directive
  of the unit pinned; `same_file_system` in both walks; the symlink-swap race now requires that a swap
  raced; redaction before truncation; the release archive (`package-release.sh`, `sha256sum -c`, install
  from the extracted archive).
- In CI, the pseudo-terminal paste test, the JavaScript tests and the `systemd-analyze` check fail instead
  of skipping when their tool is missing, and the Landlock assertions that depend on the kernel's ABI are
  required (`CCWM_REQUIRE_LANDLOCK_ABI`).
- Every test that writes a script and runs it at once lets a child shell write it (no more "text file
  busy").

### Known limitations
- Ignore rules that need a regular expression cost 17–20 KiB each. With 20,000 of them, the most the
  limits allow, and two more projects that lack their rules, ccwm holds 434 MiB (a glibc build) or
  381–392 MiB with a 480–492 MiB peak (the release binary), flat over repeated scans; each scan that
  walks the two projects compiles their rules again (1.3–1.8 s each). An ignore file that changes is
  compiled again next to the rules it replaces (docs/benchmarks.md). The unit's memory limit (2G) is far
  above that and will be lowered.
- The limit across projects goes to the most recently active projects, so a tree of projects with huge
  ignore files and recent file times can take it from older projects until those are active again. In a
  project without its rules, a change to a file they would ignore counts as activity when ccwm sees it
  live.
- The limits count rule lines, whatever a rule costs; the rules of a repository above several projects are
  counted (and compiled) once per project.
- The rule cache trusts a file's device, inode, size, modification time and change time. On a file system
  without a change time of its own (FAT), a `.gitignore` rewritten to the same size with its modification
  time restored keeps its old rules until it changes again or ccwm restarts.
- The memory limit needs the cgroup memory controller for your user manager (present on Ubuntu 24.04).
- Not run: CI on this version, the release workflow, a fresh-account install from the archive.
- Everything listed under 0.1.0 still applies, except "the ignore-file limits apply per project, not
  across projects".

## [0.1.0] — 2026-11-25

The first release. CC Workspace Manager (`ccwm`) is an independent, unofficial project, not affiliated
with or endorsed by Anthropic. Tested on Linux x86_64 only: Ubuntu 24.04, kernel 7.0, systemd 255,
Git 2.43.0.

### Discovery and tracking
- Finds projects from Claude Code sessions (the first recorded working directory, resolved to its Git
  work tree or `CLAUDE.md`) and from `CLAUDE.md` markers. A full marker walk runs on the first launch,
  then only the development roots ("Scan entire home" restores full walks). Nested projects follow the
  Git-root rule. Session-only "containers" never swallow the projects below them.
- Live activity from one inotify instance with non-recursive watches and a watch budget (25 % of
  `max_user_watches`, breadth first). Unwatched folders are checked at each reconciliation. Gitignored
  files and `.git/` never count as activity. Calendar-day buckets. Ignore files are read within limits
  (256 KiB per file; 1 MiB and 5,000 rules per project); a file over a limit is skipped and reported.
- Projects persist while their folder exists. Missing projects are kept for 30 days, can be forgotten, and
  are revived with their id when the folder returns. Moves keep the id.
- Hardened, allowlisted Git: branch, upstream, ahead/behind, staged/modified/untracked, latest commit.
  Repository-defined helpers are neutralised, every transport is blocked (including the lazy fetch of
  partial clones), and filter drivers are disabled. A filter driver whose name cannot be passed back to
  Git exactly (not valid UTF-8, `=`, control characters) turns worktree status off for that repository.
- Incremental, allowlist-only session parsing: titles, times, cwds, continuations. The last prompt is
  read on demand, redacted and never stored unless you opt in. Resume commands
  (`cd -- '<cwd>' && claude --resume <id>`) are offered for copying only, and none is generated for
  terminal-unsafe paths.

### Dashboard
- Card and table views, search, sort, filters (activity, missing only, uncommitted changes, has
  sessions), a detail panel, live WebSocket updates, dark/light/system themes, a privacy mode enforced by
  the server, and a Settings page.

### Security
- Loopback only. Host/Origin checks, strict CSP (no inline code, no workers). Single-use 30 s sign-in
  links over a peer-verified Unix socket, then hashed, rotating browser session tokens. Request heads and
  bodies have 10 s each to arrive.
- **TCP peer-UID check** on every connection, before a byte is read: one exact `sock_diag` netlink
  lookup, with a `/proc/net/tcp` fallback, chosen by a self-test at startup.
- **Landlock** self-sandbox: read-only on your projects, writes only in ccwm's directories, TCP connect
  denied, bind limited to the port, abstract sockets and signals scoped.
- **Seccomp socket filter** after the listeners are bound: no new socket and no socket pair of any
  kind, and no `io_uring`, on every thread and in children. The peer check's netlink socket is opened
  before the filter and reused. This closes UDP and path-based Unix sockets (stream and datagram), which
  Landlock leaves open.
- The daemon probes its own confinement (thread reads, a write outside its directories, an outbound
  connect, socket creation) and reports only what is verified (`ccwm status`, `ccwm doctor`,
  `/api/v1/service/status`). A probe that is not denied withdraws the claim; a probe that fails for an
  unexpected reason marks the protection `unverified`, neither claimed nor withdrawn.
- `cargo-deny` bans HTTP/TLS/DNS client crates. gitleaks runs in CI.

### CLI and service
- `ccwm serve | open | status | scan | start | stop | restart | doctor | service install | service
  uninstall [--purge] | auth revoke-all`.
- A systemd user unit with dedicated exit codes (10: port in use, 11: already running) that systemd does
  not restart on. `scripts/install.sh` and `scripts/uninstall.sh` are idempotent, need no root, and keep
  your data unless you pass `--purge`.
- A session-index rebuild on upgrade when the parsing rules change (parser version).
- Commands end quietly when their output pipe is closed (`ccwm status | head`).

### Release engineering
- GitHub Actions CI (fmt, clippy, tests with the runner's sandbox capabilities reported, cargo-deny,
  gitleaks over the full history; actions pinned to commit SHAs). A tag-triggered release workflow
  builds a static `x86_64-unknown-linux-musl` binary with bundled SQLite and embedded assets, plus
  `THIRD_PARTY_LICENSES` (cargo-about) and `SHA256SUMS`, as a draft release.

### Fixed before the release (pre-release security review, docs/reviews/v0.1.0-security-review.md)
These never shipped; they are listed because the review is part of the repository.
- **High:** a Git filter driver with a name that is not valid UTF-8 escaped the neutralisation and ran
  during `git status`. Such names now disable worktree status (fail closed).
- **Medium:** a datagram socket pair got around the seccomp filter (`socketpair()` is now denied, and
  `socket()` has no exception left); many large `.gitignore` files could exhaust memory (now limited per
  file and per project); the "impostor on the port" residual risk was understated (rewritten in
  SECURITY.md; `worker-src 'none'` added; `Clear-Site-Data` evaluated and not used).
- **Low:** credentials left in scp-like remote URLs and with a `/` in the password; a symlinked XDG
  directory inside a project made ccwm watch its own database; privacy mode showed read-rule paths in the
  sandbox notes; no timeout for request bodies; `.gitignore` rules taken from a `.git` above the discovery
  root. POSIX ACLs in the directory trust check are documented as a limitation, not checked.
- Also: the table view uses the full window width, the "too large to walk" note says "partly watched",
  and security test 5 lost its network-namespace variant (it cannot start the daemon without weakening
  the ownership checks; `strace` tracing and the seccomp filter cover it).

### Known limitations
- Linux x86_64 only, and only the environments above were tested. Not yet run: the release workflow, a
  fresh-account install from the archive, and the two-user check. The tests use a stand-in for
  `claude`; under the seccomp filter the real binary was checked by hand with Claude Code 2.1.332 only
  (`ccwm doctor` reports its check ok). If another version needs a socket for `--version`, `ccwm doctor`
  reports the check as failed.
- The ignore-file limits apply per project, not across projects. The directory trust check does not read
  POSIX ACLs. State that another local user's process leaves in the browser for the dashboard's origin
  while ccwm is not running persists until you clear that site data (see SECURITY.md).
- Roots, exclusions, depth, file-system, budget, port and session-directory changes need a restart.
- Subagent session files are not read. Gitignore evaluation approximates Git (no global
  `core.excludesFile`). Redaction is best effort.
- See [SECURITY.md](SECURITY.md) for the residual risks.
