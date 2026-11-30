-- v0.3: the hash of the bytes just before a checkpoint's offset (claude::parse::tail_hash), so a
-- session file rewritten in place — also to a larger size — is parsed again from byte 0
-- (REQUIREMENTS.md §7.2). NULL for checkpoints stored before: they take a hash at their next parse.
ALTER TABLE session_file_checkpoints ADD COLUMN tail_hash INTEGER;
