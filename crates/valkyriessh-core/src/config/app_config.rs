use anyhow::Context;
use serde::{Deserialize, Serialize};

/// Main application configuration, loaded from
/// `~/.config/valkyriessh/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub ui: UiConfig,
    pub keybindings: KeybindingsConfig,
    pub auto_key_setup: AutoKeySetupConfig,
    pub update: UpdateConfig,
    /// Optional local AI assistant (#17, Phase-2a). Disabled by default; the default
    /// endpoint is loopback-only. Nothing in this section starts automatically.
    pub ai: AiConfig,
    pub confirmations: ConfirmationsConfig,
}

/// General / runtime settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// Seconds between automatic metric refreshes.
    pub refresh_interval: u64,

    pub default_shell: String,

    /// Path to the system SSH binary.
    pub ssh_command: String,

    pub max_concurrent_connections: usize,

    /// External editor command.
    /// Examples:
    /// "zed"
    /// "code --wait"
    /// "vim"
    /// Empty = use $VISUAL → $EDITOR → vim
    pub external_editor: String,

    /// Files larger than this open externally.
    pub large_file_mb: u64,

    /// Ask before downloading a large remote file.
    pub prompt_large_files: bool,

    /// Upload remote temp files automatically after editing.
    pub auto_upload_external: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            refresh_interval: 30,
            default_shell: String::from("/bin/bash"),
            ssh_command: String::from("ssh"),
            max_concurrent_connections: 10,

            external_editor: String::new(),
            large_file_mb: 5,
            prompt_large_files: true,
            auto_upload_external: true,
        }
    }
}

/// Visual / theme settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// One of: `default`, `dracula`, `nord`, `gruvbox`.
    pub theme: String,
    // TODO(future-stage): these fields are parsed from user config but not yet
    // wired up to the renderer.  They are kept in the struct so existing config
    // files are accepted without error; the renderer will consume them once the
    // corresponding UI features land.
    pub show_ip: bool,
    pub show_uptime: bool,
    /// One of: `grid`, `list`.
    pub card_layout: String,
    /// One of: `rounded`, `plain`, `double`.
    pub border_style: String,
}

impl UiConfig {
    /// Returns the list of all available built-in theme names.
    ///
    /// These names correspond to the built-in themes of the TUI frontend.
    pub fn available_themes() -> &'static [&'static str] {
        &["default", "dracula", "nord", "gruvbox"]
    }

    /// Checks if the given theme name is valid.
    ///
    /// # Examples
    /// ```
    /// # use valkyriessh_core::config::app_config::UiConfig;
    /// assert!(UiConfig::is_valid_theme("dracula"));
    /// assert!(!UiConfig::is_valid_theme("unknown"));
    /// ```
    pub fn is_valid_theme(name: &str) -> bool {
        Self::available_themes().contains(&name)
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: String::from("default"),
            show_ip: true,
            show_uptime: true,
            card_layout: String::from("grid"),
            border_style: String::from("rounded"),
        }
    }
}

/// Keyboard shortcut overrides (all values are key name strings).
///
/// Supports plain key names (`"Tab"`, `"q"`, `"F1"`) and `"Ctrl+<char>"` format
/// (e.g. `"Ctrl+T"`, `"Ctrl+W"`) for modifiers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    pub quit: String,
    pub search: String,
    pub dashboard: String,
    pub file_manager: String,
    pub snippets: String,
    /// Key to cycle to the next app screen (dashboard → files → snippets →
    /// terminal).  Also used to switch panels in File Manager.
    /// Default: `"Tab"`.
    pub next_screen: String,
    /// Key to cycle terminal tabs / split panes.
    /// Default: `"Ctrl+N"`.
    pub next_tab: String,
}

/// Confirmation prompts before destructive UI actions (issue 141).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfirmationsConfig {
    /// Ask before a tab close (the ⌘W chord or the sidebar/tab-bar ×) would end
    /// a live terminal. Default: `true` — a stray chord must not kill a running job.
    pub confirm_close_tab: bool,
}

impl Default for ConfirmationsConfig {
    fn default() -> Self {
        Self {
            confirm_close_tab: true,
        }
    }
}

/// Auto SSH Key Setup configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoKeySetupConfig {
    /// Enable the auto key setup feature.
    pub enabled: bool,
    /// Show suggestion banner when password authentication is detected.
    pub suggest_on_password_auth: bool,
    /// Automatically disable password authentication after key setup (requires sudo).
    pub disable_password_auth: bool,
    /// SSH key type to generate (ed25519 | rsa-4096).
    pub key_type: String,
    /// Directory where SSH keys are stored (default: ~/.ssh).
    pub key_directory: String,
    /// Always create a backup of sshd_config before modification.
    pub backup_sshd_config: bool,
    /// Ask for confirmation before disabling password authentication.
    pub confirm_before_disable: bool,
}

