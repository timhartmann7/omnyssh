// Release builds link as a Windows GUI binary, so launching the app never opens a
// console window alongside it. Debug builds keep the console for cargo output.

//! ValkyrieSSH Desktop entry point. Wires the tauri-specta IPC boundary (commands +
//! events), regenerates the TypeScript bindings in dev, spawns the core-event
//! bridge, and boots the window (tech-gui.md §3.3–§3.4).

mod bridge;
mod commands;
mod dto;
mod error;
mod events;
#[cfg(target_os = "macos")]
mod menu;
mod state;
mod tray;

use commands::ai::{
    ai_api_key_configured, ai_apply_approved, ai_chat, ai_check_proposals, ai_clear_api_key,
    ai_diagnostics, ai_health, ai_save_config, ai_set_api_key, ai_test_connection,
};
use commands::auth::{answer_host_key, answer_kbd_challenge, answer_password, unlock_identity};
use commands::clipboard::{clipboard_read_text, clipboard_write_text};
use commands::diagnostics::{quick_check, test_connection};
use commands::hosts::{delete_host, list_hosts, refresh_metrics, reload_hosts, save_host};
use commands::keysetup::start_key_setup;
use commands::ops::{
    container_action, container_logs, fetch_systemd_journal, list_containers, list_systemd_units,
    sftp_plan_sync, systemd_unit_action,
};
use commands::putty::{import_putty_host, import_putty_preview};
use commands::sftp::{
    list_local_dir, list_local_roots, local_delete, local_mkdir, local_prepare_external_edit,
    local_read_file, local_rename, local_write_file, preview_local_file, scan_local_dir_recursive,
    sftp_cancel, sftp_cancel_scan, sftp_cancel_transfer, sftp_close, sftp_delete, sftp_download,
    sftp_download_dir, sftp_list, sftp_local_file_hash, sftp_mkdir, sftp_open,
    sftp_open_external_editor, sftp_prepare_external_edit, sftp_preview, sftp_queue_clear,
    sftp_queue_list, sftp_queue_retry, sftp_read_file, sftp_remove_temp_file, sftp_rename,
    sftp_scan_dir, sftp_upload, sftp_upload_dir, sftp_write_file,
};
use commands::snippets::{
    delete_snippet, execute_snippet, list_snippets, save_snippet, stop_snippet_run,
};
use commands::sync::{sync_apply, sync_configure, sync_preview, sync_push, sync_status};
use commands::sync_history::{sync_history_apply, sync_history_list, sync_history_preview};
use commands::terminal::{
    terminal_close, terminal_copy, terminal_open, terminal_paste, terminal_resize, terminal_write,
};
use commands::tray::set_tray_behavior;
use commands::tunnels::{tunnel_start, tunnel_stop};
use commands::update::{
    check_update, install_update, load_confirmations_config, load_general_config,
    load_update_config, save_confirmations_config, save_general_config, save_update_config,
};
use commands::update::{load_threshold_config, save_threshold_config};
use commands::vault::{vault_create, vault_decline, vault_lock, vault_state, vault_unlock};

use state::GuiState;
use tauri::webview::PageLoadEvent;
use tauri::Manager;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_window_state::StateFlags;
use tauri_specta::{collect_commands, collect_events, Builder};
use valkyriessh_core::event::{CoreEvent, SessionId};
use valkyriessh_core::ssh::pty::PtyManager;

// Absolute at build time, so the export target is independent of the run CWD.
#[cfg(all(debug_assertions, not(target_os = "android")))]
const BINDINGS_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/src/lib/bindings.ts");

/// How long the hidden window may wait for the page before it is revealed anyway.
/// The tray is off until the page turns it on, so a frontend that never loads must
/// not leave a running process the user cannot see or reach.
const REVEAL_FALLBACK: std::time::Duration = std::time::Duration::from_secs(3);

/// Set once the document is up. `is_visible()` stops answering that question the moment
/// the fallback reveals the window, so the render check reads this instead.
static PAGE_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A page still missing this long into a launch is a broken graphics stack, not a slow
/// disk. Deliberately far past `REVEAL_FALLBACK`: that one only reveals a window, this
/// one restarts the process.
#[cfg(all(target_os = "linux", not(debug_assertions)))]
const RENDER_HEAL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(12);

