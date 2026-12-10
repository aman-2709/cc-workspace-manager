# Troubleshooting

Start with `ccwm doctor`. It checks everything below and prints a suggested fix for each problem. It
never applies one. `ccwm status` and `journalctl --user -u ccwm` show the daemon's own view.

## Port already in use

```
ccwm: port 8765 is already in use. Choose another with `ccwm serve --port N` or set [server] port in the config file
```

The daemon exits with code **10**, and systemd does not restart it (`RestartPreventExitStatus`). ccwm never
moves to another port on its own, because the browser origin (`http://127.0.0.1:<port>`) and your sign-in
belong to that port.

- Find out who listens: `ss -ltnp 'sport = :8765'`. Another program is using the port, or a second ccwm runs
  in the foreground under a different configuration.
- Pick another port: set `[server] port = 8777` in `~/.config/ccwm/config.toml` (or on the Settings page),
  then `ccwm restart`.
- **Another user** can bind the port while your ccwm is down, and then show a fake page. Your ccwm's
  sign-in links never go to it (`ccwm open` talks to the daemon over its Unix socket only), and a token it
  captures is useless to it (TCP peer check). It can still show you false information. Run ccwm as a
  service that starts at login so the port is yours. See [SECURITY.md](../SECURITY.md).

"another ccwm daemon is already running" (exit code **11**) means a daemon of yours holds the instance lock:
use it (`ccwm open`), or stop it (`ccwm stop`, or Ctrl-C in the terminal that runs `ccwm serve`).

## Database from a newer ccwm

```
ccwm: database schema version 9 is newer than this ccwm supports (8); refusing to open it
```

(0.4.0 started on a database 0.4.1 has opened; the numbers differ between versions.) You started an older ccwm on a database a newer one has already opened (a downgrade). ccwm refuses to touch
it; nothing in it is changed. From 0.3.0 on it exits with code **12**, and systemd does not restart it
(`RestartPreventExitStatus`). To go back to the older version, restore a copy of `~/.local/share/ccwm/ccwm.db`
taken before the upgrade, or move that file away so the older version starts with a fresh database (projects
are found again; your `config.toml` is kept). Or install the newer version again.

## inotify limits

ccwm uses one inotify **instance** and, by default, up to 25 % of `fs.inotify.max_user_watches` **watches**.
Both pools are shared by every program of your user: editors, IDEs, file managers, sync tools.

| Symptom | Cause |
|---|---|
| `monitoring: none` in `ccwm status`, the "Monitoring is degraded" notice, every project "polled" | no inotify instance left (`fs.inotify.max_user_instances` reached) |
| projects "partly watched" (normal) or "polled" (DEGRADED) | the watch budget or the kernel limit is reached |
| "recovering overflow" | the kernel's event queue overflowed (a huge burst of changes); the next reconciliation rescans |

Projects without a watch still work: their changes are found at the next reconciliation, 10 minutes by
default or `ccwm scan`. They are not live.

Check the limits and what your processes use:

```bash
cat /proc/sys/fs/inotify/max_user_watches /proc/sys/fs/inotify/max_user_instances
ccwm doctor        # counts the instances and watches your processes hold
```

Raising them needs an administrator. ccwm never changes kernel settings:

```bash
printf 'fs.inotify.max_user_watches=524288\nfs.inotify.max_user_instances=512\n' | sudo tee /etc/sysctl.d/90-inotify.conf
sudo sysctl --system
ccwm restart
```

Without root, you can lower ccwm's own use instead: exclude large trees (`discovery.exclude`), set a smaller
`watch.budget`, or close other watchers.

## The service keeps restarting: out of memory

```
$ systemctl --user status ccwm
… Failed with result 'oom-kill'.
… Scheduled restart job, restart counter is at 3.
```