impl Default for AutoKeySetupConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            suggest_on_password_auth: true,
            disable_password_auth: true,
            key_type: String::from("ed25519"),
            key_directory: String::from("~/.ssh"),
            backup_sshd_config: true,
            confirm_before_disable: true,
        }
    }
}

/// Update checker configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Check GitHub Releases for a newer version on startup.
    pub check_on_startup: bool,
    /// A version the user chose to skip; it is never offered again.
    pub skip_version: String,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            skip_version: String::new(),
        }
    }
}

/// Optional lightweight AI assistant settings (#17, Phase-2a).
///
/// Persisted in the config file's `[ai]` section, mirroring `[update]`/`[general]`.
/// Disabled by default and loopback-only by default: no request ever leaves the
/// machine unless the user explicitly enables the assistant AND points it at a
/// non-loopback endpoint (which [`crate::ai::privacy_warning`] then flags for the UI).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    /// Master switch. `false` means every provider call fails with a typed error;
    /// nothing in this section is ever active without it.
    pub enabled: bool,
    /// OpenAI-compatible base URL (the client appends `/chat/completions`).
    /// Default points at a local loopback server; remote endpoints require
    /// `enabled = true` explicitly and carry a privacy warning in the UI layer.
    pub endpoint_url: String,
    /// Model name to request. Empty means "not configured" — chats fail with a
    /// typed error rather than guessing a model.
    pub model: String,
    /// Per-request wall-clock bound (seconds). Cancellation is timeout-only.
    pub timeout_secs: u64,
    /// Upper bound on generated tokens per reply.
    pub max_output_tokens: u32,
}

impl AiConfig {
    /// Inclusive bounds [`Self::sanitized`] clamps into. Out-of-range values are
    /// clamped (never rejected), so a hand-edited config can neither hang a request
    /// nor ask for an unbounded one.
    pub const MIN_TIMEOUT_SECS: u64 = 5;
    pub const MAX_TIMEOUT_SECS: u64 = 300;
    pub const MIN_OUTPUT_TOKENS: u32 = 64;
    pub const MAX_OUTPUT_TOKENS: u32 = 8192;

    /// A copy with `timeout_secs` and `max_output_tokens` clamped into the bounds
    /// above. Providers and diagnostics always go through this, so the effective
    /// request duration/token ceiling is bounded regardless of what is on disk.
    pub fn sanitized(&self) -> Self {
        Self {
            enabled: self.enabled,
            endpoint_url: self.endpoint_url.clone(),
            model: self.model.clone(),
            timeout_secs: self
                .timeout_secs
                .clamp(Self::MIN_TIMEOUT_SECS, Self::MAX_TIMEOUT_SECS),
            max_output_tokens: self
                .max_output_tokens
                .clamp(Self::MIN_OUTPUT_TOKENS, Self::MAX_OUTPUT_TOKENS),
        }
    }
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint_url: String::from("http://127.0.0.1:8080/v1"),
            model: String::new(),
            timeout_secs: 30,
            max_output_tokens: 2048,
        }
    }
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            quit: String::from("q"),
            search: String::from("/"),
            dashboard: String::from("F1"),
            file_manager: String::from("F2"),
            snippets: String::from("F3"),
            next_screen: String::from("Tab"),
            next_tab: String::from("Ctrl+N"),
        }
    }
}

// ---------------------------------------------------------------------------
// Config file loading
// ---------------------------------------------------------------------------

/// Loads the application config from `path`, or from the default location
/// (`~/.config/valkyriessh/config.toml`) when `path` is `None`.
///
/// A missing config file is silently ignored and [`AppConfig::default`] is
/// returned.  Parse errors are propagated so the user sees them at startup.
///
/// # Errors
/// Returns an error only if the file exists but cannot be read or parsed.
pub fn load_app_config(path: Option<&std::path::Path>) -> anyhow::Result<AppConfig> {
    use crate::utils::platform;

    let config_path = match path {
        Some(p) => p.to_path_buf(),
        None => match platform::app_config_path() {
            Some(p) => p,
            None => return Ok(AppConfig::default()),
        },
    };

    if !config_path.exists() {
        return Ok(AppConfig::default());
    }

    let content = std::fs::read_to_string(&config_path)
        .with_context(|| format!("Failed to read config: {}", config_path.display()))?;

    let config: AppConfig = toml::from_str(&content)
        .with_context(|| format!("Failed to parse config: {}", config_path.display()))?;

    Ok(config)
}

