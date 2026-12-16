//! Core-event bridge (tech-gui.md §3.4): one long-lived task drains the shared
//! engine channel and maps each `CoreEvent` to a typed IPC event. Status, metrics
//! and discovered services land here; the raw PTY byte stream rides its own
//! forwarder (`forward_terminal_output`) into the per-session channels (§3.6), and
//! PTY-exit is handed on to it so a session's last output is routed first.

use std::collections::HashSet;

use crate::dto::{FileEntryDto, SyncFileMetaDto, TransferProgressDto, TunnelStatusDto};
use crate::events;
use crate::state::GuiState;
use tauri::{AppHandle, Manager};
use tauri_specta::Event;
use tokio::sync::mpsc;
use valkyriessh_core::event::{CoreEvent, SessionId, TransferStage};

pub async fn forward_core_events(
    app: AppHandle,
    mut rx: mpsc::Receiver<CoreEvent>,
    exits: mpsc::Sender<SessionId>,
) {
    while let Some(event) = rx.recv().await {
        // A match with an explicit ignore arm (§3.4), grown one variant per slice.
        match event {
            CoreEvent::HostStatusChanged(host_name, status) => {
                let _ = events::HostStatusChanged {
                    host_name,
                    status: (&status).into(),
                }
                .emit(&app);
            }
            CoreEvent::MetricsUpdate(host_name, metrics) => {
                let _ = events::MetricsUpdated {
                    host_name,
                    metrics: (&metrics).into(),
                }
                .emit(&app);
            }
            CoreEvent::DiscoveryQuickScanDone(host_name, services) => {
                let _ = events::ServicesDetected {
                    host_name,
                    services: services.iter().map(crate::dto::ServiceDto::from).collect(),
                }
                .emit(&app);
            }
            CoreEvent::DiscoveryFailed(host_name, message) => {
                let _ = events::ServicesFailed { host_name, message }.emit(&app);
            }
            CoreEvent::TunnelStatusChanged(host_name, status) => {
                let status = TunnelStatusDto::from(&status);
                app.state::<GuiState>()
                    .tunnel_status_changed(&host_name, &status, || {
                        let _ = events::TunnelStatusChanged {
                            host_name: host_name.clone(),
                            status: status.clone(),
                        }
                        .emit(&app);
                    });
            }
            CoreEvent::Error(message) => {
                let _ = events::Error { message }.emit(&app);
            }
            CoreEvent::KeyPassphraseRequired {
                host_name,
                key_path,
            } => {
                let _ = events::KeyPassphraseRequired {
                    host_name,
                    key_path,
                }
                .emit(&app);
            }
            CoreEvent::PasswordRequired {
                request_id,
                host_name,
                login,
                retry,
                new_host_key,
            } => {
                let _ = events::PasswordRequired {
                    request_id,
                    host_name,
                    login,
                    retry,
                    new_host_key,
                }
                .emit(&app);
            }
            CoreEvent::KbdChallengeRequired {
                request_id,
                host_name,
                login,
                prompt,
                echo,
            } => {
                let _ = events::KbdChallengeRequired {
                    request_id,
                    host_name,
                    login,
                    prompt,
                    echo,
                }
                .emit(&app);
            }
            CoreEvent::HostKeyVerificationRequired {
                request_id,
                host,
                port,
                algorithm,
                fingerprint,
            } => {
                let _ = events::HostKeyVerificationRequired {
                    request_id,
                    host,
                    port,
                    algorithm,
                    fingerprint,
                }
                .emit(&app);
            }
            // Remote shell exit / dropped connection. The core queued the session's
            // last bytes on the raw tap before this, so the tap's forwarder ends the
            // tab behind them (§3.4).
            CoreEvent::PtyExited(inner_id) => {
                let _ = exits.send(inner_id).await;
            }
            // Auto key-setup (§4.2): `start_key_setup` drives the core and reports these
            // on the shared engine channel; the host name identifies the run.
            event @ (CoreEvent::KeySetupProgress(..)
            | CoreEvent::KeySetupComplete(..)
            | CoreEvent::KeySetupPartial(..)
            | CoreEvent::KeySetupFailed(..)
            | CoreEvent::KeySetupFailedUnsafe(..)
            | CoreEvent::KeySetupRollback(..)) => {
                if let Some(outbound) = map_key_setup_event(event) {
                    outbound.emit(&app);
                }
            }
            // A newer release found by the startup check (§4.3) → the update banner.
            CoreEvent::UpdateAvailable(info) => {
                let _ = events::UpdateAvailable {
                    info: (&info).into(),
                }
                .emit(&app);
            }
            // Background periodic sync (issue #99): ids and an optional error only —
            // never the sync key, never blob contents.
            CoreEvent::BackgroundSyncDone { pushed, error } => {
                let _ = events::BackgroundSyncDone { pushed, error }.emit(&app);
            }
            // Other variants are mapped as their producers start. `HostsLoaded`
            // is emitted directly by its command, SFTP results by the per-session
            // forwarder, and `PtyOutput` is superseded by the raw tap (§3.4/§3.6).
            _ => {}
        }
    }
}

