use clap::Parser;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

mod app;
mod cli;
mod event;
mod keybindings;
mod term_input;
mod ui;
mod utils;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = cli::Cli::parse();

    // Initialise logging. Output goes to a log file instead of stderr to prevent
    // log messages from bleeding through the TUI interface.
    // Set RUST_LOG or pass -v to enable debug output.
    let log_level = if cli.verbose { "debug" } else { "warn" };

    // Create log directory if it doesn't exist
    // Portable mode (issue #62): with a marker file beside the executable, logs
    // land next to it too; otherwise this stays on the platform config dir.
    let log_dir = valkyriessh_core::utils::platform::app_log_dir();

    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        eprintln!("Warning: Failed to create log directory: {}", e);
    }

    // Prune stale rolling log files so they don't accumulate indefinitely.
    let pruned_logs = valkyriessh_core::utils::platform::cleanup_old_logs(
        &log_dir,
        valkyriessh_core::utils::platform::LOG_RETENTION_DAYS,
    );

    // Use daily rolling file appender
    // IMPORTANT: _guard must live for the entire duration of the program.
    // If it's dropped, logs will stop being written to the file.
    let file_appender = tracing_appender::rolling::daily(&log_dir, "valkyriessh.log");
    let (non_blocking, _guard) = tracing_appender::non_blocking(file_appender);

    // russh dumps auth packets, login passwords included: its client auth code
    // at debug, every packet it writes at trace. Kept out whatever -v or
    // RUST_LOG ask for.
    let no_secrets = tracing_subscriber::filter::filter_fn(|meta| {
        let (target, level) = (meta.target(), *meta.level());
        !(target.starts_with("russh::client::encrypted") && level > tracing::Level::INFO
            || target.starts_with("russh::session") && level > tracing::Level::DEBUG)
    });
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(log_level)),
        )
        .with_writer(non_blocking)
        .finish()
        .with(no_secrets)
        .init();

    if pruned_logs > 0 {
        tracing::debug!("Pruned {} stale log file(s)", pruned_logs);
    }

    // Restore the terminal if a panic occurs so the user is not left with a
    // broken shell.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Best-effort terminal restore — ignore errors here.
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            utils::mouse::DisableMinimalMouseCapture,
        );
        default_hook(info);
    }));

    // Load application config.
    // A missing file is silently ignored; a malformed file is reported and
    // we fall back to defaults so the app always starts.
    let mut app_config =
        match valkyriessh_core::config::app_config::load_app_config(cli.config.as_deref()) {
            Ok(cfg) => {
                if let Some(ref path) = cli.config {
                    tracing::info!("Loaded config from: {}", path.display());
                }
                cfg
            }
            Err(e) => {
                tracing::warn!("Config load error (using defaults): {}", e);
                valkyriessh_core::config::app_config::AppConfig::default()
            }
        };

    // `--sync-status` (#66, phase 3): report the cloud-sync state and exit before
    // any terminal handling — no TUI, no sync key (the manifest carries digests only).
    if cli.sync_status {
        if let Err(e) = print_sync_status(&app_config) {
            eprintln!("sync status failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // `--diagnose HOST` (#105): run the connection health checks against a saved
    // host and exit before any terminal handling. Non-interactive by default —
    // it never blocks on passphrase/password prompts from a shell one-shot.
    if let Some(ref name) = cli.diagnose {
        if let Err(e) = print_diagnosis(name).await {
            eprintln!("diagnostics failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // Apply CLI theme override if provided and save it to config.
    if let Some(ref theme) = cli.theme {
        if valkyriessh_core::config::app_config::UiConfig::is_valid_theme(theme) {
            tracing::info!("Applying theme '{}' and saving to config", theme);
            app_config.ui.theme = theme.clone();

            // Save theme to config file for persistence
            if let Err(e) = valkyriessh_core::config::app_config::save_theme_to_config(theme) {
                eprintln!("Warning: Failed to save theme to config: {}", e);
                eprintln!("Theme will be applied for this session only.");
            } else {
                eprintln!("✓ Theme '{}' saved to config", theme);
            }
        } else {
            eprintln!(
                "Error: Unknown theme '{}'. Available themes: {}",
                theme,
                valkyriessh_core::config::app_config::UiConfig::available_themes().join(", ")
            );
            eprintln!(
                "Falling back to theme from config: '{}'",
                app_config.ui.theme
            );
        }
    }

    let mut app = app::App::new(app_config);
    let result = app.run().await;

    // Keep the guard alive until the very end to ensure all logs are flushed
    drop(_guard);

    result
}

/// Print the cloud-sync status for `--sync-status` (#66, phase 3): the
/// `[cloud-sync]` configuration plus the local staging manifest (ids, versions,
/// tombstones). Digests only — no sync key, no secrets, nothing written.
fn print_sync_status(
    config: &valkyriessh_core::config::app_config::AppConfig,
) -> anyhow::Result<()> {
    use valkyriessh_core::sync::{load_manifest, staging_dir};

    let cs = &config.cloud_sync;
    println!(
        "cloud sync: {}",
        if cs.enabled { "enabled" } else { "disabled" }
    );
    println!("  backend:  {}", cs.backend);
    if !cs.url.is_empty() {
        println!("  url:      {}", cs.url);
    }
    if !cs.username.is_empty() {
        let password_set = valkyriessh_core::sync::webdav_password_from_env().is_some();
        println!(
            "  username: {} (password env: {})",
            cs.username,
            if password_set {
                "set"
            } else {
                "MISSING — export VALKYRIESSH_WEBDAV_PASSWORD"
            }
        );
    }
    match staging_dir() {
        Some(dir) => {
            let manifest = load_manifest(&dir)?;
            if manifest.entries.is_empty() {
                println!("  staged entries: none");
            } else {
                println!("  staged entries:");
                for entry in &manifest.entries {
                    let state = if entry.deleted { " [deleted]" } else { "" };
                    println!("    {} (v{}){}", entry.id, entry.version_ms, state);
                }
            }
        }
        None => println!("  staging dir: unavailable on this platform"),
    }
    Ok(())
}

/// Run the connection diagnostics for `--diagnose HOST` (#105) and print the
/// redacted report. The report never carries raw error strings or credentials —
/// [`valkyriessh_core::diagnostics::DiagnosticReport::redacted_text`] formats it
/// from typed stage outcomes only, so piping it anywhere is safe. Latency is
/// recorded because the user explicitly asked for a probe run.
async fn print_diagnosis(name: &str) -> anyhow::Result<()> {
    use valkyriessh_core::config::load_all_hosts;
    use valkyriessh_core::diagnostics::{Depth, DiagnosticOptions};

    let hosts = load_all_hosts()?;
    let host = hosts
        .iter()
        .find(|h| h.name == name)
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no host named '{}' — known hosts: {}",
                name,
                if hosts.is_empty() {
                    "(none configured)".to_string()
                } else {
                    hosts
                        .iter()
                        .map(|h| h.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )
        })?;

    // record_latency is explicit here: a one-shot `--diagnose` run echoes the
    // RTT sample into the report because that IS the user asking for it now.
    let opts = DiagnosticOptions {
        depth: Depth::Full,
        record_latency: true,
        ..Default::default()
    };

    let report = valkyriessh_core::diagnostics::diagnose(&host, &opts).await;
    print!("{}", report.redacted_text());
    Ok(())
}
