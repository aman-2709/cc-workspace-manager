#!/usr/bin/env python3
"""Structure-only inspection of Claude Code's per-process session files (<config>/sessions/<pid>.json).

THE MAINTAINER RUNS THIS SCRIPT AND PASTES THE OUTPUT BACK. The coding agent must not run it on real
files (REQUIREMENTS.md section 19); it is tested only against synthetic directories.

Purpose: settle, before ccwm reads these files, whether Claude Code keeps their `status` / `waitingFor`
fields up to date while a session runs, which sessions write a file at all, and what a crash leaves.

What it prints (one JSON object per line, keys sorted):
  * a label per file (P1, P2, ... in order of first sight) -- never the pid, the file name or a path;
  * the file's top-level and nested key names with value types (a key that is not a plain identifier,
    and every key of an object with more than MAP_KEY_THRESHOLD keys, is printed as "<key>");
  * the values of kind, status, waitingFor, entrypoint, nameSource, state (agents-json) only: a value
    is printed when it is one to three lower-case words ([a-z][a-z0-9-]*, at most 24 characters each),
    otherwise as "<other: N chars>";
  * checks computed here, printed as booleans or small rounded numbers: the pid in the file equals the
    file name; the process is alive, yours, has argv[0] of Claude Code, has a non-interactive flag
    (-p/--print/--output-format/--input-format); the process start time relative to `startedAt`; the
    unit of `procStart`; whether `pidDomain` equals this script's own PID namespace; the session id is
    a UUID (and an anonymous group label S1, S2, ... shared by files with the same session id); the cwd
    is absolute; how old `statusUpdatedAt` / `updatedAt` are.
  NEVER printed: cwd, session ids, names, paths, pids, process arguments, or any other value.

Modes:
  snapshot     one pass over the directory, then a summary line.
  watch        poll the directory every --interval seconds until Ctrl-C, SIGTERM, SIGHUP or --duration;
               print each change of a file (only what changed), each removal, and each process that
               dies, then a summary with every file's status history. Type a short note and Enter in
               this terminal to print it as a MARK line with the time.
  agents-json  read the output of `claude agents --json` on stdin (the script never runs claude) and
               print its structure, plus whether each entry agrees with the matching sessions/<pid>.json.

Usage:  python3 -I scripts/inspect-session-registry.py snapshot [--root DIR] [--only-cwd-under DIR]
        python3 -I scripts/inspect-session-registry.py watch --output FILE [--interval 0.05] [...]
        claude agents --json | python3 -I scripts/inspect-session-registry.py agents-json [...]
        python3 -I scripts/inspect-session-registry.py --policy
DIR defaults to $CLAUDE_CONFIG_DIR, then ~/.claude. --only-cwd-under keeps files whose cwd is that
directory or below it (compared here, never printed); the others are only counted.
--output FILE also writes every line to FILE (a new file: an existing one is never overwritten). Use it
instead of `| tee FILE`: Ctrl-C reaches every process of a pipeline, so tee would exit before the
summary is written. When stdout goes away (a closed pipe), the script keeps writing FILE and ends
quietly; stop it with Ctrl-C.
Read-only: files are opened O_RDONLY|O_NOFOLLOW, nothing is written, renamed or touched. Entries other
than <digits>.json (e.g. Claude Code's own marker files) are counted, never opened.
"""
import argparse
import json
import os
import re
import select
import signal
import stat
import sys
import time

MAX_FILE_BYTES = 1024 * 1024
MAX_STDIN_BYTES = 8 * 1024 * 1024
MAX_FILES = 4096
MAX_DEPTH = 3
MAP_KEY_THRESHOLD = 12
ROOT_KEY_THRESHOLD = 64
MASK = "<key>"
IDENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,40}$")
ENUM_VALUE = re.compile(r"^[a-z][a-z0-9-]{0,23}( [a-z][a-z0-9-]{0,23}){0,2}$")
PID_FILE = re.compile(r"^[0-9]{1,10}\.json$")
UUID = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
VERSIONED = re.compile(rb"/claude/versions/[0-9][0-9.]*$")
ENUM_FIELDS = ("kind", "status", "waitingFor", "entrypoint", "nameSource", "state")
NONINTERACTIVE = (b"-p", b"--print", b"--output-format", b"--input-format")
AGE_FIELDS = ("statusUpdatedAt", "updatedAt")


