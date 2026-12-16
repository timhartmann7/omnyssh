//! SFTP session commands (tech-gui.md §4.2). `sftp_open` awaits the core connect and
//! spawns a per-session forwarder that stamps every `sftp-*` event with the tab's
//! session id (§3.4); the remote ops are thin `SftpCommand` enqueues whose results
//! arrive as events. Local filesystem listing/preview return directly — the GUI never
//! emits `LocalDirListed` (§4.3).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use tauri::Manager;
use tauri::{AppHandle, State};
use tokio::sync::mpsc;
use valkyriessh_core::event::CoreEvent;
use valkyriessh_core::ssh::identity;
use valkyriessh_core::ssh::password::Prompter;
use valkyriessh_core::ssh::sftp::{
    list_local_dir as core_list_local_dir, local_roots,
    preview_local_file as core_preview_local_file, SftpCommand, SftpManager,
};
use valkyriessh_core::ssh::sftp_sync::{scan_local_dir, ScanLimits};
use valkyriessh_core::ssh::transfer_queue::TransferDirection;

use crate::bridge;
use crate::dto::TransferQueueItemDto;
use crate::dto::{FileEntryDto, SyncFileMetaDto};
use crate::error::CommandError;
use crate::state::GuiState;

/// A tab's dedicated core-event channel buffer. Comfortably absorbs the connect ack
/// plus a burst of transfer-progress ticks before the forwarder drains them (§3.4).
const SFTP_EVENT_BUFFER: usize = 256;

/// Translate a failed [`GuiState::send_sftp`] into a command error (#37). The enqueue
/// fails when the session is unknown/closed or its command channel is full — every
/// handler used to discard this bool and report a false success.
fn require_enqueued(enqueued: bool, what: &str) -> Result<(), CommandError> {
    if enqueued {
        Ok(())
    } else {
        Err(CommandError {
            message: format!(
                "SFTP command '{what}' could not be queued: session unavailable or manager busy"
            ),
        })
    }
}

/// Open an SFTP session for `host_name` (tech-gui.md §4.2). Awaits the core connect,
/// registers the manager under a fresh public id, and spawns the per-session
/// forwarder; the `sftp-connected` ack then arrives stamped with that id (§3.4).
#[tauri::command]
#[specta::specta]
pub async fn sftp_open(
    app: AppHandle,
    state: State<'_, GuiState>,
    host_name: String,
) -> Result<u64, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("unknown host '{host_name}'"),
    })?;
    // A dedicated channel per tab: its owner is the session id, so the forwarder can
    // attribute the core's session-less `sftp-*` events to this tab (§3.4).
    let (tx, rx) = mpsc::channel::<CoreEvent>(SFTP_EVENT_BUFFER);
    // The prompt goes out on the engine channel: this tab's own channel only
    // carries `sftp-*` events.
    let prompter = Prompter::new(state.engine_sender(), &host_name);
    let manager = match SftpManager::connect(&host, tx, prompter).await {
        Ok(manager) => manager,
        Err(e) => {
            if let Some(path) = valkyriessh_core::ssh::session::passphrase_required(&e) {
                identity::ask_passphrase(&state.engine_sender(), &host_name, path).await;
            }
            // The whole chain: the core wraps the cause in "SFTP SSH connect".
            return Err(CommandError {
                message: format!("{e:#}"),
            });
        }
    };
    let session_id = state.register_sftp(manager);
    tauri::async_runtime::spawn(bridge::forward_sftp_events(app, session_id, rx));
    Ok(session_id)
}

/// List a remote directory (tech-gui.md §4.2); the result arrives as `sftp-dir-listed`.
#[tauri::command]
#[specta::specta]
pub fn sftp_list(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::ListDir(path)),
        "list",
    )?;
    Ok(())
}