/// Loads the on-disk config (or a default), applies `mutator`, and writes it
/// back. Reading fresh from disk avoids clobbering unrelated edits.
///
/// # Errors
/// Returns an error if the config file cannot be read, parsed, or written.
fn persist_config<F: FnOnce(&mut AppConfig)>(mutator: F) -> anyhow::Result<()> {
    use crate::utils::platform;

    let config_path = match platform::app_config_path() {
        Some(p) => p,
        None => anyhow::bail!("Cannot determine config path for this platform"),
    };

    persist_config_at(&config_path, mutator)
}

/// Runs the read-modify-write transaction on `config_path` under the config
/// transaction lock (issue #38): first the in-process mutex, then a
/// cross-process exclusive lock on the sibling `<config>.lock` file (unix
/// `flock`; no-op on Windows, where unique temp names plus the atomic rename
/// still prevent corruption but concurrent processes keep last-writer-wins).
/// The whole disk-read → mutate → write cycle is serialized, so two
/// transactions touching different sections cannot interleave a stale read
/// with a write and drop each other's changes.
pub(crate) fn persist_config_at<F: FnOnce(&mut AppConfig)>(
    config_path: &std::path::Path,
    mutator: F,
) -> anyhow::Result<()> {
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create config directory: {}", parent.display()))?;
    }

    let _tx_lock = super::config_transaction_lock();
    let _file_lock = super::ConfigFileLock::acquire(config_path)?;

    let mut config = if config_path.exists() {
        let content = std::fs::read_to_string(config_path)
            .with_context(|| format!("Failed to read config: {}", config_path.display()))?;
        toml::from_str::<AppConfig>(&content)
            .with_context(|| format!("Failed to parse config: {}", config_path.display()))?
    } else {
        AppConfig::default()
    };

    mutator(&mut config);

    let content = toml::to_string_pretty(&config).context("Failed to serialize config")?;
    super::write_private_file(config_path, content.as_bytes())
}

/// Saves the theme selection to the config file's `[ui]` section.
///
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_theme_to_config(theme_name: &str) -> anyhow::Result<()> {
    persist_config(|config| config.ui.theme = theme_name.to_string())
}

/// Saves the entire `[general]` section to the config file.
/// Shared by both the TUI and GUI so editor preferences stay synchronized.
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_general_config(general: &GeneralConfig) -> anyhow::Result<()> {
    let general = general.clone();
    persist_config(move |config| config.general = general)
}

/// Saves the update-checker preferences to the config file's `[update]`
/// section.
///
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_update_config(update: &UpdateConfig) -> anyhow::Result<()> {
    let update = update.clone();
    persist_config(move |config| config.update = update)
}

/// Saves the AI assistant preferences to the config file's `[ai]` section.
/// Mirrors [`save_update_config`]; the GUI commands land in a follow-up PR (#17).
///
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_ai_config(ai: &AiConfig) -> anyhow::Result<()> {
    let ai = ai.clone();
    persist_config(move |config| config.ai = ai)
}

