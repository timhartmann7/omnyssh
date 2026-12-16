//! OmnySSH core — the frontend-agnostic engine.
//!
//! Hosts the SSH engine, configuration handling, domain events, and the
//! self-updater. Frontends (the `omnyssh` TUI today, others later) depend on
//! this crate and never the other way around: nothing here may depend on
//! terminal-rendering, input, or CLI crates.

/// Optional lightweight AI assistant foundation (#17, Phase-2a): settings section,
/// privacy redaction guard, provider trait, deterministic diagnostics. No UI, no
/// bundled model, nothing enabled or started automatically.
pub mod ai;
pub mod config;
pub mod diagnostics;
pub mod event;
pub mod ssh;
pub mod sync;
pub mod update;
/// User-facing cloud-sync orchestration (issue #66 phase 3): allowlisted export/import,
/// preview-before-overwrite, per-session sync key. Built on the `sync` engine.
pub mod user_sync;
pub mod utils;
