//! IPC command handlers, one module per domain (tech-gui.md §3.1). Commands are
//! thin: validate input, call the core, return a DTO or an error.

/// AI assistant foundation commands (#17, Phase-2a): `ai_health` + `ai_chat`. Deliberately
/// unwired — the Svelte screen lands in a follow-up PR.
pub mod ai;
pub mod auth;
pub mod clipboard;
/// Connection diagnostics (#105): user-triggered health checks over the core
/// `diagnostics` probes. Nothing is scheduled here — every run is one click.
pub mod diagnostics;
pub mod hosts;
pub mod keysetup;
pub mod ops;
/// PuTTY migration (#88): preview a saved-session `.reg` export and adopt sessions.
pub mod putty;
pub mod sftp;
pub mod snippets;
/// Cloud sync (#66, phase 3): status/configure/preview/apply/push over the core
/// `user_sync` orchestration. The session sync key is taken per call, never stored.
pub mod sync;
/// Sync restore history (issue 106): list/preview/apply sealed restore generations.
pub mod sync_history;
pub mod terminal;
pub mod tray;
pub mod tunnels;
pub mod update;
pub mod vault;