def policy():
    return {
        "enum_fields": list(ENUM_FIELDS),
        "enum_value_pattern": ENUM_VALUE.pattern,
        "key_name_pattern": IDENT.pattern,
        "key_mask": MASK,
        "map_key_threshold": MAP_KEY_THRESHOLD,
        "root_key_threshold": ROOT_KEY_THRESHOLD,
        "max_depth": MAX_DEPTH,
        "pid_file_pattern": PID_FILE.pattern,
        "max_file_bytes": MAX_FILE_BYTES,
        "never_printed": ["cwd", "session ids", "names", "paths", "pids", "process arguments",
                          "any value outside enum_fields"],
    }


class Out:
    """Where lines go: stdout, and the --output file when given. A closed stdout is dropped, not fatal."""
    file = None
    stdout_open = True


STOP_SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


def emit(obj):
    """Write one whole line: the stop signals wait until it is written (no half line before the summary)."""
    line = json.dumps(obj, sort_keys=True, ensure_ascii=True) + "\n"
    signal.pthread_sigmask(signal.SIG_BLOCK, STOP_SIGNALS)
    try:
        write_line(line)
    finally:
        signal.pthread_sigmask(signal.SIG_UNBLOCK, STOP_SIGNALS)


def write_line(line):
    if Out.file is not None:
        Out.file.write(line)
        Out.file.flush()
    if Out.stdout_open:
        try:
            sys.stdout.write(line)
            sys.stdout.flush()
        except (BrokenPipeError, ValueError):
            drop_stdout()


def drop_stdout():
    """stdout's reader is gone: send what is left (and Python's flush at exit) to /dev/null."""
    Out.stdout_open = False
    devnull = os.open(os.devnull, os.O_WRONLY)
    os.dup2(devnull, sys.stdout.fileno())
    os.close(devnull)


def stop_on_signal(signum, frame):
    raise KeyboardInterrupt


def jtype(v):
    if v is None:
        return "null"
    if isinstance(v, bool):
        return "bool"
    if isinstance(v, (int, float)):
        return "number"
    if isinstance(v, str):
        return "string"
    if isinstance(v, list):
        return "array"
    return "object"


def enum_value(v):
    if isinstance(v, str):
        return v if ENUM_VALUE.match(v) else "<other: %d chars>" % len(v)
    return "<%s>" % jtype(v)


def key_types(value, prefix, depth, out):
    """Key paths -> sorted list of value types. Keys are printable only when they are identifiers."""
    if depth >= MAX_DEPTH:
        return out
    if isinstance(value, dict):
        limit = ROOT_KEY_THRESHOLD if depth == 0 else MAP_KEY_THRESHOLD
        data_keyed = len(value) > limit
        for k, v in value.items():
            label = MASK if data_keyed or not IDENT.match(k) else k
            path = "%s.%s" % (prefix, label) if prefix else label
            out.setdefault(path, set()).add(jtype(v))
            key_types(v, path, depth + 1, out)
    elif isinstance(value, list):
        for item in value[:20]:
            path = prefix + "[]"
            out.setdefault(path, set()).add(jtype(item))
            key_types(item, path, depth + 1, out)
    return out


