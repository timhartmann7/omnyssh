//! Backend-managed state (tech-gui.md §3.4). Holds the host cache, the
//! metrics/status poller, the PTY manager (with the raw-byte tap, §3.6), the
//! per-session terminal channels, and the session registry that maps public ids to
//! the core's inner handles. The shared engine channel feeds the bridge.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tauri::ipc::Channel;
use tokio::sync::mpsc;
use valkyriessh_core::config::vault::{FileVault, SecretStore};
use valkyriessh_core::event::{CoreEvent, SessionId, TransferId};
use valkyriessh_core::ssh::client::Host;
use valkyriessh_core::ssh::pool::PollManager;
use valkyriessh_core::ssh::pty::PtyManager;
use valkyriessh_core::ssh::sftp::{SftpCommand, SftpManager};
use valkyriessh_core::ssh::transfer_queue::{
    QueueItem, TransferDirection, TransferQueue, TransferState,
};
use valkyriessh_core::ssh::tunnel::TunnelManager;

use crate::dto::{HostDto, TerminalBytes, TunnelStatusDto};

/// Metric poll cadence. Mirrors the TUI's fixed interval; a configurable refresh
/// interval lands with settings in Stage 4.3 (tech-gui.md §4.3).
const POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Maps frontend-facing **public** session ids to the core's **inner** handles, and
/// back for terminals (the bridge labels `terminal-exited` by inner PTY id, §3.4).
/// A single monotonic id space keeps terminal — and, from Stage 3.2, SFTP — ids from
/// ever colliding in the frontend.
#[derive(Default)]
pub struct SessionRegistry {
    next: SessionId,
    pty_by_public: HashMap<SessionId, SessionId>,
    public_by_pty: HashMap<SessionId, SessionId>,
}

impl SessionRegistry {
    /// Allocate a fresh public id from the shared monotonic space (§3.4). SFTP
    /// sessions use this directly — they are keyed by their public id, with no inner
    /// mapping — so terminal and SFTP ids can never collide in the frontend.
    pub fn allocate(&mut self) -> SessionId {
        self.next += 1;
        self.next
    }

    /// Allocate a fresh public id for a terminal backed by PTY inner id `inner`.
    pub fn register_terminal(&mut self, inner: SessionId) -> SessionId {
        let public = self.allocate();
        self.pty_by_public.insert(public, inner);
        self.public_by_pty.insert(inner, public);
        public
    }

    /// The PTY inner id for a public id (command → core), if the session is live.
    pub fn pty_inner(&self, public: SessionId) -> Option<SessionId> {
        self.pty_by_public.get(&public).copied()
    }

    /// Drop a terminal by public id (user-initiated close), returning its inner id.
    pub fn remove_by_public(&mut self, public: SessionId) -> Option<SessionId> {
        let inner = self.pty_by_public.remove(&public)?;
        self.public_by_pty.remove(&inner);
        Some(inner)
    }

    /// Drop a terminal by inner id (remote exit), returning its public id.
    pub fn remove_by_pty(&mut self, inner: SessionId) -> Option<SessionId> {
        let public = self.public_by_pty.remove(&inner)?;
        self.pty_by_public.remove(&public);
        Some(public)
    }
}

/// A streamed snippet execution the frontend may stop while it runs (issue #153).
/// Held by `GuiState` and cloned (`Arc`) into every per-host task; `active` counts
/// the hosts still running, and the registry entry leaves when it hits zero.
pub struct SnippetRunHandle {
    /// Set by `stop_snippet_run`; polled by each host's stream read loop (~250 ms).
    pub cancel: Arc<AtomicBool>,
    /// Host tasks still running; last one out removes the registry entry.
    pub active: AtomicUsize,
}

pub struct GuiState {
    /// Cached host list, mapped to `HostDto` on demand for `list_hosts`.
    hosts: RwLock<Vec<Host>>,
    /// Metrics/status/discovery poller; replaced on reload, dropped on exit.
    poll: Mutex<Option<PollManager>>,
    /// All terminal sessions; constructed with the raw-byte tap (§3.6).
    pty: Mutex<PtyManager>,
    /// Terminal output routing: PTY inner id -> that tab's frontend channel.
    term_channels: Mutex<HashMap<SessionId, Channel<TerminalBytes>>>,
    /// One SFTP manager per tab, keyed by its public session id (§3.4).
    sftp: Mutex<HashMap<SessionId, SftpManager>>,
    /// SFTP progress routing: GUI-allocated transfer id -> owning session (§3.4).
    transfer_owner: Mutex<HashMap<TransferId, SessionId>>,
    /// Queue routing (issue #12): core transfer id -> queue item id, so `SftpOpDone`
    /// can report the outcome back into the global transfer queue.
    queue_item_of_transfer: Mutex<HashMap<TransferId, u64>>,
    /// Reverse of [`queue_item_of_transfer`] (#36): queue item id -> core transfer id.
    /// Re-dispatch lookups (`transfer_for_queue_item`, "which transfer belongs to the
    /// next item") hit this map in O(1) instead of scanning every entry, and both
    /// directions are inserted/removed together so they never disagree.
    queue_item_to_transfer: Mutex<HashMap<u64, TransferId>>,
    /// Global SFTP transfer queue (issue #12): every upload/download goes through it,
    /// one active item per session at a time, with retry on failure.
    pub(crate) queue: Mutex<TransferQueue>,
    /// Monotonic source for GUI-allocated transfer ids (§3.4).
    next_transfer_id: AtomicU64,
    /// Monotonic source for streamed snippet execution ids (issue #153), so the
    /// frontend can address a run's live lines and its Stop button by id.
    next_snippet_run_id: AtomicU64,
    /// Live streaming snippet runs keyed by run id. Values are `Arc`s so tasks share
    /// one handle; behind an `Arc<Mutex<..>>` (the vault precedent) so the per-host
    /// tasks hold the registry across awaits.
    snippet_runs: Arc<Mutex<HashMap<u64, Arc<SnippetRunHandle>>>>,
    /// One-shot latch so the startup update check fires once, on the frontend's first
    /// `reload_hosts` — i.e. only after its event bridge is listening (§3.4).
    update_check_started: AtomicBool,
    /// The host with a key-setup in flight, if any. One run at a time, mirroring the
    /// TUI's single-popup model — a second run would race a second `hosts.toml` write
    /// and clobber the progress panel (§4.2).
    key_setup: Mutex<Option<String>>,
    /// Public id <-> inner handle mapping for all sessions.
    sessions: Mutex<SessionRegistry>,
    /// Every host's port-forwarding tunnel. Unlike the pollers it is never rebuilt on
    /// reload — that would drop live tunnels on each save — only reconciled.
    tunnels: Mutex<TunnelManager>,
    /// One-shot latch so tunnels autostart once, on the first successful host load.
    tunnels_autostarted: AtomicBool,
    /// The last status of every tunnel that has not stopped, replayed to a
    /// frontend that reloads while its tunnels keep running.
    tunnel_statuses: Mutex<HashMap<String, TunnelStatusDto>>,
    /// This session's encrypted password vault (issues #100/#149). `None` when the
    /// config directory cannot be determined; behind an `Arc<Mutex<..>>` so commands
    /// can move the whole vault into a blocking task for the argon2 KDF (§3.4).
    vault: Arc<Mutex<Option<FileVault>>>,
    /// The frontend declined the vault-setup prompt this session — the prompt stays
    /// suppressed until the app restarts.
    vault_declined: AtomicBool,
    /// Session sync key (issue #99): entered in Settings for a preview/apply/push and
    /// kept **in memory only** for the rest of this run so the opt-in background task
    /// can seal rounds without asking again (§1 invariant 2). Never written to config,
    /// disk, or logs; gone when the process exits. `None` until first entered.
    sync_key: Arc<Mutex<Option<String>>>,
    /// Shared engine channel the bridge drains; cloned to `PollManager`/`PtyManager`.
    engine_tx: mpsc::Sender<CoreEvent>,
}