/// A typed key-setup IPC event, ready to emit.
#[derive(Debug)]
enum KeySetupOutbound {
    Progress(events::KeySetupProgress),
    Complete(events::KeySetupComplete),
    Failed(events::KeySetupFailed),
    Rollback(events::KeySetupRollback),
}

impl KeySetupOutbound {
    fn emit(self, app: &AppHandle) {
        let _ = match self {
            KeySetupOutbound::Progress(e) => e.emit(app),
            KeySetupOutbound::Complete(e) => e.emit(app),
            KeySetupOutbound::Failed(e) => e.emit(app),
            KeySetupOutbound::Rollback(e) => e.emit(app),
        };
    }
}

/// Map a core key-setup event to its IPC event (§4.3): the partial and unsafe
/// variants share the complete / failed events, told apart by their flag.
fn map_key_setup_event(event: CoreEvent) -> Option<KeySetupOutbound> {
    let complete = |host_name, key_path: std::path::PathBuf, password_off| {
        KeySetupOutbound::Complete(events::KeySetupComplete {
            host_name,
            key_path: key_path.to_string_lossy().to_string(),
            password_off,
        })
    };
    let failed = |host_name, error, password_may_be_off| {
        KeySetupOutbound::Failed(events::KeySetupFailed {
            host_name,
            error,
            password_may_be_off,
        })
    };
    Some(match event {
        CoreEvent::KeySetupProgress(host_name, step) => {
            KeySetupOutbound::Progress(events::KeySetupProgress {
                host_name,
                step: step.into(),
            })
        }
        CoreEvent::KeySetupComplete(host_name, key_path) => complete(host_name, key_path, true),
        CoreEvent::KeySetupPartial(host_name, key_path) => complete(host_name, key_path, false),
        CoreEvent::KeySetupFailed(host_name, error) => failed(host_name, error, false),
        CoreEvent::KeySetupFailedUnsafe(host_name, error) => failed(host_name, error, true),
        CoreEvent::KeySetupRollback(host_name, result) => {
            KeySetupOutbound::Rollback(events::KeySetupRollback { host_name, result })
        }
        _ => return None,
    })
}

/// Written under a session's last output when it ends: dim, then the cursor hidden
/// and any mouse reporting the dead app left on turned off, so a drag selects text.
const END_LINE: &[u8] = b"\r\n\x1b[2m[Connection closed. Press Enter to close this tab.]\x1b[0m\
    \x1b[?25l\x1b[?9;1000;1002;1003l";

/// Drains the PTY raw-output tap (§3.6) and demuxes each chunk into its tab's
/// channel, keyed by the core's inner PTY id; ends a tab once its session exits.
/// Spawned once at startup.
pub async fn forward_terminal_output(
    app: AppHandle,
    raw_rx: mpsc::Receiver<(SessionId, Vec<u8>)>,
    exit_rx: mpsc::Receiver<SessionId>,
) {
    TerminalRouter::new(AppTerminals(app))
        .run(raw_rx, exit_rx)
        .await;
}

/// Where [`TerminalRouter`] delivers: the tabs' channels and the exit event.
trait TerminalSink {
    /// Routes a chunk to its tab; `false` when no tab is open for `inner`.
    fn output(&mut self, inner: SessionId, bytes: Vec<u8>) -> bool;
    /// Drops an ended session's routing: its public id, or `None` when the user
    /// already closed the tab.
    fn exited(&mut self, inner: SessionId) -> Option<SessionId>;
    /// Tells the frontend the tab's session ended.
    fn announce(&mut self, session_id: SessionId, had_output: bool);
}

