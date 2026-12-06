# Benchmarks

Measured on 2026-11-24 with `scripts/bench.py` against a release build of the M4 tree (`ccwm 0.1.0`, built
from `93f6d2f` plus the uncommitted M4 changes). Synthetic data only (REQUIREMENTS.md §19): no real home, projects
or sessions were involved. The targets (§15) are idle CPU under 1 % averaged over 10 minutes, and RSS under
50 MB with 200 projects. Every number below was measured once on this host. Treat them as one data point,
not a guarantee for other machines.

## Host

| | |
|---|---|
| CPU | Intel Core i7-8700K @ 3.70 GHz (6 cores / 12 threads) |
| Memory | 62.6 GiB |
| OS / kernel | Ubuntu 24.04.4 LTS, Linux 7.0.0-34-generic |
| Storage | NVMe, ext4 (`/tmp` is on it, not tmpfs) |
| inotify | `max_user_watches` 65536 (so ccwm's default budget is 16384) |
| Load | a normal desktop session; other programs held ~109 of 128 inotify instances |

## Method

`scripts/bench.py --bin target/release --projects 500 --idle 600 --budget 1000 --sessions-mb 500`, plus a
separate `--only projects --projects 200 --idle 600` run. Both ran at the same time, in separate synthetic
environments. Each scenario:

1. generates a synthetic environment with `ccwm-synth` under `/tmp`;
2. gives every bulk project a small tree (7 folders, 16 files, `.gitignore`), and makes every fifth one a real
   Git repository with one commit;
3. starts the real `ccwm serve --port 0`, measuring from the moment of the process spawn.

CPU is the daemon's `utime + stime`, plus its reaped children (Git), from `/proc/<pid>/stat`. Memory is
`VmRSS` / `VmHWM` from `/proc/<pid>/status`. Watch counts and scan progress come from the daemon itself over its
Unix socket, and the burst check uses the HTTP API, signed in like a browser. "Quiet" means the daemon and its
children used no CPU for 5 s. The quiet window itself is not counted in the times below. The page cache was
warm: files were read right after they were written, and dropping caches needs root.

## Results

### Projects: discovery, memory, watches, idle

| | 200 projects | 500 projects |
|---|---|---|
| projects found (incl. the 8 fixture projects) | 208 | 508 |
| folders visited by the first scan | 1,828 | 4,528 |
| first scan finished after start | 0.18 s | 0.36 s |
| CPU quiet after start (Git status of every repository done) | 0.68 s | 1.87 s |
| CPU used until quiet (daemon / Git children) | 0.31 s / 0.39 s | 0.77 s / 1.03 s |
| inotify watches (budget 16,384) | 1,870 | 4,630 |
| projects watched / partly watched / polled | 209 / 0 / 0 | 509 / 0 / 0 |
| RSS after start (peak) | **17.6 MiB** (17.6 MiB) | 21.4 MiB (21.4 MiB) |
| threads | 25 | 25 |
| **idle CPU over 600 s** | **0.02 s = 0.003 % of one core** | **0.06 s = 0.01 % of one core** |
| RSS after the idle window | 16.4 MiB | 20.4 MiB |
| SIGTERM to exit | 0.02 s, exit 0 | 0.03 s, exit 0 |

Both targets are met with a wide margin: RSS 17.6 MiB against < 50 MB at 200 projects, and idle CPU
0.003–0.01 % against < 1 %. The 600 s window can include the one scheduled reconciliation
(`scan_interval_secs = 600`).

**Found and fixed by this benchmark.** The first run peaked at **517 threads** and 30.7 MiB at 500 projects,
because every Git refresh parked a blocking-pool thread while it waited for a database read connection. The
reader now takes an async permit per connection first (ARCHITECTURE.md §5). That run gave 25 threads and
21.4 MiB.

### Burst: 10,000 files created at once (500 projects, 20 each)

| | |
|---|---|
| time to write the files | 0.41 s |
| daemon quiet again after the burst started | 2.91 s (including the 2 s debounce) |
| CPU used by the daemon for the burst | 1.52 s |
| inotify queue overflows | 0 |
| projects showing the new *observed* activity | 500 of 500 |
| peak RSS during/after the burst | 25.0 MiB |

### Watch exhaustion and recovery (500 projects, `watch.budget = 1000`)

| | |
|---|---|
| watches in use | 1,000 (the budget) |
| projects watched / partly watched / polled | 3 / 506 / 0 — every project root is watched first (breadth first), so nothing is fully polled |
| DEGRADED | no (partly watched is normal operation) |
| reconciliation (`scan.refresh`, polls the unwatched subtrees) | 0.2 s |
| then: 400 projects deleted, two reconciliations (0.1 s each) | 931 watches; 109 watched / 0 partly watched / 0 polled — the refused subtrees were re-watched as budget freed up |

The kernel limit itself (`max_user_watches`) was not exhausted: raising or lowering it needs root. The
budget path is the same code (`ENOSPC` is handled like a full budget; see `tests/watch.rs`).

### Sessions: ~500 MiB of synthetic session files

The files use the verified record shapes (ARCHITECTURE.md §11): typed prompts, assistant text and thinking,
`tool_use`, tool results with `toolUseResult` (most of the bytes), system and `file-history-snapshot`
records, and an `ai-title` at the end. There were 93 files: one of 60 MiB (the largest real file seen was
76 MB) and 92 of 2–8 MiB, 506 MiB in total, plus the 7 fixture sessions.

| | |
|---|---|
| all 100 sessions indexed after start, from an empty database | 0.46 s |
| CPU (daemon + Git children, including discovery and Git of the 58 projects) | 0.40 s |
| peak RSS | 14.2 MiB |
| restart (checkpoints: nothing re-parsed): first scan finished | 0.14 s, CPU 0.32 s |
| 8 MiB appended to the largest file: refresh | 0.1 s, CPU 0.03 s |

The parse is cheap because the allowlist parser skips the large strings (tool results, assistant text)
without materializing them. Most of the CPU above is the daemon's normal startup work, which a restart that
parses nothing also costs. A separate check (`--sessions-mb 120 --keep`, then reading the index) confirmed
that every file was parsed to its last byte: the checkpoint offset equals the file size, the checkpoint is
not partial, and the end-of-file title was stored. With a cold page cache, reading 500 MiB from disk would
add the storage's read time. That was not measured.

### Ignore rules at their limits

Measured on 2026-11-26 with `ccwm 0.1.1` after the fixes of its review (`scripts/bench.py --only ignore`),
on the same host. This is not normal use: it is the most that ccwm's limits on ignore files allow (256 KiB
per file, 5,000 rules per project, 20,000 rules for all projects), with rules that all need a regular
expression — the expensive kind; ordinary rules such as `target/` or `*.log` cost almost nothing. Six
projects, each with a `.git` and a `.gitignore` of 5,000 rules of the shape `*1x7?b[c-d]*.x`, so four
projects fill the limit across projects and two lack their rules. Two builds: `target/release` (glibc)
and the static `x86_64-unknown-linux-musl` binary that releases ship.

