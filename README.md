# CC Workspace Manager (`ccwm`)

A local dashboard that finds your Claude Code projects, shows where you left off, and tells you which sessions need you.

CC Workspace Manager is an **independent, unofficial** open-source project. Claude and Claude Code are trademarks of Anthropic, PBC. This project is not affiliated with or endorsed by Anthropic.

![The Overview: the session in "finch-search" goes from Waiting for input to Working and to Needs approval, then back; then the Projects table and harbor-api's details beside it](docs/images/demo.gif)

*Synthetic demo data (made-up projects and sessions in a throw-away home), not real projects.*

## Why this exists

If you use Claude Code across many projects, it gets hard to remember where each one stands, which session to resume, and which terminal is waiting for an approval. ccwm finds your projects on its own, from your Claude Code sessions and `CLAUDE.md` files, and shows them in one place with their Git state and, if you turn it on, what each open session is doing right now. It runs entirely on your machine, only reads your projects, and confines itself with Landlock and seccomp.

## Features

- **Finds projects automatically** from Claude Code sessions and `CLAUDE.md` files. Nothing to register.
- **Sorts by real activity**: the latest meaningful file change, watched live with inotify, or the latest Claude Code session, whichever is newer. Gitignored files and `.git/` don't count.
- **Git status at a glance**: branch, ahead/behind, uncommitted changes, latest commit. Read with hardened Git commands that never contact a remote.
- **Live session states**, read from Claude Code's own session registry (nothing to set up): **Needs approval**, **Needs your answer**, **Working**, **Waiting for input**. Projects with an open session come first. Claude Code hooks are an optional fallback.
- **Resume where you left off**: the latest session's title (and its last prompt, read only when you ask), plus a `claude --resume` command to copy. ccwm never runs it.
- **Privacy mode**, enforced by the server: it hides paths, user names, remote URLs, session titles, prompts and resume commands, for screen sharing.
- **Sandboxed and local**: read-only on your projects, loopback only, no telemetry. Landlock and a seccomp filter keep the daemon to what it needs.

| Overview | Projects (table) |
|---|---|
| ![The Overview: Waiting for me (needs approval, needs your answer, waiting for input), Working and Also open as chips, Continue where you left off, Uncommitted changes](docs/images/overview-dark.png) | ![The Projects table: open sessions first, with the Live session column, last activity, Git and the latest session](docs/images/table-dark.png) |
| **Details** | **Cards** |
| ![The details panel: Right now with the open session, the resume command and its second-copy warning, the latest session, Git and the project](docs/images/detail-dark.png) | ![The card view: each card shows its live state and latest session, then Git and path, with Details highlighted when a session needs you](docs/images/cards-dark.png) |

## Quick start

Linux x86_64 only for now (one static binary). Download the release and its checksum file, verify, install, open:

```bash
curl -fLO https://github.com/aman-2709/cc-workspace-manager/releases/download/v0.4.0/ccwm-0.4.0-x86_64-unknown-linux-musl.tar.gz
curl -fLO https://github.com/aman-2709/cc-workspace-manager/releases/download/v0.4.0/SHA256SUMS
sha256sum -c SHA256SUMS
tar -xzf ccwm-0.4.0-x86_64-unknown-linux-musl.tar.gz
cd ccwm-0.4.0-x86_64-unknown-linux-musl && scripts/install.sh
ccwm open
```

`install.sh` puts `ccwm` in `~/.local/bin` and starts it as a systemd user service. It needs no root. Live session states need nothing to turn on: see the [user guide](docs/user-guide.md#6-live-sessions).

> **Status: v0.4.0.** Tested on Ubuntu 24.04 (kernel 7.0, systemd 255, Git 2.43) with Claude Code 2.1.335 (live session states without hooks; the session registry's format also checked on 2.1.332 and 2.1.334); Git status with Git 2.26–2.40 (safe mode) tested against upstream Git 2.26.0, 2.34.1 and 2.40.1 built from source. See the [CHANGELOG](CHANGELOG.md) for what has not been run yet.

## Privacy and security

ccwm reads your projects and Claude Code's session files and never modifies either. It sends nothing anywhere: the only network traffic is loopback HTTP to your own browser, and only connections from your own Linux user are served. Sign-in uses single-use links. Prompts are not stored unless you opt in. [SECURITY.md](SECURITY.md) has the threat model and the residual risks, and [data retention](docs/data-retention.md) lists what is stored and how to delete it.

## Documentation

- [User guide](docs/user-guide.md): install, run, sign in, the session indicator, everyday use, update, uninstall.
- [How it works](docs/how-it-works.md): the architecture, a session step by step, the session states, and what ccwm reads, stores and never does.
- [Configuration](docs/configuration.md): every setting and its default.
- [Live sessions](docs/live-sessions.md): how the live session states work, where they come from, and the optional hooks.
- [Troubleshooting](docs/troubleshooting.md)
- [Contributing](CONTRIBUTING.md)
- More: [discovery](docs/discovery.md), [service](docs/service.md), [benchmarks](docs/benchmarks.md), [specification](REQUIREMENTS.md), [architecture](ARCHITECTURE.md).

## License

MIT, see [LICENSE](LICENSE). Release archives include the licenses of all bundled dependencies (`THIRD_PARTY_LICENSES`).