/// Recursively scan a remote directory within hard depth/entry bounds (issue #11);
/// the result arrives as `sftp-scan-done`. A failed or cancelled scan is reported
/// in-band and does not tear the session down.
#[tauri::command]
#[specta::specta]
pub fn sftp_scan_dir(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::ScanDir { path }),
        "scan",
    )?;
    Ok(())
}

/// Enqueue a transfer in the global queue (issue #12), map its core transfer id back to
/// the queue item so `SftpOpDone` can report the outcome, and dispatch it when the
/// session's active slot is free. Returns the queue item id.
fn enqueue_transfer(
    state: &GuiState,
    session_id: u64,
    label: String,
    direction: TransferDirection,
    source: String,
    target: String,
) -> Result<u64, CommandError> {
    // The core transfer id is allocated first so the queue item can carry it; both the
    // progress events and the final `SftpOpDone` resolve through this mapping.
    let transfer_id = state.next_transfer(session_id);
    let item_id = {
        let mut queue = state.queue.lock().expect("queue lock poisoned");
        let item_id = queue.enqueue(session_id, label, direction, source, target);
        // Register the transfer mapping before releasing the queue lock. This prevents
        // another concurrent enqueue from activating an item before it can be routed.
        state.register_queue_item(item_id, transfer_id);
        item_id
    };
    // Only the caller that successfully activates an item dispatches it, and it uses
    // the transfer id belonging to that exact queue item (not necessarily this request).
    let active = {
        let mut queue = state.queue.lock().expect("queue lock poisoned");
        queue.activate_next(session_id)
    };
    if let Some(active_id) = active {
        let active_item = state
            .transfer_queue_items()
            .into_iter()
            .find(|item| item.id == active_id);
        if let (Some(active_item), Some(active_transfer_id)) =
            (active_item, state.transfer_for_queue_item(active_id))
        {
            // Dispatch the activated item, not the request that happened to win the
            // race to activate it.
            state.dispatch_queue_item(active_item, active_transfer_id);
        }
    }
    Ok(item_id)
}
/// Upload a local file or folder to a remote path (tech-gui.md §4.2). Allocates a
/// transfer id owned by this session so `transfer-progress` routes back to the tab
/// (§3.4).
#[tauri::command]
#[specta::specta]
pub fn sftp_upload(
    state: State<'_, GuiState>,
    session_id: u64,
    local: String,
    remote: String,
) -> Result<(), CommandError> {
    enqueue_transfer(
        &state,
        session_id,
        format!("upload {local}"),
        TransferDirection::Upload,
        local.clone(),
        remote.clone(),
    )?;
    Ok(())
}

/// Download a remote file or folder to a local path (tech-gui.md §4.2). See
/// `sftp_upload` for the transfer-id routing. `local` ends in the name the server
/// listed, which the frontend checks is one plain name; the core keeps every name in
/// a folder inside the destination (§3.2).
#[tauri::command]
#[specta::specta]
pub fn sftp_download(
    state: State<'_, GuiState>,
    session_id: u64,
    local: String,
    remote: String,
) -> Result<(), CommandError> {
    enqueue_transfer(
        &state,
        session_id,
        format!("download {remote}"),
        TransferDirection::Download,
        remote.clone(),
        local.clone(),
    )?;
    Ok(())
}
///Cancel a file/dir transfer
#[tauri::command]
#[specta::specta]
pub fn sftp_cancel_transfer(
    state: State<'_, GuiState>,
    session_id: u64,
    transfer_id: u64,
) -> Result<(), CommandError> {
    // Cancel the queue item too so it leaves the pending pool; an already-active item
    // becomes `Cancelled` and its late `SftpOpDone` is a no-op for the queue.
    if let Some(item_id) = state.queue_item_for_transfer(transfer_id) {
        state.cancel_queue_item(item_id);
    }
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::CancelTransfer { transfer_id }),
        "cancel-transfer",
    )?;
    Ok(())
}

