use clap::Parser;

/// ValkyrieSSH — TUI SSH dashboard & server manager.
///
/// Manage all your SSH servers from a single terminal window.
/// Dashboard with live metrics, SFTP file manager, command snippets,
/// and multi-session tabs with split-view.
#[derive(Parser, Debug)]
#[command(
    name = "valkyriessh",
    version,
    about = "TUI SSH dashboard & server manager",
    long_about = None,
)]
pub struct Cli {
    /// Path to a custom config file.
    ///
    /// Defaults to ~/.config/valkyriessh/config.toml (Linux),
    /// ~/Library/Application Support/valkyriessh/config.toml (macOS),
    /// or %APPDATA%\\valkyriessh\\config.toml (Windows).
    #[arg(short, long, value_name = "FILE")]
    pub config: Option<std::path::PathBuf>,

    /// Override the color theme (default | dracula | nord | gruvbox).
    ///
    /// The chosen theme is saved to the config file, so it persists on the
    /// next run without the flag.
    #[arg(short, long, value_name = "THEME")]
    pub theme: Option<String>,

    /// Enable verbose debug logging (written to a log file in the config directory).
    #[arg(short, long)]
    pub verbose: bool,

    /// Print the cloud-sync status (#66, phase 3) and exit without launching the TUI.
    /// Shows the `[cloud-sync]` configuration and the local staging manifest —
    /// no sync key is needed (the manifest carries digests only).
    #[arg(long)]
    pub sync_status: bool,

    /// Run connection diagnostics against a saved host and exit without launching the TUI (#105).
    /// Walks DNS, TCP reachability (every candidate address), SSH handshake and
    /// authentication as far as it can non-interactively, printing a redacted
    /// report with actionable hints for the first failure. The name must match a
    /// host entry exactly (hosts.toml or ~/.ssh/config).
    #[arg(long, value_name = "HOST")]
    pub diagnose: Option<String>,
}