| | glibc build | musl binary (release) |
|---|---|---|
| ignore files skipped / rules kept | 2 / 20,000 | 2 / 20,000 |
| first scan finished after start (the rules are compiled in it) | 8.3 s | 10.6 s |
| RSS with every project watched (peak) | **433.4 MiB** (433.4 MiB) | **392.0 MiB** (491.9 MiB) |
| every project polled (`watch.budget = 1`): ten more scans, each | 2.5–3.2 s | 2.8–3.6 s |
| RSS after the first and after the tenth of those scans | **432.9 MiB → 434.1 MiB** | **381.6 MiB → 381.5 MiB** |
| peak RSS in that run | 434.1 MiB | 479.9 MiB |

The kept rules take 17–20 KiB each, and that stays: the compiled rules of an ignore file are kept and
used again until the file changes (its device, inode, size, modification time or change time), so a scan
of projects whose ignore files are as they were compiles nothing for them. Polled projects are the case
that shows it: they are walked again at every scan.

**The two projects without their rules** are scanned with all of them all the same (v0.1.1 review M2): at
every scan that walks them, their rules are compiled for that walk alone, one project at a time, on one
thread of their own, and dropped. That is what the scans cost now (2.5–3.6 s instead of 0.1 s), and the
memory above the kept rules: one project's worth, about 100 MiB here. The musl binary gives it back after
each walk (381.5 MiB between scans, 479.9 MiB at the peak). The glibc build keeps it in that thread's
arena and uses it again for the next such walk: 433–434 MiB, flat. Before the walks had a thread of their
own, they ran on the blocking pool's changing threads, and the glibc build kept one more project's worth
per scan: 428 MiB after start, 1,042.5 MiB after ten scans, still growing (the musl binary was flat then
too: 381.6 MiB, peak 479.7 MiB). Until the review, such a project was not scanned with its rules at all,
and its activity stayed where it was (the first table of 0.1.1: 343.7 MiB glibc, 391.4 MiB musl, 0.1 s per
scan).