// The heal must outlast the reveal, or it would judge a page that is merely still
// loading. Prose in the doc comment above cannot fail a build; this can.
#[cfg(all(target_os = "linux", not(debug_assertions)))]
const _: () = assert!(RENDER_HEAL_DEADLINE.as_secs() > REVEAL_FALLBACK.as_secs());

/// Marks the child of a software-rendering retry so it can only ever happen once.
/// Exporting it by hand disables the retry — the intended escape hatch.
#[cfg(all(target_os = "linux", not(debug_assertions)))]
const RETRY_MARKER: &str = "VALKYRIESSH_SOFTWARE_RENDER_RETRY";

/// What the window-state plugin is allowed to restore. Geometry only: it applies every
/// flag from `on_window_ready`, before the page exists, and only sizing and moving leave
/// a hidden window hidden. `VISIBLE` shows it outright, undoing the reveal that keeps the
/// blank webview off screen; `MAXIMIZED` reaches `ShowWindow(SW_MAXIMIZE)` on Windows,
/// which carries no visibility guard of its own; `FULLSCREEN` touches the same hidden
/// window; `DECORATIONS` re-derives the macOS style mask the overlay title bar needs.
///
/// Dropping `MAXIMIZED` costs a maximised window its position: the plugin records a move
/// without checking for one, so the maximised origin becomes the saved position, and the
/// pre-maximise origin it keeps alongside is read back only for a window it also restores
/// maximised. Such a window reopens at its own size in the corner of the display.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const WINDOW_STATE_FLAGS: StateFlags = StateFlags::SIZE.union(StateFlags::POSITION);

// The reveal is the only path to a visible window until the page turns the tray on, so
// the exclusions above are too load-bearing to live in prose alone.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const _: () = assert!(!WINDOW_STATE_FLAGS.intersects(
    StateFlags::VISIBLE
        .union(StateFlags::MAXIMIZED)
        .union(StateFlags::FULLSCREEN)
        .union(StateFlags::DECORATIONS)
));