The unit limits the daemon and its `git` and `claude` children to 2 GiB together, with no swap
(`MemoryMax=2G`, `MemorySwapMax=0`; [service.md](service.md#the-unit)). ccwm normally needs 20–30 MiB, so
reaching the limit means something unusual is on disk. The kernel then kills the largest process of the
service. When that is a `git` or `claude` child, only it ends and the daemon goes on. When it is the daemon,
systemd starts it again after 5 s; after 10 starts in 10 minutes it gives up and the service stays `failed`
(`systemctl --user status ccwm` says "Start request repeated too quickly").

- Look for it: `journalctl --user -u ccwm -n 50`, and, while the daemon is up, `ccwm status`. A line about
  **skipped `.gitignore` files** points at a tree with a very large number of ignore rules (the limits are
  256 KiB per file, 5,000 rules per project, 20,000 for all projects). Exclude that tree (`discovery.exclude`
  in `config.toml`, or hide the project: **⋯ → Hide**), then `ccwm restart`.
- A very large Git repository can need hundreds of megabytes for one `git status`, and ccwm runs up to four
  at a time. If that is your case, raise the limit with a drop-in
  ([service.md](service.md#the-unit)): `systemctl --user edit ccwm`, `MemoryMax=4G`.
- To stop the restarts while you look: `ccwm stop`. Once the service gave up (`failed`), start it again
  after the fix with `systemctl --user reset-failed ccwm` and `ccwm start`.

## Landlock unavailable or partial

`ccwm status` shows `sandbox: fully_enforced (abi 8, filesystem true, network tcp_only, seccomp socket_denied)` on a kernel
with Landlock. Other results:

| Report | Meaning |
|---|---|
| `not_enforced`, "Landlock is unavailable or disabled on this kernel" | the kernel lacks Landlock (before Linux 5.13), or it is not in the active LSM list |
| `partially_enforced`, `network none` | Landlock ABI < 4 (before Linux 6.7): no TCP confinement |
| `abstract_unix_socket false`, `signal false` | ABI < 6 (before Linux 6.12): no scoping |
| `not_enforced` with a note about threads or probes | a check showed that the sandbox does not hold; ccwm claims nothing |
| `unverified` (as the status, or for `filesystem`, `network`, `seccomp`), plus a `! unverified …` line | a self-check failed for an unexpected reason, so that protection is neither confirmed nor disproved. Example: a home directory on a file system without `O_TMPFILE` (some network file systems) makes the write check inconclusive. The reason is in `sandbox.notes` of `GET /api/v1/service/status` and in the daemon's log; `ccwm doctor` warns |

ccwm runs anyway and reports exactly what is active. To get it:

- Check `cat /sys/kernel/security/lsm`. `landlock` must be in the list. Distributions that build it but do
  not enable it need `lsm=landlock,…` on the kernel command line, keeping the existing modules in their
  order. Ask your administrator.
- Use a newer kernel for TCP rules (6.7+) and scoping (6.12+).

Without Landlock, the Git hardening (REQUIREMENTS.md §6) and the seccomp socket filter still apply. The
`claude --version`/`--help` check then runs **unconfined**, with your rights.

The seccomp filter (`seccomp: socket_denied`) needs a kernel with `CONFIG_SECCOMP_FILTER`, which every
mainstream distribution kernel has. With it, the daemon and its `git` and `claude` children can create no
socket and no socket pair after startup. If it is reported as `not_applied`, UDP and path-based Unix sockets
are listed as unconfined.

## `claude` not found or unverified

Resume commands are still shown, with a warning (`claude_not_found`, `claude_unverified`).

- Under systemd, the daemon's `PATH` is `~/.local/bin:/usr/local/bin:/usr/bin:/bin` (see
  [service.md](service.md#the-unit)). If `claude` is elsewhere, add a drop-in with `systemctl --user edit
  ccwm`, then `ccwm restart`. `ccwm doctor` tells you when your shell finds a `claude` that the daemon
  cannot.
- `failed`: the daemon runs `claude --version` inside its sandbox, which can only execute programs under
  your discovery roots, the session directory and the system paths (`/usr`, `/bin`, …). A `claude`
  installed elsewhere (e.g. `/opt`) cannot run there. The command is still shown.

## No projects appear

- Projects come from Claude Code sessions and from folders containing `CLAUDE.md`. See
  [discovery.md](discovery.md). `ccwm status` lists sessions that belong to no project, by reason and
  folder (e.g. `12 outside roots (/srv/work)`).
- A session in `/tmp`, in your home directory itself or in a parent folder of several projects (a
  "container") is never a project.
- Roots outside your home must be added in Settings or `config.toml`, and need a restart: the sandbox's
  read set is fixed at startup.
- `sessions: missing` means Claude Code's directory is not where ccwm looks. Set `sessions.dir`, or
  `CLAUDE_CONFIG_DIR` in the service environment.

## The browser says "Run `ccwm open`"

Sign-in links are single-use and valid for 30 s. Run `ccwm open` again. Use the address it opens
(`http://127.0.0.1:<port>`). `localhost` is a different origin, and the sign-in does not carry over.

## A refused start: "… can be modified by other users" / "is not owned by you"

ccwm refuses to use a configuration file or directory that another user could change, because they could
redirect it. Run the `chmod` the message suggests. Group write is acceptable only by your own private group.

## Live sessions show nothing

How live sessions work: [live-sessions.md](live-sessions.md). Check, in this order:

1. `ccwm status`, the "registry:" line:
   - `recognized, N file(s): N accepted` — the registry is read; go to step 3.
   - `absent` — Claude Code has no `sessions` folder in its config folder yet: it creates it when a session
     starts, once you accepted the folder's trust dialog. A Claude Code that keeps no registry needs the
     optional hooks (step 2).
   - `unreadable — restart ccwm` — the `sessions` folder was created again after ccwm started, and ccwm's
     sandbox reads only the one that existed then ("claude config folder: narrow"): `ccwm restart`.
   - `UNREADABLE` otherwise — check the folder's owner and permissions (it must be yours).
   - files `refused`: `gone` (the process has exited; Claude Code removes its file at the next start), `reused`
     (another process holds that pid now), `not_claude`, `other_owner`, `malformed`… — such a file shows
     nothing, by design.
   - "with a value this ccwm does not know" — a newer Claude Code reports a state ccwm does not know yet; that
     session shows "Session open".
   `ccwm doctor --cross-check` compares what ccwm read with your `claude agents --json`.
2. Only with the optional hooks: the "hooks (fallback):" line — "none received" means no hook reached the
   daemon (with the registry recognized that is fine: live state comes from it). Add the output of `ccwm hooks print` to `~/.claude/settings.json` (or a
   project's `.claude/settings.local.json`), start a **new** Claude Code session, and accept the folder's trust
   dialog: hooks start only after it. Then `ccwm hooks events --follow` while you send a prompt: every event,
   and what the daemon did with it.
   - `refused: no_claude_ancestor` — the hook was not run by a Claude Code process ccwm recognises (Claude Code
     in a container, or under another name).
   - `refused: pid_mismatch` — `CLAUDE_PID` names another process than the nearest Claude Code process. Report
     it with `ccwm hooks events` and the output of `ps -o pid,ppid,comm -p <pids>` for the chain.
   - `refused: client_gone` — the `ccwm hook` process had exited before the daemon handled its event (a very
     busy daemon, or the 100 ms budget ran out); occasional ones are harmless, the next event sets the state.
   - `ignored (another process)` after a `SessionEnd` — the session is open in another Claude Code process (you
     resumed it in a second terminal); it stays open there.
   - Nothing at all — `claude --debug hooks` shows the hook's stderr line (for example "the ccwm daemon is not
     running"), or whether the hooks run at all (`--bare`, `--safe-mode`, `disableAllHooks`).
3. Sessions are read but no dot appears: the session's folder is no ccwm project yet (`ccwm status` counts it
   under "not in a project"; the session file registers the project at the next scan), the project is hidden,
   or the session is non-interactive (`-p`, an SDK host) and hidden — Settings → "Show non-interactive sessions".

"Needs approval · N min" after you approved a tool, with the tooltip "From Claude Code hooks", is expected for
a session known from hooks only: hooks report no approval, so the state changes when the tool finishes. With
the registry ("Reported by Claude Code") the state changes at once.

"since at least …" on a waiting session (and a duration that is a lower bound) is expected when ccwm could not
see the state begin: right after an install or upgrade, after "Clear session index", or when Claude Code wrote the
session file while ccwm was not running. The time is when the file last changed; the wait is at least that long.
The next state change gives an exact time again, and a restart of ccwm keeps it
([live-sessions.md](live-sessions.md), "When a state began").
