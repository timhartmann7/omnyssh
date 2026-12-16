//! The system tray exists on desktop builds only; the implementation lives in
//! `tray_desktop`. Mobile has no tray — neither an icon nor a menu bar — so this
//! module provides inert stand-ins with the same surface, letting the shared
//! startup path (`lib.rs`) compile unchanged on Android and iOS.

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray_desktop;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use tray_desktop::*;

/// Inert stand-ins for the mobile builds: no icon, no menu, and a window that is
/// simply shown when the page has loaded (the reveal fallback in `lib.rs`).
#[cfg(any(target_os = "android", target_os = "ios"))]
mod mobile {
    use std::sync::atomic::AtomicBool;

    use tauri::{AppHandle, RunEvent};

    use crate::dto::TraySupportDto;

    /// Set once the window has been revealed; mirrors the desktop static so the
    /// reveal fallback in `lib.rs` reads the same flag on both platforms.
    pub static REVEALED: AtomicBool = AtomicBool::new(false);

    /// No tray hosts exist on mobile; the type exists so `commands::tray` compiles.
    #[derive(Debug, Clone, Copy, Default)]
    // Carried through `commands::tray` untouched; nothing on mobile reads it.
    #[allow(dead_code)]
    pub struct TrayHosts {
        status_notifier: bool,
        xembed: bool,
    }

    pub fn find_hosts() -> TrayHosts {
        TrayHosts::default()
    }

    /// A tray is not available on mobile; the frontend's toggle then stays off and
    /// the window behaves as it always did.
    pub fn apply(
        _app: &AppHandle,
        _minimize: bool,
        _close: bool,
        _hosts: TrayHosts,
    ) -> Result<TraySupportDto, String> {
        Ok(TraySupportDto {
            available: false,
            minimize: false,
        })
    }

    /// Window geometry is managed by the OS on mobile; nothing to repair.
    pub fn ensure_usable_geometry(_window: &tauri::Window) {}

    /// No tray behaviour to govern; the OS owns close and minimise.
    pub fn on_window_event(_window: &tauri::Window, _event: &tauri::WindowEvent) {}

    pub fn on_run_event(_app: &AppHandle, _event: RunEvent) {}
}
#[cfg(any(target_os = "android", target_os = "ios"))]
pub use mobile::*;