/// Saves the confirmation preferences to the config file's `[confirmations]`
/// section (issue 141).
///
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_confirmations_config(confirmations: &ConfirmationsConfig) -> anyhow::Result<()> {
    let confirmations = confirmations.clone();
    persist_config(move |config| config.confirmations = confirmations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_config_defaults_to_enabled() {
        let cfg = UpdateConfig::default();
        assert!(cfg.check_on_startup);
        assert!(cfg.skip_version.is_empty());
    }

    /// A config file written by an older release (no `[update]` section)
    /// must still parse, falling back to the default update settings.
    #[test]
    fn config_without_update_section_parses() {
        let cfg: AppConfig = toml::from_str("[ui]\ntheme = \"nord\"\n").unwrap();
        assert_eq!(cfg.ui.theme, "nord");
        assert!(cfg.update.check_on_startup);
    }

    #[test]
    fn update_config_round_trips_through_toml() {
        let mut cfg = AppConfig::default();
        cfg.update.check_on_startup = false;
        cfg.update.skip_version = "1.2.3".to_string();

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&serialized).unwrap();
        assert!(!parsed.update.check_on_startup);
        assert_eq!(parsed.update.skip_version, "1.2.3");
    }

    /// The transaction reads fresh from disk inside the lock: a section nobody
    /// touched survives, and the mutator's change lands (issue #38 baseline).
    #[test]
    fn persist_config_at_preserves_untouched_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"gruvbox\"\n").unwrap();

        persist_config_at(&path, |c| c.update.check_on_startup = false).unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let cfg: AppConfig = toml::from_str(&content).unwrap();
        assert_eq!(cfg.ui.theme, "gruvbox");
        assert!(!cfg.update.check_on_startup);
    }

    /// Issue #38: two threads transact concurrently on *different* sections of
    /// the same file. The in-process mutex plus the flock guard make this
    /// deterministic — without serialization, a stale read could drop one
    /// side's change (last-writer-wins over the whole file).
    #[test]
    fn concurrent_transactions_on_different_sections_both_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        for _ in 0..20 {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

            let b1 = std::sync::Arc::clone(&barrier);
            let p1 = path.clone();
            let h1 = std::thread::spawn(move || {
                b1.wait();
                persist_config_at(&p1, |c| c.general.refresh_interval = 99)
            });

            let b2 = std::sync::Arc::clone(&barrier);
            let p2 = path.clone();
            let h2 = std::thread::spawn(move || {
                b2.wait();
                persist_config_at(&p2, |c| c.ui.theme = "nord".to_string())
            });

            h1.join()
                .unwrap()
                .expect("general-section transaction failed");
            h2.join().unwrap().expect("ui-section transaction failed");
        }

        let content = std::fs::read_to_string(&path).unwrap();
        let cfg: AppConfig = toml::from_str(&content)
            .unwrap_or_else(|e| panic!("final config must parse as TOML: {e}\n{content}"));
        assert_eq!(cfg.general.refresh_interval, 99);
        assert_eq!(cfg.ui.theme, "nord");
    }

    #[test]
    fn ai_config_defaults_to_disabled_loopback() {
        let cfg = AiConfig::default();
        assert!(
            !cfg.enabled,
            "the assistant must never be enabled by default (#17)"
        );
        assert_eq!(cfg.endpoint_url, "http://127.0.0.1:8080/v1");
        assert!(cfg.model.is_empty());
        assert_eq!(cfg.timeout_secs, 30);
        assert_eq!(cfg.max_output_tokens, 2048);
    }

    /// A config file written before the `[ai]` section existed must still parse,
    /// falling back to the disabled default (same obligation as `[update]`).
    #[test]
    fn config_without_ai_section_parses() {
        let cfg: AppConfig = toml::from_str("[ui]\ntheme = \"nord\"\n").unwrap();
        assert!(!cfg.ai.enabled);
        assert_eq!(cfg.ai.endpoint_url, "http://127.0.0.1:8080/v1");
    }

    #[test]
    fn ai_config_round_trips_through_toml() {
        let mut cfg = AppConfig::default();
        cfg.ai.enabled = true;
        cfg.ai.endpoint_url = "http://127.0.0.1:9000/v1".to_string();
        cfg.ai.model = "llama3".to_string();

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&serialized).unwrap();
        assert!(parsed.ai.enabled);
        assert_eq!(parsed.ai.endpoint_url, "http://127.0.0.1:9000/v1");
        assert_eq!(parsed.ai.model, "llama3");
    }

    /// Out-of-range bounds are clamped, not rejected: a hand-edited config can
    /// neither ask for an unbounded request nor a zero-second timeout (#17).
    #[test]
    fn ai_config_sanitized_clamps_out_of_range_bounds() {
        let cfg = AiConfig {
            timeout_secs: 0,
            max_output_tokens: 0,
            ..AiConfig::default()
        };
        let clamped = cfg.sanitized();
        assert_eq!(clamped.timeout_secs, AiConfig::MIN_TIMEOUT_SECS);
        assert_eq!(clamped.max_output_tokens, AiConfig::MIN_OUTPUT_TOKENS);

        let huge = AiConfig {
            timeout_secs: u64::MAX,
            max_output_tokens: u32::MAX,
            ..AiConfig::default()
        };
        let clamped = huge.sanitized();
        assert_eq!(clamped.timeout_secs, AiConfig::MAX_TIMEOUT_SECS);
        assert_eq!(clamped.max_output_tokens, AiConfig::MAX_OUTPUT_TOKENS);
    }

    /// Tab-close confirmation defaults to on (issue 141): a stray ⌘W must not kill a
    /// live terminal without asking.
    #[test]
    fn confirmations_default_to_asking() {
        let cfg = ConfirmationsConfig::default();
        assert!(cfg.confirm_close_tab);
    }

    /// A config file written by an older release (no `[confirmations]` section) must
    /// still parse, falling back to the default of asking.
    #[test]
    fn config_without_confirmations_section_parses() {
        let cfg: AppConfig = toml::from_str("[ui]\ntheme = \"nord\"\n").unwrap();
        assert!(cfg.confirmations.confirm_close_tab);
    }

    #[test]
    fn confirmations_config_round_trips_through_toml() {
        let mut cfg = AppConfig::default();
        cfg.confirmations.confirm_close_tab = false;

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&serialized).unwrap();
        assert!(!parsed.confirmations.confirm_close_tab);
    }
}