/// The global transfer queue snapshot (issue #12): every queued/running/finished
/// transfer across all SFTP sessions, active first.
#[tauri::command]
#[specta::specta]
pub fn sftp_queue_list(state: State<'_, GuiState>) -> Vec<TransferQueueItemDto> {
    state
        .transfer_queue_items()
        .iter()
        .map(TransferQueueItemDto::from)
        .collect()
}

/// Retry a cancelled transfer (issue #12): resets its attempt budget and puts it back
/// in its session's pending pool, where `activate_next` picks it up again.
#[tauri::command]
#[specta::specta]
pub fn sftp_queue_retry(state: State<'_, GuiState>, id: u64) -> Result<(), CommandError> {
    if !state.retry_transfer(id) {
        return Err(CommandError {
            message: format!("transfer {id} is not retryable"),
        });
    }
    // If its session slot is free, dispatch immediately so progress resumes at once.
    let item = state
        .transfer_queue_items()
        .into_iter()
        .find(|i| i.id == id);
    if let Some(item) = item {
        let active = {
            let mut queue = state.queue.lock().expect("queue lock poisoned");
            queue.activate_next(item.session_id)
        };
        if let Some(active_id) = active {
            let active_item = state
                .transfer_queue_items()
                .into_iter()
                .find(|entry| entry.id == active_id);
            if let (Some(active_item), Some(transfer_id)) =
                (active_item, state.transfer_for_queue_item(active_id))
            {
                // Dispatch the item that was actually activated; another pending item
                // may precede the one the user manually retried.
                state.dispatch_queue_item(active_item, transfer_id);
            }
        }
    }
    Ok(())
}

/// Remove finished transfers from the queue history (issue #12).
#[tauri::command]
#[specta::specta]
pub fn sftp_queue_clear(state: State<'_, GuiState>) -> Result<(), CommandError> {
    state.clear_finished_transfers();
    Ok(())
}
#[tauri::command]
#[specta::specta]
pub fn sftp_upload_dir(
    state: State<'_, GuiState>,
    session_id: u64,
    local: String,
    remote: String,
) -> Result<(), CommandError> {
    enqueue_transfer(
        &state,
        session_id,
        format!("upload dir {local}"),
        TransferDirection::Upload,
        local.clone(),
        remote.clone(),
    )?;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn sftp_download_dir(
    state: State<'_, GuiState>,
    session_id: u64,
    remote: String,
    local: String,
) -> Result<(), CommandError> {
    enqueue_transfer(
        &state,
        session_id,
        format!("download dir {remote}"),
        TransferDirection::Download,
        remote.clone(),
        local.clone(),
    )?;
    Ok(())
}

/// Create a remote directory (tech-gui.md §4.2); completion arrives as `sftp-op-done`.
#[tauri::command]
#[specta::specta]
pub fn sftp_mkdir(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::MkDir(path)),
        "mkdir",
    )?;
    Ok(())
}

/// Rename / move a remote path (tech-gui.md §4.2).
#[tauri::command]
#[specta::specta]
pub fn sftp_rename(
    state: State<'_, GuiState>,
    session_id: u64,
    from: String,
    to: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::Rename { from, to }),
        "rename",
    )?;
    Ok(())
}

/// Delete a remote file or directory. Allocates a transfer id so the normal
/// transfer-progress channel can also report delete progress to the owning tab.
#[tauri::command]
#[specta::specta]
pub fn sftp_delete(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    delete_remote(&state, session_id, path)
}

/// Body of [`sftp_delete`], split out so the transfer-owner cleanup on enqueue failure
/// is unit-testable without a Tauri runtime (#37). If `send_sftp` rejects the command,
/// the transfer id allocated by `next_transfer` is released again, so no phantom
/// progress state leaks for a delete that never started.
pub(crate) fn delete_remote(
    state: &GuiState,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    let transfer_id = state.next_transfer(session_id);
    match require_enqueued(
        state.send_sftp(
            session_id,
            SftpCommand::DeleteWithProgress { path, transfer_id },
        ),
        "delete",
    ) {
        Ok(()) => Ok(()),
        Err(e) => {
            state.release_transfer(transfer_id);
            Err(e)
        }
    }
}

