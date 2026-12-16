//! Domain events and their payload types.
//!
//! Background tasks (metrics poller, SFTP, PTY sessions, discovery, the
//! update checker) report back to the frontend by sending [`CoreEvent`]
//! values over an `mpsc` channel. Frontends wrap these into their own event
//! type alongside input events.

use std::time::Instant;

use crate::config::snippets::Snippet;
use crate::ssh::client::{ConnectionStatus, Host};
use crate::ssh::key_setup::KeySetupStep;
use crate::ssh::sftp::FileEntry;
use crate::ssh::tunnel::TunnelStatus;

/// Placeholder type aliases for future stages.
/// `HostId` is the host's `name` field — stable, human-readable key.
pub type HostId = String;
pub type SessionId = u64;
pub type TransferId = u64;

/// A single process entry for the "top processes" panel.
#[derive(Debug, Clone)]
pub struct ProcessInfo {
    /// Process / command name.
    pub name: String,
    /// CPU usage percentage.
    pub cpu_percent: f64,
    /// Memory usage percentage.
    pub mem_percent: f64,
}

/// Live metrics collected from a remote server.
#[derive(Debug, Clone)]
pub struct Metrics {
    pub cpu_percent: Option<f64>,
    pub ram_percent: Option<f64>,
    pub disk_percent: Option<f64>,
    pub gpu_percent: Option<f64>,
    pub vram_percent: Option<f64>,
    pub uptime: Option<String>,
    pub load_avg: Option<String>,
    /// OS information (e.g., "Ubuntu 22.04 LTS", "Debian GNU/Linux 11").
    pub os_info: Option<String>,
    /// Top processes by CPU usage (at most 3).
    pub top_processes: Option<Vec<ProcessInfo>>,
    /// When these metrics were last successfully collected.
    pub last_updated: Instant,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            cpu_percent: None,
            ram_percent: None,
            disk_percent: None,
            gpu_percent: None,
            vram_percent: None,
            uptime: None,
            load_avg: None,
            os_info: None,
            top_processes: None,
            last_updated: Instant::now(),
        }
    }
}

/// Domain events produced by the SSH engine, config loaders, and the update
/// checker. Background tasks send these over a dedicated channel; the
/// frontend wraps them into its own event stream.
#[derive(Debug, Clone, Copy)]
pub enum TransferStage {
    Preparing,
    Transferring,
}

#[derive(Debug)]
pub enum CoreEvent {
    /// SSH metrics received from a background task.
    MetricsUpdate(HostId, Metrics),
    /// Connection status changed for a host (reported by metrics poller).
    HostStatusChanged(HostId, ConnectionStatus),
    /// File-operation progress: transfers and recursive deletes.
    FileTransferProgress {
        transfer_id: TransferId,
        stage: TransferStage,
        root_name: String,
        current_file: String,
        bytes_done: u64,
        bytes_total: u64,
        files_done: u32,
        files_total: u32,
    },

    /// An error message surfaced to the user.
    Error(String),
    /// Host list loaded from disk / SSH config in a background task.
    HostsLoaded(Vec<Host>),
    /// Snippet list loaded from disk in a background task.
    SnippetsLoaded(Vec<Snippet>),
    /// Result of executing a snippet or quick-execute command on one host.
    /// `output` is `Ok(stdout)` or `Err(error_message)`.
    SnippetResult {
        host_name: String,
        snippet_name: String,
        output: Result<String, String>,
    },

    // -----------------------------------------------------------------------
    // File Manager events
    // -----------------------------------------------------------------------
    /// Remote directory listing completed.
    FileDirListed {
        path: String,
        entries: Vec<FileEntry>,
    },
    /// Local directory listing completed.
    LocalDirListed {
        path: String,
        entries: Vec<FileEntry>,
    },
    /// SFTP session successfully established.
    SftpConnected { host_name: String },
    /// SFTP manager ready with established connection (contains SftpManager handle).
    SftpManagerReady {
        host_name: String,
        manager: Box<crate::ssh::sftp::SftpManager>,
    },
    /// SFTP session closed or failed.
    SftpDisconnected { reason: String },
    /// Bounded recursive remote scan finished (issue #11). `files` carry root-relative
    /// paths; `truncated`/`cancelled` say why the tree may be incomplete; `error` is set
    /// when the scan could not run at all.
    SftpScanDone {
        path: String,
        files: Vec<crate::ssh::sftp_sync::SyncFileMeta>,
        truncated: bool,
        cancelled: bool,
        error: Option<String>,
    },
    /// Preview bytes available for a file.
    FilePreviewReady { path: String, content: String },
    /// Full remote file body for the in-app editor (size-capped in core).
    FileContentReady { path: String, content: String },
    /// In-app editor save finished.
    FileWriteDone {
        path: String,
        result: Result<(), String>,
    },
    /// External editor process finished; frontend uploads if the temp file changed.
    ExternalEditDone {
        remote_path: String,
        local_path: String,
        result: Result<(), String>,
    },
    /// A mutating SFTP operation (delete, mkdir, rename, upload, download) finished.
    /// `transfer_id` is `Some` when the op came from a queued transfer command, so the
    /// GUI can resolve which queue entry just finished (issue #12).
    SftpOpDone {
        result: Result<(), String>,
        transfer_id: Option<u64>,
    },