/// The single definition of the IPC surface. Shared by `main` (dev export +
/// wiring) and the drift test so they can never disagree.
fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            list_hosts,
            reload_hosts,
            save_host,
            delete_host,
            import_putty_preview,
            import_putty_host,
            list_snippets,
            save_snippet,
            delete_snippet,
            execute_snippet,
            stop_snippet_run,
            terminal_open,
            terminal_write,
            terminal_resize,
            terminal_close,
            terminal_paste,
            terminal_copy,
            clipboard_read_text,
            clipboard_write_text,
            sftp_open,
            sftp_list,
            sftp_scan_dir,
            sftp_upload,
            sftp_download,
            sftp_cancel,
            sftp_cancel_scan,
            sftp_cancel_transfer,
            sftp_queue_list,
            sftp_queue_retry,
            sftp_queue_clear,
            sftp_upload_dir,
            sftp_download_dir,
            sftp_mkdir,
            sftp_rename,
            sftp_delete,
            sftp_preview,
            sftp_read_file,
            sftp_write_file,
            sftp_prepare_external_edit,
            sftp_local_file_hash,
            sftp_open_external_editor,
            sftp_remove_temp_file,
            sftp_close,
            list_local_dir,
            scan_local_dir_recursive,
            list_local_roots,
            local_delete,
            local_mkdir,
            local_read_file,
            local_rename,
            local_write_file,
            preview_local_file,
            local_prepare_external_edit,
            start_key_setup,
            tunnel_start,
            tunnel_stop,
            refresh_metrics,
            unlock_identity,
            answer_password,
            answer_kbd_challenge,
            answer_host_key,
            set_tray_behavior,
            check_update,
            install_update,
            load_update_config,
            save_update_config,
            load_general_config,
            save_general_config,
            load_confirmations_config,
            save_confirmations_config,
            load_threshold_config,
            save_threshold_config,
            list_containers,
            container_action,
            container_logs,
            list_systemd_units,
            systemd_unit_action,
            fetch_systemd_journal,
            sftp_plan_sync,
            vault_state,
            vault_unlock,
            vault_create,
            vault_lock,
            vault_decline,
            // Cloud sync (#66, phase 3): the session sync key is a per-call argument,
            // never stored — see commands/sync.rs.
            sync_status,
            sync_configure,
            sync_preview,
            sync_apply,
            sync_push,
            // Sync restore history (issue 106): sealed generations can be listed,
            // previewed (zero writes) and applied behind explicit confirmation.
            sync_history_list,
            sync_history_preview,
            sync_history_apply,
            // Connection diagnostics (#105): user-triggered health checks.
            test_connection,
            quick_check,
            ai_health,
            ai_chat,
            // Provider controls + deterministic help (issue 107): persist the [ai]
            // section, one bounded connectivity probe, model-free built-in help.
            ai_save_config,
            ai_test_connection,
            ai_diagnostics,
            // Optional API key (#149): store/clear in the owner-only file beside
            // config.toml; status answers yes/no only, never the value.
            ai_set_api_key,
            ai_clear_api_key,
            ai_api_key_configured,
            // Proposed changes with a per-change approval gate (issue 107 remainder):
            // review rows from model output; ONE setting applies per approved call.
            ai_check_proposals,
            ai_apply_approved,
        ])
        .events(collect_events![
            events::HostsLoaded,
            events::HostStatusChanged,
            events::MetricsUpdated,
            events::ServicesDetected,
            events::ServicesFailed,
            events::TunnelStatusChanged,
            events::SnippetResult,
            events::SnippetOutput,
            events::TerminalExited,
            events::SftpConnected,
            events::SftpDirListed,
            events::SftpOpDone,
            events::SftpDisconnected,
            events::SftpScanDone,
            events::FilePreview,
            events::FileContentReady,
            events::FileContentReadFailed,
            events::FileWriteDone,
            events::TransferProgress,
            events::KeySetupProgress,
            events::KeySetupComplete,
            events::KeySetupFailed,
            events::KeySetupRollback,
            events::UpdateAvailable,
            events::KeyPassphraseRequired,
            events::PasswordRequired,
            events::KbdChallengeRequired,
            events::HostKeyVerificationRequired,
            events::Error,
            events::BackgroundSyncDone
        ])
}

/// Writes `bindings.ts` for the current IPC surface. Dev/test only — release
/// builds ship no exporter and never regenerate. Android is excluded because
/// its app directory is a read-only filesystem: the export cannot succeed
/// there, and a debug-signed CI APK would panic at startup on it (code 30).
#[cfg(all(debug_assertions, not(target_os = "android")))]
fn export_bindings(path: impl AsRef<std::path::Path>) {
    // Emit `number` for u64 fields (`ageSeconds`, later the session/transfer ids);
    // their values stay well within JS's safe-integer range.
    let ts = specta_typescript::Typescript::default()
        .bigint(specta_typescript::BigIntExportBehavior::Number);
    specta_builder()
        .export(ts, path)
        .expect("failed to export TypeScript bindings");
}

/// Whether a blank launch should be retried once with WebKit's software renderer.
///
/// Deliberately not restricted to the AppImage: the DMA-BUF failure this heals is a
/// WebKitGTK-and-driver problem, so a `.deb` or `.rpm` on the same machine blanks the
/// same way — and `install.sh` now prefers the `.rpm` on the distributions where it is
/// reported most. What keeps the retry safe is that it can only ever happen once
/// (`RETRY_MARKER`) and never overrides a renderer the user chose himself.
// Compiled everywhere and exercised by the tests, but called only from the release
// Linux heal, so every other build has to waive the unused warning.
#[cfg_attr(any(not(target_os = "linux"), debug_assertions), allow(dead_code))]
fn should_retry_software_rendering(
    page_loaded: bool,
    already_retried: bool,
    dmabuf_disabled: bool,
) -> bool {
    !page_loaded && !already_retried && !dmabuf_disabled
}

