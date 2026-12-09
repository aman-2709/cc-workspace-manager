-- v0.4.1: when each Claude Code process's registry state began (REQUIREMENTS.md §24.1), so a
-- daemon restart keeps an unchanged state's start. Keyed by process (pid, start time, boot id),
-- like open_sessions; `file_mtime_ns` is the registry file's modification time when the state
-- was last read: a file rewritten while ccwm was down makes the start a lower bound. No path,
-- no session id: states and times only (§21.10).
CREATE TABLE registry_states (
  pid INTEGER NOT NULL CHECK (pid BETWEEN 2 AND 4194304),
  pid_start INTEGER NOT NULL CHECK (pid_start >= 0), -- /proc/<pid>/stat field 22 (clock ticks after boot)
  boot_id TEXT NOT NULL,                             -- /proc/sys/kernel/random/boot_id
  state TEXT NOT NULL CHECK (length(state) <= 32),
  since INTEGER NOT NULL,
  since_at_least INTEGER NOT NULL CHECK (since_at_least IN (0, 1)), -- `since` is only a lower bound
  file_mtime_ns INTEGER NOT NULL,
  PRIMARY KEY (pid, pid_start, boot_id)
) WITHOUT ROWID;