impl GuiState {
    pub fn new(engine_tx: mpsc::Sender<CoreEvent>, pty: PtyManager) -> Self {
        Self {
            hosts: RwLock::new(Vec::new()),
            poll: Mutex::new(None),
            pty: Mutex::new(pty),
            term_channels: Mutex::new(HashMap::new()),
            sftp: Mutex::new(HashMap::new()),
            queue: Mutex::new(TransferQueue::new()),
            transfer_owner: Mutex::new(HashMap::new()),
            queue_item_of_transfer: Mutex::new(HashMap::new()),
            queue_item_to_transfer: Mutex::new(HashMap::new()),
            next_snippet_run_id: AtomicU64::new(0),
            snippet_runs: Arc::new(Mutex::new(HashMap::new())),
            next_transfer_id: AtomicU64::new(0),
            update_check_started: AtomicBool::new(false),
            key_setup: Mutex::new(None),
            sessions: Mutex::new(SessionRegistry::default()),
            tunnels: Mutex::new(TunnelManager::new(engine_tx.clone())),
            tunnels_autostarted: AtomicBool::new(false),
            tunnel_statuses: Mutex::new(HashMap::new()),
            vault: Arc::new(Mutex::new(
                FileVault::default_location().and_then(|path| FileVault::load(path).ok()),
            )),
            vault_declined: AtomicBool::new(false),
            sync_key: Arc::new(Mutex::new(None)),
            engine_tx,
        }
    }

    /// Replace the host cache with a freshly loaded list.
    pub fn set_hosts(&self, hosts: Vec<Host>) {
        *self.hosts.write().expect("hosts lock poisoned") = hosts;
    }

    /// Clone the shared engine sender for a command that drives the core directly and
    /// reports via `CoreEvent` on the bridge — key setup (§4.2) and the startup update
    /// check (§4.3). Same channel the pollers and PTY sessions use (§3.4).
    pub fn engine_sender(&self) -> mpsc::Sender<CoreEvent> {
        self.engine_tx.clone()
    }

    /// Record the session sync key entered this run (issue #99). Memory only — never
    /// persisted anywhere; used solely by the opt-in background periodic sync and gone
    /// when the process exits.
    pub fn set_sync_key(&self, key: &str) {
        *self.sync_key.lock().expect("sync-key lock poisoned") = Some(key.to_string());
    }

    /// Snapshot of this run's session sync key, if one was entered (issue #99).
    pub fn sync_key_snapshot(&self) -> Option<String> {
        self.sync_key
            .lock()
            .expect("sync-key lock poisoned")
            .clone()
    }

    /// Snapshot the cached hosts as wire DTOs (secret fields dropped by the map).
    pub fn host_dtos(&self) -> Vec<HostDto> {
        self.hosts
            .read()
            .expect("hosts lock poisoned")
            .iter()
            .map(HostDto::from)
            .collect()
    }

    /// Resolve `names` to their full `Host` records for a backend-only op (snippet
    /// execute, key setup). Secret material rides along here and never crosses the
    /// IPC boundary. Unknown names are skipped; order follows `names`.
    pub fn hosts_by_name(&self, names: &[String]) -> Vec<Host> {
        let hosts = self.hosts.read().expect("hosts lock poisoned");
        names
            .iter()
            .filter_map(|name| hosts.iter().find(|h| &h.name == name).cloned())
            .collect()
    }

    /// Clone one host record for a backend-only connect (SFTP `connect` needs the full
    /// `Host`, secrets included; they stay backend-side, §3.4).
    pub fn host_by_name(&self, name: &str) -> Option<Host> {
        self.hosts
            .read()
            .expect("hosts lock poisoned")
            .iter()
            .find(|h| h.name == name)
            .cloned()
    }

    /// Trigger an immediate metric poll of every host (tech-gui.md §4.2). A no-op if
    /// the pollers have not started yet. Non-blocking — it only nudges the poller tasks.
    pub fn refresh_metrics(&self) {
        if let Some(poll) = self.poll.lock().expect("poll lock poisoned").as_ref() {
            poll.refresh_all();
        }
    }

    /// Vault slot handle for a command that runs the KDF-heavy lifecycle on a
    /// blocking task. Cloned `Arc`, safe to move across tasks (§3.4).
    pub fn vault_handle(&self) -> Arc<Mutex<Option<FileVault>>> {
        self.vault.clone()
    }

