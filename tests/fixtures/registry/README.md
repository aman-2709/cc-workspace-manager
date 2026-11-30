# Synthetic Claude Code session-registry files

**Every value here is invented** (REQUIREMENTS.md §19, §22.12). The structure — the key set, the value
types, and the values of `kind`, `entrypoint`, `status` and `waitingFor` — follows what the structure-only
inspector (`scripts/inspect-session-registry.py`) showed of Claude Code 2.1.332's
`<config dir>/sessions/<pid>.json` files in step 0 (ARCHITECTURE.md §16). Nothing was copied from a real file.

`2.1.332/` holds one file per shape seen: a process just registered (no `status` yet), each `status`
(`idle`, `busy`, `shell`, `waiting` with `permission prompt` and with `input needed`), a `-p` run
(`entrypoint` `sdk-cli`, `kind` still `interactive`) and a background session (`kind` `bg`, a `jobId`).

**Untested values:** `untested-dialog-open.json`, `untested-worker-request.json` and
`untested-sandbox-request.json` carry `waitingFor` values that ccwm maps (REQUIREMENTS.md §22.5) but step 0
never saw. If a real Claude Code ever writes them differently, these files are the ones to correct.

Every field ccwm does not read holds a canary (`SYNTHETIC-*-CANARY`: `name`, `messagingSocketPath`,
`bridgeSessionId`, `pidDomain`, `peerFeatures`, `jobId`); `src/claude/registry.rs` checks that none reaches an
entry, and that every file here is tested.

`2.1.332/replay/step0.jsonl` is the step 0 timeline as successive file states: its first line maps the
session labels `S1`… to invented ids; each other line is a `write` (the fields that differ from
`interactive-registered.json`), a `remove` or a `kill` (the process ends, its file stays) of one process
(`B` the session under test, `C` `--continue` in a second process, `P` a `-p` run, `G` a background session,
`K` a killed one, `N` the next start), with the time it was seen and the state REQUIREMENTS.md §22.5 gives
the process when it has no hook state (`expect`; `closed` when it is no longer tracked).