struct AppTerminals(AppHandle);

impl TerminalSink for AppTerminals {
    fn output(&mut self, inner: SessionId, bytes: Vec<u8>) -> bool {
        self.0
            .state::<GuiState>()
            .send_terminal_output(inner, bytes)
    }

    fn exited(&mut self, inner: SessionId) -> Option<SessionId> {
        self.0.state::<GuiState>().terminal_exited(inner)
    }

    fn announce(&mut self, session_id: SessionId, had_output: bool) {
        let _ = events::TerminalExited {
            session_id,
            had_output,
        }
        .emit(&self.0);
    }
}

/// Largest frame a single session's burst is coalesced into before delivery
/// (#56/#169): bounded so the webview IPC bridge never saturates behind one
/// huge message, yet big enough to keep throughput high on heavy output.
const MAX_FRAME_BYTES: usize = 64 * 1024;
/// Cadence for flushing sub-frame backlog: latency bound for interactive use.
const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);
/// Hard ceiling on total buffered output across all sessions (#56). Reaching it
/// force-flushes every pending frame — the buffer never grows unbounded, and
/// no byte is dropped. Backpressure to the producers is end-to-end: session
/// tasks `await` their send on the bounded tap channel, so a slow forwarder
/// stalls them instead of letting memory grow.
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

/// Per-session output buffers coalescing bursts into bounded frames (#56).
/// Pure buffering policy — delivery and scheduling live in [`TerminalRouter`],
/// which keeps this unit-testable.
struct FrameBatcher {
    pending: std::collections::HashMap<SessionId, Vec<u8>>,
}

impl FrameBatcher {
    fn new() -> Self {
        Self {
            pending: std::collections::HashMap::new(),
        }
    }

    /// Adds `bytes` for `inner` and returns the frames that must go out now:
    /// the session's own frame once it reaches [`MAX_FRAME_BYTES`], plus — when
    /// the total backlog hits [`MAX_PENDING_BYTES`] — every pending frame, so
    /// buffering stays bounded under a multi-session flood. Bytes are never
    /// dropped; forcing a flush only delivers them sooner.
    fn push(&mut self, inner: SessionId, bytes: &[u8]) -> Vec<(SessionId, Vec<u8>)> {
        let buf = self.pending.entry(inner).or_default();
        buf.extend_from_slice(bytes);
        let mut frames = Vec::new();
        if buf.len() >= MAX_FRAME_BYTES {
            frames.push((inner, std::mem::take(buf)));
        }
        let total: usize = self.pending.values().map(Vec::len).sum();
        if total >= MAX_PENDING_BYTES {
            for (id, buffered) in self.pending.drain() {
                frames.push((id, buffered));
            }
        }
        frames
    }

    /// Hands out everything buffered so far, in per-session order.
    fn flush(&mut self) -> Vec<(SessionId, Vec<u8>)> {
        let mut frames: Vec<(SessionId, Vec<u8>)> = self
            .pending
            .drain()
            .filter(|(_, bytes)| !bytes.is_empty())
            .collect();
        // Deterministic order across sessions keeps tests and behaviour stable.
        frames.sort_by_key(|(id, _)| *id);
        frames
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Keeps each session's output ahead of its exit, and remembers which sessions
/// showed anything: only those keep their tab (§3.4).
struct TerminalRouter<S> {
    sink: S,
    /// Inner ids whose output reached an open tab.
    spoke: HashSet<SessionId>,
}

impl<S: TerminalSink> TerminalRouter<S> {
    fn new(sink: S) -> Self {
        Self {
            sink,
            spoke: HashSet::new(),
        }
    }

    /// The core queues a session's bytes on the tap before it reports the exit, so
    /// whatever the tap holds when an exit comes in is routed first. High-throughput
    /// bursts (e.g. `du -k /`) are coalesced into bounded frames by [`FrameBatcher`]
    /// (~64 KiB / ~16 ms, hard-capped total) so we never saturate the webview IPC
    /// bridge and starve other terminals (#169/#56).
    async fn run(
        &mut self,
        mut raw_rx: mpsc::Receiver<(SessionId, Vec<u8>)>,
        mut exit_rx: mpsc::Receiver<SessionId>,
    ) {
        let mut batcher = FrameBatcher::new();
        let mut flush_tick = tokio::time::interval(FLUSH_INTERVAL);
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                biased;
                Some(inner) = exit_rx.recv() => {
                    for (id, bytes) in batcher.flush() {
                        self.output(id, bytes);
                    }
                    self.exit_after_output(&mut raw_rx, inner).await;
                }
                Some((inner, bytes)) = raw_rx.recv() => {
                    // Coalesce whatever is already queued without blocking — keeping
                    // the tap drained is what lets session tasks' awaited sends proceed
                    // (#56 backpressure) — until a bounded frame forms or the queue runs
                    // dry, then deliver. Delivery never drops bytes; a frame at or over
                    // the cap goes out immediately so latency stays low.
                    let mut frames = batcher.push(inner, &bytes);
                    while frames.is_empty() {
                        match raw_rx.try_recv() {
                            Ok((next_id, next_bytes)) => frames = batcher.push(next_id, &next_bytes),
                            Err(_) => break,
                        }
                    }
                    for (id, frame) in frames {
                        self.output(id, frame);
                    }
                }
                _ = flush_tick.tick(), if !batcher.is_empty() => {
                    for (id, bytes) in batcher.flush() {
                        self.output(id, bytes);
                    }
                }
                else => break,
            }
        }
        for (id, bytes) in batcher.flush() {
            self.output(id, bytes);
        }
    }