/// Read a remote file's preview bytes (tech-gui.md §4.2); arrives as `file-preview`.
#[tauri::command]
#[specta::specta]
pub fn sftp_preview(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::ReadPreview(path)),
        "preview",
    )?;
    Ok(())
}

/// Cancel the transfer this session is running (tech-gui.md §4.2). It stops at its
/// next step, and its `sftp-op-done` says it was cancelled.
#[tauri::command]
#[specta::specta]
pub fn sftp_cancel(state: State<'_, GuiState>, session_id: u64) -> Result<(), CommandError> {
    state.cancel_sftp(session_id);
    Ok(())
}

/// Signal a running recursive scan of this session to stop at its next listing
/// (issue #11). The scan reports the cancellation in-band via `sftp-scan-done`.
#[tauri::command]
#[specta::specta]
pub fn sftp_cancel_scan(state: State<'_, GuiState>, session_id: u64) -> Result<(), CommandError> {
    state.cancel_scan(session_id);
    Ok(())
}

/// Read a complete remote file for the in-app editor. The core enforces the
/// 64 MiB editor cap and UTF-8 validation; the result arrives as `file-content-ready`.
#[tauri::command]
#[specta::specta]
pub fn sftp_read_file(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::ReadFile(path)),
        "read-file",
    )?;
    Ok(())
}

/// Write the in-app editor buffer back to the remote file.
#[tauri::command]
#[specta::specta]
pub fn sftp_write_file(
    state: State<'_, GuiState>,
    session_id: u64,
    path: String,
    content: String,
) -> Result<(), CommandError> {
    require_enqueued(
        state.send_sftp(session_id, SftpCommand::WriteFile { path, content }),
        "write-file",
    )?;
    Ok(())
}

/// Close an SFTP session and its connection, stopping its transfer (tech-gui.md §4.2).
#[tauri::command]
#[specta::specta]
pub fn sftp_close(state: State<'_, GuiState>, session_id: u64) -> Result<(), CommandError> {
    state.close_sftp(session_id);
    Ok(())
}

/// List a local directory (tech-gui.md §4.2). Returns directly off the async worker;
/// the GUI never emits `LocalDirListed` (§4.3). The core prepends a `..` entry and
/// sorts dirs-first.
#[tauri::command]
#[specta::specta]
pub async fn list_local_dir(path: String) -> Result<Vec<FileEntryDto>, CommandError> {
    // The whole chain: the OS reason ("Access is denied") is the useful part.
    let entries = core_list_local_dir(&path).await.map_err(|e| CommandError {
        message: format!("{e:#}"),
    })?;
    Ok(entries.iter().map(FileEntryDto::from).collect())
}

/// Recursively scan a local directory within hard depth/entry bounds (issue #11),
/// with content hashes for exact comparison. Returns directly off the async worker —
/// the GUI never emits an event for it (§4.3). Symlinks and unreadable entries are
/// skipped; the scan never fails wholesale on one bad entry.
#[tauri::command]
#[specta::specta]
pub async fn scan_local_dir_recursive(path: String) -> Result<Vec<SyncFileMetaDto>, CommandError> {
    let root = PathBuf::from(&path);
    if !root.is_dir() {
        return Err(CommandError {
            message: format!("'{path}' is not a directory"),
        });
    }
    // No cooperative cancel here: the scan runs to completion on its worker and the
    // caps bound it; the remote scan's cancel flag lives in the session manager.
    let outcome = tokio::task::spawn_blocking(move || {
        scan_local_dir(&root, &ScanLimits::default(), true, &AtomicBool::new(false))
    })
    .await
    .map_err(|e| CommandError {
        message: format!("local scan failed: {e}"),
    })?;
    Ok(outcome
        .files
        .into_iter()
        .map(|f| SyncFileMetaDto {
            relative_path: f.relative_path,
            size: f.size,
            mtime: f.mtime,
            hash: f.hash,
        })
        .collect())
}

