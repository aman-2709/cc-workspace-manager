//! Claude Code integration (REQUIREMENTS.md §7, §8). The **only** module that knows Claude Code's
//! file formats: where sessions live ([`locate`]), the allowlisted record fields ([`record`]),
//! incremental aggregates ([`parse`]), genuine prompts read on demand ([`prompt`]), redaction
//! ([`redact`]), resume commands ([`resume`]), the `claude` CLI check ([`cli`]), the hook
//! events of the activity indicator ([`hook`], §21), Claude Code's session registry
//! ([`registry`], §22) and `claude agents --json` for `ccwm doctor --cross-check` ([`agents`],
//! §22.8: run by the CLI, never by the daemon).
//!
//! The verified schema (ARCHITECTURE.md §11) comes from the maintainer-run, structure-only
//! inspection script (§19); the fixtures under `tests/fixtures/sessions/` are synthetic.

pub mod agents;
pub mod cli;
pub mod hook;
pub mod locate;
pub mod parse;
pub mod prompt;
pub mod record;
pub mod redact;
pub mod registry;
pub mod resume;