/// Whether the single-instance plugin can start. On Linux it unwraps the session bus
/// address, so one zbus cannot read — `disabled:`, as some sandboxes set — would abort
/// the launch. With no bus at all it just stands down, and so does this app: each launch
/// is then its own.
#[cfg(target_os = "linux")]
fn single_instance_can_start() -> bool {
    zbus::Address::session().is_ok()
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "ios")))]
fn single_instance_can_start() -> bool {
    true
}

/// Re-exec ourselves with WebKit's software renderer. Returns only on failure.
///
/// `/proc/self/exe`, not `$APPIMAGE`: inside an AppImage the runtime already put the
/// AppDir's `LD_LIBRARY_PATH` and `PATH` into this process and exec keeps them, while
/// re-running the AppImage would mount a second copy of the bundle whose first mount can
/// no longer be released — and the file may have been moved since launch (`install.sh`
/// does that). For a packaged install it is simply the installed binary.
#[cfg(all(target_os = "linux", not(debug_assertions)))]
fn exec_software_render_retry() -> std::io::Error {
    use std::os::unix::process::CommandExt;

    // `args_os`: a non-UTF-8 argument must not panic the retry.
    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new("/proc/self/exe");
    if let Some(arg0) = args.next() {
        cmd.arg0(arg0);
    }
    cmd.args(args);
    // On the child only: `env::set_var` is unsound with other threads running, and
    // clearing the environment would throw away the AppDir's library paths.
    cmd.env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
        .env(RETRY_MARKER, "1");

    let failure = cmd.exec();
    // `exec` sets up the child in *this* process before `execvp`, which includes resetting
    // SIGPIPE to SIG_DFL, and it does not undo that when `execvp` fails. Left alone, the
    // first SSH socket to close under a write would kill the app instead of erroring.
    // SAFETY: restoring the disposition the Rust runtime installs at startup.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    failure
}

// -- display backend note (#146 / #120, doc/linux-wayland.md) ------------------
// Decoration bugs under GNOME and KDE were fixed upstream in tao 0.36 (the app builds
// against 0.37); what is left is knowing which backend a bug report was filed against.
// A pure read of the compositor environment, printed to stderr at startup — it never
// changes behaviour.
#[cfg(target_os = "linux")]
fn display_backend_line() -> String {
    backend_line(
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var("GDK_BACKEND").ok().as_deref(),
    )
}

