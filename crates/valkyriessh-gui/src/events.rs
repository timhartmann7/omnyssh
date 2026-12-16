//! Typed IPC events (tech-gui.md §4.3). Each `tauri_specta::Event` derives its
//! wire name from the struct name (`HostsLoaded` -> "hosts-loaded",
//! `MetricsUpdated` -> "metrics-updated"), so the frontend consumes them through
//! the generated `events` object.

use serde::{Deserialize, Serialize};

use crate::dto::{
    ConnectionStatusDto, FileEntryDto, HostDto, KeySetupStepDto, MetricsDto, ServiceDto,
    SyncFileMetaDto, TransferProgressDto, TunnelStatusDto, UpdateInfoDto,
};

/// Full host list broadcast. Emitted by `reload_hosts` after refreshing the
/// cache; the bridge does not map `HostsLoaded` (tech-gui.md §3.4).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
pub struct HostsLoaded(pub Vec<HostDto>);

/// A host's connection status changed (tech-gui.md §4.3).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct HostStatusChanged {
    pub host_name: String,
    pub status: ConnectionStatusDto,
}

/// A fresh metrics sample for a host (tech-gui.md §4.3).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct MetricsUpdated {
    pub host_name: String,
    pub metrics: MetricsDto,
}

/// Services detected on a host by the discovery quick-scan (tech-gui.md §4.3).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct ServicesDetected {
    pub host_name: String,
    pub services: Vec<ServiceDto>,
}

/// Discovery failed for a host (tech-gui.md §4.3).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct ServicesFailed {
    pub host_name: String,
    pub message: String,
}

/// A host's port-forwarding tunnel changed state (tech-gui.md §4.3).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatusChanged {
    pub host_name: String,
    pub status: TunnelStatusDto,
}

/// Result of running a snippet on one host (tech-gui.md §4.3). Emitted directly by
/// `execute_snippet` per host (one-shot `SshSession::run_command`), not via the
/// shared bridge — the same "the command owns the result" pattern the SFTP
/// per-session forwarder uses (§3.4). The core's `Result<String, String>` is
/// flattened to `ok` + `output` (stdout on success, the error message on failure).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SnippetResult {
    pub host_name: String,
    pub snippet_name: String,
    pub ok: bool,
    pub output: String,
}

/// One completed stdout line from a **streaming** snippet run (issue #153, tech-gui.md
/// §4.3). Emitted while `execute_snippet` runs in stream mode; `run_id` ties every
/// line to one execution so concurrent runs never interleave on screen. The final
/// `snippet-result` still closes the run — streamed lines are a live view of the same
/// output the result carries.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SnippetOutput {
    pub run_id: u64,
    pub host_name: String,
    pub snippet_name: String,
    pub line: String,
}

/// A terminal session's remote shell exited or its connection dropped (tech-gui.md
/// §4.3). Carries the **public** registry id (the forwarder maps the core's inner PTY
/// id, §3.4). A tab that got output stays open on its last screen, closed by the user;
/// one that never did (a failed connect) is torn down. User-initiated closes never
/// emit this.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct TerminalExited {
    pub session_id: u64,
    pub had_output: bool,
}

/// An SFTP session connected (tech-gui.md §4.3). The per-session forwarder stamps
/// `sessionId` from the channel's owner — the core `SftpConnected` carries only the
/// host name (§3.4).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SftpConnected {
    pub session_id: u64,
    pub host_name: String,
}

/// A remote directory listing completed for one SFTP tab (tech-gui.md §4.3). Stamped
/// with `sessionId`; the core `FileDirListed` carries only the path (§3.4).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SftpDirListed {
    pub session_id: u64,
    pub path: String,
    pub entries: Vec<FileEntryDto>,
}

/// A mutating SFTP op (upload/download/mkdir/rename/delete) finished (tech-gui.md
/// §4.3). The core's `Result<(), String>` is flattened to `ok` + an optional `error`;
/// `transfer_id` resolves which queued transfer the op belongs to (issue #12).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SftpOpDone {
    pub session_id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<u64>,
}

/// An SFTP operation reported a failure (tech-gui.md §4.3). The core emits this on a
/// listing error with a human reason; it does not by itself tear the session down.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SftpDisconnected {
    pub session_id: u64,
    pub reason: String,
}