    /// Claim the next streamed-snippet run id — monotonic, starting at 1.
    pub fn next_snippet_run_id(&self) -> u64 {
        self.next_snippet_run_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The live-run registry, cloned into spawned tasks so `stop_snippet_run` and
    /// the completion path agree on one map.
    pub fn snippet_runs(&self) -> Arc<Mutex<HashMap<u64, Arc<SnippetRunHandle>>>> {
        Arc::clone(&self.snippet_runs)
    }

    /// `(exists, unlocked)` pair the frontend's vault prompt renders from: a vault
    /// file on disk and whether it is unlocked in this session. A missing slot (no
    /// config directory) yields both false.
    pub fn vault_status(&self) -> (bool, bool) {
        match self.vault.lock().expect("vault lock poisoned").as_ref() {
            Some(vault) => (vault.is_initialized(), vault.is_unlocked()),
            None => (false, false),
        }
    }

    /// Drop the session key; the blob stays on disk.
    pub fn vault_lock(&self) {
        if let Some(vault) = self.vault.lock().expect("vault lock poisoned").as_mut() {
            vault.lock();
        }
    }

    /// The stored secret for `name`, only while the vault is unlocked; a locked,
    /// missing or failing lookup yields `None` so callers degrade to no-secret.
    pub fn vault_lookup(&self, name: &str) -> Option<String> {
        let slot = self.vault.lock().expect("vault lock poisoned");
        match slot.as_ref() {
            Some(vault) if vault.is_unlocked() => vault.lookup(name).ok().flatten(),
            _ => None,
        }
    }

    /// Snapshot the cached hosts as full records for a backend-only export (the
    /// cloud-sync push filters secrets upstream — `crate::user_sync` — so nothing
    /// here crosses the IPC boundary).
    pub fn host_records(&self) -> Vec<Host> {
        self.hosts.read().expect("hosts lock poisoned").clone()
    }

    /// Names of hosts that have a secret in this session's *unlocked* vault —
    /// reference information only (design doc §1): the secrets themselves never
    /// leave this method. Issue #98: backed by the vault enumeration API
    /// (`SecretStore::enumerate`) instead of a per-host lookup loop — one
    /// decrypt pass over the blob, and the answer no longer depends on which
    /// host records happen to be loaded. A locked or unavailable vault yields
    /// an empty list.
    pub fn vault_reference_names(&self) -> Vec<String> {
        let slot = self.vault.lock().expect("vault lock poisoned");
        match slot.as_ref() {
            Some(vault) if vault.is_unlocked() => vault.enumerate().unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Re-hydrate hosts from the vault: a stored secret wins over any legacy
    /// plaintext still on disk (`load_hosts_with_vault` semantics). No-op while
    /// locked; per-host failures skip that host only.
    pub fn hydrate_vault_secrets(&self, hosts: &mut [Host]) {
        for host in hosts.iter_mut() {
            if let Some(secret) = self.vault_lookup(&host.name) {
                host.password = Some(secret);
            }
        }
    }

    /// Store `secret` for `host` in the vault; `Err` carries the vault's own message
    /// (never the secret). Callers gate on [`Self::vault_status`] first.
    pub fn vault_store(&self, host: &str, secret: &str) -> Result<(), String> {
        let mut slot = self.vault.lock().expect("vault lock poisoned");
        match slot.as_mut() {
            Some(vault) => vault.store(host, secret).map_err(|e| e.to_string()),
            None => Err("Vault unavailable: cannot determine the config directory".to_string()),
        }
    }

    /// Best-effort drop of `host`'s secret from the vault (delete host / key setup
    /// superseding a password). Errors are swallowed: the visible outcome already
    /// succeeded, and a stale secret is harmless.
    pub fn vault_remove(&self, host: &str) {
        if let Ok(mut slot) = self.vault.lock() {
            if let Some(vault) = slot.as_mut() {
                let _ = vault.remove(host);
            }
        }
    }

    /// Carry `host`'s stored secret over to `new_name` (issue #55: in-place rename).
    /// Backend-side only (§3.4): the secret is decrypted and re-sealed here, never
    /// routed through the UI boundary. A no-op when the vault is absent or locked —
    /// a legacy plaintext record then rides through the hosts write untouched. The
    /// store runs before the removal, so a failure leaves the old entry intact and
    /// surfaces as the command's error while the host still sits at its old name.
    pub fn vault_rename(&self, old_name: &str, new_name: &str) -> Result<(), String> {
        if self.vault_status() != (true, true) {
            return Ok(());
        }
        if let Some(secret) = self.vault_lookup(old_name) {
            self.vault_store(new_name, &secret)?;
            self.vault_remove(old_name);
        }
        Ok(())
    }

    /// Mark the session's vault prompt declined; one-shot until app restart.
    /// Returns whether this call was the first decline of the session.
    pub fn mark_vault_declined(&self) -> bool {
        self.vault_declined
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Reserve the single key-setup slot for `host`. `Ok` starts the run; `Err` names the
    /// host already running one, so a concurrent start is rejected instead of racing a
    /// second `hosts.toml` write and clobbering the progress panel (§4.2). Paired with
    /// `end_key_setup`, called on every terminal outcome of the run.
    pub fn try_begin_key_setup(&self, host: &str) -> Result<(), String> {
        let mut slot = self.key_setup.lock().expect("key_setup lock poisoned");
        if let Some(active) = slot.as_ref() {
            return Err(format!("Key setup is already running for '{active}'"));
        }
        *slot = Some(host.to_string());
        Ok(())
    }

    /// Release the key-setup slot when a run reaches any terminal outcome.
    pub fn end_key_setup(&self) {
        *self.key_setup.lock().expect("key_setup lock poisoned") = None;
    }

    /// Claim the one-shot startup update check: `true` exactly once, on the first call.
    /// Driven from `reload_hosts` so the check runs only after the frontend's event
    /// bridge is listening, never dropping `update-available` on a listener race (§3.4).
    pub fn claim_update_check(&self) -> bool {
        self.update_check_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Start (or restart) the pollers for the cached hosts. Must run inside the
    /// Tauri async runtime — `PollManager::start` spawns tokio tasks (§3.4).
    pub fn restart_pollers(&self) {
        let hosts = self.hosts.read().expect("hosts lock poisoned").clone();
        let mut poll = self.poll.lock().expect("poll lock poisoned");
        if let Some(old) = poll.take() {
            old.shutdown();
        }
        *poll = Some(PollManager::start(
            hosts,
            self.engine_tx.clone(),
            POLL_INTERVAL,
        ));
    }

    /// Start (or restart) `name`'s tunnel. Must run inside the Tauri async runtime —
    /// the tunnel is a tokio task.
    pub fn start_tunnel(&self, name: &str) -> Result<(), String> {
        let host = self
            .host_by_name(name)
            .ok_or_else(|| format!("unknown host '{name}'"))?;
        if host.local_forwards.is_empty() {
            return Err(format!("'{name}' has no port forwards"));
        }
        self.tunnels
            .lock()
            .expect("tunnels lock poisoned")
            .start(host);
        Ok(())
    }

    /// Stop `name`'s tunnel; a no-op when none runs.
    pub fn stop_tunnel(&self, name: &str) {
        self.tunnels
            .lock()
            .expect("tunnels lock poisoned")
            .stop(name);
    }

    /// Apply a reloaded host list to the running tunnels: restart the ones whose
    /// connection or rules changed, stop the ones whose host or rules are gone.
    pub fn sync_tunnels(&self) {
        let hosts = self.hosts.read().expect("hosts lock poisoned").clone();
        self.tunnels
            .lock()
            .expect("tunnels lock poisoned")
            .sync(&hosts);
    }

    /// Start every tunnel marked to start on launch — once, on the first call that
    /// finds hosts loaded. Driven from `reload_hosts`, so the statuses reach a
    /// frontend that is already listening (§3.4).
    pub fn autostart_tunnels(&self) {
        if self
            .tunnels_autostarted
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let hosts = self.hosts.read().expect("hosts lock poisoned").clone();
        self.tunnels
            .lock()
            .expect("tunnels lock poisoned")
            .autostart(&hosts);
    }

    /// Record a tunnel's status and `emit` it under one lock, so a replay can never
    /// deliver an older status after a newer one.
    pub fn tunnel_status_changed(
        &self,
        host_name: &str,
        status: &TunnelStatusDto,
        emit: impl FnOnce(),
    ) {
        let mut statuses = self
            .tunnel_statuses
            .lock()
            .expect("tunnel_statuses lock poisoned");
        if matches!(status, TunnelStatusDto::Stopped) {
            statuses.remove(host_name);
        } else {
            statuses.insert(host_name.to_string(), status.clone());
        }
        emit();
    }

    /// `emit` the last status of every tunnel of a host still in the list — the
    /// frontend's store is empty after a reload (§3.4). A status left by a host
    /// that is gone is dropped here.
    pub fn replay_tunnel_statuses(&self, mut emit: impl FnMut(&str, &TunnelStatusDto)) {
        let names: Vec<String> = self
            .hosts
            .read()
            .expect("hosts lock poisoned")
            .iter()
            .map(|h| h.name.clone())
            .collect();
        let mut statuses = self
            .tunnel_statuses
            .lock()
            .expect("tunnel_statuses lock poisoned");
        statuses.retain(|name, _| names.contains(name));
        for (name, status) in statuses.iter() {
            emit(name, status);
        }
    }

    /// Open a terminal for `host_name`, wiring its raw-output `channel`, and return
    /// the public session id. The session task starts here but cannot emit output
    /// until it connects, so registering the channel right after `open` beats the
    /// first byte (§3.4). Locks are taken un-nested to stay deadlock-free.
    pub fn open_terminal(
        &self,
        host_name: &str,
        cols: u16,
        rows: u16,
        channel: Channel<TerminalBytes>,
    ) -> Result<SessionId, String> {
        let host = self
            .hosts
            .read()
            .expect("hosts lock poisoned")
            .iter()
            .find(|h| h.name == host_name)
            .cloned()
            .ok_or_else(|| format!("unknown host '{host_name}'"))?;
        let inner = self
            .pty
            .lock()
            .expect("pty lock poisoned")
            .open(&host, cols, rows, self.engine_tx.clone())
            .map_err(|e| e.to_string())?;
        self.term_channels
            .lock()
            .expect("term_channels lock poisoned")
            .insert(inner, channel);
        Ok(self
            .sessions
            .lock()
            .expect("sessions lock poisoned")
            .register_terminal(inner))
    }

    /// Resolve a public id to its live PTY inner id and run `f` on the manager. The
    /// un-nested lock order (sessions dropped before pty is taken) lives here alone so
    /// write/resize can't drift apart. Unknown/closed ids are a no-op.
    fn on_pty_inner(&self, public: SessionId, f: impl FnOnce(&mut PtyManager, SessionId)) {
        let inner = self
            .sessions
            .lock()
            .expect("sessions lock poisoned")
            .pty_inner(public);
        if let Some(inner) = inner {
            let mut pty = self.pty.lock().expect("pty lock poisoned");
            f(&mut pty, inner);
        }
    }

    /// Forward keystrokes to a terminal. Unknown/closed ids are a no-op.
    pub fn write_terminal(&self, public: SessionId, data: &[u8]) {
        self.on_pty_inner(public, |pty, inner| {
            let _ = pty.write(inner, data);
        });
    }

    /// Relay a resize (window_change) to a terminal. Unknown/closed ids are a no-op.
    pub fn resize_terminal(&self, public: SessionId, cols: u16, rows: u16) {
        self.on_pty_inner(public, |pty, inner| {
            let _ = pty.resize(inner, cols, rows);
        });
    }

    /// User-initiated close: tear down the core session and drop its routing state,
    /// so the task's later `PtyExited` finds no mapping and emits no `terminal-exited`
    /// (the frontend already tore the tab down, §3.4).
    pub fn close_terminal(&self, public: SessionId) {
        let inner = self
            .sessions
            .lock()
            .expect("sessions lock poisoned")
            .remove_by_public(public);
        if let Some(inner) = inner {
            self.pty.lock().expect("pty lock poisoned").close(inner);
            self.term_channels
                .lock()
                .expect("term_channels lock poisoned")
                .remove(&inner);
        }
    }

    /// Route a raw PTY chunk (keyed by inner id) into its tab's channel. Called by
    /// the raw-output forwarder; unknown/closed ids are dropped (§3.6). `true` when a
    /// tab took it.
    pub fn send_terminal_output(&self, inner: SessionId, bytes: Vec<u8>) -> bool {
        let channel = self
            .term_channels
            .lock()
            .expect("term_channels lock poisoned")
            .get(&inner)
            .cloned();
        channel.is_some_and(|channel| channel.send(TerminalBytes(bytes)).is_ok())
    }

    /// Remote-side exit: map the inner id to its public id and drop all routing
    /// state. Returns the public id to emit `terminal-exited` for, or `None` if the
    /// user already closed it (§3.4). The ended task never prunes its own
    /// `PtyManager` slot, so — like the TUI's `PtyExited` handler — we `close` it
    /// here (a no-op control send to a dead task) to avoid leaking the session Vec
    /// entry on every remote exit or failed connect.
    pub fn terminal_exited(&self, inner: SessionId) -> Option<SessionId> {
        let public = self
            .sessions
            .lock()
            .expect("sessions lock poisoned")
            .remove_by_pty(inner);
        self.pty.lock().expect("pty lock poisoned").close(inner);
        self.term_channels
            .lock()
            .expect("term_channels lock poisoned")
            .remove(&inner);
        public
    }

    /// Store a freshly connected SFTP manager under a new public session id (§3.4).
    /// The id comes from the shared registry so it never collides with a terminal id.
    pub fn register_sftp(&self, manager: SftpManager) -> SessionId {
        let id = self
            .sessions
            .lock()
            .expect("sessions lock poisoned")
            .allocate();
        self.sftp
            .lock()
            .expect("sftp lock poisoned")
            .insert(id, manager);
        id
    }

    /// Enqueue a command to a live SFTP session. Unknown/closed ids are a no-op
    /// (fire-and-forget, mirroring the core's own model, §3.4).
    pub fn send_sftp(&self, session_id: SessionId, cmd: SftpCommand) -> bool {
        self.sftp
            .lock()
            .expect("sftp lock poisoned")
            .get(&session_id)
            .is_some_and(|manager| manager.send(cmd))
    }

    /// Dispatch the active queue item. A closed session or full command channel is
    /// reported to the queue instead of leaving an item stuck as Active; bounded
    /// retries then advance the session to its next item.
    pub fn dispatch_queue_item(&self, mut item: QueueItem, mut transfer_id: TransferId) {
        loop {
            let is_directory =
                item.label.starts_with("upload dir ") || item.label.starts_with("download dir ");
            let command = match (item.direction, is_directory) {
                (TransferDirection::Upload, true) => SftpCommand::UploadDir {
                    local: item.source.clone(),
                    remote: item.target.clone(),
                    transfer_id,
                },
                (TransferDirection::Upload, false) => SftpCommand::Upload {
                    local: item.source.clone(),
                    remote: item.target.clone(),
                    transfer_id,
                },
                (TransferDirection::Download, true) => SftpCommand::DownloadDir {
                    remote: item.source.clone(),
                    local: item.target.clone(),
                    transfer_id,
                },
                (TransferDirection::Download, false) => SftpCommand::Download {
                    remote: item.source.clone(),
                    local: item.target.clone(),
                    transfer_id,
                },
            };
            if self.send_sftp(item.session_id, command) {
                return;
            }
            let Some((next_item, next_transfer_id)) = self.report_queue_item(
                item.id,
                Err("SFTP session is closed or its command queue is full".into()),
            ) else {
                return;
            };
            item = next_item;
            transfer_id = next_transfer_id;
        }
    }

    /// Snapshot of every queued/active/finished transfer for the queue UI.
    pub fn transfer_queue_items(&self) -> Vec<QueueItem> {
        self.queue
            .lock()
            .expect("queue lock poisoned")
            .items()
            .to_vec()
    }

    /// Manually retry a cancelled transfer (issue #12). Returns false for unknown
    /// ids or items that are not cancelled.
    pub fn retry_transfer(&self, id: u64) -> bool {
        self.queue.lock().expect("queue lock poisoned").retry(id)
    }

    /// Remove finished transfers from the queue history (issue #12).
    pub fn clear_finished_transfers(&self) {
        // The core drops exactly the terminal, non-in-flight items (#35 retain rule);
        // collect their ids first so their routing bookkeeping can be released with
        // them — otherwise the maps grow for as long as the history does (#36).
        let droppable: Vec<u64> = self
            .queue
            .lock()
            .expect("queue lock poisoned")
            .items()
            .iter()
            .filter(|i| {
                matches!(i.state, TransferState::Done | TransferState::Cancelled) && !i.in_flight
            })
            .map(|i| i.id)
            .collect();
        self.queue
            .lock()
            .expect("queue lock poisoned")
            .clear_finished();
        for item_id in droppable {
            self.release_queue_routing(item_id);
        }
    }

    /// Remember which core transfer id belongs to which queue item (issue #12), so a
    /// `SftpOpDone` carrying that transfer id can report the outcome back into the
    /// queue and let it advance.
    pub fn register_queue_item(&self, item_id: u64, transfer_id: TransferId) {
        self.queue_item_of_transfer
            .lock()
            .expect("queue_item_of_transfer lock poisoned")
            .insert(transfer_id, item_id);
        // Keep the reverse direction in lockstep (#36).
        self.queue_item_to_transfer
            .lock()
            .expect("queue_item_to_transfer lock poisoned")
            .insert(item_id, transfer_id);
    }

    /// The queue item a finished core transfer belongs to (issue #12).
    pub fn queue_item_for_transfer(&self, transfer_id: TransferId) -> Option<u64> {
        self.queue_item_of_transfer
            .lock()
            .expect("queue_item_of_transfer lock poisoned")
            .get(&transfer_id)
            .copied()
    }

    /// The core transfer id of a queue item, for re-dispatch after a manual retry.
    pub fn transfer_for_queue_item(&self, item_id: u64) -> Option<TransferId> {
        // O(1) reverse lookup via the mirrored map (#36).
        self.queue_item_to_transfer
            .lock()
            .expect("queue_item_to_transfer lock poisoned")
            .get(&item_id)
            .copied()
    }

    /// Cancel one queue item (user cancel); active items become `Cancelled`, queued
    /// ones are dropped. Returns false for unknown/finished ids.
    ///
    /// A dropped queued item will never receive a completion, so its routing
    /// bookkeeping is released here (#35) — a stray transfer id then routes to nothing
    /// instead of into a dead queue entry. An active item keeps its mappings until its
    /// late report arrives; the core retains it until then.
    pub fn cancel_queue_item(&self, item_id: u64) -> bool {
        let mut queue = self.queue.lock().expect("queue lock poisoned");
        // `is_pending` items are the ones `cancel` deletes outright (queued / awaiting
        // retry); only those never reached the manager and owe no completion.
        let discarded = queue
            .items()
            .iter()
            .any(|i| i.id == item_id && i.is_pending());
        let removed = queue.cancel(item_id);
        drop(queue);
        if removed && discarded {
            self.release_queue_routing(item_id);
        }
        removed
    }

    /// Drop every routing entry that points at `item_id` — the transfer→item mapping and
    /// the transfer-owner entry — for an item discarded before it was ever dispatched
    /// (#35). The transfer ids themselves stay consumed; only the maps shrink. The
    /// reverse (item→transfer) entry goes too, so both directions agree (#36).
    pub fn release_queue_routing(&self, item_id: u64) {
        if let Some(transfer_id) = self
            .queue_item_to_transfer
            .lock()
            .expect("queue_item_to_transfer lock poisoned")
            .remove(&item_id)
        {
            self.queue_item_of_transfer
                .lock()
                .expect("queue_item_of_transfer lock poisoned")
                .remove(&transfer_id);
            self.release_transfer(transfer_id);
        }
    }

    /// Report the outcome of a finished transfer back into the queue (issue #12):
    /// `Ok` marks it done, `Err` retries it within its budget. The queue then activates
    /// the session's next pending item so transfers keep flowing without user action.
    ///
    /// Order matters (#36): the routing mappings are read first to compute the next
    /// dispatch, and only afterwards is a Done item's routing pruned — a Failed item
    /// (retries left) or Cancelled item keeps its mapping because a manual retry
    /// re-dispatches through it and history pruning releases it later.
    pub fn report_queue_item(
        &self,
        item_id: u64,
        result: Result<(), String>,
    ) -> Option<(QueueItem, TransferId)> {
        let mut queue = self.queue.lock().expect("queue lock poisoned");
        // Remember the session before reporting: after `report` the item may be Done or
        // Cancelled and no longer locatable by id alone.
        let session_id = queue
            .items()
            .iter()
            .find(|i| i.id == item_id)
            .map(|i| i.session_id);
        let outcome = queue.report(item_id, result);
        // Keep the session's queue moving: dispatch its next pending item (a failed
        // item with retries left is pending again; a Done/Cancelled slot is free).
        let dispatched = (|| {
            let sid = session_id?;
            let next_id = queue.activate_next(sid)?;
            let item = queue
                .items()
                .iter()
                .find(|item| item.id == next_id)?
                .clone();
            // O(1) reverse lookup instead of scanning the forward map (#36).
            let transfer_id = self
                .queue_item_to_transfer
                .lock()
                .expect("queue_item_to_transfer lock poisoned")
                .get(&next_id)
                .copied()?;
            Some((item, transfer_id))
        })();
        // A Done item is never dispatched or retried again — once the next dispatch
        // decision has been computed, its routing entries are pruned (#36). Late
        // duplicates of its completion then route to a clean no-op.
        if outcome == TransferState::Done {
            self.release_queue_routing(item_id);
        }
        dispatched
    }

    /// Cancel the transfer a live SFTP session is running; unknown ids are a no-op.
    pub fn cancel_sftp(&self, session_id: SessionId) {
        if let Some(manager) = self
            .sftp
            .lock()
            .expect("sftp lock poisoned")
            .get(&session_id)
        {
            manager.cancel();
        }
    }

    /// Signal a running recursive scan ([`SftpCommand::ScanDir`]) of this session to stop
    /// at its next listing (issue #11); unknown ids are a no-op. The scan reports the
    /// cancellation in-band via `sftp-scan-done`.
    pub fn cancel_scan(&self, session_id: SessionId) {
        if let Some(manager) = self
            .sftp
            .lock()
            .expect("sftp lock poisoned")
            .get(&session_id)
        {
            manager.cancel_scan();
        }
    }

    /// Allocate a transfer id owned by `session_id`, so its `FileTransferProgress`
    /// events route back to the right tab via `transfer_owner` (§3.4).
    pub fn next_transfer(&self, session_id: SessionId) -> TransferId {
        let id = self.next_transfer_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.transfer_owner
            .lock()
            .expect("transfer_owner lock poisoned")
            .insert(id, session_id);
        id
    }

    /// Release a transfer-owner mapping allocated by [`next_transfer`] when the command
    /// that requested it never reached the manager (#37), so no phantom progress state
    /// leaks. The id itself stays consumed — only the routing entry is dropped.
    pub fn release_transfer(&self, transfer_id: TransferId) {
        self.transfer_owner
            .lock()
            .expect("transfer_owner lock poisoned")
            .remove(&transfer_id);
    }

    /// The session that owns a transfer id, for progress routing (§3.4/§4.1).
    pub fn transfer_session(&self, transfer_id: TransferId) -> Option<SessionId> {
        self.transfer_owner
            .lock()
            .expect("transfer_owner lock poisoned")
            .get(&transfer_id)
            .copied()
    }

    /// User-initiated SFTP close: drop the manager (its transfer cancelled, a graceful
    /// `Disconnect` to its task) and prune this session's routing from BOTH maps (§3.4,
    /// #36): every transfer id it owns loses its owner entry and — when registered in
    /// the queue — both queue-routing directions. Late events route to clean no-ops.
    pub fn close_sftp(&self, session_id: SessionId) {
        if let Some(manager) = self
            .sftp
            .lock()
            .expect("sftp lock poisoned")
            .remove(&session_id)
        {
            manager.disconnect();
        }
        let owned: Vec<TransferId> = self
            .transfer_owner
            .lock()
            .expect("transfer_owner lock poisoned")
            .iter()
            .filter(|(_, owner)| **owner == session_id)
            .map(|(transfer_id, _)| *transfer_id)
            .collect();
        for transfer_id in owned {
            self.transfer_owner
                .lock()
                .expect("transfer_owner lock poisoned")
                .remove(&transfer_id);
            // Follow the queue routing through both directions when registered (#36).
            if let Some(item_id) = self
                .queue_item_of_transfer
                .lock()
                .expect("queue_item_of_transfer lock poisoned")
                .remove(&transfer_id)
            {
                self.queue_item_to_transfer
                    .lock()
                    .expect("queue_item_to_transfer lock poisoned")
                    .remove(&item_id);
            }
        }
        // Cancel this session's queued transfers (issue #12). report() on a cancelled
        // id is a no-op, so the in-flight task can finish without panicking.
        let mut queue = self.queue.lock().expect("queue lock poisoned");
        let ids: Vec<u64> = queue
            .items_for_session(session_id)
            .into_iter()
            .map(|item| item.id)
            .collect();
        for id in ids {
            queue.cancel(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ids_are_unique_and_monotonic() {
        let mut reg = SessionRegistry::default();
        let a = reg.register_terminal(1);
        let b = reg.register_terminal(2);
        let c = reg.register_terminal(3);
        assert_eq!((a, b, c), (1, 2, 3));
    }

    #[test]
    fn distinct_inner_ids_get_distinct_public_ids() {
        // Two PTY sessions that (hypothetically) reused an inner id space still map
        // to unique public ids — the frontend never sees a collision (§3.4).
        let mut reg = SessionRegistry::default();
        let first = reg.register_terminal(1);
        let second = reg.register_terminal(1);
        assert_ne!(first, second);
    }

    #[test]
    fn maps_public_to_inner_both_ways() {
        let mut reg = SessionRegistry::default();
        let public = reg.register_terminal(7);
        assert_eq!(reg.pty_inner(public), Some(7));
    }

    #[test]
    fn remove_by_public_clears_both_directions() {
        let mut reg = SessionRegistry::default();
        let public = reg.register_terminal(7);
        assert_eq!(reg.remove_by_public(public), Some(7));
        assert_eq!(reg.pty_inner(public), None);
        // The reverse mapping is gone too: a late exit finds nothing to emit.
        assert_eq!(reg.remove_by_pty(7), None);
    }

    #[test]
    fn remove_by_pty_returns_public_for_the_exit_event() {
        let mut reg = SessionRegistry::default();
        let public = reg.register_terminal(9);
        assert_eq!(reg.remove_by_pty(9), Some(public));
        assert_eq!(reg.pty_inner(public), None);
    }

    #[test]
    fn removing_one_session_leaves_others_intact() {
        let mut reg = SessionRegistry::default();
        let a = reg.register_terminal(10);
        let b = reg.register_terminal(20);
        reg.remove_by_public(a);
        assert_eq!(reg.pty_inner(b), Some(20));
    }

    #[test]
    fn unknown_ids_resolve_to_none() {
        let reg = SessionRegistry::default();
        assert_eq!(reg.pty_inner(999), None);
    }

    #[test]
    fn sftp_and_terminal_ids_share_one_monotonic_space() {
        // An SFTP `allocate` and a terminal `register` draw from the same counter, so
        // the frontend never sees a terminal id collide with an SFTP id (§3.4).
        let mut reg = SessionRegistry::default();
        let term = reg.register_terminal(1);
        let sftp = reg.allocate();
        let term2 = reg.register_terminal(1);
        assert_eq!((term, sftp, term2), (1, 2, 3));
        // The SFTP id has no inner PTY mapping — it is keyed by its public id directly.
        assert_eq!(reg.pty_inner(sftp), None);
    }

    #[test]
    fn transfer_ids_are_unique_and_route_to_their_owning_session() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        // Two concurrent SFTP tabs (public ids 1 and 2) each issue transfers.
        let (a, b) = (1, 2);
        let t1 = state.next_transfer(a);
        let t2 = state.next_transfer(b);
        let t3 = state.next_transfer(a);
        assert!(
            t1 != t2 && t2 != t3 && t1 != t3,
            "transfer ids must be unique"
        );
        assert_eq!(state.transfer_session(t1), Some(a));
        assert_eq!(state.transfer_session(t2), Some(b));
        assert_eq!(state.transfer_session(t3), Some(a));
        assert_eq!(state.transfer_session(999), None);

        // Closing one session prunes only its transfers; the other tab is untouched.
        state.close_sftp(a);
        assert_eq!(state.transfer_session(t1), None);
        assert_eq!(state.transfer_session(t3), None);
        assert_eq!(state.transfer_session(t2), Some(b));
    }

    /// `release_transfer` drops exactly one routing entry — the rest of the map stays
    /// intact (#37).
    #[test]
    fn release_transfer_drops_only_the_released_mapping() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        let keep = state.next_transfer(7);
        let released = state.next_transfer(8);
        assert_eq!(state.transfer_session(released), Some(8));

        state.release_transfer(released);
        assert_eq!(state.transfer_session(released), None);
        assert_eq!(state.transfer_session(keep), Some(7));
        assert_eq!(
            state.transfer_owner.lock().unwrap().len(),
            1,
            "the owner map is back to baseline"
        );
    }

    /// Cancelling a *queued* item deletes it from the queue; no completion will ever
    /// arrive for its transfer id, so both routing maps must be released (#35). An
    /// unrelated item's mappings survive.
    #[test]
    fn cancel_queued_item_releases_its_routing_bookkeeping() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        // Two items on one session, registered exactly like `enqueue_transfer` does.
        let keep_transfer = state.next_transfer(3);
        let keep_item = {
            let mut q = state.queue.lock().unwrap();
            let id = q.enqueue(
                3,
                "dl a".into(),
                TransferDirection::Download,
                "/r/a".into(),
                "/l/a".into(),
            );
            state.register_queue_item(id, keep_transfer);
            id
        };
        let dropped_transfer = state.next_transfer(3);
        let dropped_item = {
            let mut q = state.queue.lock().unwrap();
            let id = q.enqueue(
                3,
                "dl b".into(),
                TransferDirection::Download,
                "/r/b".into(),
                "/l/b".into(),
            );
            state.register_queue_item(id, dropped_transfer);
            id
        };

        assert!(state.cancel_queue_item(dropped_item));
        assert_eq!(state.queue_item_for_transfer(dropped_transfer), None);
        assert_eq!(state.transfer_session(dropped_transfer), None);
        // The reverse direction is released too, so both maps agree (#36).
        assert_eq!(state.transfer_for_queue_item(dropped_item), None);
        assert_eq!(
            state.queue_item_to_transfer.lock().unwrap().len(),
            1,
            "only the surviving item's reverse entry remains"
        );
        // The surviving item's routing is untouched.
        assert_eq!(
            state.queue_item_for_transfer(keep_transfer),
            Some(keep_item)
        );
        assert_eq!(state.transfer_session(keep_transfer), Some(3));
        assert_eq!(
            state.transfer_for_queue_item(keep_item),
            Some(keep_transfer)
        );
    }

    /// The stall regression (#35): a cancelled active item survives `clear_finished`
    /// while in flight, and its late completion still routes — the session's next item
    /// is handed back for dispatch instead of being stranded in the queue.
    #[test]
    fn cancelled_active_item_survives_clear_and_its_late_report_advances() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        let active_transfer = state.next_transfer(5);
        let active_item = {
            let mut q = state.queue.lock().unwrap();
            let id = q.enqueue(
                5,
                "dl a".into(),
                TransferDirection::Download,
                "/r/a".into(),
                "/l/a".into(),
            );
            state.register_queue_item(id, active_transfer);
            id
        };
        let next_transfer = state.next_transfer(5);
        let next_item = {
            let mut q = state.queue.lock().unwrap();
            let id = q.enqueue(
                5,
                "dl b".into(),
                TransferDirection::Download,
                "/r/b".into(),
                "/l/b".into(),
            );
            state.register_queue_item(id, next_transfer);
            id
        };

        // Activate A (mirrors `enqueue_transfer`'s dispatch), then cancel it while active.
        let activated = state
            .queue
            .lock()
            .unwrap()
            .activate_next(5)
            .expect("slot free");
        assert_eq!(activated, active_item);
        assert!(state.cancel_queue_item(active_item));
        // The cancelled item keeps its routing until its late report (#35).
        assert_eq!(
            state.queue_item_for_transfer(active_transfer),
            Some(active_item)
        );

        // History clear must not drop the in-flight cancelled item.
        state.clear_finished_transfers();
        assert!(state
            .queue
            .lock()
            .unwrap()
            .items()
            .iter()
            .any(|i| i.id == active_item));

        // The late completion arrives: it routes, clears the marker, and hands B back.
        let (item, transfer_id) = state
            .report_queue_item(active_item, Ok(()))
            .expect("the session's queue keeps moving");
        assert_eq!(item.id, next_item);
        assert_eq!(transfer_id, next_transfer);
        // The cancelled item stays routable for a manual retry until history is
        // cleared; clearing then releases its routing from BOTH maps (#36).
        assert_eq!(
            state.transfer_for_queue_item(active_item),
            Some(active_transfer)
        );
        state.clear_finished_transfers();
        assert_eq!(state.transfer_for_queue_item(active_item), None);
        assert_eq!(state.queue_item_for_transfer(active_transfer), None);
        assert_eq!(state.transfer_session(active_transfer), None);
    }

    /// The delete path against an unknown session reports Err and releases the transfer
    /// id it allocated, so no phantom progress state leaks (#37). The pre-existing entry
    /// owned by another session proves the map returns to its baseline.
    #[test]
    fn delete_on_unknown_session_errors_and_leaves_no_transfer_owner_entry() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());
        let keep = state.next_transfer(7);

        let err = crate::commands::sftp::delete_remote(&state, 999, "/remote/file".into())
            .expect_err("an unknown session cannot enqueue");
        assert!(
            err.message.contains("could not be queued"),
            "user-visible message: {}",
            err.message
        );
        // The delete path allocated one transfer id and must have released it again.
        assert_eq!(
            state.transfer_owner.lock().unwrap().len(),
            1,
            "transfer_owner is back to baseline"
        );
        assert_eq!(state.transfer_session(keep), Some(7));
    }

    /// Enqueue + register exactly like `commands/sftp::enqueue_transfer` does, minus the
    /// dispatch — returns (item id, transfer id).
    fn enqueue_registered(state: &GuiState, session_id: u64, label: &str) -> (u64, TransferId) {
        let transfer_id = state.next_transfer(session_id);
        let item_id = {
            let mut q = state.queue.lock().unwrap();
            let id = q.enqueue(
                session_id,
                label.into(),
                TransferDirection::Download,
                "/r/x".into(),
                "/l/x".into(),
            );
            state.register_queue_item(id, transfer_id);
            id
        };
        (item_id, transfer_id)
    }

    /// The growth regression (#36): every successfully completed transfer releases its
    /// routing from all three maps, so N complete-report cycles leave the state at its
    /// baseline. Mid-queue completion still hands back the next item BEFORE pruning —
    /// the dispatch decision reads the mappings first.
    #[test]
    fn completed_transfers_leave_every_routing_map_at_baseline() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        // Two items on one session: the first completion must still return the second.
        let (item_a, transfer_a) = enqueue_registered(&state, 4, "dl a");
        let (item_b, transfer_b) = enqueue_registered(&state, 4, "dl b");
        assert_eq!(state.queue.lock().unwrap().activate_next(4), Some(item_a));
        let (next_item, next_transfer) = state
            .report_queue_item(item_a, Ok(()))
            .expect("the session's queue keeps moving");
        assert_eq!((next_item.id, next_transfer), (item_b, transfer_b));
        // Item A's routing is gone; B's is untouched (prune after the dispatch read).
        assert_eq!(state.queue_item_for_transfer(transfer_a), None);
        assert_eq!(state.transfer_for_queue_item(item_a), None);
        assert_eq!(state.transfer_session(transfer_a), None);
        assert_eq!(state.queue_item_for_transfer(transfer_b), Some(item_b));
        assert_eq!(state.transfer_for_queue_item(item_b), Some(transfer_b));

        // B completes with nothing pending: every map is back to baseline (#36).
        let drained = state.report_queue_item(item_b, Ok(()));
        assert!(drained.is_none(), "nothing left to activate");
        assert_eq!(state.queue_item_of_transfer.lock().unwrap().len(), 0);
        assert_eq!(state.queue_item_to_transfer.lock().unwrap().len(), 0);
        assert_eq!(state.transfer_owner.lock().unwrap().len(), 0);
    }

    /// Closing a session prunes its routing from BOTH maps (#36), while another
    /// session's entries survive. A late completion of the closed session's transfer
    /// routes to a clean no-op.
    #[test]
    fn close_sftp_prunes_both_routing_maps_for_the_session() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        let (closed_item, closed_transfer) = enqueue_registered(&state, 1, "dl a");
        // A plain delete-style transfer with no queue item — owner entry only.
        let lone_transfer = state.next_transfer(1);
        let (keep_item, keep_transfer) = enqueue_registered(&state, 2, "dl b");

        state.close_sftp(1);

        assert_eq!(state.transfer_session(closed_transfer), None);
        assert_eq!(state.queue_item_for_transfer(closed_transfer), None);
        assert_eq!(state.transfer_for_queue_item(closed_item), None);
        assert_eq!(state.transfer_session(lone_transfer), None);
        // The other session's routing is untouched, in both directions.
        assert_eq!(state.transfer_session(keep_transfer), Some(2));
        assert_eq!(
            state.queue_item_for_transfer(keep_transfer),
            Some(keep_item)
        );
        assert_eq!(
            state.transfer_for_queue_item(keep_item),
            Some(keep_transfer)
        );
        assert_eq!(state.queue_item_of_transfer.lock().unwrap().len(), 1);
        assert_eq!(state.queue_item_to_transfer.lock().unwrap().len(), 1);
    }

