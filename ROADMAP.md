# ROADMAP

Source: `REQUIREMENTS.md` §16–§20. A box is ticked only when the item was built **and run**. Each milestone
ends with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test` green;
ROADMAP.md + CLAUDE.md updated; one local commit; a report; then **wait for go-ahead** (M1 was pre-approved to
start immediately; later milestones are not).

Current position: **v0.2.0 is released** (tag `v0.2.0`, annotated, at `9f997b8`; the GitHub release "ccwm v0.2.0" published 2026-11-28; the repository is public; `origin/main` at `405d105`, all seen 2026-11-28 with `gh` and `git ls-remote`). **v0.2.1** is committed and tagged (`v0.2.1`). **v0.2.2** (older Git, user folders) is committed and tagged (`v0.2.2`, annotated, at `516dc9e`). The registry inspector is committed on `main` (`f720aa5`). **v0.3.0** (Claude Code's session registry as the indicator's first source, below) is **merged and tagged** (2026-12-03, the maintainer: CI passed on the branch; PR #1 merged into `main` at `2dac5c5`, tag `v0.3.0` there — seen in the local refs; the GitHub release "ccwm v0.3.0" (`ccwm-0.3.0-x86_64-unknown-linux-musl.tar.gz`, `SHA256SUMS`) published 2026-12-03 02:11 UTC — seen with `gh` 2026-12-03).

---

## M1 — Foundation
Accept (synthetic environment): `ccwm serve` + `ccwm open` show marker-discovered projects; unauthenticated,
wrong-Host and wrong-Origin requests are rejected; the CLI refuses an impostor TCP listener; a restart shows
cached projects immediately; security acceptance tests **1, 6, 7, 9, 11** pass.

- [x] Spec revision applied; ARCHITECTURE.md / ROADMAP.md / CLAUDE.md rewritten
- [x] Full `.gitignore` before any code; local `git init`
- [x] Cargo scaffold (`cc-workspace-manager` / `ccwm`, `rust-version=1.94`, `Cargo.lock`), `LICENSE` (MIT, holder TBD), `config.example.toml`
- [x] `paths` (XDG + fallback, 0700, owner/mode verification, 108-byte socket limit, passwd home, refuse root, umask 0077) · `config` · `clock`
- [x] `sandbox`: Landlock policy applied before any thread, `SandboxReport` in log + `service.status`
- [x] `instance`: flock + `instance.json`
- [x] SQLite: pragmas, migration 1, writer thread, read pool
- [x] Discovery: exclusions, hard boundaries, mountinfo FUSE detection, DFS walk, marker rules, nested rule, non-UTF-8 skip, progressive batches, status counters
- [x] Auth: bootstrap (in-memory, single-use, 60 s), exchange, sessions (hashed, sliding 30 d), rotate (+60 s grace), logout, revoke-all
- [x] Service layer + Unix-socket server (SO_PEERCRED) + client (verifies peer) — ops `ping`, `auth.bootstrap`, `auth.revoke_all`, `service.status`
- [x] HTTP: security headers, Host/Origin/auth middleware, error envelope, body limit, routes `/health /auth/* /projects /stats /discovery/status /service/status`
- [x] CLI: `serve [--port --config]`, `open [--print]`, `--version`, `--help` (unofficial notice)
- [x] UI: embedded `index.html`/`app.css`/`app.js`; fragment → `replaceState` → exchange; polling; card list; loading/empty/error/unauthenticated/partial-progress states; unofficial footer; no `innerHTML`
- [x] Synthetic environment generator (`ccwm-synth`, shared with tests)
- [x] `scripts/inspect-session-schema.py` (tested on synthetic data only; handed to the maintainer, never run by the agent on real data)
- [x] `deny.toml` network-crate bans written (first run in M1.1, see below)
- [x] Tests: unit + HTTP + process-level + acceptance **1, 6, 7, 9, 11**
- [x] Manual acceptance run in a synthetic env (see CLAUDE.md "How to run"); the UI was exercised with a Node DOM stub, **not in a real browser** (the Chrome extension was not connected)
- [x] fmt / clippy / test green; docs + roadmap updated; local commit

## M1.1 — Security hardening (review of M1, `docs/reviews/m1-security-review.md`)
No new features. Spec changes approved by the maintainer and applied to REQUIREMENTS.md §11 and SECURITY.md.

- [x] L6 (first): schema script masks every key of a data-keyed object (> 12 distinct keys over the corpus, 64 at the record top level), independent of record order; tag labels only from the script's own table; timestamp shapes keep only digits→9 and `-:.TZ+`; canary tests
- [x] H1/H2: TCP peer-UID check on every accepted connection (`/proc/net/tcp{,6}`, fail closed, per connection); bootstrap TTL 30 s; `hidepid=invisible` documented as optional; impostor fake UI documented as residual risk
- [x] M1: Landlock scopes `AbstractUnixSocket | Signal` (ABI 6, best effort, reported); `sandbox::child_command` drops `DBUS_*`/`XDG_RUNTIME_DIR`/agent/display/systemd IPC variables; network reported as `tcp_only`; UDP and path-based Unix connect listed in `unconfined`
- [x] M2: no read grant for the `--config` directory; read rules that are `/` or an ancestor of home are flagged in the report
- [x] M3: descriptor-based walk (`openat(O_DIRECTORY|O_NOFOLLOW)` + `(dev, ino)` check; entries read from the fd; markers via `openat2(RESOLVE_BENEATH)` with a strict fallback); `skipped.changed` counter
- [x] M4: `apply` requires `/proc/self/task` = 1 entry, else `not_enforced`; worker and blocking-pool thread probes recorded in the report
- [x] L1 overdue token accepted only on `/auth/rotate` · L2 UI follows `storage` events, a 401 clears storage only if the stored token was the rejected one · L3 hourly purge + cap of 10 live sessions (LRU revoked), `ccwm open` revokes nothing · L4 ownership/mode checks of the config file and every ancestor of the XDG dirs (private-group rule) · L5 64-connection cap before `accept` + 10 s header-read timeout (hyper http1), Unix socket usable under load · L7 `CLAUDE_CONFIG_DIR` always a hard boundary · L8 stored `sort_key` (migration 2) for ORDER BY and cursors
- [x] Tests: 11 (harness-less, real `daemon_policy()`, exact errnos, threads and grandchildren, scopes, Unix-connect residual, `CCWM_REQUIRE_LANDLOCK=1`; real daemon's report and probes), 7 (`--config`, XDG vars, `CLAUDE_CONFIG_DIR`, symlink-swap race with mutation check), 9 (names from `paths.rs`, `instance.json.tmp`, in-repo synthetic env, fail in CI without git), 6 (concurrent rotation, logout/revoke-all in grace, simulated TCP peer-UID mismatch, overdue rotation), 1 (XDG dirs inside the walked home), log check at `CCWM_LOG=trace`, WAL/SHM modes
- [x] `cargo deny check` run and clean (cargo-deny 0.21.0 in `target/tools/`): unused license allowances removed, known `syn` 2/3 duplicate skipped with a reason
- [x] fmt / clippy / test / cargo deny green; docs updated; local commit
- [x] Spec additions L1, L3, L4, L5 (§11) approved by the maintainer (2026-11-24)

## Pre-M2 (maintainer requests, 2026-11-24)
- [x] Test 5: strace fallback (`strace -f -e trace=connect,execve`, every `connect()` of the daemon and its Git children must be loopback or a Unix socket; Git execs must appear in the trace); network-namespace variant (`unshare --user --map-current-user --net`, probed with the exact wrapper) used where it works. **Ran here: the strace variant** (unshare blocked by AppArmor)
- [x] UI: home-relative paths (`display_path`, `~/…`), single line, left-ellipsized, full path in the tooltip; uniform card heights. Nested `CLAUDE.md` with/without its own Git root covered by `tests/discovery.rs::nested_projects_follow_the_git_root_rule` (`e/f`, `g/h` vs `c/d`, `a/b`); synthetic `dev/beta/packages/inner` is the **with its own Git root** case
- [x] Licensing: LICENSE holder, `license = "MIT"`, README with the trademark line, CONTRIBUTING (MIT inbound = outbound, DCO, no CLA); §17 `THIRD_PARTY_LICENSES` via `cargo-about` (M4)
- [x] SECURITY.md: same-user forwarders bypass the peer-UID check; test: a valid token over a peer-UID-rejected connection is still rejected (every endpoint, incl. the WebSocket upgrade)
- [x] Build commit in `/health`, `service.status` and `ccwm status`; `ccwm status` warns on a mismatch (pulled `ccwm status` and `ccwm scan` forward from M4; systemd state stays M4)

## M2 — Activity tracking
Accept: editing a file moves its project to the top live; creating `CLAUDE.md` in a watched area registers a
project without reload; Git status is correct; security acceptance tests **3, 4, 5** pass (5 needs a host with
unprivileged user namespaces — skipped with notice on the development host).

- [x] One notify watcher / one inotify instance (polled fallback if creation fails); non-recursive watches (`IN_DONT_FOLLOW`, `IN_ONLYDIR`); dynamic add/remove; budget `min(8192, 25 %)`; priority roots → parents → rest of each tree by recency
- [x] Degraded/polled mode (budget, kernel limit, no instance, truncated tree, `IN_Q_OVERFLOW` or our queue full → full rescan) + UI banner + advice text in `service.status` (for `ccwm doctor`, M4)
- [x] Reconciliation (10 min, non-overlapping, back-off, coalesced refresh, `scans_finished` counter) + `POST /refresh` + socket op `scan.refresh` + `ccwm scan`
- [x] Meaningful-activity rules (in-process gitignore matcher), inferred vs observed, bounded `file_events`; buckets (0/1/6/7/29/30, midnight, DST), "this week", sorting incl. unknown-last in both orders
- [x] `git/`: allowlist; hardened env/flags; `--attr-source` + all-scope filter nulling; unsafe driver names fail closed; `--no-show-signature`; min-version gate (2.41.0) with disabled state + `git.allow_unhardened_status`; 5 s timeout + process-group kill; concurrency 4; cache/invalidation by `.git` events, file activity and reconciliation; URL sanitization; no-git/detached/unborn/worktree/nested/home-repo/`safe.directory`
- [x] Sentinel tests for every §16-test-4 vector (with control runs); acceptance test 3; Git subprocess variant of Landlock test 11
- [x] Move/rename (paired events keep the id; fallback matcher: same HEAD + remote, or same marker hash, unique match only), missing state, retention purge, ignore/un-ignore (ignore follows a moved project)
- [x] WebSocket: Origin, auth message/5 s timeout/4401, nothing before auth, close on revocation/expiry/rotation-out/overdue, events (project, project_removed, stats, discovery, monitoring, resync), reconnect with back-off + fresh snapshot
- [x] UI: card + table (sortable columns, 100-row pages), search/sort/filters, stats, ignore/un-ignore, missing and ignored filters, degraded and reconnecting banners, theme (system/light/dark), view and theme persisted
- [x] `/projects/{id}`, ignore endpoints; acceptance (synthetic env, real browser): an edit moves its project to the top live, a new `CLAUDE.md` registers a project without reload, Git status correct; tests 3, 4, 5 pass
- [x] fmt / clippy / test / cargo deny green; docs; local commit

## M2.1 — Git transport hardening and real-home defects (review `docs/reviews/m2-security-review.md` + maintainer's real-home test)
No new features. Spec changes approved by the maintainer and applied to REQUIREMENTS.md §0/§5.1/§5.3/§6/§9/§16 and SECURITY.md.

- [x] H1: `GIT_ALLOW_PROTOCOL=` (empty) and `GIT_NO_LAZY_FETCH=1` in the Git environment; `-c protocol.{ext,ssh,file,git,http,https}.allow=never`; `GIT_NO_LAZY_FETCH` verified on the host's Ubuntu 2.43.0 build (CVE-2024-32465 backport), upstream 2.45.0; partial clones degrade to `partial_clone` ("Git status unavailable (partial clone)") instead of being refused
- [x] Test 4: promisor vectors (`ext::`, `file://` + `uploadpack`, `ssh://` + `core.sshCommand`), `HEAD` object removed, control = plain `git status`/`log`; each transport block alone tested; the `ls-remote` `sshCommand` control removed
- [x] Test 5: `execve` allowlist (daemon + `git --version|rev-parse|status|log|config`), zero fetch children for three promisor projects (L3), `strace -s 256`
- [x] L1, L4: SECURITY.md notes. L2: notify drops `IN_ONLYDIR` on `ENOTDIR` ⇒ directory check after every watch + real-inotify test; SECURITY.md note
- [x] Watches breadth first (roots → parents → `.git` + top level → deeper by recency); *partly watched* projects poll only their unwatched subtrees (`Cmd::Retry`); ancestor `.gitignore`/`info/exclude` of the work tree applied; new directories walked with the project's rules; `ccwm status` shows watched / partly watched / polled; test: one huge project + 20 small ones
- [x] Default budget 25 % of `max_user_watches` (no 8192 ceiling)
- [x] Activity: `activity.days_ago` from the classifier; the UI's relative time uses it (6/7-day boundary tested at a non-midnight time, Rust and JS)
- [x] UI: paths shortened at a `/` boundary; non-Git cards one Git line; "1 folder" plural + unreadable paths (discovery status `unreadable[]`, `ccwm status`, tooltip); degraded banner one line + `<details>`
- [x] `ccwm open` / `status` / `scan` wait up to ~5 s for a starting daemon (only "not running" errors are retried)
- [x] fmt / clippy / test (`CCWM_REQUIRE_LANDLOCK=1 CCWM_REQUIRE_INOTIFY=1`) / cargo deny green; synthetic daemon + real browser check; docs; local commit

## M3 — Development continuity
Accept: a project with sessions but no `CLAUDE.md` appears; detail panel shows last prompt (read on demand), Git
status, files, correct resume command (first recorded cwd, escaped); no prompt text persisted by default;
privacy mode removes the listed fields; security acceptance tests **2, 8, 10** pass. Built from the
maintainer's pasted §19 script output + synthetic fixtures only.

Pre-M3 maintainer decisions (2026-11-24): O5 and the `notify` license exceptions approved (now per crate in
`deny.toml`); schema output pasted (ARCHITECTURE.md §11); parser, title, prompt, resume and discovery-redesign
decisions recorded in REQUIREMENTS.md §4, §7, §8; `_build` excluded; DEGRADED only for real failures; privacy also
hides unreadable-folder paths; the CLI waits only while the instance lock is held.

- [x] Synthetic versioned fixture corpus (`tests/fixtures/sessions/{2.1.331,2.1.220}`, embedded by `synth`); session locator (`CLAUDE_CONFIG_DIR` / `sessions.dir`, fd-based, top-level files only, others counted); non-recursive, debounced session-directory watches (first in the budget)
- [x] Allowlist parser (lenient fields; skipped payloads never materialized); incremental checkpoints (partial line, truncation, rotation, same-size rewrite, 8 MiB cap, counters); min/max timestamps; first/last cwd; latest `ai-title` (redacted); `continued-in` / `derived-from`
- [x] Prompt classifier (`typed`/`queued`/`suggestion_accepted`; `sdk`/`system` excluded; older records via the classifier; all 31 schema signatures tested); on-demand bounded (4 MiB) reads, 2,000-char cap, redaction; opt-in "Store prompt text" (off deletes the cache)
- [x] Session-based discovery: cwd → nearest Git root / marker (never home), nested rule, unassigned reasons counted; full marker scan on first launch, then development roots; "Scan entire home"; projects persist (missing = directory gone)
- [x] Resume command (UUID validation, POSIX quoting + adversarial shell test, first cwd, latest continuation, warnings); `claude` CLI verification (5 s, cached by path+size+mtime, in `ccwm status` and `/service/status`)
- [x] Detail panel (Git, files, latest session, last/first prompt, resume + copy); table "Copy resume"; card/table session info; `sort=session`, `has_sessions`
- [x] Privacy mode (server-side omission in REST and WebSocket, search ignores hidden fields, also status/settings paths); Settings page + `GET/PUT /settings` (atomic 0600 write, live vs restart); clear session index
- [x] `_build` exclusion; DEGRADED/banner only for real failures; CLI waits only while the instance lock is held
- [x] Security acceptance tests 2, 8, 10 (process level; `service uninstall --purge` part in M4); test 5 with the session cycle and the `claude` check
- [x] fmt / clippy / test (`CCWM_REQUIRE_LANDLOCK=1 CCWM_REQUIRE_INOTIFY=1`) / cargo deny green; synthetic daemon + real browser check; docs; local commit

## M3.1 — M3 review fixes and real-home defects (review `docs/reviews/m3-security-review.md` + maintainer's real-home test)
Spec changes approved by the maintainer and recorded in REQUIREMENTS.md (§4.4, §4.5, §7.1–§7.3, §8, §9, §10, §12,
§13, §16, §18, Appendix A).

- [x] M1: no resume command for a cwd with C0/C1 controls, DEL or bidi/format characters; `cwd_unsafe_characters`; escaped display; adversarial test expects no command for `\n`, `\r`, `\x15`, `ESC[201~`, `U+202E`; pty paste regression test (bash, bracketed paste on and off, control runs)
- [x] M2: writer-side prompt-cache guard (flag cleared before `ClearPromptCache`); one settings lock from merge to apply; the page sends only changed fields; tests: stale form, concurrent saves, in-flight read during turn-off
- [x] M3: identifier-suffix keyword rule (incl. quoted JSON/YAML keys), PGP/generic PEM keys, `sk_`/`rk_` live/test, `glpat-`, `npm_`, `AIza`, Basic credentials; every review table row tested; no stray quote; SECURITY.md wording
- [x] M4: session-only candidates never nest others, `container` when projects lie below (both orders tested, unit and ingest); nested rule also against marker directories on disk (`monorepo/services/api` → `monorepo` on the first launch)
- [x] L1 privacy on ignore and settings-save responses + real canaries; L2 `same_file_system`/`max_depth`; L3 caps/stripping, cwd not redacted (documented); L4 lower-case ids, first file wins, duplicates counted; L5 same-project continuations; L6 `secure_delete` + WAL checkpoint; L7 settings allowlist, port 0 and broad session dirs rejected; L8 flags before content
- [x] SECURITY.md: unconfined `claude --version/--help` without Landlock
- [x] Tests: DB scanned before and after clearing the index; test 10 restarts on an empty DB and waits for a full re-ingest
- [x] Test isolation: the hygiene test runs in a throwaway repository under `/tmp`; the full run leaves the working tree unchanged
- [x] Forget (missing projects, database only; `DELETE /projects/{id}`) and "Missing only" (`missing_only`)
- [x] `ccwm status`: unassigned sessions by reason and folder; duplicates
- [x] Early stop for sessions whose first cwd can never name a project (migration 5, partial checkpoints)
- [x] UI: fixed-width actions column, inferred marker with tooltip, "—" for no commit, "sessions in projects", restart wording
- [x] Test confirms `monorepo/services/api` (CLAUDE.md, no own Git) resolves to the monorepo (resolver unit test and ingest test)
- [ ] ~~"Claude running" indicator~~ — deferred to v0.2 (maintainer decision; see the backlog and ARCHITECTURE §14)
- [x] fmt / clippy / test (`CCWM_REQUIRE_LANDLOCK=1 CCWM_REQUIRE_INOTIFY=1`) / cargo deny green; synthetic daemon + real browser check; docs; local commit

## M4 — Release readiness
Accept: a fresh user account installs from the release archive; service starts at login (and at boot with
lingering); projects appear; all tests including the full security acceptance suite pass; CI (gitleaks +
cargo-deny bans) green; benchmarks documented.

Pre-M4 maintainer decisions (2026-11-24): O1 and O7 approved (O1 permanent: no in-process reconfiguration, Landlock
cannot widen its rules); the M3.1 narrowed Basic-auth redaction rule approved.

- [x] CLI `start/stop/restart` (`systemctl --user`, wait for the socket / the lock), `doctor` (Landlock/seccomp from
  the daemon, inotify limits and usage of all the user's processes, Git, `claude` from the daemon's sandboxed check,
  session dir, permissions, port, systemd, lingering; suggests, never applies), `service install|uninstall [--purge]`,
  `auth revoke-all`; `status` gains the systemd line; exit codes 10 (port in use) / 11 (lock held) in
  `RestartPreventExitStatus=`
- [x] systemd user unit (directives verified with the real daemon in transient user units; `ProtectSystem`/
  `ProtectHome`/`PrivateTmp` tested and rejected: their user namespace breaks the ownership checks);
  `scripts/install.sh` / `uninstall.sh` (idempotent, no root, data kept unless `--purge`); lingering documented, never run
- [x] TCP peer lookup via `sock_diag` (exact 4-tuple request), procfs fallback chosen by a startup self-test,
  `peer_lookup` reported; fail-closed reply tests + a real-connection comparison with procfs
- [x] Seccomp filter after the listeners are bound (TSYNC; `socket()` denied except `NETLINK_SOCK_DIAG`, `io_uring` and
  x32 entry points denied; `seccompiler`, justified in ARCHITECTURE §4) — closes UDP and path-based Unix connect
- [x] Daemon-level probes: write outside (`O_TMPFILE`), outbound connect, socket creation on a worker and a blocking
  thread; claims withdrawn on a non-denial; asserted in the process tests and the harness-less sandbox test
- [x] Parser version: `PARSER_VERSION` vs `meta.session_parser_version`, the session index cleared at database open
  when they differ (M3 databases included)
- [x] Tests: test 8 canaries in malformed, oversized (9 MiB), appended-malformed lines and an unreadable session file
  (counters prove the paths ran); `/service/status?privacy=1` in the process privacy loop (+ a control); tests 2 and
  10 with `uninstall --purge` (`tests/service.rs`); `CCWM_REQUIRE_NETNS` for test 5; process tests use a stub
  `systemctl` (never the real user manager); a racy Git assertion in the M3 acceptance test now waits for the Git queue
- [x] Benchmarks (`scripts/bench.py`, synthetic, release build): idle CPU, RSS, discovery time, watches, 500
  projects, 10k-file burst, watch exhaustion/recovery, ~500 MiB of sessions — [docs/benchmarks.md](docs/benchmarks.md).
  Found and fixed: the reader parked one blocking thread per waiting caller (517 threads at 500 projects → 25)
- [x] CI (`.github/workflows/ci.yml`: fmt, clippy, test with runner capability report + `CCWM_REQUIRE_*` gating +
  NOTICE summary, cargo-deny, gitleaks over the full history; SHA-pinned; `contents: read`) and release workflow
  (`release.yml`: musl, strip, static check, cargo-about, `package-release.sh`, draft release) — **prepared, not run**
- [x] `about.toml` + `about.hbs` (cargo-about 0.9.3, pinned licenses = deny.toml); `.gitleaksignore` + `.gitleaks.toml`
- [x] Docs: README (install from release, screenshots from the synthetic env, privacy summary, notices), SECURITY
  (seccomp, probes, sock_diag, unit, residual risks, manual verification), docs/{configuration, discovery, service,
  troubleshooting, data-retention, benchmarks, two-user-verification, release-checklist}.md, CHANGELOG (0.1.0)
- [x] musl release binary built, stripped, static, smoke-tested in a synthetic env; package + `sha256sum -c` locally
- ~~Test 5 network-namespace variant~~ — removed in the v0.1.0 fix pass (it cannot start the daemon without
  weakening the ownership checks); test 5 uses strace
- [x] CI on GitHub: green as of `2b97ea0` (pushed by the maintainer). The first runs found two tests that
  depended on the runner: a rejected connection closing before the client wrote (`7323ef9`), and the lingering
  state of the runner's user (`2b97ea0`)
- [ ] The release workflow on GitHub (runs on a tag: owner action)
- [ ] Fresh-account install from the archive, start at login / at boot with lingering (owner, release checklist)
- [ ] Manual two-user check (owner; procedure in docs/two-user-verification.md)
- [ ] History/secret audit sign-off, repository recreation, naming-conflict check (O3), tag + release (owner;
  docs/release-checklist.md)
- [x] Spec changes "M4, needs approval" (REQUIREMENTS.md Appendix A): all approved by the maintainer on 2026-11-26,
  the seccomp and probe rows as amended by the fix pass

### v0.1.0 fix pass (pre-release security review; local commit, not pushed)

- [x] **H1** filter-driver names: exact or refused (non-UTF-8 names disable status); fuzz-style sentinel test with
  control runs; the rule recorded in REQUIREMENTS.md §6
- [x] **M1** seccomp denies `socketpair()` too; the peer check's netlink socket is opened before the filter and
  reused, so `socket()` has no exception; SIGTERM shutdown and Git under the filter tested (also the musl binary)
- [x] **M2** ignore files capped: 256 KiB per file, 1 MiB and 5,000 rules per project; skipped files counted and
  reported; hostile-repository tests (unit and real daemon); worst-case memory measured
- [x] **M3** residual-risk text rewritten; `worker-src 'none'`; `Clear-Site-Data` evaluated and **not** sent
  (reasons in SECURITY.md)
- [x] **L1** remote URL credentials (scp-like form, `/` in a password); **L2** canonical home and boundaries;
  **L3** privacy mode hides sandbox notes and the path of a failed save; **L5** request-body timeout (`408`);
  **L6** work-tree search bounded by the discovery root, `.git` must be the user's
- [x] **L4** POSIX ACLs: documented as a limitation (not checked)
- [x] Probes that fail for an unexpected reason report `unverified` (status, doctor, log)
- [x] `ccwm … | head` ends quietly on a closed pipe; "too large to walk" says "partly watched"; table view uses
  the window width, Activity column has a fixed width
- [x] CI: test 5's network-namespace variant and `CCWM_REQUIRE_NETNS` removed; workflows linted (actionlint)
- [x] Info: I1, I2, I4, I5, I6 (documentation), I9 (message)
- [x] Left for later then, done in v0.1.1 (below): I3 (WebSocket send timeout / `biased` select), I7
  (`wal_checkpoint` result), I8 (session-file cap), the stricter `PUT /settings` checks of I6, the review's
  remaining test-coverage gaps (4–8), a limit on ignore rules across projects, `MemoryMax=` in the unit
- [x] Maintainer's review of the choices made during the pass: approved on 2026-11-26 — the 5,000-rule ignore
  limit, `notes_hidden`, `408` for a late body, exit status 0 on a closed pipe (ARCHITECTURE.md §14). Also verified
  by the maintainer on the real home: the real `claude` (2.1.332) passes its check under the `socket`/`socketpair`
  denial
- ~~Live reconfiguration of roots/exclusions/budget~~ — dropped (O1 approved as permanent)

---

## v0.1.1 — maintenance release (built 2026-11-26; local commit, not pushed, not tagged)

No new features. What was run is in ARCHITECTURE.md §13i; the spec changes are the last rows of REQUIREMENTS.md
Appendix A (all approved on 2026-11-26).

- [x] Session titles on cards and table rows are rendered so that they cannot be mistaken for a status: quoted
  and in italics, with a tooltip (and screen-reader text) that says "Session title". Seen in real use: an AI
  title worded like a status message (it said that a session was being resumed) read as the state of the
  project. UI only; checked in Chrome against a synthetic daemon
- [x] systemd unit: `MemoryMax=2G` and `MemorySwapMax=0`; verified with the real daemon in transient user units
  on Ubuntu 24.04 (limits in the cgroup, `oom-kill` and restart below the limit's need, a normal run under it);
  documented with how to override it (docs/service.md, docs/troubleshooting.md)
- [x] A limit on ignore rules across all projects (20,000), next to the limits per file and per project; files
  beyond it are skipped and counted. **Allocated by recency** (maintainer decision, 2026-11-26): the most recently
  active projects keep their rules, as a function of the projects alone (last activity, path between equals),
  not of the order of their walks; re-established after walks and at every scan, giving up before taking
  (`tree::RuleStore`, `Tracker::rebalance_rules`)
- [x] **Compiled ignore rules are cached** (maintainer decision, 2026-11-26): per ignore file, reused while its
  device, inode, size, modification time and change time are unchanged, dropped with the project. Repeated scans of the
  worst-case fixture keep memory flat in both builds (a test in `tests/process.rs`, run for the glibc and the
  musl target; the 20,000-rule measurement in docs/benchmarks.md). Before: a glibc build reached 1.66 GiB
- [x] Review items **I3** (WebSocket: revocation first, 5 s send timeout), **I7** (the WAL truncation's result
  is checked; a failed one is retried), **I8** (a session listing cut off at its limit removes nothing), **I6**
  (`PUT /settings` refuses broad roots and home as the session directory)
- [x] Test-coverage gaps **4–8** of the v0.1.0 review (the list is in ARCHITECTURE.md §13i)
- [x] The remaining scripts that tests write and run at once (`src/claude/cli.rs`, `tests/process.rs`,
  `tests/service.rs`) are written by a child shell (`synth::write_executable`)
- [x] Version 0.1.1; CHANGELOG; fmt / clippy / test (`CCWM_REQUIRE_LANDLOCK=1 CCWM_REQUIRE_LANDLOCK_ABI=8
  CCWM_REQUIRE_INOTIFY=1`) / cargo deny / gitleaks green; docs; one local commit
- [x] README: no changes wanted for now (maintainer, 2026-11-26); only the version in the install commands and
  the status line changed
- [x] Maintainer's decisions (2026-11-26): every "v0.1.1, needs approval" row approved; `MemorySwapMax=0`
  approved; `MemoryMax=2G` approved for now; the 20,000-rule limit approved, to be allocated by recency; the
  memory finding to be fixed in v0.1.1 with a rule cache; no README changes
- [x] The rule added with the allocation by recency — a scan of a project that lacks ignore rules because of
  the limit across projects does not move a known activity time — approved by the maintainer (2026-11-26);
  **superseded by the review's M2** (below).
  Scan-derived times only: watcher-observed changes in such a project update its activity as always
  (confirmed, tested in `tests/tracker.rs`, documented in REQUIREMENTS.md §5.2)
- [x] `st_ctime` (seconds and nanoseconds) in the rule-cache key (maintainer decision, 2026-11-26): a rewrite in
  place to the same size with the modification time restored is now seen; the known-limit note and its test
  updated
- [x] **The v0.1.1 review** (docs/reviews/v0.1.1-review.md; fixes decided by the maintainer, 2026-11-26; what
  was run is in ARCHITECTURE.md §13j):
  - [x] **M1** walks of part of a project's tree (new directories, polled subtrees) hold no more rules than the
    project; an ignore file they cannot take has the project walked whole. The M1 reproduction (24 directories
    of 4,900 expensive rules moved in together): peak 98.9 MiB (glibc) / 107.6 MiB (musl), was 2,138 / 2,462 MiB
  - [x] **M2** a project that lacks ignore rules is scanned with all of them, compiled for that walk alone, one
    project at a time (replaces the scan-only freeze); `ccwm status` shows "ignore rules limited"
  - [x] **L1** one full walk per project at a time; `contended` also above the limit. **L2** projects that left
    are forgotten by a list read after a mark, never one enrolled meanwhile. **L3** WAL truncation retries do
    not wait, warn once, and the first write after a start truncates. **L4** `OOMPolicy=continue`,
    `StartLimitIntervalSec=10min`, `StartLimitBurst=10` (verified in transient user units). **L5** the stop is
    sent before the reconciler is woken. **L6** the documents' wording
  - [x] Info: **I1** message; **I2** a cut-off listing removes gone sessions from the folders it listed
    completely, warns once, shows in `ccwm status`; **I5** files changed within 2 s of a read are not
    reused; **I6** the `/dev/shm` exception recorded in CLAUDE.md; **I7** the purge test kills its daemon on
    failure. **I3** and **I4** not done (below)
- [ ] Maintainer: push, CI, tag, the release workflow (docs/release-checklist.md)

After v0.1.1:

- [ ] **Tighten `MemoryMax=`** (2G is approved for now). With the rule cache the worst measured case is the
  kept rules plus one project's worth while a project that lacks rules is scanned with them (v0.1.1 review
  M2): 434 MiB in a glibc build, 381–392 MiB with a 480–492 MiB peak with the release binary, flat over
  repeated scans; no longer 0.8–1.7 GiB. Choose the lower value from a new measurement that also covers what is not in the
  benchmarks: `git status` children on very large repositories, and `claude --version`
- [ ] **v0.1.1 review I4**: the limits count rule lines whatever they cost; ordinary rules cost almost nothing.
  Weigh counting (or weighting more) only the rules that need a regular expression, together with the
  `MemoryMax=` change above
- [ ] **v0.1.1 review I3** (not done in v0.1.1: it changes the allocation model): the rules of a repository
  above several projects are compiled and counted once per project. Sharing those layers (one `Arc` per
  file across projects) would save memory; counting them once makes the shares no longer additive per
  project, which `RuleStore::rebalance` assumes

---

## v0.2 — Session activity indicator (REQUIREMENTS.md §21, ARCHITECTURE.md §11a, §13k, §15)

### Phase 1 — verification and design (2026-11-26; docs only, one local commit)
- [x] Hook events and input fields verified against Claude Code 2.1.332: `claude --help`, the hook documentation,
  the schemas embedded in the binary, one live `claude -p` run in `/tmp` (approved by the maintainer) — §11a
- [x] Where the pid comes from: no input field; `CLAUDE_PID` in the hook environment (verified live), checked as an
  ancestor of the socket peer (`SO_PEERCRED` + `/proc/<pid>/status`)
- [x] Readable inside ccwm's Landlock (ABI 8) + seccomp sandbox: `/proc/<pid>/status`, `stat` (start time),
  `cmdline`; `exe`/`cwd`/`environ` `EACCES`; `pidfd_open` works — throwaway probe with the real policy and filter
  (§13k)
- [x] Design in REQUIREMENTS.md §21 and ARCHITECTURE.md §15: `ccwm hook` and its message, states, liveness,
  restart, the three §14 answers, UI, filters, privacy, security, `ccwm hooks print`; spec changes in Appendix A;
  verdicts 9–12 in Appendix B
- [x] Maintainer's decisions (2026-11-26): design approved (O9) with O10 (the daemon walks to the nearest `claude`
  ancestor; `CLAUDE_PID` only a cross-check), O12 (verified in documentation and binary: `permission_prompt`
  exists ⇒ "needs approval" added), O13–O16 as proposed plus an "Open" filter, O17 (non-interactive sessions
  hidden by default, Settings toggle), a 100 ms budget for `ccwm hook` and a guarded snippet; every v0.2 Appendix
  A row approved. Left: O11 (phase 2, on the real home) and the choices for review (REQUIREMENTS.md §21.12)

### Phase 2 — build (go-ahead 2026-11-26; two stops; ARCHITECTURE.md §15)

#### Stop 1 — plumbing (built 2026-11-26; one local commit, not pushed)
- [x] `claude/hook.rs` (allowlist stdin parser, fixtures `tests/fixtures/hooks/2.1.332/` with canaries in every
  skipped field), `ccwm hook <Event>` (before clap, exit 0, no stdout, 100 ms socket budget, 1 s watchdog, 16 MiB
  stdin), `ccwm hooks print` (the guarded command for the nine events)
- [x] Socket op `hook.event` (32 KiB limit, shape and field validation, the peer's pid); the trace log names ops
  only
- [x] `presence/`: `ProcFs` (bounded reads, injectable root), the walk to the nearest `claude` with the
  `CLAUDE_PID` cross-check — both paths tested —, identity (pid, start time, boot id), non-interactive detection,
  the open-session store (open/closed, limit 256, counters), 5 s sweep; migration 6, restore at start; "Clear
  session index" clears it
- [x] Debug command `ccwm hooks events [--follow]` (maintainer request; REQUIREMENTS.md §21.10)
- [x] Tests: unit, `tests/hooks.rs` (fake `claude` tree, budgets, the guarded snippet under dash, restart, sweep,
  canaries in the trace log, database and debug output)
- [x] fmt / clippy / test green; one local commit; O11 steps for the maintainer
- [x] **O11 on the real home** (2026-11-26): the maintainer's runs, then a session-driven re-run at the
  maintainer's request with a scoped read of the test project's session files (ARCHITECTURE.md §11a). Decisions
  P1–P4 (REQUIREMENTS.md §21.12)

#### Stop 2 — after O11 (built 2026-11-26; one local commit, not pushed)
- [x] REQUIREMENTS.md §21 adjusted: §21.2a (recorded facts from the session file), "Needs approval · N min",
  the three `argv[0]` rules, the verified facts; ARCHITECTURE.md §11a (O11)
- [x] The state machine (`needs_approval`, `working`, `waiting`, `unknown`; stale `prompt_id`s; subagent events);
  the recorded facts with the current-turn rule; tracker resolution and re-resolution of the session's project
- [x] `[indicator] show_noninteractive` (live setting, Settings toggle)
- [x] API and WebSocket (`live` fields, `live=waiting|working|open`, `/stats`, `/service/status` `hooks`);
  `ccwm status`, `ccwm doctor`
- [x] UI: dot and label for four states, pulse, reduced motion, "Claude" column, detail panel, the three filters
  with counts, the minutes of "Needs approval"; privacy mode
- [x] Tests (§21.11): the state machine, aggregates, filters, API/WebSocket, fixtures per record shape, DOM
  helper tests
- [x] Docs: docs/session-hooks.md, README, SECURITY.md, configuration, troubleshooting, data retention;
  CHANGELOG 0.2.0; version 0.2.0
- [x] fmt / clippy / test green; synthetic daemon + real browser check; one local commit; report
- [x] **v0.2 review** (docs/reviews/v0.2.0-review.md, one local commit)

#### Fix pass — the v0.2 review and the maintainer's real use (built 2026-11-26; one local commit, not pushed)
- [x] L1 `SessionEnd` only from the owning process; L2 one process = one session (`SessionStart` closes the
  process's other sessions); L7 the client re-checked after the walk (`client_gone`); L8 ordered resolutions
- [x] L3, L4 documented as known limits (REQUIREMENTS.md §21.2, §21.6; docs/session-hooks.md), no code change
- [x] L5 no NSS lookup on the `ccwm hook` path (`strace` test); L6 the raw-invalid-UTF-8 test of the unread fields
- [x] Info: I1 `>/dev/null` in the snippet, I2 symlink warning, I4 the listen-queue test fails instead of hanging,
  I6 one list of refusal reasons, I7 `--follow` across a restart, I8/I9 documented, the CLAUDE.md tag drift
- [x] UI from real use: "Show live sessions first" (`[indicator] live_first`, default on; server-side leading
  keyset key), teal "waiting", magenta "needs approval", the card's indicator on its own line, contrast ≥ 4.5:1
  (node test)
- [x] CHANGELOG 0.2.0, docs; fmt / clippy / test green; musl indicator suites; real browser on a synthetic daemon
- [x] **Maintainer:** review; pushing, CI, tagging and the release (v0.2.0 published 2026-11-28)

## v0.2.1 — cards and release packaging (maintainer request 2026-11-28; built, uncommitted)

- [x] Cards: three labeled sections (Files, Git, Claude) on a neutral background, two lines each; "about 2 days
  ago" + "Estimated from file times — not seen live" instead of "≈"; the live state on its own line only while
  open; no source/monitoring tags (moved to Details: "Found from", "Watching"); footer Copy resume / Details / ⋯
  (Hide, Unhide, Forget); uniform heights
- [x] "Show hidden", "Hide"/"Unhide", Settings "Hidden projects"; API and config names unchanged
- [x] Table: Hide/Unhide/Forget in the same ⋯ menu
- [x] Light/dark, privacy mode, keyboard access for ⋯, contrast ≥ 4.5:1 (node test incl. the new `--section`);
  the missing card no longer dimmed (it was 3.01:1)
- [x] **Ship `docs/` in the release archive**: every file Git tracks under `docs/` (images and reviews included)
  plus `CONTRIBUTING.md`, `REQUIREMENTS.md`, `ARCHITECTURE.md`; a test follows every relative Markdown link inside
  the extracted archive
- [x] Session counts say "recorded" ("24 recorded sessions", "Sessions recorded", "N recorded sessions in
  projects", tooltip on `cleanupPeriodDays`); "· N open" on the live label with several open sessions (one
  `liveLabel` for render and minute counter); the table's Claude column 15rem
- [x] Last activity (newer of file change and latest session; file time without sessions) for the badge, the
  default sort ("Last activity, newest first"), the activity filter and the header counts ("active today"); a
  "Last file change" sort (`sort=file`); the badge underlined with a two-line tooltip on hover, keyboard focus
  and click, described for screen readers; "2 sessions open" for several sessions of unknown state
- [x] README screenshots and demo GIF regenerated (synthetic, privacy-checked); user guide, discovery, data
  retention, troubleshooting wording; REQUIREMENTS.md §4.5, §9, Appendix A; CHANGELOG 0.2.1; version 0.2.1
- [x] fmt / clippy / test (Landlock ABI 8, inotify required) / node / cargo-deny green; real browser on a synthetic
  daemon (ARCHITECTURE.md §13o)
- [x] **Maintainer:** committed (`1f59740`), tagged `v0.2.1`

## v0.2.2 — older Git, user folders (maintainer request 2026-11-29; committed, tagged `v0.2.2` at `516dc9e`)

Found testing v0.2.1 on a second machine (Ubuntu 22.04, Git 2.34.1).

- [x] **Safe mode for Git 2.26–2.40** (REQUIREMENTS.md §6): one `config --show-scope --get-regexp '^filter\.'`
  read; any repository-scoped `filter.*` key ⇒ `status_disabled_local_filters`; every global driver nulled; the
  attributes size guard (CVE-2022-23521 trigger: `info/attributes`, top-level and tracked `.gitattributes`,
  ≥ 100 MiB or not regular ⇒ `status_disabled_attributes_file`); `core.fsmonitor=` (empty) for every version
- [x] **Proven** (ARCHITECTURE.md §12, §13p): `tests/git.rs` parameterized by `CCWM_TEST_GIT`; 22/22 against
  upstream Git 2.26.0, 2.34.1 and 2.40.1 built from source (`scripts/build-old-git.sh`) and the system 2.43.0;
  safe-mode tests (scope rule, size guard, `strace` exec allowlist); mutations caught; CI job `git-safe-mode`
  (2.34.1)
- [x] UI: one Git notice in the header banner area, `ccwm doctor` ("safe mode"), `ccwm status` (`status:`);
  cards "status unavailable", the reason in Details; "with uncommitted changes" "—" + tooltip
  (`uncommitted_unknown` in `/stats`)
- [x] Home and the XDG user folders (`user-dirs.dirs`, English fallback) never project roots, the folder itself
  only; `user_folder` unassigned reason; projects that can no longer be roots (that, or below an exclusion)
  dropped at the next reconciliation like Forget, logged once
- [x] REQUIREMENTS.md §4.2, §4.3, §4.5, §6, §9, §16, §17, Appendix A; SECURITY.md; user guide, discovery,
  configuration; CHANGELOG 0.2.2; version 0.2.2
- [x] Follow-ups (2026-11-29): `--purge` example in the user guide §9; the unused state directory is no longer
  created (only as the runtime fallback's parent; not writable otherwise; purged when present); CHANGELOG 0.2.1
  dated; `-h`/`--help` and usage errors (exit 2) for `install.sh`/`uninstall.sh`; `ls-files` in test 5's exec
  allowlist
- [x] `GIT_NO_LAZY_FETCH` (2026-11-29): an offline probe at start; on a Git that ignores it, partial clones get
  neither `status` nor `log` (`partial_clone_no_lazy_fetch`) in every mode; no allowlist exception left; test 5
  against `CCWM_TEST_GIT` (2.26.0, 2.34.1, 2.40.1, system), also in CI's `git-safe-mode` job
- [ ] **Maintainer:** review (choices: ARCHITECTURE.md §14 "v0.2.2"); commit, push, CI (the new `git-safe-mode`
  job is unrun), tag 0.2.2, release; optionally `ccwm doctor` and the dashboard on the Ubuntu 22.04 machine

---

## v0.3.0 — session registry (REQUIREMENTS.md §22, ARCHITECTURE.md §16; approved 2026-11-30; merged and tagged 2026-12-03)

Branch `v0.3-registry` from `main` (`f720aa5`); one local commit per step, signed off, no AI attribution; never
on `main`, never pushed by the agent (CI runs on every push). **Review stops** after steps 1, 5, 8 and 10.
Step 0 (2026-11-29): the registry verified on the real home with `scripts/inspect-session-registry.py`
(ARCHITECTURE.md §16).

- [x] **Step 1 — spec:** REQUIREMENTS.md §4.1, §21.1, §21.7 first, then §7.2, §8, §11.5, §13, §18, §21.5–§21.11,
  the new §22 and Appendix A; SECURITY.md (the registry, the cross-check, the credentials residual risk);
  ARCHITECTURE.md §16 and the module map; this section. **→ Maintainer review (done 2026-11-30):** the exact `procStart`
  check accepted, the §22.13 choices accepted, the label renamed "Needs your answer", separate limits for
  non-interactive processes, the debounce capped at 500 ms; A4 by `strace` only.
- [x] **Step 2 — the checkpoint hash:** the hash of the bytes before the offset (migration 7) and the post-read check
  (`Outcome::Raced`); tests for a rewrite in place that grows the file (caught; a mutation that skips the hash
  comparison fails it), appends, short files, legacy checkpoints without a hash, the DB round trip
- [x] **Step 3 — reader:** `claude::registry` (allowlist, bounds, names, owner, validation, unknown values,
  cache); fixtures `tests/fixtures/registry/2.1.332/` with canaries, the untested values marked, a replay of step 0
  (67 events); `record::ObjectOnly<T>` shared with `claude::hook`; `dirfd::Stamp` (an `fstatat` that opens nothing);
  mutations of the owner check and of the one-object rule fail their tests
- [x] **Step 4 — identity:** `ProcFs::validate_registered` (alive, not a zombie, real and effective UID,
  `argv[0]`; `procStart` equal to `/proc` stat field 22 = `StartCheck::Exact`, else start ≤ `startedAt` + 2 s through
  `/proc/stat` `btime` = `StartCheck::Fallback`; `RegistryReject` gone/other_user/not_claude/reused/unverified);
  non-interactive by command line or `sdk-cli`; tests for suspend/resume, clock steps back and forward, slewing,
  spare processes (days), `USER_HZ` against `getconf CLK_TCK`; a mutation accepting any `procStart` fails them
- [x] **Step 5 — presence per process:** `store::Open` per process (`HookState` + `RegPart`, `Open::shown` with
  `Provenance`), `State::{NeedsInput, WorkingBackground}`, `registry_state`, `Store::apply_registry`, the limits
  (256 interactive + 64 non-interactive, overflow by kind), `Presence::{with_registry, refresh_registry,
  registry_status}`, the registry read before `restore` at start; migration 8; the downgrade checked against a
  v0.2.2 build (A2: exit 1, the message, the database unchanged); tests ported (`store/tests.rs`,
  `presence/mod.rs`, `tests/live_api.rs` with one process per session) and new (the resolution table, the six documented limits of `docs/session-hooks.md` as cases,
  the step 0 replay, migration 8, `tests/process.rs` downgrade refusal). **→ Maintainer review.**
- [x] **Step 6 — intake:** the watch on `<config dir>/sessions` (`Owner::Registry`, 100 ms of quiet, at most 500 ms
  after the first change, only `<pid>.json` names, never activity; queued before the monitor runs), reads in a
  task of their own (`Tracker::run_registry`: on a change, every 5 s, the watch asked for again while the
  directory exists without one, projects resolved for new processes); tests (`tests/watch.rs` with a paused
  clock — tokio `test-util`, dev only — and the process-level `tests/registry.rs`; `StepClaude` moved to
  `tests/common/claude.rs`); the registry benchmark (`scripts/bench.py --only registry`, glibc and musl)
- [x] **Step 7 — API, UI, `ccwm status`:** `/service/status` `registry` (the last read: state, files, accepted,
  refused by reason, unknown values, start-time fallbacks, other entries, time; the limit overflow by kind stays
  in `hooks`); "Waiting for me" with needs input (already in `LiveFilter`, now tested at process level); the UI
  labels "Needs your answer" (magenta, minutes) and "Working (background task)" (purple, steady), classes, the
  provenance in every tooltip, the approval note only with a hook's state (`urgentLabel`, `URGENT_SINCE`,
  `PROVENANCE`, `refreshUrgentLabels`); `ccwm status`: an "open sessions" line (every source), a registry line,
  the hook line labelled "hooks (fallback)"; node, unit and process-level tests
- [x] **Step 8 — the config-dir read rule:** `covered` / `narrow` / `broad`, reported in `/service/status`,
  `ccwm status` and `ccwm doctor` (the root hidden in privacy mode); a recreated `sessions/` under the narrow rule
  reported "unreadable — restart ccwm"; `tests/sandbox.rs` (real policy, real reader). A4: no `strace` of the real
  `claude` (maintainer, 2026-12-01); the maintainer checks by hand whether `sessions/` survives. **Approved.**
- [x] **Step 9 — doctor:** the registry line; `--cross-check` (CLI-side `claude agents --json`, the `registry.view`
  socket op, a fresh read before and after; counts and field names only); tests against a stand-in `claude`.
  A5 (the maintainer, 2.1.334): `claude agents --json` writes nothing under the config directory
- [x] **Step 10 — docs and release prep:** `docs/live-sessions.md` (was `session-hooks.md`, a stub stays),
  how-it-works, user guide, troubleshooting, README, data retention, configuration, SECURITY.md, benchmarks;
  CHANGELOG 0.3.0 (with the downgrade note); version 0.3.0; the release archive without `docs/plans/`;
  ARCHITECTURE.md §13q "what was run"; the real-home checklist (docs/plans/v0.3.0.md). **→ Maintainer review**, then a fresh structure-only snapshot
  (`scripts/inspect-session-registry.py snapshot`; Claude Code is now 2.1.334) confirming the registry format is
  unchanged from step 0, then the real-home check (the step 0 sequence against ccwm, plus a suspend/resume)
- [x] **Follow-ups (2026-12-02):** the idle benchmark and its two fixes (`9e3384f`, `5bea025`, `3ebfac3`), table
  headers that wrap, the 2.1.334 snapshot (unchanged; fixtures `tests/fixtures/registry/2.1.334/`), durations on
  the timed states (minutes, then hours), long live labels ending in "…", the A5 wording, the hooks line by the
  registry's state
- [x] **The real-home check (the maintainer, 2026-12-02, Claude Code 2.1.335): passed**, without hooks (approval →
  working at once, needs your answer, Esc, a restart restoring the states, "· 2 open", suspend/resume). A4: `sessions/`
  persists with no Claude Code running.
- [x] **Maintainer (2026-12-03):** CI passed on the branch; merged into `main` (`2dac5c5`, PR #1); tagged `v0.3.0`.
- [x] **Maintainer:** the release workflow: the GitHub release "ccwm v0.3.0" (`ccwm-0.3.0-x86_64-unknown-linux-musl.tar.gz`, `SHA256SUMS`) published 2026-12-03 02:11 UTC — seen with `gh` 2026-12-03

---

## v0.4.0 — dashboard redesign (REQUIREMENTS.md §23, ARCHITECTURE.md §17; approved 2026-12-03; in progress)

Branch `v0.4-ui` from `main` (`316a6a4`); one local commit per reviewable step, signed off, no AI attribution;
never on `main`, never pushed or tagged by the agent. **Review stops:** stop 1 (Phase 1, approved 2026-12-03),
stop 2 after step 3, stop 3 after step 9, stop 4 after step 11. The Playwright script (outside the repository) is
re-run and reported at every stop. Plan: `docs/plans/v0.4.0.md`; design record: `docs/design/v0.4/`.

- [x] **Stop 1 — Phase 1:** re-audit, concept C, mockups, the re-check against the brief; approved 2026-12-03.
- [x] **Step 0 — re-read** of README, ARCHITECTURE.md, SECURITY.md, `docs/`, the UI tests (2026-12-03); findings in
  the design record §16, decisions §17.
- [x] **Step 1 — spec** (`327144c`): REQUIREMENTS.md §23 (+ §0, §7.3, §9, §10, §11, §12, §21.8, §22.10, Appendix A);
  ARCHITECTURE.md §17 (+ two stale lines); this section; the plan; `docs/design/v0.4/`; `docs/design/` out of the
  release archive (`package-release.sh`, `tests/service.rs`); the user guide's broken `#turn-it-off` link.
- [x] **Step 2 — tokens:** the design tokens in `app.css` (surfaces, lines, text, accent, focus, state colours, type,
  spacing, radii, fonts) and every existing rule moved onto them; every text colour ≥ 4.5:1 on every surface and every
  font size a token ≥ 12 px (node tests); no layout change. The icon builder and new components come with their first
  use (step 3 on).
- [x] **Step 3 — app shell:** sidebar (counts, the rail, the fold remembered), status block (service, discovery,
  sandbox, live-source line with "Why?", version, Theme menu, Privacy, Scan now, Sign out), notice slot (one notice by
  severity, deferred while the pointer or focus is in the page), hash router (only `#bt=` removed), Settings in the
  shell (Sign out), footer; the slot keeps its height and "disconnected" never waits (stop 2 review). The `table`
  default moved to step 6 (stop 2 review). "Jump to… Ctrl K" and the Keyboard shortcuts switch
  come with the palette and the shortcuts (step 10): until then they would control nothing. **→ Review stop 2.**
- [x] **Step 4 — B1:** `prompts=0|1` (default `0`) with its tests; `not_requested`; Copy resume reads no session
  file; the v0.3.0 details dialog asks `prompts=1` until step 7. B2 and B3 each their own commit, only if approved.
- [x] **Step 5 — keyed rendering:** the store by id, in-place patches, reconciliation, deferred reordering
  ("Order updated · Apply"), delegated actions and tooltips, the disconnected labels ("as of HH:MM", muted).
- [x] **Step 6 — Projects table:** toolbar, Filters and Sort menus, chips, column sets, row keyboard, widths;
  `ui.default_view` default `table` (from step 3, stop 2 review).
- [x] **Step 7 — details panel:** non-modal beside the list (over it below 1,200 px), §23.5's sections, Show last
  prompt (B1), open sessions matched by id with "started HH:MM", the second-copy warning, Esc with focus return.
  No pid (B3 declined at stop 3). **→ Review stop 3** (moved here from after step 9 by the maintainer, 2026-12-03),
  approved with two fixes: "N more open sessions"; the toolbar stays on one line with the panel open.
- [x] **Step 8 — Overview:** the default route; Waiting for me, Working and Also open, Continue where you left
  off, Uncommitted changes; the subtitle's tooltips. **→ Review stop 3a** (added at stop 3, 2026-12-03).
- [x] **B2 — is the latest recorded session open** (approved at stop 3a): `sessions.latest.live` (a state, no id),
  the title in Waiting for me rows only then, the definite second-copy note; a privacy-mode test.
- [x] **Step 9 — cards:** flat, the live line, Details first while open, equal heights; content tooltips through the
  shared popover. (Steps 9–11 run to stop 4.)
- [x] **Step 10 — palette and shortcuts** (with "Jump to… Ctrl K" and the Keyboard shortcuts switch, moved from step 3).
- [x] **Step 11 — validation and docs:** the full Playwright run, timings, `bench.py`, README and user-guide images,
  docs, CHANGELOG 0.4.0, version 0.4.0. **→ Review stop 4** (before/after screenshots). Stop 4 (2026-12-04): fixes
  (notice slot in the heading row, expanding search beside the panel, steady card footers, one timestamp format, one
  live-time convention, named rail status dots, icon tools), images from a demo dataset, the archive built locally,
  token rotation tested. Real-data review (2026-12-04): larger type, Open sessions in the sidebar, every waiting
  project on the Overview (with "since"), Copy resume never copies in privacy mode, images in a neutral home → the
  maintainer pushes `v0.4-ui` and opens the PR.
- [x] **Polish round** (2026-12-04, the maintainer's real-data review of `4fb04b8`; new commits on the pushed branch):
  the width up to the details panel and cards in more columns, a disabled-looking Copy resume, one-line Uncommitted
  tiles, compact Waiting rows (the title only for the session in the row's state), no underline on relative times,
  no activity value selected under a sidebar filter, the panel's hierarchy, no commit line on cards, a 16 px body;
  a page overflow from a cut path's screen-reader copy fixed; images re-shot.
- [x] **Polish round 2** (2026-12-04, the maintainer's real-data use): the status block at 14 px, status lines only;
  Scan now and a labelled privacy toggle in the heading row, the theme in Settings and the palette, Sign out in
  Settings; resizable sidebar and details panel (separators, clamped so the table fits, remembered); the Claude column
  sized to its longest label; the page a step darker than its panels, 18 px icons, 32 px controls; images re-shot.
- [x] **Polish round 3** (2026-12-04, frontend only): the panel at 384 px; Git counts never clip ("N changed", then
  wrap); theme menu and Sign out in the heading row (quiet) and in Settings; live labels wrap; name tooltips only when
  cut; cards ≥ 20rem; Details filled only where a session waits for the user; no Copy resume without a session (space
  kept); the Overview in two columns where it has room; the fold control beside the name; the Waiting count coloured
  when above 0; images re-shot.
- [x] **Polish round 4** (2026-12-04, an external review; frontend only): filtered views lead with the matching state
  and are headed by the filter; every Copy resume names the session it resumes and copies only it, none on a Waiting
  row whose waiting session is not the latest; the palette searches every project (exact names first, short paths
  for duplicates, a heading per kind, Esc back to the invoker); "Live session" and "No open session"; cards with the
  session context first and the selected card marked; the panel's header in view; search a field beside the panel;
  images re-shot. Deferred: empty-palette suggestions, shrinking card rows, the "View session" label.
- [x] **v0.4.0 final** (2026-12-05, the freeze lifted for this only; frontend only): the sidebar at 272 px (name 18 px
  bold, 15 px items in 40 px rows, an accent bar on the current page, the Waiting pill, Settings at the foot above one
  13 px status card); a labelled "Dark" theme switch instead of the theme menu (System in Settings, reflected); the
  activity segment also folds into its menu below 1,024 px of toolbar; the 1,280 px table re-checked, both themes;
  images re-shot.

## v0.4.1 — fixes from real-home use (REQUIREMENTS.md §24, ARCHITECTURE.md §18; approved 2026-12-09; merged 2026-12-09)

Plan: `docs/plans/v0.4.1.md`. Branch `v0.4.1` from `main` `e88ac76`; one signed-off commit per step. Merged into `main` by PR #5 (`668101d`) without step 8; CI added serde_json 1.0.157 (RUSTSEC-2026-0649, -0650, -0659). Step 8, if step 0 allows it, comes in a later release.

- [ ] 0 The maintainer: what a `claude -p` session records as `entrypoint` (structure-only; gates step 8)
- [x] 1 Spec and plan
- [x] 2 SECURITY.md: the private reporting route (item 11)
- [x] 3 Submodules at another commit count as modified (item 3)
- [x] 4 Privacy mode hides branches, commit subjects and file names (items 4, 8)
- [x] 5 The details panel lists every open session (item 5)
- [x] 6 Days and dates for long waits (item 7)
- [x] 7 A state's start survives a restart, or says "at least" (item 1)
- [ ] 8 The latest interactive session (item 10; gated on step 0)
- [x] 9 Addresses for Uncommitted and Missing; filters last for a visit (items 2, 9)
- [x] 10 The details panel closes on a page change (item 6)
- [x] 11 Release docs, version 0.4.1, handoff

## Backlog — v0.2 and later (REQUIREMENTS.md §18; **do not implement in v0.1**)

- [ ] Full session history, expandable conversations, resume for older sessions
- [ ] CLAUDE.md rendering (pulldown-cmark + ammonia, server-side sanitization)
- [ ] Project notes, pending tasks, next steps, tags, custom descriptions
- [ ] Git commit history view, file activity timeline
- [ ] Pinning, pins-first mode, advanced filters, sort by discovery date
- [ ] Full-text session search (FTS5)
- [ ] Manual project split/merge overrides
- [ ] Project-name anonymization in privacy mode
- [ ] Data export
- [ ] Local usage statistics (local only, no telemetry)
- [ ] ARM64 (aarch64-musl) release binaries on native runners
- [ ] Additional AI coding assistants (introduce the provider abstraction then)
- [ ] macOS and Windows support
- [ ] Keep Claude Code's config directory out of the daemon's read set under a home root (v0.3, instead of narrowing; REQUIREMENTS.md §18): a rule per child of home, or `READ_DIR` on home plus a `READ_FILE` per child file (`~/.gitconfig` still granted as a file)
- [ ] Git `core.excludesFile` (the user's global ignore file) in the activity rules (maintainer request, post-v0.1)
- [ ] Display of `pr-link` records (the session's pull request) in the detail panel (maintainer request, post-v0.1)
- [ ] **Session activity indicator — the v0.2 headline** (extends the "Claude running" indicator deferred from M3.1; maintainer, 2026-11-25): opt-in Claude Code hooks `SessionStart`/`SessionEnd` and `UserPromptSubmit`/`Stop` call a `ccwm` subcommand that reports `session_id`, `cwd`, `pid` over the Unix socket. States: dim steady dot = session open, waiting for input; bright, gently pulsing dot = Claude working on a turn; no dot = no open session. Liveness from `/proc/<pid>/status` (+ `cmdline`); never inferred from file or session activity; a text label is always present; the pulse is off under `prefers-reduced-motion`; filters "Waiting for me" and "Working". ccwm documents the hook config and never edits `~/.claude`. First: verify the event names and input fields against the installed Claude Code version (ARCHITECTURE §14) — **done in v0.2 phase 1; see the v0.2 section above**