class ProcFacts:
    """Reads of /proc for one pid. Arguments are compared, never kept or printed."""

    def __init__(self):
        self.uid = os.getuid()
        self.clk = os.sysconf("SC_CLK_TCK")
        self.btime = None
        try:
            with open("/proc/stat", "rb") as fh:
                for line in fh:
                    if line.startswith(b"btime "):
                        self.btime = int(line.split()[1])
        except OSError:
            pass
        try:
            self.own_pidns = os.readlink("/proc/self/ns/pid")
        except OSError:
            self.own_pidns = None

    def stat(self, pid):
        """(state, start ticks) or None."""
        try:
            with open("/proc/%d/stat" % pid, "rb") as fh:
                text = fh.read(4096)
        except OSError:
            return None
        rest = text[text.rfind(b")") + 1:].split()
        if len(rest) < 20:
            return None
        return rest[0], int(rest[19])

    def facts(self, pid):
        st = self.stat(pid)
        if st is None or st[0] in (b"Z", b"X", b"x"):
            return {"pid_alive": False}, None
        out = {"pid_alive": True}
        try:
            with open("/proc/%d/status" % pid, "rb") as fh:
                for line in fh.read(16384).splitlines():
                    if line.startswith(b"Uid:"):
                        ids = line.split()[1:3]
                        out["pid_same_uid"] = all(int(i) == self.uid for i in ids)
        except OSError:
            out["pid_same_uid"] = None
        try:
            with open("/proc/%d/cmdline" % pid, "rb") as fh:
                argv = fh.read(256 * 1024).split(b"\0")
            a0 = argv[0] if argv else b""
            out["pid_argv0_is_claude"] = (a0.rsplit(b"/", 1)[-1] == b"claude" or a0.startswith(b"claude ")
                                          or bool(VERSIONED.search(a0)))
            opts = []
            for a in argv[1:]:
                if a == b"--":
                    break
                opts.append(a)
            out["pid_noninteractive_flag"] = any(
                a in NONINTERACTIVE or a.startswith(b"--output-format=") or a.startswith(b"--input-format=")
                for a in opts)
        except OSError:
            out["pid_argv0_is_claude"] = None
        start_ms = None
        if self.btime is not None and self.clk:
            start_ms = (self.btime + st[1] / self.clk) * 1000.0
        return out, (st[1], start_ms)


def proc_start_unit(value, ticks, start_ms):
    if ticks is None:
        return "unknown (process gone)"
    if isinstance(value, bool) or value is None:
        return "<%s>" % jtype(value)
    if isinstance(value, str) and value.isdigit():
        return "proc_stat_ticks (string)" if int(value) == ticks else "other (digit string)"
    if isinstance(value, (int, float)):
        if value == ticks:
            return "proc_stat_ticks"
        if start_ms is not None and abs(value - start_ms) < 1500:
            return "epoch_ms"
        if start_ms is not None and abs(value * 1000 - start_ms) < 1500:
            return "epoch_s"
        return "other (number)"
    return "<%s>" % jtype(value)


def pid_domain_check(value, own):
    if value is None:
        return None
    if own is None:
        return "unknown"
    digits = own[own.find("[") + 1:own.rfind("]")] if "[" in own else own
    if str(value) in (own, digits):
        return "matches_own_pid_namespace"
    return "differs (%s)" % jtype(value)


def under(cwd, base):
    if not isinstance(cwd, str) or base is None:
        return base is None
    cwd = os.path.normpath(cwd)
    return cwd == base or cwd.startswith(base.rstrip("/") + "/")


class Labels:
    def __init__(self, prefix):
        self.prefix, self.map = prefix, {}

    def get(self, key):
        if key not in self.map:
            self.map[key] = "%s%d" % (self.prefix, len(self.map) + 1)
        return self.map[key]