    // -----------------------------------------------------------------------
    // PTY multi-session terminal events
    // -----------------------------------------------------------------------
    /// A PTY session produced output. The bytes are already parsed into the
    /// session's `Arc<Mutex<vt100::Parser>>`; this event is a lightweight
    /// render-nudge so the main loop can update `has_activity` state without
    /// copying bulk output data through the channel.
    PtyOutput(SessionId),
    /// The PTY child process exited (reader thread reached EOF or I/O error).
    PtyExited(SessionId),
    /// A remote terminal app requested a local clipboard write via an OSC 52
    /// escape sequence (#58) — tmux copy mode, vim, CLI AI agents. The text is
    /// already decoded; the TUI writes it through the platform copy tool and
    /// the GUI front end handles the same sequences inside xterm.js itself.
    PtyOsc52Copy { text: String },

    // -----------------------------------------------------------------------
    // Smart Server Context — Discovery events
    // -----------------------------------------------------------------------
    /// Quick scan completed for a host, services detected.
    DiscoveryQuickScanDone(HostId, Vec<DetectedService>),
    /// Discovery failed for a host with an error message.
    DiscoveryFailed(HostId, String),

    // -----------------------------------------------------------------------
    // Port forwarding
    // -----------------------------------------------------------------------
    /// A host's tunnel changed state.
    TunnelStatusChanged(HostId, TunnelStatus),

    // -----------------------------------------------------------------------
    // Auto SSH Key Setup events
    // -----------------------------------------------------------------------
    /// Progress update from key setup (host_id, current step, total steps).
    KeySetupProgress(HostId, KeySetupStep),
    /// Key setup completed successfully (host_id, private_key_path).
    KeySetupComplete(HostId, std::path::PathBuf),
    /// Key setup failed with an error (host_id, error_message).
    KeySetupFailed(HostId, String),
    /// Emergency rollback was triggered (host_id, rollback_result).
    KeySetupRollback(HostId, String),
    /// Key login works, but password login stayed on: changing the server's
    /// settings needs sudo without a password (host_id, private_key_path).
    KeySetupPartial(HostId, std::path::PathBuf),
    /// Key setup failed and the server's password login may be off: the
    /// rollback failed or the disable step never answered (host_id, error_message).
    KeySetupFailedUnsafe(HostId, String),

    /// A private key is encrypted and no passphrase is cached for it yet.
    /// Frontends prompt once per key path and call [`crate::ssh::identity::unlock`].
    KeyPassphraseRequired { host_name: HostId, key_path: String },
    /// A connection to `host_name` waits for the login password of `login`
    /// (`user@host`). Frontends answer with [`crate::ssh::password::answer`];
    /// `retry` says the previous one was refused, and `new_host_key` is the
    /// fingerprint of a host key first seen on this connection.
    PasswordRequired {
        request_id: u64,
        host_name: HostId,
        login: String,
        retry: bool,
        new_host_key: Option<String>,
    },
    /// A connection's keyboard-interactive login asked for something other than
    /// the password — typically a one-time code (2FA), issue #47. Frontends show
    /// `prompt` verbatim (the server's own text) and answer with
    /// [`crate::ssh::password::answer_kbd_challenge`]; `echo` says whether the
    /// server echoes what is typed. Several may arrive in a row: the server may
    /// ask more than one challenge before deciding.
    KbdChallengeRequired {
        request_id: u64,
        host_name: HostId,
        login: String,
        prompt: String,
        echo: bool,
    },
    /// A connection encountered an unknown SSH host key and requires explicit user
    /// confirmation before authentication proceeds. Frontends answer with
    /// [`crate::ssh::host_key::answer`].
    HostKeyVerificationRequired {
        request_id: u64,
        host: String,
        port: u16,
        algorithm: String,
        fingerprint: String,
    },

    // -----------------------------------------------------------------------
    // Update checker events
    // -----------------------------------------------------------------------
    /// A newer release was found on GitHub at startup.
    UpdateAvailable(crate::update::UpdateInfo),
    /// A self-update finished — `Ok` on success, `Err` with a message on failure.
    UpdateInstalled(Result<(), String>),

    // -----------------------------------------------------------------------
    // Background cloud-sync events (issue #99)
    // -----------------------------------------------------------------------
    /// An opt-in background periodic sync round finished. `pushed` lists the entry
    /// ids that were sealed and sent; `error` is set when the round could not run
    /// at all (backend unreachable, wrong key material). Never carries secrets or
    /// the sync key — digests and ids only.
    BackgroundSyncDone {
        pushed: Vec<String>,
        error: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// Smart Server Context — Data structures
// ---------------------------------------------------------------------------

/// Describes a service detected on a remote server.
#[derive(Debug, Clone)]
pub struct DetectedService {
    pub kind: ServiceKind,
    pub metrics: Vec<ServiceMetric>,
}

/// Type of service detected on the server.
/// Only 5 core services are supported: Docker, Nginx, PostgreSQL, Redis, Node.js.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ServiceKind {
    Docker,
    Nginx,
    PostgreSQL,
    Redis,
    NodeJS,
}

/// A metric collected from a specific service.
#[derive(Debug, Clone)]
pub struct ServiceMetric {
    pub name: String,       // e.g., "containers_running"
    pub value: MetricValue, // Typed value
}

/// Typed metric value.
#[derive(Debug, Clone)]
pub enum MetricValue {
    Integer(i64),
}
