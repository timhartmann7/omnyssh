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
    /// Metric severity thresholds shared by TUI and GUI (issue #53). Defaults keep
    /// the historic 60 % / 85 % levels; see [`ThresholdConfig`] for the rationale.
    pub thresholds: ThresholdConfig,
    /// Optional cloud configuration sync (#66, phase 2 transport). Disabled by
    /// default: nothing leaves the machine until `enabled = true` AND a backend
    /// is configured. See `docs/design/cloud-sync.md` and [`crate::sync`].
    pub cloud_sync: CloudSyncConfig,
    /// Security-sensitive opt-ins (issue #59). Holds the master switch that gates
    /// sudo auto-fill; default off — see [`SecurityConfig`].
    pub security: SecurityConfig,
}

/// Security-sensitive opt-in behaviors. Every field defaults to false, so a
/// config written by an older version stays valid and behavior-neutral.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    /// Master switch for sudo password auto-fill in terminal tabs (issue #59,
    /// design `docs/design/sudo-autofill.md`). Default **off**: a fill sends the
    /// host's stored credential to a privilege-escalation prompt, so it requires
    /// this global switch *and* the per-host `sudo_autofill = true` flag — either
    /// missing means no fill, ever.
    pub sudo_autofill_enabled: bool,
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

    /// Honour OSC 52 clipboard-write sequences from remote terminal apps
    /// (tmux copy mode, vim yanks, CLI AI agents) — issue #58. Enabled by
    /// default; set `osc52_enabled = false` under `[general]` to opt out so
    /// nothing on the server can write to the local clipboard.
    pub osc52_enabled: bool,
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
            osc52_enabled: true,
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

/// Metric warning/critical percentage thresholds (issue #53).
///
/// Historically the severity of every metric percentage (CPU, RAM, disk, GPU) was
/// hardcoded at 60 % warn / 85 % critical. That is wrong for large volumes — a
/// 100 TB disk at 70 % is perfectly healthy — and for workloads where "full" is a
/// normal state (ZFS ARC memory, for instance). This section makes the pair
/// configurable; it applies uniformly to every metric percentage, matching the
/// previous single-pair design.
///
/// Both values must be in `1..=99` and `warn_percent < crit_percent`. Values read
/// from a hand-edited file are repaired by [`Self::sanitized`] (clamped, falling
/// back to the defaults when the pair is inconsistent), while the GUI save command
/// rejects invalid input with an error so the user sees the problem.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThresholdConfig {
    /// Warn at or above this percentage (default 60). Inclusive upper bound of the
    /// OK band is one below: `percent < warn` is OK.
    pub warn_percent: u8,
    /// Critical above this percentage (default 85). `warn..=crit` renders as WARN.
    pub crit_percent: u8,
}

impl ThresholdConfig {
    /// Inclusive bounds every value must sit in; `sanitized` clamps into them and
    /// the GUI save command validates against them.
    pub const MIN_PERCENT: u8 = 1;
    pub const MAX_PERCENT: u8 = 99;

    /// True when both values are within [`Self::MIN_PERCENT`]..=[`Self::MAX_PERCENT`]
    /// and the warning level sits strictly below the critical one.
    pub fn is_valid(&self) -> bool {
        Self::MIN_PERCENT <= self.warn_percent
            && self.warn_percent <= Self::MAX_PERCENT
            && Self::MIN_PERCENT <= self.crit_percent
            && self.crit_percent <= Self::MAX_PERCENT
            && self.warn_percent < self.crit_percent
    }

    /// A copy repaired for hand-edited config files: each value is clamped into the
    /// bounds above; a pair that is still inconsistent afterwards (warn >= crit)
    /// falls back to the defaults rather than rendering every metric as one level.
    pub fn sanitized(&self) -> Self {
        let warn = self
            .warn_percent
            .clamp(Self::MIN_PERCENT, Self::MAX_PERCENT);
        let crit = self
            .crit_percent
            .clamp(Self::MIN_PERCENT, Self::MAX_PERCENT);
        if warn < crit {
            Self {
                warn_percent: warn,
                crit_percent: crit,
            }
        } else {
            Self::default()
        }
    }
}