class Inspector:
    def __init__(self, root, only_under):
        self.dir = os.path.join(root, "sessions")
        self.only = os.path.normpath(only_under) if only_under else None
        self.proc = ProcFacts()
        self.files = Labels("P")
        self.sessions = Labels("S")

    def read(self, name):
        """(record or None, file facts). Opens <digits>.json without following a symlink."""
        path = os.path.join(self.dir, name)
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
        except OSError as e:
            kind = "symlink" if e.errno == 40 else "unreadable"
            return None, {"parse": kind}
        try:
            st = os.fstat(fd)
            facts = {"regular": stat.S_ISREG(st.st_mode), "owner_is_you": st.st_uid == os.getuid(),
                     "mode": "%04o" % stat.S_IMODE(st.st_mode), "size_bytes": st.st_size}
            if not stat.S_ISREG(st.st_mode):
                return None, dict(facts, parse="not_a_regular_file")
            if st.st_size > MAX_FILE_BYTES:
                return None, dict(facts, parse="too_large")
            data = b""
            while len(data) <= MAX_FILE_BYTES:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                data += chunk
        finally:
            os.close(fd)
        try:
            rec = json.loads(data)
        except ValueError:
            return None, dict(facts, parse="invalid_json")
        if not isinstance(rec, dict):
            return None, dict(facts, parse="not_an_object")
        return rec, dict(facts, parse="ok")

    def describe(self, name, now_ms):
        """(printable description, private raw values). The raw values never reach the output."""
        rec, facts = self.read(name)
        desc = {"file": facts}
        raw = {}
        if rec is None:
            return desc, raw
        raw = {"cwd": rec.get("cwd"), "ages": {f: rec.get(f) for f in AGE_FIELDS}}
        desc["keys"] = {k: sorted(v) for k, v in sorted(key_types(rec, "", 0, {}).items())}
        desc["enums"] = {f: enum_value(rec[f]) for f in ENUM_FIELDS if f in rec}
        checks = {}
        file_pid = int(name[:-5])
        pid = rec.get("pid")
        checks["pid_field_matches_filename"] = isinstance(pid, int) and not isinstance(pid, bool) and pid == file_pid
        pfacts, start = self.proc.facts(file_pid)
        checks.update(pfacts)
        ticks, start_ms = start if start else (None, None)
        started = rec.get("startedAt")
        if start_ms is not None and isinstance(started, (int, float)) and not isinstance(started, bool):
            checks["startedAt_minus_process_start_s"] = round((started - start_ms) / 1000.0, 1)
        if "procStart" in rec:
            checks["procStart_unit"] = proc_start_unit(rec["procStart"], ticks, start_ms)
        if "pidDomain" in rec:
            checks["pidDomain"] = pid_domain_check(rec["pidDomain"], self.proc.own_pidns)
        sid = rec.get("sessionId")
        checks["sessionId_is_uuid"] = isinstance(sid, str) and bool(UUID.match(sid))
        if isinstance(sid, str):
            checks["session_group"] = self.sessions.get(sid)
        cwd = rec.get("cwd")
        checks["cwd_is_absolute"] = isinstance(cwd, str) and cwd.startswith("/")
        for f in AGE_FIELDS:
            v = rec.get(f)
            if isinstance(v, (int, float)) and not isinstance(v, bool):
                checks[f + "_age_s"] = round((now_ms - v) / 1000.0, 1)
        desc["checks"] = checks
        return desc, raw

    def listing(self):
        """(pid file names, number of other entries). Other entries are never opened."""
        names, others = [], 0
        try:
            with os.scandir(self.dir) as it:
                for e in it:
                    if PID_FILE.match(e.name) and len(names) < MAX_FILES:
                        names.append(e.name)
                    else:
                        others += 1
        except FileNotFoundError:
            return None, 0
        return sorted(names, key=lambda n: int(n[:-5])), others

    def identity(self, name):
        try:
            st = os.lstat(os.path.join(self.dir, name))
        except OSError:
            return None
        return (st.st_ino, st.st_mtime_ns, st.st_size)


def now_ms():
    return time.time() * 1000.0


