# How ccwm works

A plain-language tour for users and new contributors. It is not the specification:
[REQUIREMENTS.md](../REQUIREMENTS.md) is, and [ARCHITECTURE.md](../ARCHITECTURE.md) has the depth (module map,
[data flow](../ARCHITECTURE.md#3-data-flow), [sandbox policy](../ARCHITECTURE.md#9-sandbox-landlock-policy),
[the indicator's state machine](../ARCHITECTURE.md#state-machine)).

## The big picture

ccwm is one daemon (`ccwm serve`) that runs as your user. It reads your project folders, Claude Code's session
files and Claude Code's session registry (plus the optional hooks), keeps an index in SQLite, and serves a
dashboard to your browser on `127.0.0.1`. The `ccwm` commands talk to it over a Unix socket.

```mermaid
flowchart LR
  subgraph sources["Sources (read only)"]
    PF["Project folders<br/>files, .gitignore, CLAUDE.md, Git"]
    SF["Claude Code session files<br/>one .jsonl per session, in ~/.claude/projects"]
    RF["Claude Code's session registry<br/>one file per running session, in ~/.claude/sessions"]
  end
  CC["Claude Code<br/>(your sessions)"] -->|"writes"| RF
  CC -.->|"runs the hooks you added (optional)"| HOOK["ccwm hook &lt;Event&gt;"]

  subgraph sandbox["Sandbox: ccwm serve"]
    WG["File watcher (inotify)<br/>+ hardened git"]
    SP["Session parser"]
    RR["Registry reader<br/>(checks each process in /proc)"]
    HR["Open sessions<br/>(registry first, hooks as fallback)"]
    DB[("SQLite index")]
    WEB["HTTP + WebSocket<br/>127.0.0.1:8765"]
    SOCK["Unix socket"]
  end

  PF --> WG
  SF --> SP
  WG --> DB
  SP --> DB
  RF --> RR
  RR -->|"the state Claude Code reports"| HR
  SP -->|"interrupted / turn ended"| HR
  HR -->|"open sessions"| DB
  HOOK -->|"hook.event"| SOCK
  SOCK --> HR
  DB --> WEB
  HR -->|"state changes"| WEB
  WEB <-->|"pages, API, live updates"| BR["Browser dashboard"]
  CLI["ccwm open / status / scan …"] <--> SOCK
```

Everything inside the box runs confined: Landlock lets the daemon read your projects and Claude Code's
session folder but write only its own directories, and lets it accept TCP connections on its port but open
none; a seccomp filter forbids new sockets once it is listening. Its `git` children inherit both. `ccwm hook`
and the other commands run outside, as you, like any command you type.

## A session, step by step

What happens when you start `claude` in a project. Claude Code keeps its state in its registry, and ccwm reads
it:

```mermaid
sequenceDiagram
  actor You
  participant CC as Claude Code
  participant R as ~/.claude/sessions/4242.json
  participant D as ccwm daemon
  participant B as Browser

  You->>CC: start claude in ~/dev/app (trusted folder)
  CC->>R: write the file: pid, session id, cwd, status idle
  R-->>D: inotify: the folder changed
  Note over D: 100 ms of quiet (at most 500 ms), then read the changed files<br/>is pid 4242 alive, yours, Claude Code, and the process that wrote it?
  D->>D: open the process in memory: Waiting for input
  D->>D: start resolving the cwd to a project (in the background)
  D->>B: WebSocket: project changed (batched for 200 ms)
  B->>D: fetch the listing again
  Note over B: live sessions first: the card moves to the top<br/>(once the pointer and focus leave the list)

  You->>CC: send a prompt
  CC->>R: status busy
  D->>B: Working
  CC->>R: status waiting, waitingFor "permission prompt"
  D->>B: Needs approval
  You->>CC: approve
  CC->>R: status busy
  D->>B: Working
  CC->>R: status idle
  D->>B: Waiting for input
  You->>CC: /exit
  CC->>R: remove the file
  D->>B: (no dot)
```

A file Claude Code leaves behind after a crash shows nothing: its process is gone. Details and limits:
[live-sessions.md](live-sessions.md).

### With the optional hooks

For a session without a registry file, ccwm's hooks (if you added them to your Claude Code settings) report
events instead:

```mermaid
sequenceDiagram
  actor You
  participant CC as Claude Code
  participant H as ccwm hook
  participant D as ccwm daemon
  participant B as Browser

  You->>CC: start claude in ~/dev/app
  CC->>H: SessionStart hook (event JSON on stdin)
  Note over H: reads only the event name, session id, cwd,<br/>prompt id, source and notification type, never your prompt
  H->>D: hook.event over the Unix socket (100 ms budget)
  Note over D: same Linux user? (SO_PEERCRED)<br/>walk up /proc to the nearest claude process,<br/>which must match CLAUDE_PID
  D->>D: open the session in memory: Waiting for input
  D->>D: start resolving the cwd to a project (in the background)
  D-->>H: accepted
  H-->>CC: exit 0, nothing on stdout
  D->>B: WebSocket: project changed (batched for 200 ms)
  B->>D: fetch the listing again
  Note over B: live sessions first: the card moves to the top<br/>(once the pointer and focus leave the list)

  You->>CC: send a prompt
  CC->>H: UserPromptSubmit
  H->>D: hook.event
  D->>B: Working
  CC->>H: Notification (permission_prompt, ~6 s after the dialog)
  H->>D: hook.event
  D->>B: Needs approval
  You->>CC: approve, and the tool runs to the end
  CC->>H: PostToolUse
  H->>D: hook.event
  D->>B: Working
  CC->>H: Stop (Claude finished)
  H->>D: hook.event
  D->>B: Waiting for input

  You->>CC: Esc during the next reply
  Note over CC,H: no hook runs for an interrupt
  CC->>D: an interruption record lands in the session file (inotify)
  Note over D: about 2 s later the session parser reads its<br/>structural fields (never the text), for the current turn only
  D->>B: Waiting for input
```

Each hook is a guarded one-liner (`command -v '<ccwm>' … && '<ccwm>' hook <Event> >/dev/null; exit 0`), so
it does nothing when ccwm is missing, never prints, and never fails or blocks Claude Code. Details and limits:
[live-sessions.md](live-sessions.md#hooks-optional).

## The states of a session

From the registry, the state is what Claude Code reports, read as it is written:

| Registry `status` | State |
|---|---|
| `busy` | Working |
| `shell` (a background task runs after the turn) | Working (background task) |
| `idle` | Waiting for input |
| `waiting` + `permission prompt` | Needs approval |
| `waiting` + `input needed` | Needs your answer |
| a value ccwm does not know | Session open |

Per process, the registry's state wins; without a registry file the hook state below applies; without either,
"Session open" (the process runs). The tooltip names the source.

From hook events alone, ccwm follows this state machine:

```mermaid
stateDiagram-v2
  state "Open session" as Open {
    state "Waiting for input" as Waiting
    state "Working" as Working
    state "Needs approval" as NeedsApproval
    state "Session open (unknown)" as Unknown

    [*] --> Waiting: SessionStart
    [*] --> Unknown: ccwm restarted
    Waiting --> Working: prompt
    Unknown --> Working: prompt or tool event
    Working --> NeedsApproval: permission prompt
    Waiting --> NeedsApproval: permission prompt
    Unknown --> NeedsApproval: permission prompt
    NeedsApproval --> Working: tool event or prompt
    Working --> Waiting: turn ends
    NeedsApproval --> Waiting: turn ends
    Unknown --> Waiting: turn ends
  }
  [*] --> Open
  Open --> [*]: SessionEnd, or the claude process exits
```

| Label | Events |
|---|---|
| prompt | `UserPromptSubmit` |
| permission prompt | `Notification` with `permission_prompt` (about 6 s after the dialog appears) |
| tool event | `PostToolUse`, `PostToolUseFailure`, `PostToolBatch` |
| turn ends | `Stop`, `StopFailure`, `Notification` with `idle_prompt`, or an interrupt or turn end recorded in the session file |
| ccwm restarted | a session whose process is still alive is restored without its state; a first `SessionStart` with source `compact` also opens it here |

The rules behind the arrows:

- **Any event opens** a session ccwm does not know yet (for example, hooks added mid-session): it starts in
  the state that event leads to. `SessionEnd` never opens one.
- **A tool event while waiting changes nothing**: a turn that ended stays ended until the next prompt.
- **An event from an older turn** (its prompt id differs from the current one) changes nothing.
- **Unknown** means the process is alive but the activity is not known: after a ccwm restart, until the
  session's next event. ccwm never guesses a state or uses timeouts.
- **Closed** means not tracked, no dot: `SessionEnd` from the session's own process, or its process is gone
  (checked at each event and every 5 s).
- **Claude Code reports no approval.** After you approve, the state stays "Needs approval" until the tool
  finishes, and the minutes keep counting.

## What ccwm reads

- **Your project folders:** directory entries and file times (inotify), `.gitignore` files, and `CLAUDE.md`
  (its SHA-256 recognises a moved project). Git state comes from allowlisted, hardened `git` commands that run
  no repository-defined helpers and contact no remote. A submodule counts as modified when it is checked out at
  another commit than the one recorded; Git never looks inside it (nothing of the submodule's own runs).
- **Claude Code's session files:** an allowlist of fields, such as the session id, working folder,
  timestamps, AI title, Git branch, Claude Code version, and the structural markers of an interrupt or a turn's
  end. Files are read incrementally. Tool results, Claude's replies and attachments are never read. The last
  prompt is read only when you open a project's details (copying a resume command reads none), and it is
  redacted.
- **Claude Code's session registry:** of each `<pid>.json`, the pid, session id, working folder, start times,
  kind, entry point, status and what it waits for. Names, paths and identifiers in the file are skipped
  unread; other entries of the folder are never opened.
- **Hook events** (optional): the event name, session id, working folder, prompt id, `SessionStart`'s source
  and the notification type. The prompt, Claude's reply and every tool field are skipped unread by `ccwm hook`.
- **`/proc`** (`status`, `stat`, `cmdline`) of a registered process, and of a hook's parent processes, to
  check that it is your Claude Code process.

## What ccwm stores

One SQLite file, `~/.local/share/ccwm/ccwm.db` (mode 0600): an **index**, not copies of your work. Projects and
their latest activity (with recent file events: 200 per project by default), Git summaries, session summaries (ids, times, AI titles), the open sessions known
from hooks (session id, process identity, first working folder; deleted when the session closes), hashed
browser tokens. The current *state* of a session lives only in memory, and so do what the registry says and the
last 256 hook events.
The full list, and how to delete each: [data-retention.md](data-retention.md).

## What ccwm never does

- **Writes to your projects** or to Claude Code's directory, or edits Claude Code's settings. You add the
  optional hooks yourself.
- **Uses the network** beyond loopback. No telemetry, no update check. Git never fetches.
- **Stores prompt text**, unless you turn on Settings → "Store prompt text" (off by default).
- **Runs your resume command** or controls Claude Code: it never answers a dialog, sends input or signals a
  process.
- **Serves another Linux user**: every TCP and socket connection's peer user is checked first.

## How updates reach the browser

The browser signs in with a single-use link from `ccwm open` and opens one WebSocket, authenticated with its
token. When something changes (a file, a Git status, a session, a session's state), the daemon collects changes for
200 ms, then sends one message per changed project to every open dashboard; in privacy mode, the server has
already removed paths, branch names, commit subjects, file names, titles and prompts. The page updates that project where it is shown at once, then fetches
the listing again, so the order (including "live sessions first") always comes from the server. A new order waits
while the pointer or keyboard focus is in the list, so nothing moves under you: "Order updated · Apply" offers it,
and it applies once the pointer and focus leave. A dashboard that falls behind gets `resync` and reloads. While
the WebSocket is disconnected, live states are muted and read "as of HH:MM"; after it reconnects they come from
the server again, never from the page's own clock.