    /// Routes what the tap holds now, then ends `inner`.
    async fn exit_after_output(
        &mut self,
        raw_rx: &mut mpsc::Receiver<(SessionId, Vec<u8>)>,
        inner: SessionId,
    ) {
        // `len` counts a send still mid-write too, which `recv` awaits without
        // blocking the runtime thread (`try_recv` would park it).
        for _ in 0..raw_rx.len() {
            let Some((inner, bytes)) = raw_rx.recv().await else {
                break;
            };
            self.output(inner, bytes);
        }
        self.exit(inner);
    }

    fn output(&mut self, inner: SessionId, bytes: Vec<u8>) {
        if self.sink.output(inner, bytes) {
            self.spoke.insert(inner);
        }
    }

    fn exit(&mut self, inner: SessionId) {
        let had_output = self.spoke.remove(&inner);
        if had_output {
            self.sink.output(inner, END_LINE.to_vec());
        }
        if let Some(public) = self.sink.exited(inner) {
            self.sink.announce(public, had_output);
        }
    }
}

/// A typed SFTP event stamped with its owning session id, ready to emit. Built by
/// [`map_sftp_event`] so per-session routing stays pure and unit-testable (§3.4).
enum SftpOutbound {
    Connected(events::SftpConnected),
    DirListed(events::SftpDirListed),
    OpDone(events::SftpOpDone),
    Disconnected(events::SftpDisconnected),
    ScanDone(events::SftpScanDone),
    Preview(events::FilePreview),
    ContentReady(events::FileContentReady),
    ContentReadFailed(events::FileContentReadFailed),
    WriteDone(events::FileWriteDone),
    Progress(events::TransferProgress),
}

impl SftpOutbound {
    fn emit(self, app: &AppHandle) {
        let _ = match self {
            SftpOutbound::Connected(e) => e.emit(app),
            SftpOutbound::DirListed(e) => e.emit(app),
            SftpOutbound::OpDone(e) => e.emit(app),
            SftpOutbound::Disconnected(e) => e.emit(app),
            SftpOutbound::ScanDone(e) => e.emit(app),
            SftpOutbound::Preview(e) => e.emit(app),
            SftpOutbound::ContentReady(e) => e.emit(app),
            SftpOutbound::ContentReadFailed(e) => e.emit(app),
            SftpOutbound::WriteDone(e) => e.emit(app),
            SftpOutbound::Progress(e) => e.emit(app),
        };
    }
}