def snapshot(ins):
    names, others = ins.listing()
    if names is None:
        emit({"event": "no_sessions_directory"})
        return 0
    shown = filtered = 0
    for name in names:
        desc, raw = ins.describe(name, now_ms())
        if desc["file"].get("parse") == "ok" and not under(raw.get("cwd"), ins.only):
            filtered += 1
            continue
        shown += 1
        emit(dict(desc, event="file", label=ins.files.get(name)))
    emit({"event": "summary", "pid_files_shown": shown, "pid_files_filtered_out": filtered,
          "other_entries": others})
    return 0


def changed_leaves(old, new, prefix=""):
    out = {}
    for k in sorted(set(old) | set(new)):
        a, b = old.get(k, "<absent>"), new.get(k, "<absent>")
        path = "%s.%s" % (prefix, k) if prefix else k
        if isinstance(a, dict) and isinstance(b, dict):
            out.update(changed_leaves(a, b, path))
        elif a != b:
            out[path] = b
    return out


def stable(desc):
    """The description without the ages (they change at every look) for change detection."""
    d = json.loads(json.dumps(desc))
    for f in AGE_FIELDS:
        d.get("checks", {}).pop(f + "_age_s", None)
    return d


def watch(ins, interval, duration):
    t0 = time.monotonic()
    seen = {}       # name -> (identity, stable description, raw ages, writes, label)
    filtered = {}   # name -> identity of a file whose cwd is outside --only-cwd-under
    others_seen = None
    last_alive_check = 0.0
    history = {}    # label -> list of [t, status, waitingFor]
    interactive = sys.stdin.isatty()
    emit({"event": "watch_started", "interval_s": interval, "marks": interactive})
    try:
        while duration is None or time.monotonic() - t0 < duration:
            t = round(time.monotonic() - t0, 3)
            if interactive and select.select([sys.stdin], [], [], 0)[0]:
                note = sys.stdin.readline().strip()[:80]
                emit({"event": "MARK", "t": t, "note": note})
            names, others = ins.listing()
            if names is None:
                names = []
            if others != others_seen:
                emit({"event": "other_entries", "t": t, "count": others})
                others_seen = others
            for name in set(seen) - set(names):
                _, _, _, writes, label = seen.pop(name)
                emit({"event": "removed", "t": t, "label": label, "writes_seen": writes})
            for name in set(filtered) - set(names):
                del filtered[name]
            for name in names:
                ident = ins.identity(name)
                prev = seen.get(name)
                if ident is None or (prev and prev[0] == ident) or filtered.get(name) == ident:
                    continue
                stamp = now_ms()
                desc, raw = ins.describe(name, stamp)
                if desc["file"].get("parse") == "ok" and not under(raw.get("cwd"), ins.only):
                    filtered[name] = ident
                    if prev:
                        seen.pop(name)
                    continue
                filtered.pop(name, None)
                label = prev[4] if prev else ins.files.get(name)
                st = stable(desc)
                ages = raw.get("ages", {})
                if prev is None:
                    emit(dict(desc, event="appeared", t=t, label=label))
                    writes = 1
                else:
                    writes = prev[3] + 1
                    ev = {"event": "rewritten", "t": t, "label": label, "write_no": writes,
                          "changed": changed_leaves(prev[1], st)}
                    for f in AGE_FIELDS:
                        a, b = prev[2].get(f), ages.get(f)
                        ev[f + "_moved"] = a != b
                        if a != b and isinstance(b, (int, float)) and not isinstance(b, bool):
                            ev[f + "_lag_ms"] = int(round(stamp - b))
                    emit(ev)
                enums = desc.get("enums", {})
                h = history.setdefault(label, [])
                cur = [enums.get("status", "<absent>"), enums.get("waitingFor", "<absent>")]
                if not h or h[-1][1:] != cur:
                    h.append([t] + cur)
                seen[name] = (ident, st, ages, writes, label)
            if time.monotonic() - last_alive_check >= 0.5:
                last_alive_check = time.monotonic()
                for name, (ident, st, ages, writes, label) in list(seen.items()):
                    alive = ins.proc.facts(int(name[:-5]))[0]["pid_alive"]
                    if st.get("checks", {}).get("pid_alive") and not alive:
                        emit({"event": "process_gone_file_remains", "t": t, "label": label})
                        st["checks"]["pid_alive"] = False
            time.sleep(interval)
    except KeyboardInterrupt:
        pass
    for sig in STOP_SIGNALS:
        signal.signal(sig, signal.SIG_IGN)
    emit({"event": "summary",
          "stopped_by": "duration" if duration is not None and time.monotonic() - t0 >= duration else "signal", "duration_s": round(time.monotonic() - t0, 1),
          "status_history": history, "pid_files_filtered_out": len(filtered)})
    return 0