/// The roots the local pane can switch to: every drive letter on Windows, `/`
/// elsewhere (tech-gui.md §4.2).
#[tauri::command]
#[specta::specta]
pub fn list_local_roots() -> Vec<String> {
    local_roots()
}

/// Read up to 4 KiB of a local file as UTF-8 for preview (tech-gui.md §4.2).
#[tauri::command]
#[specta::specta]
pub async fn preview_local_file(path: String) -> Result<String, CommandError> {
    core_preview_local_file(&path)
        .await
        .map_err(|e| CommandError {
            message: e.to_string(),
        })
}

/// Create a local directory (tech-gui.md §4.2). Mirrors `sftp_mkdir` for the
/// local filesystem so both panes expose the same toolbar actions.
#[tauri::command]
#[specta::specta]
pub async fn local_mkdir(path: String) -> Result<(), CommandError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|e| CommandError {
            message: e.to_string(),
        })
}

/// Rename or move a local file or directory (tech-gui.md §4.2). Mirrors
/// `sftp_rename` and preserves the unified local/remote workflow.
#[tauri::command]
#[specta::specta]
pub async fn local_rename(from: String, to: String) -> Result<(), CommandError> {
    tokio::fs::rename(from, to).await.map_err(|e| CommandError {
        message: e.to_string(),
    })
}

/// Delete exactly one local filesystem entry. Directories are removed only when
/// already empty; the SFTP view enumerates directory contents and deletes entries
/// one-by-one so cancellation can happen between entries.
#[tauri::command]
#[specta::specta]
pub async fn local_delete(path: String) -> Result<(), CommandError> {
    remove_local_entry(&path).await.map_err(|e| CommandError {
        message: e.to_string(),
    })
}

/// Removal decision for [`local_delete`], split out so the symlink semantics are
/// unit-testable without a Tauri runtime. Symlinks are inspected with
/// `symlink_metadata` (same approach as the core SFTP post-open guard) so the
/// link itself is removed and its target is never traversed (#39).
async fn remove_local_entry(path: &str) -> std::io::Result<()> {
    let meta = tokio::fs::symlink_metadata(path).await?;

    if meta.is_symlink() {
        return remove_local_symlink(path).await;
    }

    if meta.is_dir() {
        tokio::fs::remove_dir(path).await
    } else {
        tokio::fs::remove_file(path).await
    }
}

/// Unix: `unlink(2)` removes the symlink itself regardless of what it points to
/// (or whether the target exists), so `remove_file` is always correct here.
#[cfg(unix)]
async fn remove_local_symlink(path: &str) -> std::io::Result<()> {
    tokio::fs::remove_file(path).await
}

/// Windows: directory symlinks and junctions are removed with `RemoveDirectory`,
/// which detaches the link without touching the target. File symlinks (and any
/// case where `remove_dir` refuses) fall back to `DeleteFile`; if both attempts
/// fail, the original `remove_dir` error is reported.
#[cfg(windows)]
async fn remove_local_symlink(path: &str) -> std::io::Result<()> {
    match tokio::fs::remove_dir(path).await {
        Ok(()) => Ok(()),
        Err(dir_err) => match tokio::fs::remove_file(path).await {
            Ok(()) => Ok(()),
            Err(_) => Err(dir_err),
        },
    }
}

/// Read a complete local UTF-8 text file for the in-app editor (tech-gui.md §4.2).
/// Mirrors `sftp_read_file` so the editor can switch backends transparently.
#[tauri::command]
#[specta::specta]
pub async fn local_read_file(path: String) -> Result<String, CommandError> {
    tokio::fs::read_to_string(path)
        .await
        .map_err(|e| CommandError {
            message: e.to_string(),
        })
}

