# Live sessions

ccwm shows, per project, whether a Claude Code session is open there and what it is doing:

| Dot | Label | Meaning |
|---|---|---|
| magenta, steady | **Needs approval** (from the first minute: **Needs approval · N min**, from the first hour: **· N h**, from two days: **· N days**) | Claude waits for you to approve a tool use or a network request |
| magenta, steady | **Needs your answer** (from the first minute: **Needs your answer · N min**, from the first hour: **· N h**, from two days: **· N days**) | Claude asked you something and waits for your answer |
| purple, pulsing | **Working** | Claude is working on a turn |
| purple, steady | **Working (background task)** (from the first minute: **· N min**, from the first hour: **· N h**, from two days: **· N days**) | the turn has ended, a background task it started still runs (a dev server can, for hours) |
| teal, steady | **Waiting for input** | the session is open; Claude waits for your next prompt |
| hollow gray ring | **Session open** | the session's process runs, what it is doing is not known |

A label too long for its place (the table's "Live session" column, a narrow card) wraps to a second line; the
tooltip always holds the whole state. The label is text; the dot only repeats it (its colour and pulse carry no extra meaning, and the pulse stops
when your system asks for reduced motion). Every colour has at least 4.5:1 contrast in both themes, and the
magenta is kept well apart from the orange of uncommitted changes. On cards the state has a line of its own
under the project name. With several sessions in one project the most urgent state is shown with the number of
open sessions ("Working · 2 open"; "2 sessions open" while their state is unknown), and the tooltip counts them
("2 open sessions: 1 needs approval, 1 working"). The tooltip also says where the state comes from (below). The
toolbar's **Filters** menu has three live filters, each with its count: **Waiting for me** (needs approval, needs
your answer, or waiting for input), **Working** (with or without a background task), **Open** (any state). Under one of these filters, a row leads with the state that matched ("Waiting for input · 1 of 2 open") and gives
the other open sessions after it ("also 1 working"). The
table has a "Live session" column; the details panel lists the open sessions, each with its title (when recorded),
when it started and where its state comes from, and says when the session its resume command resumes is open. While ccwm has no live states (the
sidebar's foot says "Live states unavailable"), the Live session column and these filters are not shown.

**On the Overview** the projects that wait for you come first: needs approval, needs your answer, then waiting
for input, each with when it began ("since 16:00", or "since Dec 2, 5:32 PM" when that was another day); the working and other open sessions follow as chips.

**Disconnected.** While the page has lost its connection to the daemon, every state is muted, stops counting
and reads "as of HH:MM" (the time of the last update): it is not live. After the page reconnects, the states come
from the daemon again.

**Live sessions first** (on by default): projects with an open session come first — needs approval or your
answer, then working, then waiting, then open — and within each group, and after them, your chosen sort
applies. The table heads them "Open sessions · N" and the others "No open session · N". A new order waits while
the pointer or keyboard focus is in the list ("Order updated · Apply"). Settings → "Show live sessions first" (`[indicator] live_first`) turns it off; it applies at once.

## Where the state comes from

**Claude Code's session registry, first.** Each running Claude Code process keeps a small file,
`<Claude Code's config folder>/sessions/<pid>.json`, with its current state, and rewrites it at every change
(verified with Claude Code 2.1.332; the format ccwm reads is unchanged in 2.1.334; the live states checked on 2.1.335). ccwm reads these files: there is **nothing to turn on**, and no setting of
yours is read or changed. A change shows within about a tenth of a second (ccwm waits for 100 ms of quiet, and
never more than 500 ms while the files keep changing); after a ccwm restart every open session shows its state
at once.

**When a state began** ("Needs your answer · 6 days", "since Dec 2, 5:32 PM") is the time Claude Code wrote the
file that first showed it, not the moment ccwm read it. ccwm keeps that time, so a restart of ccwm does not start
the clock again. When it cannot be sure — the file was rewritten while ccwm was not running, or ccwm reads the
file for the first time (just started, a fresh install, or after "Clear session index") — the time is the file's
last change and the page says **"since at least …"**: the wait is at least that long. A state that comes only
from hooks still shows "Session open" after a restart, until its next event.

**Claude Code hooks, as a fallback** — optional, see [Hooks](#hooks-optional). They matter only for a session
without a registry file (a Claude Code that writes none, or a file ccwm refused).

**The session file**, for what neither reports (an interrupted turn: see
[below](#when-claude-code-reports-nothing-the-session-file)).

The tooltip names the source of each state: **Reported by Claude Code** (the registry), **From Claude Code
hooks**, **From the session file**, or **The process runs; its state is not known**.

What ccwm reads of a registry file: the process id, the session id, the working folder, the start time, whether
the session is interactive, and the state. Everything else in the file — names, paths, identifiers — is skipped
without being read into memory. Before a file counts, ccwm checks that its process runs, is yours, is Claude
Code, and is the process that wrote the file (its start time matches): a file left behind by a crash, or one
whose process id was reused, shows nothing. Files of the folder that are not `<pid>.json`, or that are not
regular files owned by you, are never opened. A state value ccwm does not know shows "Session open" and is
counted in `ccwm status` — never guessed.

### When the sessions folder is outside your discovery roots

ccwm's sandbox lets the daemon read only what it needs (SECURITY.md). With the default root (your home folder)
Claude Code's config folder is inside a root already. If it is not (`CLAUDE_CONFIG_DIR` elsewhere, or other
roots), ccwm reads only its `projects` and `sessions` folders — as they were when ccwm started. If the `sessions`
folder is deleted and created again while ccwm runs, ccwm cannot read the new one until it restarts: `ccwm status`
and `ccwm doctor` then say **"unreadable — restart ccwm"**, and the "Open" filter's empty page says so too. If
the folder did not exist at ccwm's start, ccwm reads the whole config folder and finds `sessions` when it
appears. `ccwm status` shows which rule applies ("claude config folder: covered / narrow / broad").

## Know about

- **One process, one session.** A Claude Code process holds one session at a time (`/clear`, `/resume` and
  `--continue` switch it). Resume a session in a second terminal while the first runs, and each process is
  counted and ends on its own ("· 2 open").
- **Non-interactive sessions** (`claude -p`, and SDK hosts such as editor extensions) are tracked but hidden.
  Settings → "Show non-interactive sessions" (`[indicator] show_noninteractive`) shows them; it applies at
  once. Background sessions (`claude --bg`) are shown. ccwm tracks at most 256 interactive and, apart from them,
  64 non-interactive processes, so a fan-out of `claude -p` runs never keeps an interactive session out; past a
  limit a process is not tracked, and `ccwm status` counts it.
- **Never activity:** a session's state does not change a project's "last change", the activity, name, commit
  or session sort, or its watches, and it never registers a project (the session file does). Only the "live
  sessions first" grouping follows it, and it can be turned off. A session in a folder that is no project is
  counted in `ccwm status` but shows nowhere.
- **No timeouts:** a state stays until Claude Code changes it or the process exits (checked every 5 s).
- **Not found:** a Claude Code in a container (another PID namespace) or started under another name.
- **A reboot** ends every Claude Code process, and so every open session.
- **Privacy mode** keeps the indicator: it holds states, counts and times only — no path, process id or text.

## Hooks (optional)

Hooks are Claude Code's way to run a command at each event. ccwm offers them as a fallback for sessions the
registry does not cover. With a Claude Code that keeps the registry you do not need them.

### Turn them on

```bash
ccwm hooks print
```

prints a `{"hooks": {…}}` object. Merge it into one of:

- `~/.claude/settings.json` — every project;
- a project's `.claude/settings.local.json` — that project only (not committed).

If the file has no `hooks` yet, add the object's `hooks` key as it is; otherwise add each event's entry to the
event's list. Claude Code merges hooks across settings files, and an identical handler defined twice runs once.
In an interactive session the hooks start after you accept the folder's trust dialog. ccwm never reads or
edits a Claude Code settings file.

Each hook runs this command (one per event, `<ccwm>` being the binary's absolute path):

```sh
command -v '<ccwm>' >/dev/null 2>&1 && '<ccwm>' hook <Event> >/dev/null; exit 0
```

It is safe when ccwm is missing or broken: a missing ccwm is not called, `>/dev/null` discards whatever an
older or foreign binary at that path might print, and `exit 0` ends the hook with status 0 whatever happened.
(Claude Code adds a `SessionStart` or `UserPromptSubmit` hook's stdout to the conversation and reads status 2
as "block": `ccwm hook` never prints on stdout and always exits 0.) Its stderr stays visible in
`claude --debug hooks`. If `ccwm` is on Claude Code's `PATH` you can use
`command -v ccwm >/dev/null 2>&1 && ccwm hook <Event> >/dev/null; exit 0` instead. `ccwm hooks print` warns
when the running binary is not `~/.local/bin/ccwm`, and when `~/.local/bin/ccwm` is a symbolic link: the hooks
then name the link's target, and after an upgrade that moves the link, run `ccwm hooks print` again (a hook
whose path no longer exists does nothing, silently). `scripts/install.sh` copies the binary, so this does not
arise with it.

### What `ccwm hook` does

Claude Code runs it with the event's JSON on stdin. It reads at most 16 MiB, keeps only the event name, the
session id, the working folder, the prompt id, `SessionStart`'s source and `Notification`'s type — the
prompt, Claude's reply and every tool field are skipped without being read into memory — and sends one
message over ccwm's Unix socket, waiting at most **100 ms** for the answer. A 1 s watchdog ends it whatever it
waits for. It never retries, opens no file, and does nothing when the daemon is not running. Cost: one process
start and one socket round trip per event (about 3–4 ms measured), including after every tool call
(`PostToolUse`, `PostToolBatch`). It looks up nothing in the user and group databases (no NSS, no LDAP or
sssd round trip) as long as `$HOME` is yours and the runtime directory has no group-writable parent.

The daemon checks where the message comes from: it walks up from the sending process to the nearest process of
your user that is Claude Code (`claude`, Claude Code's own process titles, or its versioned binary), at most 8
levels, and the `CLAUDE_PID` Claude Code sets must name the same process. Events from elsewhere are refused.
Hook events attach to that process. When the registry has a file for it, the registry's state wins (a
disagreement is counted for `ccwm hooks events`).

### What hooks alone miss

For a session ccwm knows only from hooks, these limits of Claude Code's hook events apply (the registry closes
all of them):

- **An approval is not reported.** After you approve a tool, the state stays "Needs approval" until the tool
  finishes — the minutes keep counting. The tooltip says so.
- **An approval inside a subagent** shows "Needs approval" until the whole subagent finishes.
- **A Stop hook of your own that keeps Claude working** (one that exits 2 or answers `{"decision":"block"}`)
  leaves the session "Waiting for input" while Claude carries on, until the continued turn ends or your next
  prompt. (Reasoned from Claude Code's documented hook behaviour; not run.)
- **A lost event** (the 100 ms ran out) leaves the last known state until the session's next event.
- **After a ccwm restart** a session shows "Session open" until its next event.
- **No hooks run** under `claude --bare`, `--safe-mode`, `--restricted`, with `disableAllHooks` or a managed
  `allowManagedHooksOnly`, or before the trust dialog is accepted. A shell whose runtime directory differs from
  the daemon's reaches no daemon. With ccwm uninstalled the hooks do nothing until you remove them.

### When Claude Code reports nothing: the session file

Claude Code runs **no hook** when you interrupt a turn — Esc during a reply, "No" or Esc in a permission
dialog, Esc while an approved tool runs. It writes each of these into the session file, and ccwm (which
already reads the session files for its session index) takes them from there: a session known from hooks then
shows "Waiting for input", about 2 seconds later. ccwm reads only a few structural fields of those records,
never their text, and uses a record only for the turn it belongs to. (The registry reports these too.)

## Check it

```bash
ccwm status                  # "open sessions: …", "registry: recognized, …", "hooks (fallback): …"
ccwm doctor                  # the registry line and the config folder's read rule
ccwm doctor --cross-check    # compare with `claude agents --json` (below)
ccwm hooks events --follow   # every hook event as it arrives: time, event, session id, what the daemon did
```

`ccwm status`'s registry line says what the last read found: `recognized` with the files read, accepted and
refused by reason (`gone`, `reused`, `not_claude`, `malformed`, …), values this ccwm does not know, and other
entries of the folder (never opened); `absent` (no sessions folder yet — Claude Code creates it when a session
starts); or `unreadable`.

`ccwm doctor --cross-check` runs your own `claude agents --json` once — from the command line, with your
rights, outside the daemon's sandbox; 10 s at most — and compares it with what the daemon read: it prints how
many sessions agree, and for each process id the names of the fields that differ (`sessionId`, `status`,
`waitingFor`), never a folder, a name or a session id. A session that changes state while the check runs is
set aside, not counted as a difference. `claude agents --json` was verified on 2.1.334: writes nothing under the config directory (it only
reads the session files).

`ccwm hooks events` keeps the last 256 hook events in the daemon's memory (not on disk). A refused event says
why: `no_claude_ancestor` (not run by Claude Code, or Claude Code under another name), `pid_mismatch`
(`CLAUDE_PID` names another process), `malformed`, `limit`, `client_gone` (the `ccwm hook` process had already
exited when the daemon handled its event, so its ancestry could not be checked). `--follow` waits for the daemon
through a restart and says so. `claude --debug hooks` shows the line `ccwm hook` writes to stderr when something
fails.

## Turn it off

The registry needs nothing on your side, and there is no switch for it: ccwm reads it whenever it exists. To
stop the hooks, remove their entries from the settings file. ccwm stores no more than the open sessions known
from hooks — process, session id and working folder, deleted when they close; what the registry says is kept in
memory only.