**Directories moved into a project** (v0.1.1 review M1; release builds of the review's commit and of the
fix, the review's reproduction: one watched project, 24 directories that each hold a `.gitignore` of 4,900
such rules, moved in together):

| | before the fix | after |
|---|---|---|
| glibc: RSS before, peak, 30 s later | 14.5 MiB, **2,138.3 MiB**, 1,788.4 MiB | 14.9 MiB, **98.9 MiB**, 96.6 MiB |
| musl: RSS before, peak, 30 s later | 11 MiB, **2,462 MiB**, 21 MiB (the review's run) | 11.1 MiB, **107.6 MiB**, 103.1 MiB |
| ignore files reported as skipped | 0 | 23 |

Each new directory used to be walked with what the limit left the project, on a blocking thread of its
own, so 24 of them compiled 24 times 4,900 rules at once. Now such a walk holds no more rules than the
project and compiles none; the project is walked again once, which reads the first file (4,900 rules, about
85 MiB) and skips the other 23 within the project's limit of 5,000 rules.

**Before the rules were cached** (the first 0.1.1 build, same fixture) every such scan compiled all 20,000
rules again, 5–6 s each, next to the ones they replaced. The musl binary gave the memory back (peak 775 MiB,
395–399 MiB after each scan). The glibc build did not: 672, 1,002, 1,332 and 1,661 MiB after scans 1 to 4.
With a smaller set (6 projects of 500 such rules, about 60 MiB kept) the glibc build reached 633 MiB after
30 scans. That measurement is why the cache exists.

The same check is a test (`tests/process.rs`, four polled projects of 400 such rules, twelve scans, memory
must not grow by more than 4 MiB): it passes for the glibc and for the musl target, and fails with reuse
switched off (99 MiB → 244 MiB in ten scans, glibc). Not measured: a pattern built to make the matcher
itself use as much memory as it can; ignore files that change at every scan (each change compiles that
file again, next to the rules it replaces, one project at a time).

The systemd unit carries a hard limit all the same, `MemoryMax=2G` with `MemorySwapMax=0`
([service.md](service.md#the-unit)): far above normal use (17–26 MiB in the tables above) and above this
worst case (about 490 MiB at the peak). With the cache it can be lower; that is planned (ROADMAP.md). A short re-run of the
500-project scenario with 0.1.1 gave 21.6 MiB after start and a 25.8 MiB peak in the 10,000-file burst
(0.1.0: 21.4 and 25.0).

### Idle with open Claude Code sessions (v0.3.0)

Measured on 2026-12-02 with `scripts/bench.py --only idle` (release builds, glibc), on the same host, four runs at
a time in separate synthetic environments. The method of the projects table above: 200 projects (every fifth a
Git repository), the daemon started and left until quiet, then 600 s in which nothing is done to it, which
includes the one scheduled reconciliation (`scan_interval_secs = 600`; it ran Git in none of the runs). Fake
Claude Code processes (`bash` started under the name `claude`, never the real binary) each have their
`sessions/<pid>.json`, state idle; with none, the `sessions` folder exists and is empty. Every project was
watched (1,870 watches) and, in 0.3.0, the registry folder too; `bench.py` now refuses a run where it is not so
(below).

Final build (`3ebfac3`), the four runs together:

| | ccwm | Claude Code processes | idle CPU over 600 s | context switches of the runtime's threads |
|---|---|---|---|---|
| | 0.2.2 (no registry: the files are ignored) | 0 | 0.07 s = 0.012 % of one core | 398 |
| (a) | 0.2.2 | 32 | 0.05 s = 0.008 % | 400 |
| (b) | 0.3.0 | 0 | 0.09 s = 0.015 % | 764 |
| (c) | 0.3.0 | 32 | 0.50 s = 0.083 % | 785 |

Earlier the same day, the builds before the two changes below (four runs together, then again):

| | ccwm | Claude Code processes | idle CPU over 600 s | context switches |
|---|---|---|---|---|
| (a) | 0.2.2 | 32 | 0.03 s = 0.005 % | 402 |
| (b) | `5bea025` (two 5 s timers) | 0 | 0.07 s = 0.012 % | 929 |
| (c) | `5bea025` | 32 | 0.42 s = 0.070 % | 1,024 |
| (c) | `b41a2d2` (every process checked in full every 5 s) | 32 | 0.92 s = 0.153 % | 1,041 |

CPU is counted in 10 ms ticks: (a) and (b) are 3 to 9 ticks in ten minutes, and the same build varies by a few
ticks from run to run (0.2.2 with 32 processes: 0.03 s, then 0.05 s). Without open sessions, 0.3.0 idles like
0.2.2. The 0.003 % of the projects table (0.1.0) predates the 5 s sweep of open sessions that 0.2 added.

- **Every process checked in full every 5 s** (until `5bea025`): four `/proc` reads per registered process
  per read. Now a file unchanged since its last check, whose process has the same pid and start time, gets
  one `/proc/<pid>/stat` read (REQUIREMENTS.md §22.4): (c) 0.92 s → 0.42–0.50 s.
- **Two 5 s timers** (until `3ebfac3`): the presence sweep (0.2) and the registry read woke the daemon twice
  per interval. One timer now runs both, in one call on the blocking pool: (b) 929 → 764 context switches. The
  rest above 0.2.2's 400 is that call's hand-off to the blocking pool (0.2.2 swept on the runtime's thread).
- **What (c) still costs**, per 5 s and 32 processes: a listing of the folder and a `stat` of each file, then
  two `/proc/<pid>/stat` reads per process (the sweep's and the registry's), about 4 ms of CPU.

**Measured wrongly first.** The first runs of this comparison, the same day, gave 0.12 % for (a) and (b) and
0.25 % for (c): other programs held all of this user's inotify watches (65,554 of `max_user_watches` 65,536), so
every synthetic daemon got one or two and polled all its projects. Those numbers measured polling. Since
`9e3384f` `bench.py` stops with an error when a project is polled or partly watched, or the registry has no
watch.

### Session registry (v0.3.0)

Measured on 2026-12-02 with release builds of `3ebfac3` (`scripts/bench.py --only registry`), on the same host,
everything watched. 32 fake Claude Code processes, each with its `sessions/<pid>.json` written the way Claude Code
writes it (a new file renamed over the old one), in a synthetic config folder with the 8 fixture projects.

| | glibc build | musl binary (release) |
|---|---|---|
| idle CPU over 60 s (3 and 6 ticks) | 0.03 s = 0.05 % of one core | 0.06 s = 0.10 % |
| RSS while idle | 15.9 MiB | 12.1 MiB |
| one file rewritten → the new state in the HTTP API (40 changes, the API polled every 5 ms): median, p95, max | 106, 109, 111 ms | 115, 118, 119 ms |
| all 31 other files rewritten every second for 30 s: CPU | 2.2 % of one core | 2.7 % of one core |
| RSS after that | 16.6 MiB | 12.2 MiB (peak 12.5 MiB) |

100 ms of each latency is the quiet window ccwm waits for before it reads (REQUIREMENTS.md §22.7). Rewriting
every file every second is far more than Claude Code does (a file changes when its session changes state), and
every rewritten file gets the full check. That test gave 1.2–2.7 % over the builds and days it was run (1.6 % /
1.2 % on the step 6 build on 2026-12-01; on 2026-12-02 the step 6 build 2.0 % and later builds 1.8–2.7 % under the
same load): the host's load, not the code. (An earlier version of this table, measured the same morning, said
0.12 % / 0.17 % idle; whether its 8 projects were all watched then was not checked.)

### v0.4.0: the redesign, against v0.3.0 on this host (2026-12-03)

v0.4.0 changes the dashboard and two API details (prompts on request; whether a project's latest session is the
open one, one more column in the project query). Both release builds (v0.3.0 from `git archive v0.3.0`) ran
`scripts/bench.py` with the defaults, one after the other, nothing else running; then the ignore scenario twice
more each, alternating, because its first numbers differed.

| | v0.3.0 | v0.4.0 |
|---|---|---|
| 500 projects: first scan / CPU quiet after start | 0.36 s / 1.87 s | 0.46 s / 1.97 s |
| RSS after start | 22.5 MiB | 22.4 MiB |
| idle CPU over 600 s | 0.08 s (0.013 %) | 0.11 s (0.018 %) |
| burst of 10,000 files: settled after / CPU | 2.93 s / 2.0 s | 2.91 s / 1.83 s |
| watch exhaustion: a reconciliation | 0.3 s | 0.2 s |
| ~506 MiB of sessions: indexed / CPU / peak RSS | 0.66 s / 0.50 s / 15.6 MiB | 0.66 s / 0.56 s / 15.9 MiB |
| ignore rules at their limits: first scan (three runs) | 7.78, 7.68, 7.88 s | 9.89, 8.17, 7.58 s |
| ignore: RSS after ten polled scans | 434.3 MiB | 434.0 MiB |
| registry, 32 processes: idle CPU over 60 s | 0.03 s | 0.06 s |
| registry: file change to API, median / p95 | 109.0 / 116.4 ms | 110.1 / 114.0 ms |
| registry: every file rewritten each second, CPU | 2.01 % | 1.94 % |

No regression beyond run-to-run noise: the code the ignore scenario exercises is unchanged, and v0.4.0's
three runs spread around v0.3.0's (7.58–9.89 s against 7.68–7.88 s); the idle differences are 0.03 s.

**The frontend** (v0.4.0; Playwright's Chromium against a debug-build daemon in `ccwm-synth`, 1,280 × 800):

| | 109 projects | 509 projects |
|---|---|---|
| page load to the table's rows | 176 ms | 175 ms |
| a live update of one project (a file changed): long tasks, the longest | 3–4, 87–115 ms | 3, 85–133 ms |
| Projects to the Overview | 81–95 ms | 71–74 ms |

Three runs each (the later ones during full Playwright runs, 2026-12-03 and 12-04). The table shows 100 rows a page;
the store holds every project (`loadAll`), so a live update re-renders one page's rows in place (`morph`); the
longest task was 133 ms.

## Reproducing

```bash
cargo build --release --bins
scripts/bench.py --bin target/release                        # ~15 minutes (10 of them idle)
scripts/bench.py --bin target/release --idle 0 --only burst,exhaustion
scripts/bench.py --bin target/release --only ignore          # the ignore-rule limits, about two minutes
scripts/bench.py --bin target/release --only registry        # the session registry, about two minutes
scripts/bench.py --bin target/release --only idle --projects 200 --idle 600 --idle-processes 32   # idle with open sessions
```

The directories-moved-in measurement is the procedure in the appendix of
[reviews/v0.1.1-review.md](reviews/v0.1.1-review.md) (M1); it is not part of `bench.py`.

The script prints one JSON document (host, method, every measurement). Keep raw results out of the
repository (`/bench-results/` is gitignored).