#[cfg(target_os = "linux")]
fn backend_line(
    wayland_display: Option<&std::ffi::OsStr>,
    session_type: Option<&str>,
    gdk_backend: Option<&str>,
) -> String {
    // An explicit GDK_BACKEND=x11 wins even inside a Wayland session.
    if gdk_backend == Some("x11") {
        return "running on X11 (GDK_BACKEND=x11)".to_string();
    }
    // Tao reaches native Wayland when the compositor names its socket; the session
    // type confirms it, because some environments export a stale WAYLAND_DISPLAY.
    match wayland_display {
        Some(display) if !display.is_empty() && session_type == Some("wayland") => {
            format!("running on Wayland ({})", display.to_string_lossy())
        }
        _ => "running on X11/XWayland".to_string(),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Which display backend a Linux launch got — the one fact every decoration bug
    // report needs first. stderr only; nothing depends on it.
    #[cfg(target_os = "linux")]
    eprintln!("ValkyrieSSH: {}", display_backend_line());

    let builder = specta_builder();

    // Android's FS is read-only at runtime — the exporter would panic there.
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    export_bindings(BINDINGS_PATH);

    let mut app = tauri::Builder::default();
    // First, so a second launch exits before anything else starts; it brings the running
    // window forward, from the tray too.
    // Mobile builds ship neither plugin's concept (no session bus, no re-exec).
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if single_instance_can_start() {
        app = app.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::reveal(app)
        }));
    }
    // Replaces Tauri's default, whose ⌘W and ⌘Q close and quit without asking.
    #[cfg(target_os = "macos")]
    {
        app = app.menu(menu::build);
    }
    app = app
        // Persists UI prefs (theme, sidebar collapse, refresh interval) from the
        // frontend JS API — no bespoke command (tech-gui.md §4.2, §5.1).
        .plugin(tauri_plugin_store::Builder::new().build())
        // Desktop self-update (tech-gui.md §4.3); endpoints/signing land in Stage 5.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Opens the support dialog's GitHub/Telegram links in the default browser.
        .plugin(tauri_plugin_opener::init());

    // Desktop-only: window state and the tray's menu have no mobile counterpart.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        app = app.plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(WINDOW_STATE_FLAGS)
                .build(),
        );
        app = app.on_menu_event(tray::on_menu_event);
    }

    app
        .invoke_handler(builder.invoke_handler())
        .on_window_event(tray::on_window_event)
        // The window is created hidden (tauri.conf.json `visible: false`) so the
        // launch never shows the webview's blank base colour; reveal it once the
        // document — stylesheet included — is up.
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), PageLoadEvent::Finished) {
                PAGE_LOADED.store(true, std::sync::atomic::Ordering::Release);
                // Reveal once: a later page load must not raise the window over
                // whatever the user is doing, nor out of the tray.
                if !tray::REVEALED.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    let window = webview.window();
                    tray::ensure_usable_geometry(&window);
                    let _ = window.show();
                    // A window shown after build does not become key on its own everywhere.
                    let _ = window.set_focus();
                }
            }
        })
        .setup(move |app| {
            builder.mount_events(app);

            let reveal = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(REVEAL_FALLBACK).await;
                // Only when the page never got there: on macOS showing an
                // already-visible window raises it over whatever the user switched to
                // meanwhile.
                if !tray::REVEALED.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    if let Some(window) = reveal.get_webview_window("main") {
                        tray::ensure_usable_geometry(&window.as_ref().window());
                        let _ = window.show();
                    }
                }
            });

            // Released Linux builds only: an interface that never loaded is usually
            // WebKit's DMA-BUF renderer losing to the host's graphics driver. Retry once
            // with software rendering — anything that loaded, or already retried, is left
            // alone. Kept out of debug builds because `tauri dev` waits on a dev server,
            // and a slow one starting is not a broken graphics stack.
            #[cfg(all(target_os = "linux", not(debug_assertions)))]
            let heal = app.handle().clone();
            #[cfg(all(target_os = "linux", not(debug_assertions)))]
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(RENDER_HEAL_DEADLINE).await;
                if should_retry_software_rendering(
                    PAGE_LOADED.load(std::sync::atomic::Ordering::Acquire),
                    std::env::var_os(RETRY_MARKER).is_some(),
                    // WebKit's own test: set, and not "0".
                    std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER")
                        .is_some_and(|value| value != "0"),
                ) {
                    eprintln!(
                        "ValkyrieSSH: the interface never loaded — restarting once with software rendering"
                    );
                    // The restarted image claims the single-instance name again, and
                    // finding it still held it would take itself for a second launch
                    // and quit.
                    tauri_plugin_single_instance::destroy(&heal);
                    // `exec` returns only on failure; carry on with this process.
                    let err = exec_software_render_retry();
                    eprintln!("ValkyrieSSH: the restart failed ({err}) — continuing as is");
                }
            });

            let (engine_tx, engine_rx) = tokio::sync::mpsc::channel::<CoreEvent>(256);
            valkyriessh_core::ssh::host_key::register_prompter(engine_tx.clone());
            // Keyboard-interactive challenges (#47) ride the same engine channel.
            valkyriessh_core::ssh::password::register_challenge_prompter(engine_tx.clone());
            // The additive PTY raw-byte tap (§3.6): the manager mirrors each session's
            // bytes into `raw_tx`; a forwarder demuxes them into per-tab channels.
            let (raw_tx, raw_rx) = tokio::sync::mpsc::channel::<(SessionId, Vec<u8>)>(256);
            let pty = PtyManager::with_raw_output(raw_tx);
            // The bridge hands each PTY exit to that forwarder, behind the session's bytes.
            let (exit_tx, exit_rx) = tokio::sync::mpsc::channel::<SessionId>(64);

            // Pre-load the shared host config so the first `list_hosts` paints
            // immediately. A load failure here is non-fatal — the frontend's
            // `reload_hosts` re-attempts and surfaces the error (tech-gui.md §3.4).
            let gui_state = GuiState::new(engine_tx, pty);
            if let Ok(hosts) = valkyriessh_core::config::load_all_hosts() {
                gui_state.set_hosts(hosts);
            }
            app.manage(gui_state);

            // Spawn the forwarders after `manage` so both can reach `GuiState` via
            // `app.state()` (the bridge tracks tunnel statuses; the tap routes raw bytes
            // and ends exited tabs).
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(bridge::forward_core_events(
                handle.clone(),
                engine_rx,
                exit_tx,
            ));
            // Opt-in background periodic sync (issue #99): one task re-reads the
            // config every minute and pushes the selected entries on the user's
            // cadence. Dormant and silent until opted in AND a session key was
            // entered this run, so it cannot race the webview's listener
            // registration (§3.4) — same reasoning as the pollers below.
            tauri::async_runtime::spawn(commands::sync::background_sync_loop(handle.clone()));

            tauri::async_runtime::spawn(bridge::forward_terminal_output(handle, raw_rx, exit_rx));

            // The pollers and the startup update check are both started by the frontend's
            // first `reload_hosts`, once its event bridge is listening — starting them
            // here would race listener registration and drop `HostStatusChanged` /
            // `UpdateAvailable` before the webview can receive them (§3.4).
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to launch ValkyrieSSH Desktop")
        .run(tray::on_run_event);
}