/// A bounded recursive remote scan finished (issue #11). `path` is the scanned root;
/// `files` carries normalized relative paths (possibly nested); `truncated` says a
/// depth/entry bound stopped the scan early; `cancelled` says [`SftpManager::cancel_scan`]
/// stopped it; `error` reports an in-band failure that did not tear the session down.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct SftpScanDone {
    pub session_id: u64,
    pub path: String,
    pub files: Vec<SyncFileMetaDto>,
    pub truncated: bool,
    pub cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Preview bytes for a remote file (tech-gui.md §4.3). Stamped with `sessionId`; the
/// core `FilePreviewReady` carries only the path + content (§3.4).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct FilePreview {
    pub session_id: u64,
    pub path: String,
    pub content: String,
}

/// Full UTF-8 remote file content for the in-app editor.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct FileContentReady {
    pub session_id: u64,
    pub path: String,
    pub content: String,
}

/// Result of an in-app editor save.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct FileWriteDone {
    pub session_id: u64,
    pub path: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A full-file editor read failed for a specific SFTP tab.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct FileContentReadFailed {
    pub session_id: u64,
    pub path: String,
    pub error: String,
}

/// Live transfer progress (tech-gui.md §4.3). The payload is `TransferProgressDto`,
/// routed to its owning session via `transfer_owner` (§3.4/§4.1).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
pub struct TransferProgress(pub TransferProgressDto);

/// A progress step of an auto key-setup run (tech-gui.md §4.3). Mapped by the shared
/// engine bridge from `CoreEvent::KeySetupProgress`; the host name identifies the run.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct KeySetupProgress {
    pub host_name: String,
    pub step: KeySetupStepDto,
}

/// Key setup finished — key auth is configured (tech-gui.md §4.3). `keyPath` is the
/// generated private-key path (a path, never key material, §3.4). `passwordOff` is
/// false when the server's password login stayed on (no passwordless sudo).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct KeySetupComplete {
    pub host_name: String,
    pub key_path: String,
    pub password_off: bool,
}

/// Key setup failed (tech-gui.md §4.3). `passwordMayBeOff` is true when ValkyrieSSH could
/// not confirm the server's password login is on: the rollback failed, or the disable
/// step never answered. Otherwise password login was not changed, or was restored.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct KeySetupFailed {
    pub host_name: String,
    pub error: String,
    pub password_may_be_off: bool,
}

/// Key setup rolled the server's sshd config back after a late failure (tech-gui.md
/// §4.3). `result` is the failure that triggered the rollback.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct KeySetupRollback {
    pub host_name: String,
    pub result: String,
}

/// A newer release was found by the startup check (tech-gui.md §4.3). Mapped by the
/// shared engine bridge from `CoreEvent::UpdateAvailable`; drives the update banner.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAvailable {
    pub info: UpdateInfoDto,
}

/// A private key is encrypted and no passphrase is cached yet. Frontends prompt
/// once per key path; the passphrase never crosses back out of the backend.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct KeyPassphraseRequired {
    pub host_name: String,
    pub key_path: String,
}

/// A connection waits for the login password of `login` (`user@host`). Answered
/// with `answer_password`; the password only ever crosses inbound. `retry` says
/// the previous one was refused; `newHostKey` is the fingerprint of a host key
/// first seen on this connection, to check before typing.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct PasswordRequired {
    pub request_id: u64,
    pub host_name: String,
    pub login: String,
    pub retry: bool,
    pub new_host_key: Option<String>,
}

/// A connection's keyboard-interactive login asked for something other than the
/// password — typically a one-time code (issue #47). Answered with
/// `answer_kbd_challenge`; `prompt` is the server's own text, shown verbatim, and
/// `echo` says whether what is typed comes back on screen. Several may arrive in
/// a row: the server may ask more than one challenge before deciding.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct KbdChallengeRequired {
    pub request_id: u64,
    pub host_name: String,
    pub login: String,
    pub prompt: String,
    pub echo: bool,
}

/// An unknown SSH host key was presented during handshake and requires explicit
/// user trust confirmation before authentication proceeds.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyVerificationRequired {
    pub request_id: u64,
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
}

/// A background error surfaced to the user.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
pub struct Error {
    pub message: String,
}

/// An opt-in background periodic sync round finished (issue #99). `pushed` lists
/// the entry ids that were sealed and sent; `error` is set when the round could
/// not run at all. Never carries secrets or the sync key — ids only.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundSyncDone {
    pub pushed: Vec<String>,
    pub error: Option<String>,
}
