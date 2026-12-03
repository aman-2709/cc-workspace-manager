-- v0.3: the persisted open sessions of the activity indicator are kept per Claude Code process
-- (REQUIREMENTS.md §22.6, §22.11): a process holds one session at a time, and several processes
-- may hold the same session id. Only processes known from hook events are kept (the session
-- registry is read again at start). Rows of v0.2: one per session; where a process held several
-- (a SessionEnd that was lost), the newest is kept.
CREATE TABLE open_processes (
  pid INTEGER NOT NULL CHECK (pid BETWEEN 2 AND 4194304),
  pid_start INTEGER NOT NULL CHECK (pid_start >= 0), -- /proc/<pid>/stat field 22 (clock ticks after boot)
  boot_id TEXT NOT NULL,                             -- /proc/sys/kernel/random/boot_id
  session_id TEXT NOT NULL CHECK (length(session_id) = 36),
  first_cwd TEXT NOT NULL CHECK (length(CAST(first_cwd AS BLOB)) <= 4096), -- as received; never logged
  opened_at INTEGER NOT NULL,
  PRIMARY KEY (pid, pid_start, boot_id)
) WITHOUT ROWID;
INSERT OR IGNORE INTO open_processes (pid, pid_start, boot_id, session_id, first_cwd, opened_at)
  SELECT pid, pid_start, boot_id, session_id, first_cwd, opened_at FROM open_sessions
  ORDER BY opened_at DESC, session_id DESC;
DROP TABLE open_sessions;
ALTER TABLE open_processes RENAME TO open_sessions;
