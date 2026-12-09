# User guide

This guide takes you from download to everyday use. Each step has commands to copy and the output to expect.
For the details behind a step, follow the links to the reference docs. For what happens under the hood,
see [How it works](how-it-works.md).

CC Workspace Manager (`ccwm`) is an independent, unofficial project, not affiliated with or endorsed by
Anthropic.

1. [Requirements](#1-requirements)
2. [Install](#2-install)
3. [Try it once without a service](#3-try-it-once-without-a-service)
4. [Run it as a user service](#4-run-it-as-a-user-service)
5. [Open the dashboard and sign in](#5-open-the-dashboard-and-sign-in)
6. [Live sessions](#6-live-sessions)
7. [Everyday use](#7-everyday-use)
8. [Update to a new version](#8-update-to-a-new-version)
9. [Uninstall](#9-uninstall)
10. [Troubleshooting](#10-troubleshooting)

## 1. Requirements

| | Needed for | Without it |
|---|---|---|
| **Linux x86_64** | everything | the release binary does not run (macOS, Windows and ARM are not supported yet) |
| **Claude Code** | the sessions ccwm reads (`~/.claude/projects`), the resume command, the live indicator | projects come only from `CLAUDE.md` files; resume commands carry a "`claude` not found" warning |
| **Git 2.41 or newer** (2.26–2.40: safe mode) | Git status on each project | with Git 2.26–2.40 (e.g. Ubuntu 22.04's 2.34.1), Git status runs in *safe mode*: it shows as "status unavailable" in repositories that define their own filter drivers (e.g. `git lfs install --local`) or have an attributes file of 100 MiB or more; a notice at the top of the page and `ccwm doctor` say so. Older than 2.26, or no Git: no uncommitted changes are shown, and the Uncommitted count shows "—" for them. On a Git that ignores `GIT_NO_LAZY_FETCH` (upstream before 2.45 without the May 2024 fixes; ccwm checks this itself when it starts), partial clones (`git clone --filter=…`) also show "status unavailable" |
| **systemd user session** | running ccwm as a service | run it in the foreground (`ccwm serve`) |
| **jq** | the copy-paste commands of [step 6](#optional-add-claude-code-hooks) (adding the optional hooks to your Claude Code settings) | edit the settings file by hand ([live-sessions.md](live-sessions.md#turn-them-on)) |
| **Landlock** (Linux 5.13+; 6.7+ for TCP rules, 6.12+ for scoping) | the filesystem and network sandbox | ccwm runs anyway and reports exactly what is active |

Tested on Ubuntu 24.04 (kernel 7.0, systemd 255, Git 2.43) with Claude Code 2.1.335. Nothing else has been
tested yet.

`ccwm doctor` checks all of this once ccwm is installed: the daemon, systemd, lingering, the port, inotify
limits, Git, `claude`, Claude Code's session folder and session registry, the hooks, file permissions, and the sandbox. It only
suggests fixes; it never changes anything.

## 2. Install

### From a release (recommended)

The release is one static binary (no runtime libraries) plus two scripts.

1. Download the archive and its checksum file into an empty folder:

   ```bash
   mkdir ccwm-download && cd ccwm-download
   curl -fLO https://github.com/aman-2709/cc-workspace-manager/releases/download/v0.3.0/ccwm-0.3.0-x86_64-unknown-linux-musl.tar.gz
   curl -fLO https://github.com/aman-2709/cc-workspace-manager/releases/download/v0.3.0/SHA256SUMS
   ```

2. Check the download:

   ```bash
   sha256sum -c SHA256SUMS
   ```

   Expected:

   ```
   ccwm-0.3.0-x86_64-unknown-linux-musl.tar.gz: OK
   ```

   Anything other than `OK` means the file is damaged or not the one released: delete it and download again.
   The checksum shows that the file is intact. It is not a signature: both files come from the same
   release page.

3. Unpack and install:

   ```bash
   tar -xzf ccwm-0.3.0-x86_64-unknown-linux-musl.tar.gz
   cd ccwm-0.3.0-x86_64-unknown-linux-musl
   scripts/install.sh
   ```

   Expected (with your own home directory):

   ```
   Installed /home/you/.local/bin/ccwm (ccwm 0.3.0)
   Installed /home/you/.config/systemd/user/ccwm.service
   ccwm 0.3.0 (running). Open the dashboard with `ccwm open`.
   It starts when you log in. To start it at boot, before you log in, enable lingering: `loginctl enable-linger you` (may need administrator authorization).
   Next: ccwm open
   ```

   `install.sh` copies the binary to `~/.local/bin/ccwm` and installs and starts a systemd **user** service.
   It needs no root and runs no privileged command. If the last line says `~/.local/bin` is not on your
   `PATH`, add it (for bash: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc`, then open a new
   terminal), or call `~/.local/bin/ccwm` by its full path.

   If you want to try ccwm before installing a service, skip `install.sh` and go to
   [step 3](#3-try-it-once-without-a-service) with `./ccwm` from the unpacked folder.

### From source

You need Rust 1.94 (the only tested toolchain) and a C compiler.

```bash
git clone https://github.com/aman-2709/cc-workspace-manager.git
cd cc-workspace-manager
cargo build --release --locked
scripts/install.sh target/release/ccwm
```

The output is the same as above. The source build links against glibc; the release binary is a static musl
build.

## 3. Try it once without a service

`ccwm serve` runs the daemon in your terminal. It is exactly what the service runs.

1. Start it (from the unpacked release folder, or use `ccwm` if it is installed):

   ```bash
   ./ccwm serve
   ```

   Among the first log lines:

   ```
   INFO cc_workspace_manager::daemon: landlock fully_enforced: abi=8 filesystem=true network=tcp_only …
   INFO cc_workspace_manager::daemon: listening on http://127.0.0.1:8765 (run `ccwm open` to sign in) port=8765
   INFO cc_workspace_manager::tracker: reconciliation finished dirs=… projects=… full=true
   ```

2. In a second terminal, open the dashboard ([step 5](#5-open-the-dashboard-and-sign-in) has the details):

   ```bash
   ./ccwm open
   ```

3. Stop it with **Ctrl-C** in the first terminal. It shuts down cleanly (`shutting down` in the log).

Only one ccwm daemon runs per user. If the service is already running, `ccwm serve` exits with
"another ccwm daemon is already running" (exit code 11): use the running one, or `ccwm stop` first.

A foreground run creates the same index as the service (in `~/.local/share/ccwm`, see
[data retention](data-retention.md)). If you decide not to keep ccwm, [step 9](#9-uninstall) removes it.

## 4. Run it as a user service

`scripts/install.sh` already did this. To do it by hand, or again after `ccwm service uninstall`:

```bash
ccwm service install
```

It writes `~/.config/systemd/user/ccwm.service`, then runs `systemctl --user daemon-reload` and
`systemctl --user enable --now ccwm.service`.

Check it:

```bash
ccwm status
```

Expected, roughly:

```
systemd: ccwm.service active (enabled)
ccwm daemon 0.3.0 (commit …) running, port 8765, up 2m
  discovery: idle, last scan 2026-11-27 09:00:11, next scan 2026-11-27 09:10:11
  monitoring: inotify, 46 watches (budget 16384), projects: 25 watched, 0 partly watched, 0 polled
  git: /usr/bin/git 2.43.0 (status: hardened)
  claude: verified 2.1.335 (Claude Code) (resume supported: true)
  open sessions: 1 (1 working)
  registry: recognized, 1 file(s): 1 accepted; read 2026-11-27 09:01:40
  hooks (fallback): none received (optional; live state comes from Claude Code's session registry)
  sandbox: fully_enforced (abi 8, filesystem true, network tcp_only, seccomp socket_denied)
  claude config folder: covered by the discovery root /home/you (readable in full)
  sessions: ok (120 files, 120 indexed; 4 not in a project)
```

Everyday service commands:

| Command | What it does |
|---|---|
| `ccwm start` / `ccwm stop` / `ccwm restart` | start, stop or restart the service, and wait until it answers |
| `ccwm status` | the service's and the daemon's state |
| `ccwm doctor` | check the installation and suggest fixes |
| `journalctl --user -u ccwm -f` | follow the logs |

### Start at login or at boot

A user service runs while you are logged in: systemd starts it when you log in and stops it after your last
session ends. That is usually what you want, since the dashboard is for you, in your browser.

To start ccwm at **boot** and keep it running after you log out, enable **lingering** for your user:

```bash
loginctl enable-linger "$USER"
loginctl show-user "$USER" --property=Linger      # expected: Linger=yes
```

Depending on your system's policy, `enable-linger` may need administrator authorization. **ccwm never runs
it for you.** `loginctl disable-linger "$USER"` turns it off. More in [service.md](service.md#start-at-login-vs-at-boot).

## 5. Open the dashboard and sign in

```bash
ccwm open
```

Expected:

```
Opening the dashboard in your browser (the sign-in link is single-use and expires in 30 seconds).
```

Your browser opens `http://127.0.0.1:8765/`, already signed in. The link inside is **single-use and valid
for 30 seconds**: if the page says "Run `ccwm open`", run it again.

If no browser opens (no desktop session, or you want another browser on the same machine), print the link
instead and open it yourself within 30 seconds:

```bash
ccwm open --print
```

```
http://127.0.0.1:8765/#bt=…
```

Keep `127.0.0.1` as it is: `localhost` is a different origin, and the sign-in does not carry over.

**Remote machines.** ccwm serves the browser on the same machine only. Do not forward its port (`ssh -L`,
`socat`, an editor's port forwarding): a forwarder that runs as you passes ccwm's "same Linux user" check,
so anyone who can reach the forwarded port could use a leaked sign-in link or token through it
([SECURITY.md](../SECURITY.md#residual-risks)).

To sign out a browser, use **Sign out** (the last icon in the page's heading row, or in Settings). `ccwm auth revoke-all` signs out every browser.

## 6. Live sessions

The dashboard shows, per project, whether a Claude Code session is open there and what it is doing:
**Needs approval**, **Needs your answer**, **Working**, **Working (background task)**, **Waiting for input**,
or **Session open**. **There is nothing to turn on**: Claude Code keeps a small file per running session in its
config folder (`~/.claude/sessions/`), and ccwm reads it. Check it with:

```bash
ccwm status | grep -E 'open sessions|registry'
```

```
  open sessions: 1 (1 working)
  registry: recognized, 1 file(s): 1 accepted; read …
```

"registry: absent" means Claude Code has not written the folder yet (it does when a session starts). How it
works, what is checked, and what it cannot see: [live-sessions.md](live-sessions.md).

### Optional: add Claude Code hooks

Hooks are a fallback for sessions the registry does not cover (a Claude Code that writes no registry file).
With a Claude Code that keeps the registry you can skip this. **ccwm never reads or edits Claude Code's settings
files**: you add the hooks yourself.

The steps below merge ccwm's hooks into your user settings file (every project) without touching your
existing hooks or any other setting. They need `jq`. To use the hooks in one project only, use the same
steps with that project's `.claude/settings.local.json`. How the hooks work:
[live-sessions.md](live-sessions.md#hooks-optional).

1. Name the settings file (Claude Code reads `$CLAUDE_CONFIG_DIR` instead of `~/.claude` when it is set):

   ```bash
   SETTINGS="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/settings.json"
   [ -f "$SETTINGS" ] || (umask 077 && echo '{}' > "$SETTINGS")
   ```

2. Back it up (the date in the name keeps an earlier backup if you run these steps again):

   ```bash
   BACKUP="$SETTINGS.before-ccwm-$(date +%Y%m%d-%H%M%S)"
   cp -p "$SETTINGS" "$BACKUP" && echo "backup: $BACKUP"
   ```

3. Look at the hooks you already have:

   ```bash
   jq '.hooks // "no hooks yet"' "$SETTINGS"
   ```

   If `jq` reports a parse error, stop here: the file is not plain JSON, and the merge below would fail. Edit
   it by hand instead ([live-sessions.md](live-sessions.md#turn-them-on) says how).

4. Save ccwm's hooks to a file:

   ```bash
   ccwm hooks print > ccwm-hooks.json
   ```

   Each hook calls ccwm by its full path, guarded so it does nothing when ccwm is missing and never fails or
   blocks Claude Code:

   ```sh
   command -v '/home/you/.local/bin/ccwm' >/dev/null 2>&1 && '/home/you/.local/bin/ccwm' hook Stop >/dev/null; exit 0
   ```

   If `ccwm hooks print` prints a warning, read it: it means the binary you ran is not
   `~/.local/bin/ccwm`, and the hooks will call that other path.

5. Merge them. This **appends** ccwm's entries to each event's list, keeps every existing hook and setting,
   and adds nothing that is already there (running it twice changes nothing):

   ```bash
   jq -s '.[0] as $cur | .[1].hooks as $new
     | $cur | .hooks = (reduce ($new | keys_unsorted[]) as $e ($cur.hooks // {};
         .[$e] = ((.[$e] // []) + ($new[$e] - (.[$e] // []))) ))' \
     "$SETTINGS" ccwm-hooks.json > settings.merged.json
   ```

6. Check the result before you use it. Your own hooks must still be there, and each event must have one
   ccwm entry:

   ```bash
   jq '.hooks | map_values([.[].hooks[]?.command | if test("ccwm.* hook ") then "ccwm" else . end])' settings.merged.json
   ```

   Expected (with one hook of your own on `Stop`):

   ```json
   {
     "Stop": ["notify-send done", "ccwm"],
     "SessionStart": ["ccwm"],
     "UserPromptSubmit": ["ccwm"],
     "Notification": ["ccwm", "ccwm"],
     …
   }
   ```

   (`Notification` has two ccwm entries on purpose: one for permission prompts, one for idle prompts.)

7. Put it in place. `cp` keeps the settings file's permissions:

   ```bash
   cp settings.merged.json "$SETTINGS" && rm settings.merged.json
   ```

8. Verify. Start a **new** Claude Code session (hooks load at session start; in a new folder, accept the
   trust dialog first), send a prompt, then:

   ```bash
   ccwm status | grep hooks
   ```

   ```
     hooks (fallback): last event …; 3 received, 0 stale, 0 from session files, refused: none
   ```

   The project's card shows **Working**. `ccwm hooks events --follow` shows every event as it arrives, and
   why one was refused, if any.

### Remove the hooks

Remove exactly the entries you added (it uses the `ccwm-hooks.json` from step 4; if you no longer have it,
run `ccwm hooks print > ccwm-hooks.json` again with the same ccwm):

```bash
jq -s '.[1].hooks as $new | .[0]
  | if .hooks then
      .hooks = (reduce ($new | keys_unsorted[]) as $e (.hooks; if .[$e] then .[$e] -= $new[$e] else . end)
                | with_entries(select(.value | length > 0)))
      | if .hooks == {} then del(.hooks) else . end
    else . end' \
  "$SETTINGS" ccwm-hooks.json > settings.cleaned.json
jq '.hooks // "no hooks"' settings.cleaned.json        # check: none of ccwm's left, yours still there
cp settings.cleaned.json "$SETTINGS" && rm settings.cleaned.json
```

Or restore the backup from step 2, which also undoes any other change made to the file since:
`ls "$SETTINGS".before-ccwm-*` lists the backups, then `cp -p "<backup>" "$SETTINGS"`.

## 7. Everyday use

**The dashboard.** A sidebar on the left: **Overview**, **Projects** (with the number of projects), **Waiting for
me** (open sessions that need you), **Open sessions** (projects with at least one open Claude Code session; both
shown only while ccwm has live states), **Uncommitted** (projects with uncommitted changes), **Missing** (only when
a project's folder is gone) and **Settings**. Waiting for me, Open sessions, Uncommitted and Missing open Projects
with that filter alone. (Projects with recorded sessions, open or not, are **Filters → Has sessions**.) Below 1,200 px, or when you fold it (**Fold the
sidebar**, remembered in this browser), the sidebar is a narrow rail of icons. Its foot says what the daemon
reports: whether the page is connected (Running, Disconnected), the last scan, the sandbox in the daemon's own
words, where live states come from ("Live states from Claude Code · 2 open"; "from hooks only" or "unavailable",
with **Why?**), and the version. On the folded sidebar each status dot can be pointed at or tabbed to for what
it says. Drag the sidebar's right edge (or the details panel's left edge) to make it wider or narrower — or tab to
the edge and use ← and →; double-click it to go back to the default. Both widths are remembered in this browser,
and neither grows so far that the table stops fitting.

At the right of every page's heading are **Scan now**, the privacy switch, which says whether privacy mode is
on ("Privacy on", in yellow) or off, then the **Dark** switch (on: dark, off: light) and **Sign out**. To follow your
desktop, choose System in Settings → This browser (or "Theme: System" in the command palette); the switch then shows
the desktop's theme, and flipping it chooses Dark or Light again. Sign out is also in Settings. Settings sits at the
foot of the sidebar, above the status card. To fold
the sidebar to a rail of icons, use the button beside its name. Each page and sidebar item has its own
address (`#/projects`, `#/projects?live=waiting`, `#/projects?filter=uncommitted`, `#/projects?filter=missing`,
`#/settings`), so Back and Forward and a reload keep it. Search, the activity buttons and the **Filters** menu last
for one visit to Projects: leaving it, or opening a Projects address from another page, starts with them cleared
(sort and view stay).

**The Overview.** The dashboard opens here: what needs you, then where you left off. **Waiting for me** lists the
projects with a session that needs approval or your answer, then those with one waiting for input — whatever their
other sessions do ("Waiting for input · 1 of 2 open") — each with its state ("Needs approval · 4 min") and "since
16:00" under it where it is known (with the date when the wait began on another day) (and the project's other open sessions: "also 1 working"), beside **Details** and
**Copy resume**. A resume command always resumes the project's latest recorded session, so a row offers Copy resume
only when that session is the one waiting: then the row shows its title, and Copy resume warns that resuming it
starts a second copy. When an older session is the one waiting, use **Details**.
**Working** and **Also open** are one line of chips each ("background task · 3 h"); a chip opens the details.
These live sections show only while ccwm has live states and something is in them. **Continue where you left
off** lists up to six other projects with a recorded session, the most recent first: the session's title (never a
prompt), when it was last active, the Git state and **Copy resume**. **Uncommitted changes** shows up to four
projects with changes that are not already above, marked *dormant* when they are (one line when all of them are
above); **Show all** opens Projects filtered to them. The line under the heading counts projects, projects with uncommitted changes and recorded
sessions (point at the last two for what they count).

**Notices.** At most one notice shows, beside the page heading, in a space that keeps its height so nothing moves:
"Live updates are disconnected" first (it shows at once), then "Monitoring is degraded", then the Git notice; the
others are behind its **Details**. While the pointer or keyboard focus is in the page, a new monitoring or Git
notice waits until they leave.

**Find a project.** Projects opens as a table. Type in the search box (name, path or branch). The row of
buttons **All · Today · This week · Inactive · Dormant**, each with its count, narrows the list by last
activity. Under a sidebar item's filter (Waiting for me, Open sessions, Uncommitted, Missing) none of them is
selected; **All** then shows every project again. **Filters** shows only projects with uncommitted changes or with sessions, brings back missing or
hidden ones (**Show missing**, **Show hidden**), and has **Missing only**, **Unknown activity** and, while ccwm has
live states, **Waiting for me**, **Working** and **Open**. Each applied filter appears as a chip under the
toolbar; its **×** removes it and **Clear filters** removes them all. While a project's details are open beside the
list, the search box is an icon: click it, tab to it or press **/** and it opens over the toolbar. **Sort** offers last activity (the
default), last file change, name, latest commit and latest session; the arrow beside it reverses the order. The
**Project**, **Last activity** and **Latest session** headers sort too.

**The table.** One row per project: the name over its path; **Claude**, the state of an open session (only
while ccwm has live states); **Last activity**; **Git**, the branch and "clean" or "N changed" (on a window of
1,600 px or more, "1 staged", "4 modified", "2 untracked"), with ↑ ahead and ↓ behind (a submodule checked out at another commit than the one recorded counts as modified;
changes inside a submodule do not); **Latest session**, its title as a quotation. Text that does not fit ends in "…": point at it, or tab to it, for the whole text. **Copy
resume** and **⋯** show when you point at a row or tab into it. Click a row (or press Enter on it) for its
details; ↑ and ↓ (or j and k) move between rows and **c** copies the row's resume command. On a narrower window
the table drops Latest session rather than scroll sideways.

**Last activity.** The Last activity column, the activity buttons, the default sort and the counts use a
project's *last activity*: its latest file change or its latest Claude Code session, whichever is newer (a
project without sessions uses its file time). A time estimated from file times at a scan, not seen live, has
"estimated" under it. Point at it, or tab to it, for the exact time, the activity (Today, Recent, Inactive,
Dormant), the last changed file and both times: "Files: about 2 days ago · Claude: 3 h ago".

**Recorded or open?** "24 recorded sessions" counts the Claude Code conversations whose transcripts are on disk
(Claude Code deletes them after 30 days without activity by default), while only the live line under a
project's name ("Working", or "Working · 2 open" with several) says that a session is open right now.

**See what needs you.** Projects with an open session come first, under "Open sessions · N": needs approval
or your answer, then working, then waiting; the rest follow under "No open session". **Waiting for me**,
**Working** and **Open** in **Filters** show only those. Under such a filter each row says why it is there: under
Waiting for me a project with one waiting and one working session reads "Waiting for input · 1 of 2 open", with
"also 1 working" under it. The page's heading names the sidebar item you chose (Waiting for me, Open sessions,
Uncommitted, Missing). Settings → "Show live sessions first" turns the ordering
off. While you point at the list or work in it, a new order waits: "Order updated · Apply" offers it, and it
applies once you leave the list.

**Cards or table.** Switch with the two buttons at the right of the toolbar (Table, Cards); your choice is
remembered in this browser, and Settings → "Default view" sets it for the others. A card shows the project's name
and its last activity (point at it for the activity, Today, Recent…, and both times), the state of an open Claude
Code session on its own line (only while one is open), then:

- the session line: the latest session's title, when it was last active and the number of recorded sessions ("24
  recorded sessions"); "No Claude Code sessions yet" otherwise;
- the Git line: branch · status (for example `main · 2 modified`; point at it for the counts per kind and the
  latest commit's subject); "Not a Git repository" otherwise. "status unavailable" means ccwm did not run Git status for this project (with Git older
  than 2.41, see [Requirements](#1-requirements)); **Details** says why. While any project's status is
  unavailable, the "with uncommitted changes" count shows "—" (point at it for how many);
- the path.

At the bottom of every card: **Details** (filled while a session waits for you), **Copy resume** (only when there
is a session to resume; greyed out, with the reason when you point at it, in privacy mode) and **⋯** with more
actions. All cards in a row have the same height; the card whose details are open is marked like the table's
selected row. How a project was found and whether it is
fully watched are in **Details** ("Found from", "Watching").

**Details.** Click a project's row (or press Enter on it, or **Details** on a card): its details open beside
the list (over it on a window narrower than 1,200 px), and the list stays where it was. **Right now** (only while
a session is open) gives the state, the counts per state and where the state comes from, then one line per open
session with its title and when it started. **Resume** has the resume command (below); **Latest session** its
title, times, Claude Code version and the number of recorded sessions; **Show last prompt** reads the session's
last prompt (and for an untitled session its first) from its file only when you ask, redacted and not stored.
**Git** has the branch, tracking ("local refs; ccwm never fetches"), the latest commit, the remote and the changed
files; **Project** the last change, how it was found and watched, and **Hide** or **Forget**. **Copy path** copies
the project's folder. The project's name and **×** stay at the top while the details scroll. **Esc** or **×** closes
the details, and focus goes back to where it was (Esc in a field you are typing in stays with the field). Going to
another page closes them too. With the details open the toolbar keeps the search box and folds
the activity buttons into one **Activity** menu.

**Resume a session.** The details show the resume command:

```
cd -- '/home/you/dev/my-project' && claude --resume <session-id>
```

**Copy** it (or **Copy resume** on the card or table row, or **c** on a row) and paste it into a terminal. ccwm
never runs it. Every Copy resume names the session it resumes (the latest recorded one: point at it, or read it
above the command in the details), and "Copied" names the session that was copied. When that session is still open
somewhere, the details and the confirmation say so: resuming it starts a second copy. If a newer session was
recorded since the list was drawn, nothing is copied ("Not copied"); the list catches up and the next click copies
the session it then names.

**Keyboard.** **Ctrl K** (⌘K on a Mac), or **Jump to…** at the top of the sidebar, opens the command palette: type
part of a page, a filter or a project's name and press Enter to go there, apply the filter, open the project's
details, or copy its resume command or path. The palette searches every project, whatever the page is filtered
to; an exact name comes first, and two projects with the same name show a short path (not in privacy mode). The
results are grouped (Pages, Filters, Theme, Projects, Copy resume command, Copy path); **Esc** closes it and returns
to where you were. What you type never leaves the browser. Other keys: **/** search, **g o** / **g p** / **g u** Overview, Projects, Uncommitted, **?**
the list of keys; in the table ↑ ↓ (or j k) move between rows, Enter opens the details and **c** copies the resume
command; **Esc** closes the palette, the details or a menu. Single keys never act while you type in a field, and
Settings → "Keyboard shortcuts" (or the switch in the **?** list) turns them off in this browser; Ctrl K and the
arrow keys keep working. Everything is also reachable with the pointer and Tab.

**Theme.** The dashboard is dark by default. The **Dark** switch in the page's heading row chooses Dark or Light;
Settings → This browser and the command palette ("Theme: Light") also offer System, which follows your desktop. Your
choice is remembered in this browser. Settings → "Default theme" sets what browsers that have not
chosen get.

**Privacy mode.** The **Privacy off/on** switch at the right of the page's heading hides paths, user names, remote URLs, branch names,
commit subjects, file names (the counts stay), session titles, prompts and resume commands, and search no longer
matches branches. The server removes them before they reach the browser, so they are not just hidden on screen.
**Project names stay visible**: rename a project's folder if its name itself is private. Use it when you share your
screen. The default for new browsers is in Settings.

**Hide a project.** **⋯ → Hide** (on its card or table row) hides it and stops tracking it. Nothing on disk
changes. **Show hidden** brings hidden projects back into the list, marked *Hidden*, with **⋯ → Unhide**;
Settings lists them too. (Older versions called this "Ignore"; the API and `config.toml` still do.)

**Forget a missing project.** A project whose folder is gone is marked *missing* and forgotten after 30 days.
**⋯ → Forget** (on its card or row, in place of Hide; also in its details; click it twice to confirm) removes it
from ccwm's index now. Nothing on disk changes.

**Settings.** Roots, exclusions, scan interval, theme, privacy default, the indicator's options, and more.
Some apply at once, the rest after `ccwm restart` (the page says which). All keys:
[configuration.md](configuration.md). An exclusion also removes the projects already found below it, after
the restart (nothing on disk changes).

**Downloads, Desktop and the other user folders** are never projects themselves: a `CLAUDE.md` saved into
`~/Downloads` is ignored, while a repository or project folder *inside* `~/Downloads` is found as usual.
ccwm uses the names your desktop gave these folders (`~/.config/user-dirs.dirs`, read at start). A
`~/Downloads` project found by a version before 0.2.2 disappears after the restart that updates ccwm.

**Rescan now.** **Scan now** at the right of the page's heading, or `ccwm scan` in a terminal.

## 8. Update to a new version

Download, check and unpack the new release as in [step 2](#from-a-release-recommended), then run **its**
`install.sh`:

```bash
cd ccwm-<new version>-x86_64-unknown-linux-musl
scripts/install.sh
ccwm status          # the first daemon line shows the new version
```

`install.sh` replaces the binary atomically and restarts the running service. Your settings, index and
sign-ins are kept. The hooks call `~/.local/bin/ccwm` by path, so they keep working without changes.

## 9. Uninstall

From the unpacked release folder (or the repository):

| Command | Removes | Keeps |
|---|---|---|
| `scripts/uninstall.sh` | the service and `~/.local/bin/ccwm` | your ccwm settings and index |
| `scripts/uninstall.sh --purge` | the above, then, after you type `yes`: `~/.config/ccwm`, `~/.local/share/ccwm`, `$XDG_RUNTIME_DIR/ccwm` (and `~/.local/state/ccwm`, which versions before 0.2.2 created empty) | nothing of ccwm's |

Expected for the plain uninstall (ccwm's own lines):

```
Removed /home/you/.config/systemd/user/ccwm.service
Your ccwm data is kept (/home/you/.config/ccwm, /home/you/.local/share/ccwm). `ccwm service uninstall --purge` deletes it.
Removed /home/you/.local/bin/ccwm
```

With `--purge` it lists exactly the folders it found, then waits for you (ccwm's own lines; your answer
after the prompt):

```
Removed /home/you/.config/systemd/user/ccwm.service
This deletes ccwm's data (configuration, database, runtime files):
  /home/you/.config/ccwm
  /home/you/.local/share/ccwm
  /run/user/1000/ccwm
Your projects and Claude Code sessions are not touched. Type 'yes' to continue: yes
Deleted /run/user/1000/ccwm
Deleted /home/you/.local/share/ccwm
Deleted /home/you/.config/ccwm
Removed /home/you/.local/bin/ccwm
```

Anything but `yes` (including just Enter) deletes nothing: the service and the binary are removed, your data
stays, and the script exits with an error. `scripts/uninstall.sh --help` (and `scripts/install.sh --help`)
prints what the script does and its options.

The middle line names `ccwm service uninstall --purge`, but the plain `scripts/uninstall.sh` has just
removed `~/.local/bin/ccwm`, so that command is gone. To delete the kept data later, use the `ccwm` from the
unpacked release folder:

```bash
./ccwm service uninstall --purge     # asks before deleting; the service is already gone
```

or delete the folders listed in the table yourself.

Your projects and Claude Code's sessions are never touched either way. If you added the hooks, remove them
too ([Remove the hooks](#remove-the-hooks)); until then they do nothing, silently.

## 10. Troubleshooting

Start with `ccwm doctor`: it checks everything below and suggests a fix for each problem. The five most
common:

| Symptom | Fix |
|---|---|
| `port 8765 is already in use` (exit code 10) | another program uses the port: pick another in Settings or `config.toml` (`[server] port`), then `ccwm restart`. [Port already in use](troubleshooting.md#port-already-in-use) |
| No projects, or fewer than expected | projects come from Claude Code sessions and `CLAUDE.md` files; `ccwm status` lists sessions that belong to no project, and why. [No projects appear](troubleshooting.md#no-projects-appear) |
| The page says "Run `ccwm open`" | the sign-in link is single-use and lives 30 s: run `ccwm open` again, and use `127.0.0.1`, not `localhost`. [Details](troubleshooting.md#the-browser-says-run-ccwm-open) |
| No dots for open sessions | `ccwm status` should show "registry: recognized" ([step 6](#6-live-sessions)). [Live sessions show nothing](troubleshooting.md#live-sessions-show-nothing) |
| Projects "polled" or a "Monitoring is degraded" notice | inotify limits reached (shared with editors and IDEs); raising them needs an administrator. [inotify limits](troubleshooting.md#inotify-limits) |

Everything else: [troubleshooting.md](troubleshooting.md).
