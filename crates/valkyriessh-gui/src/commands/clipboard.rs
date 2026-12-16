//! System clipboard commands for PuTTY-style terminal copy/paste (copy on select,
//! right-click / middle-click / Shift+Insert paste). Routed through `arboard` so
//! clipboard access works reliably outside webview user gestures without prompting.

use crate::error::CommandError;

#[cfg(target_os = "linux")]
fn with_clipboard<T>(
    op: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, CommandError> {
    use std::sync::{Mutex, OnceLock};
    // On X11, clipboard ownership is lost as soon as the Clipboard handle is dropped,
    // so keep it alive for the process lifetime.
    static CLIPBOARD: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
    let lock = CLIPBOARD.get_or_init(|| Mutex::new(arboard::Clipboard::new().ok()));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(arboard::Clipboard::new().map_err(|e| CommandError {
            message: e.to_string(),
        })?);
    }
    let cb = guard.as_mut().expect("clipboard initialized");
    op(cb).map_err(|e| CommandError {
        message: e.to_string(),
    })
}

// Mobile targets have no `arboard` backend (issue #96 phase 3): the commands below
// are re-declared as clean "unsupported" stubs there, so the UI can fall back to
// the webview clipboard instead of failing the build.
#[cfg(not(target_os = "linux"))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn with_clipboard<T>(
    op: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
) -> Result<T, CommandError> {
    // On Windows and macOS the OS owns clipboard data; creating a fresh handle per
    // operation avoids any stale clipboard state across window focus changes.
    let mut cb = arboard::Clipboard::new().map_err(|e| CommandError {
        message: e.to_string(),
    })?;
    op(&mut cb).map_err(|e| CommandError {
        message: e.to_string(),
    })
}

/// Read the system clipboard as text.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
#[specta::specta]
pub fn clipboard_read_text() -> Result<String, CommandError> {
    with_clipboard(|cb| cb.get_text())
}

/// Put `text` on the system clipboard.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tauri::command]
#[specta::specta]
pub fn clipboard_write_text(text: String) -> Result<(), CommandError> {
    with_clipboard(|cb| cb.set_text(text))
}

/// Mobile stubs: `arboard` does not compile for Android/iOS, and the OS clipboard
/// is reachable from the webview anyway (navigator.clipboard), which the UI prefers.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
#[specta::specta]
pub fn clipboard_read_text() -> Result<String, CommandError> {
    Err(CommandError {
        message: "native clipboard is not available on mobile".to_string(),
    })
}

/// Mobile stub — see `clipboard_read_text`.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[tauri::command]
#[specta::specta]
pub fn clipboard_write_text(_text: String) -> Result<(), CommandError> {
    Err(CommandError {
        message: "native clipboard is not available on mobile".to_string(),
    })
}