    /// Reverse-lookup correctness after mixed insert/remove (#36): registrations, a
    /// cancelled-while-active item that keeps its mapping until its late report, and a
    /// history clear each resolve the right way in O(1) — no stale or cross-wired hits.
    #[test]
    fn reverse_lookup_stays_consistent_across_mixed_insert_and_remove() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        let (item_1, transfer_1) = enqueue_registered(&state, 6, "dl a");
        let (item_2, transfer_2) = enqueue_registered(&state, 6, "dl b");
        let (item_3, transfer_3) = enqueue_registered(&state, 7, "dl c");
        for (item, transfer) in [
            (item_1, transfer_1),
            (item_2, transfer_2),
            (item_3, transfer_3),
        ] {
            assert_eq!(state.transfer_for_queue_item(item), Some(transfer));
            assert_eq!(state.queue_item_for_transfer(transfer), Some(item));
        }

        // Cancel item 2 while queued: it is deleted outright, so its routing (both
        // directions) is released immediately (#35/#36).
        assert!(state.cancel_queue_item(item_2));
        assert_eq!(state.transfer_for_queue_item(item_2), None);
        assert_eq!(state.queue_item_for_transfer(transfer_2), None);
        // Neighbours are unaffected.
        assert_eq!(state.transfer_for_queue_item(item_1), Some(transfer_1));
        assert_eq!(state.transfer_for_queue_item(item_3), Some(transfer_3));