/// Stamp a core SFTP event with `session_id` (its resolved owner) and map it to a
/// typed IPC event (§3.4). `None` for a variant that never travels a per-session SFTP
/// channel. Pure: the session id comes from the channel's owner, never from the
/// (absent) event field — this is what makes two tabs listing the same path resolve
/// to distinct sessions.
fn map_sftp_event(session_id: SessionId, event: CoreEvent) -> Option<SftpOutbound> {
    Some(match event {
        CoreEvent::SftpConnected { host_name } => SftpOutbound::Connected(events::SftpConnected {
            session_id,
            host_name,
        }),
        CoreEvent::FileDirListed { path, entries } => {
            SftpOutbound::DirListed(events::SftpDirListed {
                session_id,
                path,
                entries: entries.iter().map(FileEntryDto::from).collect(),
            })
        }
        CoreEvent::SftpOpDone {
            result,
            transfer_id,
        } => {
            let (ok, error) = match result {
                Ok(()) => (true, None),
                Err(message) => (false, Some(message)),
            };
            SftpOutbound::OpDone(events::SftpOpDone {
                session_id,
                ok,
                error,
                transfer_id,
            })
        }
        CoreEvent::SftpDisconnected { reason } => {
            SftpOutbound::Disconnected(events::SftpDisconnected { session_id, reason })
        }
        CoreEvent::SftpScanDone {
            path,
            files,
            truncated,
            cancelled,
            error,
        } => SftpOutbound::ScanDone(events::SftpScanDone {
            session_id,
            path,
            files: files
                .into_iter()
                .map(|f| SyncFileMetaDto {
                    relative_path: f.relative_path,
                    size: f.size,
                    mtime: f.mtime,
                    hash: f.hash,
                })
                .collect(),
            truncated,
            cancelled,
            error,
        }),
        CoreEvent::FilePreviewReady { path, content } => {
            SftpOutbound::Preview(events::FilePreview {
                session_id,
                path,
                content,
            })
        }
        CoreEvent::FileContentReady { path, content } => {
            SftpOutbound::ContentReady(events::FileContentReady {
                session_id,
                path,
                content,
            })
        }
        CoreEvent::FileWriteDone { path, result } => {
            let (ok, error) = match result {
                Ok(()) => (true, None),
                Err(message) => (false, Some(message)),
            };
            SftpOutbound::WriteDone(events::FileWriteDone {
                session_id,
                path,
                ok,
                error,
            })
        }
        CoreEvent::Error(message) if message.starts_with("edit-read:") => {
            let error = message.trim_start_matches("edit-read:").to_string();
            // The core error currently carries no path. Keep this as a generic
            // session error; the requested path is retained in the frontend editor state.
            SftpOutbound::ContentReadFailed(events::FileContentReadFailed {
                session_id,
                path: String::new(),
                error,
            })
        }
        CoreEvent::FileTransferProgress {
            transfer_id,
            stage,
            root_name,
            current_file,
            bytes_done,
            bytes_total,
            files_done,
            files_total,
        } => SftpOutbound::Progress(events::TransferProgress(TransferProgressDto {
            session_id: session_id as u32,
            transfer_id: transfer_id as u32,
            stage: match stage {
                TransferStage::Preparing => "preparing".into(),
                TransferStage::Transferring => "transferring".into(),
            },
            root_name,
            current_file,
            bytes_done,
            bytes_total,
            files_done,
            files_total,
        })),
        // Not produced on a per-session SFTP channel (`SftpManagerReady` is TUI-only).
        _ => return None,
    })
}