/// Overwrite a local file with the editor buffer (tech-gui.md §4.2). Mirrors
/// `sftp_write_file` and keeps the editor backend-agnostic.
#[tauri::command]
#[specta::specta]
pub async fn local_write_file(path: String, content: String) -> Result<(), CommandError> {
    tokio::fs::write(path, content)
        .await
        .map_err(|e| CommandError {
            message: e.to_string(),
        })
}

/// Prepares external editors for local files
#[tauri::command]
#[specta::specta]
pub fn local_prepare_external_edit(app: tauri::AppHandle, path: String) -> Result<String, String> {
    let src = PathBuf::from(&path);

    if !src.exists() {
        return Err(format!("File not found: {}", path));
    }

    let cache_dir = app
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?
        .join("external-edits");

    std::fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

    // Keep the original extension for editors that select a mode from it, but
    // never reuse a basename: two source paths can have the same name and edits
    // can be opened concurrently. create_new makes the allocation collision-safe.
    use std::fs::OpenOptions;
    use std::time::{SystemTime, UNIX_EPOCH};

    let stem = src.file_stem().and_then(|n| n.to_str()).unwrap_or("file");
    let extension = src.extension().and_then(|n| n.to_str());
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    for attempt in 0..100u32 {
        let unique_name = match extension {
            Some(ext) if !ext.is_empty() => {
                format!("{stem}-{}-{nonce}-{attempt}.{ext}", std::process::id())
            }
            _ => format!("{stem}-{}-{nonce}-{attempt}", std::process::id()),
        };
        let temp = cache_dir.join(unique_name);
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => {
                drop(file);
                if let Err(error) = std::fs::copy(&src, &temp) {
                    let _ = std::fs::remove_file(&temp);
                    return Err(error.to_string());
                }
                return Ok(temp.to_string_lossy().to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }

    Err("Could not allocate a unique external-edit temporary file".to_string())
}

/// Create a unique local temporary path for a large-file external edit. The empty
/// file is created with `create_new` so a collision cannot overwrite an existing file.
#[tauri::command]
#[specta::specta]
pub fn sftp_prepare_external_edit(remote_path: String) -> Result<String, CommandError> {
    use std::fs::{create_dir_all, OpenOptions};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    let temp_root = std::env::temp_dir().join("omnyssh");
    create_dir_all(&temp_root).map_err(|e| CommandError {
        message: e.to_string(),
    })?;

    let filename = Path::new(&remote_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| CommandError {
            message: e.to_string(),
        })?
        .as_nanos();

    let path = temp_root.join(format!("{}-{}-{}", std::process::id(), stamp, filename));

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| CommandError {
            message: e.to_string(),
        })?;

    Ok(path.to_string_lossy().into_owned())
}

/// Hash a local edit file for change detection without sending its contents through IPC.
#[tauri::command]
#[specta::specta]
pub async fn sftp_local_file_hash(path: String) -> Result<String, CommandError> {
    tokio::fs::read(&path)
        .await
        .map(|bytes| {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            bytes.hash(&mut hasher);
            format!("{:016x}", hasher.finish())
        })
        .map_err(|e| CommandError {
            message: e.to_string(),
        })
}

/// Run the user's configured external editor and wait for it to exit.
/// GUI editors are launched directly in blocking mode, while terminal editors
/// are opened inside the platform's terminal application.
#[tauri::command]
#[specta::specta]
pub async fn sftp_open_external_editor(path: String, editor: String) -> Result<bool, CommandError> {
    tokio::task::spawn_blocking(move || {
        use std::process::Command;

        let editor = if editor.trim().is_empty() {
            std::env::var("VALKYRIESSH_EDITOR")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| std::env::var("VISUAL").ok())
                .or_else(|| std::env::var("EDITOR").ok())
                .unwrap_or_else(|| "nano".to_string())
        } else {
            editor
        };

        let mut parts = shell_words::split(&editor)
            .map_err(|error| CommandError {
                message: format!("Invalid external editor command: {error}"),
            })?
            .into_iter();
        let program = parts.next().ok_or_else(|| CommandError {
            message: "External editor is empty".into(),
        })?;

        let mut args: Vec<String> = parts.collect();

        // Make common GUI editors block automatically.
        match program.as_str() {
            "zed" => {
                if !args.iter().any(|a| a == "--wait") {
                    args.push("--wait".into());
                }
            }
            "code" | "code-insiders" => {
                if !args.iter().any(|a| a == "--wait") {
                    args.push("--wait".into());
                }
            }
            "gedit" => {
                if !args.iter().any(|a| a == "--wait") {
                    args.push("--wait".into());
                }
            }
            "kate" if !args.iter().any(|a| a == "--block") => {
                args.push("--block".into());
            }
            _ => {}
        }

        let terminal_editors = ["nano", "vim", "nvim", "hx", "helix", "kak", "fresh"];

        let is_terminal = terminal_editors.contains(&program.as_str());

        let status = if is_terminal {
            #[cfg(target_os = "linux")]
            {
                let terminals = [
                    "x-terminal-emulator",
                    "kgx",
                    "gnome-terminal",
                    "kitty",
                    "konsole",
                    "xfce4-terminal",
                    "xterm",
                ];

                let terminal = terminals
                    .iter()
                    .find(|t| {
                        Command::new("which")
                            .arg(t)
                            .output()
                            .map(|o| o.status.success())
                            .unwrap_or(false)
                    })
                    .ok_or_else(|| CommandError {
                        message: "No terminal emulator found".into(),
                    })?;

                match *terminal {
                    "gnome-terminal" | "kgx" => Command::new(terminal)
                        .arg("--")
                        .arg(program)
                        .args(&args)
                        .arg(&path)
                        .status(),

                    "konsole" => Command::new(terminal)
                        .arg("-e")
                        .arg(program)
                        .args(&args)
                        .arg(&path)
                        .status(),

                    _ => Command::new(terminal)
                        .arg("-e")
                        .arg(program)
                        .args(&args)
                        .arg(&path)
                        .status(),
                }
            }

            #[cfg(target_os = "macos")]
            {
                let shell = format!(
                    "{} {} ; exit",
                    program,
                    std::iter::once(path.clone())
                        .chain(args.clone())
                        .map(|s| format!("'{}'", s.replace('\'', "'\\''")))
                        .collect::<Vec<_>>()
                        .join(" ")
                );

                Command::new("osascript")
                    .arg("-e")
                    .arg(format!(
                        r#"tell application "Terminal" to do script "{}""#,
                        shell.replace('"', "\\\"")
                    ))
                    .arg("-e")
                    .arg(r#"tell application "Terminal" to activate"#)
                    .status()
            }

            #[cfg(target_os = "windows")]
            {
                Command::new("wt.exe")
                    .arg(program)
                    .args(&args)
                    .arg(&path)
                    .status()
            }

            // No terminal emulator to hand off to: mobile builds edit in place.
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
            {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "External terminal editing is desktop-only",
                ))
            }
        } else {
            Command::new(program).args(&args).arg(&path).status()
        }
        .map_err(|e| CommandError {
            message: e.to_string(),
        })?;

        Ok(status.success())
    })
    .await
    .map_err(|e| CommandError {
        message: e.to_string(),
    })?
}