impl Default for ThresholdConfig {
    fn default() -> Self {
        Self {
            // Mirrors the historic hardcoded levels in `ssh::metrics` so an absent
            // `[thresholds]` section behaves exactly like older releases.
            warn_percent: crate::ssh::metrics::DEFAULT_WARN_PERCENT as u8,
            crit_percent: crate::ssh::metrics::DEFAULT_CRIT_PERCENT as u8,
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

/// Optional cloud configuration sync settings (#66, phase 2).
///
/// Persisted in the config file's `[cloud-sync]` section. Off by default and
/// offline-safe by default (`backend = "local"`): no request ever leaves the
/// machine unless the user explicitly enables the section AND points it at a
/// remote endpoint.
///
/// **No secret is ever persisted here.** The sync passphrase (blob sealing key)
/// is a per-session runtime value, exactly like the vault master password; the
/// WebDAV HTTP password is read from the [`crate::sync::WEBDAV_PASSWORD_ENV`]
/// environment variable at run time. A future OS-keyring slot can replace that
/// lookup behind the same seam the vault's [`crate::config::vault::SecretStore`]
/// documents, without touching callers or the on-disk format.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudSyncConfig {
    /// Master switch. `false` means backend construction fails with a typed
    /// error; nothing in this section is ever active without it.
    pub enabled: bool,
    /// Which [`crate::sync::SyncBackend`] implementation to use: `"local"` (the
    /// phase-1 reference directory backend — offline) or `"webdav"` (the phase-2
    /// remote transport). Anything else is rejected when the section is enabled.
    pub backend: String,
    /// WebDAV base URL (collection path), e.g. `https://dav.example.org/valkyrie`.
    /// Required when `backend = "webdav"`; must be an `http(s)` URL with a host.
    pub url: String,
    /// Basic-auth username for the WebDAV endpoint. A username, not a secret;
    /// empty means anonymous access. The matching password comes from the
    /// environment (see [`crate::sync::WEBDAV_PASSWORD_ENV`]), never this file.
    pub username: String,
    /// Per-request wall-clock bound (seconds), clamped by [`Self::sanitized`]
    /// so a hand-edited config can neither hang nor run unbounded requests.
    pub timeout_secs: u64,
    /// Selective per-entry sync (issue #98): which allowlisted entry ids this
    /// machine *pushes*. `hosts` staying on means the host list always rides —
    /// that is what makes sync useful at all; `settings` and `vault-refs` are
    /// opt-out. An id outside the core allowlist here is ignored, never pushed.
    pub sync_entries: Vec<String>,
    /// Opt-in background periodic sync (issue #99): master switch for the timer.
    /// Off by default — nothing runs on a schedule until the user turns it on,
    /// and even then only while cloud sync itself is enabled.
    pub background_sync: bool,
    /// Cadence of the background round in minutes, clamped by [`Self::sanitized`]
    /// so a hand-edited config can neither spin nor run unbounded rounds. Only
    /// meaningful when `background_sync` is true.
    pub sync_interval_mins: u64,
}

impl CloudSyncConfig {
    /// Inclusive bounds [`Self::sanitized`] clamps into (same discipline as
    /// [`AiConfig`]).
    pub const MIN_TIMEOUT_SECS: u64 = 5;
    pub const MAX_TIMEOUT_SECS: u64 = 300;
    /// Background-sync cadence bounds in minutes (issue #99): no faster than one
    /// round every 5 minutes, no slower than once a week.
    pub const MIN_SYNC_INTERVAL_MINS: u64 = 5;
    pub const MAX_SYNC_INTERVAL_MINS: u64 = 10_080;

    /// A copy with `timeout_secs` clamped into the bounds above, so every
    /// backend built from this config carries a bounded request timeout.
    /// `sync_entries` is filtered to the core allowlist with duplicates and
    /// empties removed, so a hand-edited config can never smuggle an id past
    /// [`crate::user_sync::push_allowlisted`].
    pub fn sanitized(&self) -> Self {
        let mut sync_entries: Vec<String> = self
            .sync_entries
            .iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .filter(|id| crate::user_sync::allowed_entry_ids().contains(&id.as_str()))
            .collect();
        sync_entries.sort();
        sync_entries.dedup();
        Self {
            enabled: self.enabled,
            backend: self.backend.clone(),
            url: self.url.clone(),
            username: self.username.clone(),
            timeout_secs: self
                .timeout_secs
                .clamp(Self::MIN_TIMEOUT_SECS, Self::MAX_TIMEOUT_SECS),
            sync_entries,
            // Background periodic sync (issue #99): the switch stays as set, but a
            // hand-edited cadence is clamped so no config can spin the timer.
            background_sync: self.background_sync,
            sync_interval_mins: self
                .sync_interval_mins
                .clamp(Self::MIN_SYNC_INTERVAL_MINS, Self::MAX_SYNC_INTERVAL_MINS),
        }
    }
}

impl Default for CloudSyncConfig {
    fn default() -> Self {
        Self {
            // Off by default: sync is opt-in and per-machine (design doc §1).
            enabled: false,
            // The offline reference backend — enabling without picking a remote
            // never touches the network.
            backend: String::from("local"),
            url: String::new(),
            username: String::new(),
            timeout_secs: 30,
            // Every allowlisted entry syncs by default (issue #98): selective
            // sync is opt-*out* — the historical behaviour stays the default.
            sync_entries: vec![
                crate::user_sync::ENTRY_HOSTS.to_string(),
                crate::user_sync::ENTRY_SETTINGS.to_string(),
                crate::user_sync::ENTRY_VAULT_REFS.to_string(),
            ],
            // Background periodic sync (issue #99) is opt-*in*: off by default,
            // and even when on it only runs while `enabled` is true. Hourly is a
            // sane cadence for a desktop that stays open.
            background_sync: false,
            sync_interval_mins: 60,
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

/// Saves the metric severity thresholds to the config file's `[thresholds]`
/// section (issue #53).
///
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_threshold_config(thresholds: &ThresholdConfig) -> anyhow::Result<()> {
    let thresholds = thresholds.clone();
    persist_config(move |config| config.thresholds = thresholds)
}

/// Saves the cloud-sync preferences to the config file's `[cloud-sync]`
/// section (#66, phase 2). Mirrors [`save_ai_config`]; the settings screen and
/// IPC bindings land in a later phase per the design doc's scope.
///
/// # Errors
/// Returns an error if the config file cannot be written or parsed.
pub fn save_cloud_sync_config(cloud_sync: &CloudSyncConfig) -> anyhow::Result<()> {
    let cloud_sync = cloud_sync.clone();
    persist_config(move |config| config.cloud_sync = cloud_sync)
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

    /// OSC 52 clipboard writes (#58) are on by default and an explicit opt-out
    /// survives a TOML round trip.
    #[test]
    fn osc52_is_enabled_by_default_and_opt_out_round_trips() {
        assert!(AppConfig::default().general.osc52_enabled);
        let parsed: AppConfig = toml::from_str("[general]\nosc52_enabled = false\n").unwrap();
        assert!(!parsed.general.osc52_enabled);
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

    /// Issue #53: defaults keep the historic hardcoded 60 % / 85 % levels, and they
    /// must stay in lockstep with the constants `ssh::metrics` uses for the
    /// compatibility `threshold_level` entry point.
    #[test]
    fn threshold_config_defaults_match_metrics_constants() {
        let cfg = ThresholdConfig::default();
        assert_eq!(
            cfg.warn_percent as f64,
            crate::ssh::metrics::DEFAULT_WARN_PERCENT
        );
        assert_eq!(
            cfg.crit_percent as f64,
            crate::ssh::metrics::DEFAULT_CRIT_PERCENT
        );
        assert!(cfg.is_valid());
    }

    /// A config file written by an older release (no `[thresholds]` section) must
    /// still parse, falling back to the historic defaults.
    #[test]
    fn config_without_thresholds_section_parses() {
        let cfg: AppConfig = toml::from_str("[ui]\ntheme = \"nord\"\n").unwrap();
        assert_eq!(cfg.thresholds.warn_percent, 60);
        assert_eq!(cfg.thresholds.crit_percent, 85);
    }

    #[test]
    fn threshold_config_round_trips_through_toml() {
        let mut cfg = AppConfig::default();
        // The motivating case from timhartmann7/omnyssh#160: a huge disk should not
        // warn at 70 %.
        cfg.thresholds.warn_percent = 80;
        cfg.thresholds.crit_percent = 95;

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed.thresholds.warn_percent, 80);
        assert_eq!(parsed.thresholds.crit_percent, 95);
    }

    /// Validation accepts the documented range and rejects out-of-range values and
    /// an inverted pair.
    #[test]
    fn threshold_config_validation_bounds_and_order() {
        assert!(ThresholdConfig::default().is_valid());
        assert!(ThresholdConfig {
            warn_percent: 1,
            crit_percent: 99
        }
        .is_valid());

        // Out of range (0 and 100 are not meaningful percentages here).
        assert!(!ThresholdConfig {
            warn_percent: 0,
            crit_percent: 85
        }
        .is_valid());
        assert!(!ThresholdConfig {
            warn_percent: 60,
            crit_percent: 100
        }
        .is_valid());
        // warn must sit strictly below crit.
        assert!(!ThresholdConfig {
            warn_percent: 85,
            crit_percent: 85
        }
        .is_valid());
        assert!(!ThresholdConfig {
            warn_percent: 90,
            crit_percent: 70
        }
        .is_valid());
    }

    /// Hand-edited files are repaired, never rejected: values clamp into 1..=99 and
    /// an inconsistent pair falls back to the defaults (mirrors `AiConfig::sanitized`).
    #[test]
    fn threshold_config_sanitized_clamps_and_falls_back() {
        let clamped = ThresholdConfig {
            warn_percent: 0,
            crit_percent: 200,
        }
        .sanitized();
        assert_eq!(clamped.warn_percent, ThresholdConfig::MIN_PERCENT);
        assert_eq!(clamped.crit_percent, ThresholdConfig::MAX_PERCENT);

        let inverted = ThresholdConfig {
            warn_percent: 90,
            crit_percent: 70,
        }
        .sanitized();
        assert_eq!(
            inverted.warn_percent,
            ThresholdConfig::default().warn_percent
        );
        assert_eq!(
            inverted.crit_percent,
            ThresholdConfig::default().crit_percent
        );

        let equal = ThresholdConfig {
            warn_percent: 85,
            crit_percent: 85,
        }
        .sanitized();
        assert!(equal.is_valid());
    }

    /// Sync must be off by default (#66): nothing reaches the network, and no
    /// endpoint or credential is configured until the user opts in. The default
    /// backend is the offline local reference implementation.
    #[test]
    fn cloud_sync_defaults_to_disabled() {
        let cfg = CloudSyncConfig::default();
        assert!(!cfg.enabled, "cloud sync must never be on by default (#66)");
        assert_eq!(cfg.backend, "local");
        assert!(cfg.url.is_empty());
        assert!(cfg.username.is_empty());
        assert_eq!(cfg.timeout_secs, 30);
    }

    /// A config file written before the `[cloud-sync]` section existed must still
    /// parse, falling back to the disabled default (same obligation as `[ai]`).
    #[test]
    fn config_without_cloud_sync_section_parses() {
        let cfg: AppConfig = toml::from_str("[ui]\ntheme = \"nord\"\n").unwrap();
        assert!(!cfg.cloud_sync.enabled);
        assert_eq!(cfg.cloud_sync.backend, "local");
    }

    #[test]
    fn cloud_sync_config_round_trips_through_toml() {
        let mut cfg = AppConfig::default();
        cfg.cloud_sync.enabled = true;
        cfg.cloud_sync.backend = "webdav".to_string();
        cfg.cloud_sync.url = "https://dav.example.org/valkyrie".to_string();
        cfg.cloud_sync.username = "alice".to_string();

        let serialized = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&serialized).unwrap();
        assert!(parsed.cloud_sync.enabled);
        assert_eq!(parsed.cloud_sync.backend, "webdav");
        assert_eq!(parsed.cloud_sync.url, "https://dav.example.org/valkyrie");
        assert_eq!(parsed.cloud_sync.username, "alice");
    }

    /// The timeout bound is clamped, not rejected: a hand-edited config can
    /// neither ask for a zero-second (disabled) timeout nor an unbounded one.
    #[test]
    fn cloud_sync_timeout_is_clamped() {
        let cfg = CloudSyncConfig {
            timeout_secs: 0,
            ..CloudSyncConfig::default()
        };
        assert_eq!(
            cfg.sanitized().timeout_secs,
            CloudSyncConfig::MIN_TIMEOUT_SECS
        );

        let huge = CloudSyncConfig {
            timeout_secs: u64::MAX,
            ..CloudSyncConfig::default()
        };
        assert_eq!(
            huge.sanitized().timeout_secs,
            CloudSyncConfig::MAX_TIMEOUT_SECS
        );
    }

    /// Selective per-entry sync (issue #98): every allowlisted entry syncs by
    /// default, so existing behaviour is unchanged for anyone who never touches
    /// the new field.
    #[test]
    fn cloud_sync_defaults_to_all_entries() {
        let cfg = CloudSyncConfig::default();
        assert_eq!(
            cfg.sync_entries,
            vec![
                crate::user_sync::ENTRY_HOSTS.to_string(),
                crate::user_sync::ENTRY_SETTINGS.to_string(),
                crate::user_sync::ENTRY_VAULT_REFS.to_string(),
            ]
        );
    }

    /// `sanitized()` filters `sync_entries` down to the core allowlist: an id
    /// that is not one of the three may never survive into a push, duplicates
    /// collapse, and surrounding whitespace is trimmed. A hand-edited config
    /// cannot smuggle `secrets` or `*` past [`crate::user_sync::push_allowlisted`].
    #[test]
    fn sync_entries_are_filtered_to_the_allowlist() {
        let cfg = CloudSyncConfig {
            sync_entries: vec![
                String::from(" settings "),
                String::from("secrets"),
                String::from("*"),
                String::from("settings"),
                String::from(""),
                String::from(crate::user_sync::ENTRY_HOSTS),
            ],
            ..CloudSyncConfig::default()
        };
        assert_eq!(
            cfg.sanitized().sync_entries,
            vec![
                crate::user_sync::ENTRY_HOSTS.to_string(),
                crate::user_sync::ENTRY_SETTINGS.to_string(),
            ]
        );
    }

    #[test]
    fn security_section_defaults_off_and_round_trips() {
        // A config written before `[security]` existed loads with the master
        // switch off (issue #59): default-off means no behavior change anywhere.
        let legacy: AppConfig = toml::from_str("").expect("empty config parses");
        assert!(!legacy.security.sudo_autofill_enabled);

        let on: AppConfig =
            toml::from_str("[security]\nsudo_autofill_enabled = true\n").expect("parses");
        assert!(on.security.sudo_autofill_enabled);

        let text = toml::to_string(&on).expect("serializes");
        let back: AppConfig = toml::from_str(&text).expect("round-trips");
        assert!(back.security.sudo_autofill_enabled);
    }
}