def agents_json(ins):
    data = sys.stdin.buffer.read(MAX_STDIN_BYTES + 1)
    if len(data) > MAX_STDIN_BYTES:
        emit({"event": "agents_json", "error": "too_large"})
        return 0
    try:
        entries = json.loads(data)
    except ValueError:
        emit({"event": "agents_json", "error": "not_json", "bytes": len(data)})
        return 0
    if not isinstance(entries, list):
        emit({"event": "agents_json", "error": "not_an_array (%s)" % jtype(entries)})
        return 0
    labels = Labels("E")
    filtered = 0
    for i, entry in enumerate(entries):
        if not isinstance(entry, dict):
            emit({"event": "entry", "label": labels.get(i), "error": "not_an_object (%s)" % jtype(entry)})
            continue
        if not under(entry.get("cwd"), ins.only):
            filtered += 1
            continue
        out = {"event": "entry", "label": labels.get(i),
               "keys": {k: sorted(v) for k, v in sorted(key_types(entry, "", 0, {}).items())},
               "enums": {f: enum_value(entry[f]) for f in ENUM_FIELDS if f in entry}}
        checks = {}
        pid = entry.get("pid")
        if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0:
            checks.update(ins.proc.facts(pid)[0])
            name = "%d.json" % pid
            rec, facts = ins.read(name)
            checks["in_registry"] = facts.get("parse") == "ok"
            if rec is not None:
                for f in ("status", "waitingFor", "sessionId", "cwd", "kind"):
                    checks["registry_%s_equal" % f] = rec.get(f) == entry.get(f)
                checks["registry_file_label"] = ins.files.get(name)
        sid = entry.get("sessionId")
        if isinstance(sid, str):
            checks["session_group"] = ins.sessions.get(sid)
        out["checks"] = checks
        emit(out)
    emit({"event": "summary", "entries": len(entries), "filtered_out": filtered})
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("mode", nargs="?", choices=["snapshot", "watch", "agents-json"])
    ap.add_argument("--root", help="Claude config directory (default $CLAUDE_CONFIG_DIR or ~/.claude)")
    ap.add_argument("--only-cwd-under", help="keep only files whose cwd is this directory or below it")
    ap.add_argument("--interval", type=float, default=0.05, help="watch: seconds between polls (default 0.05)")
    ap.add_argument("--duration", type=float, help="watch: stop after this many seconds (default: Ctrl-C)")
    ap.add_argument("--output", help="also write every line to this new file (never overwritten)")
    ap.add_argument("--policy", action="store_true", help="print the allowlists and exit")
    args = ap.parse_args()
    if args.policy:
        emit(policy())
        return 0
    if args.mode is None:
        ap.error("a mode is required: snapshot, watch or agents-json")
    if not 0.01 <= args.interval <= 10:
        ap.error("--interval must be between 0.01 and 10 seconds")
    root = args.root or os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(os.path.expanduser("~"), ".claude")
    if args.output:
        try:
            Out.file = open(args.output, "x", encoding="ascii")
        except FileExistsError:
            ap.error("--output: the file exists already (it is never overwritten)")
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, stop_on_signal)
    ins = Inspector(root, args.only_cwd_under)
    if args.mode == "snapshot":
        return snapshot(ins)
    if args.mode == "watch":
        return watch(ins, args.interval, args.duration)
    return agents_json(ins)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