#[cfg(test)]
mod tests {
    use super::{export_bindings, should_retry_software_rendering, BINDINGS_PATH};

    /// The committed bindings must match a fresh export — fails loudly on drift
    /// without mutating the tracked file (tech-gui.md §0.2 acceptance, §3.3).
    #[test]
    fn committed_bindings_are_in_sync() {
        let tmp = std::env::temp_dir().join(format!("omnyssh-bindings-{}.ts", std::process::id()));
        export_bindings(&tmp);
        let generated = std::fs::read_to_string(&tmp).expect("read fresh bindings");
        let _ = std::fs::remove_file(&tmp);

        let committed = std::fs::read_to_string(BINDINGS_PATH).expect("read committed bindings");
        assert_eq!(
            committed, generated,
            "ui/src/lib/bindings.ts is out of date — regenerate with `cargo tauri dev`"
        );
    }

    /// The retry exists for one case only: no page, not already retried, and no renderer the
    /// user himself must pick. Everything else must launch exactly as it does today.
    #[test]
    fn the_software_render_retry_fires_once_on_a_blank_launch() {
        assert!(should_retry_software_rendering(false, false, false));
        // The page arrived — there is nothing to heal.
        assert!(!should_retry_software_rendering(true, false, false));
        // Already the retry, or the user asked for software rendering himself: a second
        // restart would only loop.
        assert!(!should_retry_software_rendering(false, true, false));
        assert!(!should_retry_software_rendering(false, false, true));
        // Both guards at once, in case one is ever dropped.
        assert!(!should_retry_software_rendering(false, true, true));
    }

    /// The startup note reports the backend Tao will actually use (#146 / #120):
    /// native Wayland only when both the socket and the session say so, an explicit
    /// GDK_BACKEND=x11 wins outright.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_display_backend_line_names_the_compositor_session() {
        use super::backend_line;
        assert_eq!(
            backend_line(
                Some(std::ffi::OsStr::new("wayland-0")),
                Some("wayland"),
                None
            ),
            "running on Wayland (wayland-0)"
        );
        // A stale socket outside a Wayland session is XWayland.
        assert_eq!(
            backend_line(Some(std::ffi::OsStr::new("wayland-0")), Some("x11"), None),
            "running on X11/XWayland"
        );
        // Neither set: plain X11.
        assert_eq!(backend_line(None, None, None), "running on X11/XWayland");
        // An empty socket names nothing.
        assert_eq!(
            backend_line(Some(std::ffi::OsStr::new("")), Some("wayland"), None),
            "running on X11/XWayland"
        );
        // The user's override wins even inside a Wayland session.
        assert_eq!(
            backend_line(
                Some(std::ffi::OsStr::new("wayland-0")),
                Some("wayland"),
                Some("x11")
            ),
            "running on X11 (GDK_BACKEND=x11)"
        );
    }
}
