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
pub mod event;
pub mod ssh;
pub mod sync;
pub mod update;
pub mod utils;