/// Remove an external-editor temporary file. Cleanup is idempotent.
#[tauri::command]
#[specta::specta]
pub async fn sftp_remove_temp_file(path: String) -> Result<(), CommandError> {
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CommandError {
            message: e.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::remove_local_entry;
    use std::path::{Path, PathBuf};

    /// The enqueue guard maps `send_sftp == false` to a clear user-facing error (#37);
    /// the full delete-path flow (unknown session -> Err + no owner entry) is covered
    /// by state.rs's transfer_owner tests, which can see the private map.
    #[test]
    fn require_enqueued_maps_false_to_a_clear_error() {
        assert!(super::require_enqueued(true, "list").is_ok());
        let err = super::require_enqueued(false, "delete").unwrap_err();
        assert!(
            err.message.contains("delete"),
            "names the failed command: {}",
            err.message
        );
        assert!(
            err.message.contains("could not be queued"),
            "explains the failure: {}",
            err.message
        );
    }

    /// Unique scratch directory under the system temp dir (no tempfile dep).
    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "valkyruessh-local-delete-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remove_local_entry_unlinks_symlinks_without_touching_targets() {
        let dir = scratch_dir("unix");
        let target_file = dir.join("target-file.txt");
        std::fs::write(&target_file, b"payload").expect("write target file");
        let target_dir = dir.join("target-dir");
        std::fs::create_dir(&target_dir).expect("create target dir");
        // Non-empty so a traversal into the target could never "succeed" quietly.
        std::fs::write(target_dir.join("inner.txt"), b"inner").expect("write inner file");

        let link_file = dir.join("link-to-file");
        let link_dir = dir.join("link-to-dir");
        std::os::unix::fs::symlink(&target_file, &link_file).expect("symlink file");
        std::os::unix::fs::symlink(&target_dir, &link_dir).expect("symlink dir");

        remove_local_entry(link_file.to_str().unwrap())
            .await
            .expect("delete file symlink");
        remove_local_entry(link_dir.to_str().unwrap())
            .await
            .expect("delete dir symlink");

        // Both links gone (symlink_metadata: NotFound — the link itself is gone).
        assert!(std::fs::symlink_metadata(&link_file).is_err());
        assert!(std::fs::symlink_metadata(&link_dir).is_err());
        // Targets untouched.
        assert_eq!(
            std::fs::read(&target_file).expect("target file readable"),
            b"payload"
        );
        assert!(target_dir.is_dir());
        assert!(target_dir.join("inner.txt").is_file());

        cleanup(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remove_local_entry_still_removes_plain_files_and_dirs() {
        let dir = scratch_dir("plain");
        let file = dir.join("file.txt");
        std::fs::write(&file, b"payload").expect("write file");
        let sub = dir.join("subdir");
        std::fs::create_dir(&sub).expect("create subdir");

        remove_local_entry(file.to_str().unwrap())
            .await
            .expect("delete plain file");
        remove_local_entry(sub.to_str().unwrap())
            .await
            .expect("delete plain dir");

        assert!(std::fs::symlink_metadata(&file).is_err());
        assert!(std::fs::symlink_metadata(&sub).is_err());

        cleanup(&dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn remove_local_entry_unlinks_symlinks_without_touching_targets() {
        let dir = scratch_dir("windows");
        let target_file = dir.join("target-file.txt");
        std::fs::write(&target_file, b"payload").expect("write target file");
        let target_dir = dir.join("target-dir");
        std::fs::create_dir(&target_dir).expect("create target dir");

        let link_file = dir.join("link-to-file");
        let link_dir = dir.join("link-to-dir");
        std::os::windows::fs::symlink_file(&target_file, &link_file)
            .expect("file symlink (needs SeCreateSymbolicLink or dev mode)");
        std::os::windows::fs::symlink_dir(&target_dir, &link_dir)
            .expect("dir symlink (needs SeCreateSymbolicLink or dev mode)");

        // Windows semantics: dir symlinks are removed via remove_dir first;
        // remove_local_entry falls back to remove_file for file symlinks.
        remove_local_entry(link_file.to_str().unwrap())
            .await
            .expect("delete file symlink");
        remove_local_entry(link_dir.to_str().unwrap())
            .await
            .expect("delete dir symlink");

        assert!(std::fs::symlink_metadata(&link_file).is_err());
        assert!(std::fs::symlink_metadata(&link_dir).is_err());
        assert_eq!(
            std::fs::read(&target_file).expect("target file readable"),
            b"payload"
        );
        assert!(target_dir.is_dir());

        cleanup(&dir);
    }
}