        // A Done completion drains its own entry only; the others stay routable.
        assert_eq!(state.queue.lock().unwrap().activate_next(6), Some(item_1));
        assert!(state.report_queue_item(item_1, Ok(())).is_none());
        assert_eq!(state.transfer_for_queue_item(item_1), None);
        assert_eq!(state.transfer_for_queue_item(item_3), Some(transfer_3));
        assert_eq!(
            state.queue_item_to_transfer.lock().unwrap().len(),
            1,
            "only the untouched item's reverse entry remains"
        );
    }

    // A remote exit must prune the core PtyManager slot (the ended task never removes
    // its own entry). Without `pty.close` in `terminal_exited` this leaks per exit.
    #[tokio::test]
    async fn remote_exit_prunes_the_pty_session() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let (raw_tx, _raw_rx) = mpsc::channel(8);
        let state = GuiState::new(engine_tx, PtyManager::with_raw_output(raw_tx));
        state.set_hosts(vec![Host {
            name: "h".to_string(),
            ..Host::default()
        }]);

        // A no-op output channel is enough — this asserts lifecycle, not bytes.
        let channel = Channel::new(|_| Ok(()));
        let public = state.open_terminal("h", 80, 24, channel).unwrap();
        let inner = state
            .sessions
            .lock()
            .unwrap()
            .pty_inner(public)
            .expect("registered");

        // Live session: `parser_for` is Some only while the manager holds the slot.
        assert!(state.pty.lock().unwrap().parser_for(inner).is_some());

        assert_eq!(state.terminal_exited(inner), Some(public));
        // Pruned — no leaked PtyManager.sessions entry.
        assert!(state.pty.lock().unwrap().parser_for(inner).is_none());
    }

    #[test]
    fn key_setup_runs_one_at_a_time() {
        // A second start while one is in flight is rejected (no racing hosts.toml write /
        // panel clobber); the slot frees on the terminal outcome so a retry succeeds (§4.2).
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());

        assert!(state.try_begin_key_setup("web-1").is_ok());
        let busy = state.try_begin_key_setup("web-2").unwrap_err();
        assert!(
            busy.contains("web-1"),
            "rejection names the busy host: {busy}"
        );
        // The same host cannot double-start either.
        assert!(state.try_begin_key_setup("web-1").is_err());

        state.end_key_setup();
        assert!(state.try_begin_key_setup("web-2").is_ok());
    }

    #[test]
    fn update_check_is_claimed_exactly_once() {
        // The startup update check must fire once (the first reload), never again — so a
        // later `reload_hosts` (after a host edit) does not re-hit GitHub (§3.4).
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());
        assert!(state.claim_update_check());
        assert!(!state.claim_update_check());
        assert!(!state.claim_update_check());
    }

    #[test]
    fn open_terminal_rejects_an_unknown_host() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());
        let channel = Channel::new(|_| Ok(()));
        assert!(state.open_terminal("nope", 80, 24, channel).is_err());
    }

    fn tunnel_host(name: &str, autostart: bool, forwards: &[&str]) -> Host {
        Host {
            name: name.to_string(),
            // Nothing answers on port 1, so a started tunnel just keeps retrying.
            hostname: "127.0.0.1".to_string(),
            port: 1,
            local_forwards: forwards.iter().map(|f| f.parse().expect("rule")).collect(),
            tunnel_autostart: autostart,
            ..Host::default()
        }
    }

    /// A loopback port nothing listens on right now.
    fn free_port() -> u16 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        probe.local_addr().expect("addr").port()
    }

    #[tokio::test]
    async fn start_tunnel_needs_a_known_host_with_forwards() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());
        state.set_hosts(vec![tunnel_host("bare", false, &[])]);
        assert!(state
            .start_tunnel("ghost")
            .unwrap_err()
            .contains("unknown host"));
        assert!(state
            .start_tunnel("bare")
            .unwrap_err()
            .contains("no port forwards"));
    }

    #[tokio::test]
    async fn tunnels_autostart_once_and_only_where_asked() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(64);
        let state = GuiState::new(engine_tx, PtyManager::new());
        let rule = |port: u16| format!("{port}:localhost:80");
        state.set_hosts(vec![
            tunnel_host("auto", true, &[&rule(free_port())]),
            tunnel_host("manual", false, &[&rule(free_port())]),
            tunnel_host("empty", true, &[]),
        ]);

        state.autostart_tunnels();
        let running = |name| state.tunnels.lock().unwrap().is_running(name);
        assert!(running("auto"));
        assert!(!running("manual") && !running("empty"));

        // A later reload must not start what the user has since stopped.
        state.stop_tunnel("auto");
        state.autostart_tunnels();
        assert!(!running("auto"));
    }

    #[test]
    fn a_reloaded_frontend_gets_the_live_tunnel_statuses_back() {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());
        state.set_hosts(vec![
            tunnel_host("up", false, &[]),
            tunnel_host("down", false, &[]),
        ]);

        let mut emitted = 0;
        let retrying = TunnelStatusDto::Retrying {
            message: "connection lost".to_string(),
        };
        state.tunnel_status_changed("up", &TunnelStatusDto::Up, || emitted += 1);
        state.tunnel_status_changed("down", &retrying, || emitted += 1);
        state.tunnel_status_changed("down", &TunnelStatusDto::Stopped, || emitted += 1);
        state.tunnel_status_changed("gone", &TunnelStatusDto::Up, || emitted += 1);
        assert_eq!(emitted, 4, "every change still goes out live");

        // Only a tunnel that has not stopped, of a host still listed, comes back.
        let mut replayed = Vec::new();
        state.replay_tunnel_statuses(|name, status| {
            replayed.push((name.to_string(), status.clone()))
        });
        assert_eq!(replayed.len(), 1);
        assert!(matches!(replayed[0].1, TunnelStatusDto::Up));
    }

    /// A `GuiState` whose vault slot holds an initialized, unlocked vault in a fresh
    /// temp directory (issue #55 tests). Each call gets its own path so parallel
    /// tests never share a blob.
    fn state_with_unlocked_vault(tag: &str) -> GuiState {
        let (engine_tx, _engine_rx) = mpsc::channel::<CoreEvent>(8);
        let state = GuiState::new(engine_tx, PtyManager::new());
        let path = std::env::temp_dir().join(format!("vsk55-vault-rename-{tag}.bin"));
        let _ = std::fs::remove_file(&path);
        let mut vault = FileVault::load(&path).expect("load fresh vault path");
        vault
            .initialize("master-password")
            .expect("initialize vault");
        *state.vault_handle().lock().expect("vault lock poisoned") = Some(vault);
        state
    }

    #[test]
    fn vault_rename_moves_the_secret_and_drops_the_old_entry() {
        // Issue #55: the stored secret survives a host rename, server-side — the UI
        // boundary never sees it (§3.4).
        let state = state_with_unlocked_vault("move");
        state.vault_store("web-old", "s3cr3t").expect("store");

        state
            .vault_rename("web-old", "web-new")
            .expect("rename while unlocked");

        assert_eq!(
            state.vault_lookup("web-new").as_deref(),
            Some("s3cr3t"),
            "the secret now answers under the new name"
        );
        assert_eq!(state.vault_lookup("web-old"), None, "the old slot is gone");
    }

    #[test]
    fn vault_rename_is_a_no_op_while_locked() {
        // Locked vault: nothing moves, nothing fails — the legacy plaintext record
        // rides through the hosts write untouched (save_host's documented fallback).
        let state = state_with_unlocked_vault("locked");
        state
            .vault_store("web", "s3cr3t")
            .expect("store while unlocked");
        state.vault_lock();

        assert!(state.vault_rename("web", "renamed").is_ok());
        // Unreachable while locked, but the entry stayed under the old name for the
        // next unlock — a rename must not orphan or drop it either way.
        {
            let handle = state.vault_handle();
            let mut slot = handle.lock().expect("vault lock poisoned");
            slot.as_mut()
                .expect("vault present")
                .unlock("master-password")
                .expect("unlock");
        }
        assert_eq!(state.vault_lookup("web").as_deref(), Some("s3cr3t"));
        assert_eq!(state.vault_lookup("renamed"), None);
    }

    #[test]
    fn vault_rename_without_a_stored_secret_succeeds() {
        // A host without a vault entry renames like any other; there is nothing to move.
        let state = state_with_unlocked_vault("no-secret");
        assert!(state.vault_rename("web", "renamed").is_ok());
    }
}