/// Per-session SFTP forwarder (§3.4): drains a tab's dedicated core-event channel,
/// stamps each event with the tab's `session_id`, and emits the typed IPC event.
/// Transfer progress is attributed to its owner via `transfer_owner` (the
/// GUI-allocated transfer id's session). A finished queued transfer (`SftpOpDone` with
/// a `transfer_id`) is reported back into the global queue (issue #12), which marks it
/// done/failed and dispatches the session's next pending item. Ends when the core task
/// drops its sender.
pub async fn forward_sftp_events(
    app: AppHandle,
    session_id: SessionId,
    mut rx: mpsc::Receiver<CoreEvent>,
) {
    while let Some(event) = rx.recv().await {
        // A transfer's owner comes from `transfer_owner`; every other event is stamped
        // with this forwarder's own session (§3.4).
        let owner = match &event {
            CoreEvent::FileTransferProgress { transfer_id, .. } => app
                .state::<GuiState>()
                .transfer_session(*transfer_id)
                .unwrap_or(session_id),
            _ => session_id,
        };
        // Report queued-transfer outcomes back into the global queue (issue #12). The
        // mapping is transfer id -> queue item id; unknown ids (plain deletes) are no-ops.
        if let CoreEvent::SftpOpDone {
            result,
            transfer_id: Some(tid),
        } = &event
        {
            let state = app.state::<GuiState>();
            if let Some(item_id) = state.queue_item_for_transfer(*tid) {
                if let Some((next_item, next_transfer_id)) =
                    state.report_queue_item(item_id, result.clone())
                {
                    state.dispatch_queue_item(next_item, next_transfer_id);
                }
            }
        }
        if let Some(outbound) = map_sftp_event(owner, event) {
            outbound.emit(&app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use valkyriessh_core::ssh::sftp::FileEntry;

    #[derive(Debug, PartialEq)]
    enum Delivered {
        Output(SessionId, Vec<u8>),
        Exited(SessionId, bool),
    }

    /// Open tabs by inner id (-> public id) and everything delivered to them.
    struct Tabs {
        open: HashMap<SessionId, SessionId>,
        log: Vec<Delivered>,
    }

    impl TerminalSink for Tabs {
        fn output(&mut self, inner: SessionId, bytes: Vec<u8>) -> bool {
            let open = self.open.contains_key(&inner);
            if open {
                self.log.push(Delivered::Output(inner, bytes));
            }
            open
        }

        fn exited(&mut self, inner: SessionId) -> Option<SessionId> {
            self.open.remove(&inner)
        }

        fn announce(&mut self, session_id: SessionId, had_output: bool) {
            self.log.push(Delivered::Exited(session_id, had_output));
        }
    }

    fn router(open: &[(SessionId, SessionId)]) -> TerminalRouter<Tabs> {
        TerminalRouter::new(Tabs {
            open: open.iter().copied().collect(),
            log: Vec::new(),
        })
    }

    fn output(inner: SessionId, text: &str) -> Delivered {
        Delivered::Output(inner, text.as_bytes().to_vec())
    }

    // A server that refuses the shell says why in the session's last chunk, which must reach
    // the tab before the exit drops the tab's routing.
    #[tokio::test]
    async fn a_sessions_last_output_is_routed_before_its_exit() {
        let (raw_tx, mut raw_rx) = mpsc::channel(8);
        for chunk in ["Permission denied", ", please try again."] {
            raw_tx.try_send((1, chunk.as_bytes().to_vec())).unwrap();
        }

        let mut router = router(&[(1, 11)]);
        router.exit_after_output(&mut raw_rx, 1).await;

        let end_line = Delivered::Output(1, END_LINE.to_vec());
        assert_eq!(
            router.sink.log,
            [
                output(1, "Permission denied"),
                output(1, ", please try again."),
                end_line,
                Delivered::Exited(11, true),
            ]
        );
        assert!(router.sink.open.is_empty(), "routing dropped");
        assert!(router.spoke.is_empty(), "nothing kept per session");
    }

    #[test]
    fn a_session_that_never_spoke_ends_without_the_end_line() {
        let mut router = router(&[(2, 12)]);
        router.exit(2);
        assert_eq!(router.sink.log, [Delivered::Exited(12, false)]);
    }

    // `close_terminal` drops the routing first, so the exit that follows finds no tab.
    #[test]
    fn a_tab_the_user_closed_gets_no_end_line_and_no_event() {
        let mut router = router(&[(3, 13)]);
        router.output(3, b"$ ".to_vec());
        router.sink.open.remove(&3);
        router.exit(3);
        assert_eq!(router.sink.log, [output(3, "$ ")]);
        assert!(router.spoke.is_empty());
    }

    #[test]
    fn output_nobody_took_does_not_count() {
        let mut router = router(&[(5, 15)]);
        router.output(4, b"stray".to_vec());
        assert!(router.spoke.is_empty());
        // Another session's exit leaves this one's output and state alone.
        router.output(5, b"up".to_vec());
        router.exit(4);
        assert_eq!(router.sink.log, [output(5, "up")]);
        assert!(router.spoke.contains(&5));
    }

    // --- FrameBatcher: bounded frames, bounded backlog, no dropped bytes (#56)

    fn fill(value: u8, len: usize) -> Vec<u8> {
        vec![value; len]
    }

    #[test]
    fn a_sub_cap_push_buffers_without_delivering() {
        let mut batcher = FrameBatcher::new();
        assert!(batcher.push(1, b"hello").is_empty());
        assert!(!batcher.is_empty(), "the bytes wait for the next flush");
    }

    #[test]
    fn a_burst_coalesces_into_bounded_frames_and_loses_nothing() {
        let mut batcher = FrameBatcher::new();
        let chunk = fill(b'a', 1024);
        let total = 300 * 1024;
        let mut frames = Vec::new();
        for _ in 0..total / 1024 {
            frames.extend(batcher.push(1, &chunk));
        }
        frames.extend(batcher.flush());
        // Small pushes keep every frame at or below the cap.
        assert!(frames.iter().all(|(_, f)| f.len() <= MAX_FRAME_BYTES));
        let rebuilt: Vec<u8> = frames.into_iter().flat_map(|(_, f)| f).collect();
        assert_eq!(rebuilt.len(), total, "no byte of the burst is dropped");
        assert!(rebuilt.iter().all(|&b| b == b'a'));
    }

    #[test]
    fn interleaved_sessions_stay_separate_and_in_order() {
        let mut batcher = FrameBatcher::new();
        let chunk_a = fill(b'a', 40 * 1024);
        let chunk_b = fill(b'b', 40 * 1024);
        let mut frames = Vec::new();
        frames.extend(batcher.push(1, &chunk_a));
        frames.extend(batcher.push(2, &chunk_b));
        assert!(frames.is_empty(), "both are still under the frame cap");
        // A second 40 KiB push takes session 1's buffer to 80 KiB: over the frame
        // cap, so its whole frame goes out now — session 2's backlog is untouched.
        frames.extend(batcher.push(1, &chunk_a));
        let joined_a = [chunk_a.clone(), chunk_a].concat();
        assert_eq!(frames, [(1, joined_a.clone())]);
        frames.extend(batcher.flush());
        assert_eq!(frames, [(1, joined_a), (2, chunk_b)]);
    }

    #[test]
    fn the_global_cap_flushes_everything_and_drops_nothing() {
        let mut batcher = FrameBatcher::new();
        // Many quiet sessions each hold a sub-frame backlog; their combined weight
        // trips the hard cap, which must hand back every buffered frame at once.
        let chunk = fill(b'x', MAX_FRAME_BYTES / 2);
        let sessions: SessionId = (MAX_PENDING_BYTES / (MAX_FRAME_BYTES / 2) + 8) as SessionId;
        let mut frames = Vec::new();
        let mut max_frames_at_once = 0;
        for session in 1..=sessions {
            let emitted = batcher.push(session, &chunk);
            max_frames_at_once = max_frames_at_once.max(emitted.len());
            frames.extend(emitted);
        }
        frames.extend(batcher.flush());
        assert!(
            max_frames_at_once > 1,
            "the cap must force a multi-frame flush"
        );
        // Nothing is dropped: every session's bytes come back exactly once.
        let delivered: usize = frames.iter().map(|(_, f)| f.len()).sum();
        assert_eq!(delivered, sessions as usize * chunk.len());
        for session in 1..=sessions {
            let got: Vec<u8> = frames
                .iter()
                .filter(|(id, _)| *id == session)
                .flat_map(|(_, f)| f.iter().copied())
                .collect();
            assert_eq!(
                got.len(),
                chunk.len(),
                "session {session} lost or doubled bytes"
            );
            assert!(got.iter().all(|&b| b == b'x'));
        }
    }

    fn file(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/srv/{name}"),
            size: 0,
            is_dir: false,
            modified: None,
        }
    }

    // Two tabs listing the SAME path resolve to DISTINCT sessions — the id comes from
    // the channel's owner, not the (absent) event field (tech-gui.md §3.2/§3.4).
    #[test]
    fn same_path_listing_stamps_distinct_sessions() {
        let listing = || CoreEvent::FileDirListed {
            path: "/srv".to_string(),
            entries: vec![file("a")],
        };
        match (
            map_sftp_event(1, listing()).unwrap(),
            map_sftp_event(2, listing()).unwrap(),
        ) {
            (SftpOutbound::DirListed(a), SftpOutbound::DirListed(b)) => {
                assert_eq!(a.path, b.path, "same remote path");
                assert_eq!(a.session_id, 1);
                assert_eq!(b.session_id, 2, "distinct sessions");
                assert_eq!(a.entries.len(), 1);
                assert_eq!(a.entries[0].name, "a");
            }
            _ => panic!("expected DirListed for both"),
        }
    }

    #[test]
    fn connected_is_stamped_with_the_owning_session() {
        match map_sftp_event(
            5,
            CoreEvent::SftpConnected {
                host_name: "web-1".to_string(),
            },
        )
        .unwrap()
        {
            SftpOutbound::Connected(e) => {
                assert_eq!(e.session_id, 5);
                assert_eq!(e.host_name, "web-1");
            }
            _ => panic!("expected Connected"),
        }
    }

    #[test]
    fn progress_carries_the_resolved_owner_and_transfer_id() {
        match map_sftp_event(
            7,
            CoreEvent::FileTransferProgress {
                transfer_id: 42,
                stage: TransferStage::Transferring,
                root_name: "test.txt".into(),
                current_file: "test.txt".into(),
                bytes_done: 512,
                bytes_total: 2048,
                files_done: 1,
                files_total: 1,
            },
        )
        .unwrap()
        {
            SftpOutbound::Progress(events::TransferProgress(dto)) => {
                assert_eq!(dto.session_id, 7);
                assert_eq!(dto.transfer_id, 42);
                assert_eq!((dto.bytes_done, dto.bytes_total), (512, 2048));
            }
            _ => panic!("expected Progress"),
        }
    }

    #[test]
    fn op_done_flattens_ok_and_error() {
        match map_sftp_event(
            1,
            CoreEvent::SftpOpDone {
                result: Ok(()),
                transfer_id: None,
            },
        )
        .unwrap()
        {
            SftpOutbound::OpDone(e) => {
                assert!(e.ok);
                assert!(e.error.is_none());
            }
            _ => panic!("expected OpDone"),
        }
        match map_sftp_event(
            1,
            CoreEvent::SftpOpDone {
                result: Err("permission denied".to_string()),
                transfer_id: Some(9),
            },
        )
        .unwrap()
        {
            SftpOutbound::OpDone(e) => {
                assert!(!e.ok);
                assert_eq!(e.error.as_deref(), Some("permission denied"));
                assert_eq!(e.transfer_id, Some(9));
            }
            _ => panic!("expected OpDone"),
        }
    }

    #[test]
    fn unrelated_variants_never_map_to_an_sftp_event() {
        // A terminal render-nudge would never arrive here, but the catch-all keeps the
        // forwarder robust and the match exhaustive without inventing an event (§3.4).
        assert!(map_sftp_event(1, CoreEvent::PtyOutput(3)).is_none());
    }

    /// The wire payload of a key-setup event as JSON.
    fn key_setup_json(event: CoreEvent) -> serde_json::Value {
        match map_key_setup_event(event).expect("a key-setup event") {
            KeySetupOutbound::Progress(e) => serde_json::to_value(e),
            KeySetupOutbound::Complete(e) => serde_json::to_value(e),
            KeySetupOutbound::Failed(e) => serde_json::to_value(e),
            KeySetupOutbound::Rollback(e) => serde_json::to_value(e),
        }
        .expect("serialise")
    }

    #[test]
    fn key_setup_outcomes_carry_the_password_state() {
        let key = std::path::PathBuf::from("/k/omnyssh_web_ed25519");
        assert_eq!(
            key_setup_json(CoreEvent::KeySetupComplete("web".into(), key.clone())),
            serde_json::json!({
                "hostName": "web", "keyPath": "/k/omnyssh_web_ed25519", "passwordOff": true
            })
        );
        assert_eq!(
            key_setup_json(CoreEvent::KeySetupPartial("web".into(), key))["passwordOff"],
            false
        );
        assert_eq!(
            key_setup_json(CoreEvent::KeySetupFailed("web".into(), "boom".into())),
            serde_json::json!({ "hostName": "web", "error": "boom", "passwordMayBeOff": false })
        );
        assert_eq!(
            key_setup_json(CoreEvent::KeySetupFailedUnsafe("web".into(), "boom".into()))
                ["passwordMayBeOff"],
            true
        );
        assert_eq!(
            key_setup_json(CoreEvent::KeySetupRollback("web".into(), "restored".into())),
            serde_json::json!({ "hostName": "web", "result": "restored" })
        );
        assert!(map_key_setup_event(CoreEvent::Error("x".into())).is_none());
    }
}
