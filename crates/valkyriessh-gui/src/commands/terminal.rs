//! Terminal session commands (tech-gui.md §4.2). Thin wrappers over the PTY manager
//! and session registry in `GuiState`. Output flows out-of-band on the per-session
//! raw `Channel` (§3.3/§3.6) — never as a command return or a global event; the
//! frontend-facing ids are the registry's public ids.

use tauri::ipc::Channel;
use tauri::State;

use crate::dto::TerminalBytes;
use crate::error::CommandError;
use crate::state::GuiState;

/// Open a terminal for `host_name`, streaming raw output into `on_output`. Returns
/// the public session id used by the write/resize/close commands (tech-gui.md §4.2).
#[tauri::command]
#[specta::specta]
pub async fn terminal_open(
    state: State<'_, GuiState>,
    host_name: String,
    cols: u16,
    rows: u16,
    on_output: Channel<TerminalBytes>,
) -> Result<u64, CommandError> {
    // Async so this runs on the Tauri async runtime: `PtyManager::open` spawns the
    // session task with `tokio::spawn`, which panics ("no reactor running") from a
    // sync command on the main thread. Mirrors async `sftp_open`/`reload_hosts`.
    state
        .open_terminal(&host_name, cols, rows, on_output)
        .map_err(|message| CommandError { message })
}

/// Send keystrokes / pasted bytes to a terminal (tech-gui.md §4.2). Input is
/// low-volume, so the ordinary `number[]` path is fine here (only output is raw).
#[tauri::command]
#[specta::specta]
pub fn terminal_write(
    state: State<'_, GuiState>,
    session_id: u64,
    data: Vec<u8>,
) -> Result<(), CommandError> {
    state.write_terminal(session_id, &data);
    Ok(())
}

/// Reflow a terminal to `cols` x `rows` (tech-gui.md §4.2).
#[tauri::command]
#[specta::specta]
pub fn terminal_resize(
    state: State<'_, GuiState>,
    session_id: u64,
    cols: u16,
    rows: u16,
) -> Result<(), CommandError> {
    state.resize_terminal(session_id, cols, rows);
    Ok(())
}

/// Close a terminal and its connection (tech-gui.md §4.2). The frontend has already
/// dropped the tab, so the resulting `PtyExited` emits no `terminal-exited` (§3.4).
#[tauri::command]
#[specta::specta]
pub fn terminal_close(state: State<'_, GuiState>, session_id: u64) -> Result<(), CommandError> {
    state.close_terminal(session_id);
    Ok(())
}

/// Paste into the focused terminal the way the webview's own Ctrl+Shift+V does.
/// WebKitGTK binds that chord by its key symbol, so under a non-Latin layout it never
/// fires and the frontend asks here instead. The other webviews bind it by the
/// physical key and never need this.
#[tauri::command]
#[specta::specta]
pub fn terminal_paste(webview: tauri::Webview) -> Result<(), CommandError> {
    #[cfg(target_os = "linux")]
    webview
        .with_webview(|platform| {
            use webkit2gtk::WebViewExt;
            platform.inner().execute_editing_command("PasteAsPlainText");
        })
        .map_err(|e| CommandError {
            message: e.to_string(),
        })?;
    #[cfg(not(target_os = "linux"))]
    let _ = webview;
    Ok(())
}

/// Write `text` to the host clipboard. Used for OSC 52 clipboard sequences emitted by
/// remote terminal apps (e.g. TUI copy actions over SSH), which arrive asynchronously
/// outside any webview user gesture where `navigator.clipboard.writeText` may be denied.
#[tauri::command]
#[specta::specta]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn terminal_copy(text: String) -> Result<(), CommandError> {
    use std::sync::{Mutex, OnceLock};

    // Keep the clipboard handle alive across calls so X11 clipboard ownership survives
    // after the command returns.
    static CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
    let mutex = CLIPBOARD.get_or_init(|| Mutex::new(None));
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(arboard::Clipboard::new().map_err(|e| CommandError {
            message: e.to_string(),
        })?);
    }
    if let Err(err) = guard.as_mut().unwrap().set_text(&text) {
        // Re-initialize once in case the handle went stale (e.g. display session change).
        let mut fresh = arboard::Clipboard::new().map_err(|e| CommandError {
            message: format!("{err}; clipboard reinit failed: {e}"),
        })?;
        fresh.set_text(&text).map_err(|e| CommandError {
            message: e.to_string(),
        })?;
        *guard = Some(fresh);
    }
    Ok(())
}

/// Mobile stub — `arboard` does not compile for Android/iOS (issue #96 phase 3).
/// The UI falls back to the webview clipboard; remote OSC 52 copies no-op here.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
#[specta::specta]
pub fn terminal_copy(_text: String) -> Result<(), CommandError> {
    Err(CommandError {
        message: "native clipboard is not available on mobile".to_string(),
    })
}
