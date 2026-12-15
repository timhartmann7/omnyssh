//! SSH connection management.
//!
//! Connections delegated to the system SSH binary.
//! Also provides russh-based client for live metrics.

use serde::{Deserialize, Deserializer, Serialize};

use crate::ssh::tunnel::LocalForward;

/// Indicates where a host entry originated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HostSource {
    /// Imported from `~/.ssh/config` at startup.
    SshConfig,
    /// Added manually through the TUI form.
    #[default]
    Manual,
}

/// How a host is watched on the dashboard.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum MonitorMode {
    /// A live SSH session with shell metrics — the default.
    #[default]
    Ssh,
    /// A plain TCP connect, with no login. For devices that answer SSH but have
    /// no POSIX shell to collect metrics from, such as network appliances.
    // The wire and the TUI form spell this differently; accept both, because a
    // rejected value fails the whole file and takes every manual host with it.
    #[serde(alias = "tcp", alias = "tcpPort")]
    TcpPort,
}

impl MonitorMode {
    /// Lets the default stay out of `hosts.toml` entirely.
    fn is_ssh(&self) -> bool {
        matches!(self, Self::Ssh)
    }
}

/// Environment classification for production safeguards (issue 16).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HostEnvironment {
    /// Unclassified / general-purpose host (default for backward compatibility).
    #[default]
    Standard,
    Development,
    Staging,
    Production,
}

impl HostEnvironment {
    fn is_standard(&self) -> bool {
        matches!(self, Self::Standard)
    }
}

/// Result of checking a host selection against production and read-only policies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiHostPolicyError {
    /// One or more selected hosts are marked read-only and refuse automated command execution.
    ReadOnlyHosts(Vec<String>),
    /// One or more selected hosts are marked Production and require explicit confirmation.
    ProductionConfirmationRequired(Vec<String>),
}

impl std::fmt::Display for MultiHostPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOnlyHosts(names) => write!(
                f,
                "Refused: host(s) marked read-only cannot run snippets ({})",
                names.join(", ")
            ),
            Self::ProductionConfirmationRequired(names) => write!(
                f,
                "Confirmation required: target selection includes production host(s) ({})",
                names.join(", ")
            ),
        }
    }
}

/// Enforces host safety policies before executing a snippet/command on `hosts`.
pub fn check_multi_host_policy(
    hosts: &[Host],
    confirm_production: bool,
) -> Result<(), MultiHostPolicyError> {
    let read_only: Vec<String> = hosts
        .iter()
        .filter(|h| h.read_only)
        .map(|h| h.name.clone())
        .collect();
    if !read_only.is_empty() {
        return Err(MultiHostPolicyError::ReadOnlyHosts(read_only));
    }
    let prod: Vec<String> = hosts
        .iter()
        .filter(|h| h.environment == HostEnvironment::Production)
        .map(|h| h.name.clone())
        .collect();
    if !prod.is_empty() && !confirm_production {
        return Err(MultiHostPolicyError::ProductionConfirmationRequired(prod));
    }
    Ok(())
}

/// A single host entry used for SSH connections.
///
/// Populated either from `~/.ssh/config` (via the parser) or from
/// `~/.config/valkyriessh/hosts.toml` (manual entries added through the TUI).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Host {
    /// Display name / alias (e.g. `"web-prod-1"`).
    pub name: String,
    /// Hostname or IP address to connect to.
    pub hostname: String,
    /// Further public addresses this host can be reached by, tried in declared
    /// order when connecting (#60, one logical server behind several IPs).
    /// Optional and empty for every entry written before it existed — those
    /// keep the single-address [`Self::hostname`] semantics. When set, the
    /// list replaces `hostname` as the dial targets; `hostname` stays the
    /// display name and the known_hosts fallback. Only connect-level failures
    /// (TCP refused/unreachable, timeout) fall through to the next address —
    /// a host-key mismatch or a credential refusal surfaces immediately.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    /// SSH user. Defaults to `"root"` when not specified.
    #[serde(default = "default_user")]
    pub user: String,
    /// SSH port. Defaults to `22` when not specified.
    #[serde(default = "default_port")]
    pub port: u16,
    /// Path to the private key file (e.g. `~/.ssh/id_ed25519`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    /// Path to the OpenSSH certificate that authenticates with the identity key
    /// (issue #148). Unset, ssh(1)'s convention applies: `<identity>-cert.pub`
    /// next to the identity file is auto-discovered. Optional in `hosts.toml`, so
    /// configs written before this field still deserialize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_file: Option<String>,
    /// Offer only the identity file's key (the default keys without one), even
    /// from the agent: `IdentitiesOnly yes`. An agent holding many keys would
    /// otherwise use up the server's `MaxAuthTries` first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub identities_only: bool,
    /// Password for password-based authentication.
    ///
    /// NEVER persisted to `hosts.toml` (issue #100): legacy plaintext values in
    /// existing config files are still parsed into this field on load, but any
    /// save drops them from disk. The persistent home for secrets is the
    /// encrypted vault in [`crate::config::vault`]. When no password is present
    /// at connect time the interactive prompt flow (PasswordRequired) applies.
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    /// ProxyJump host alias (for bastion / jump-host setups).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    /// Organisational tags (e.g. `["production", "web"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Environment tier for production safeguards (defaults to `standard`).
    #[serde(default, skip_serializing_if = "HostEnvironment::is_standard")]
    pub environment: HostEnvironment,
    /// When true, blocks automated snippet/command execution against this host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// Optional default tmux session name to attach/create when opening a terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tmux_session: Option<String>,
    /// Free-text notes about this host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Where this entry came from.
    #[serde(default)]
    pub source: HostSource,
    /// Original host name from `~/.ssh/config` if this host was renamed.
    /// Used to prevent duplicate entries when a SSH-config host is renamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_ssh_host: Option<String>,
    /// How this host is watched.
    #[serde(default, skip_serializing_if = "MonitorMode::is_ssh")]
    pub monitoring: MonitorMode,
    /// Port for the reachability probe. Falls back to `port` when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_port: Option<u16>,
    /// Local port forwards (`ssh -L`) carried by this host's tunnel.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "readable_forwards"
    )]
    pub local_forwards: Vec<LocalForward>,
    /// Local SOCKS5 proxy ports (`ssh -D`) this host's tunnel serves. Each port
    /// listens on the loopback only, and every CONNECT through it rides its own
    /// `direct-tcpip` channel over the same connection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_forwards: Vec<u16>,
    /// Start the tunnel when OmnySSH starts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tunnel_autostart: bool,
    /// Lend the local SSH agent to this host's terminals (`ssh -A`). Anyone with
    /// root on the host can use it while a terminal is open, so it is opt-in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forward_agent: bool,
    /// Command run instead of the interactive shell when a terminal opens
    /// (`ssh -t host 'cmd'`, issue #163). The value is passed to the server
    /// verbatim; `None` keeps the plain login shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_command: Option<String>,
    /// Force a PTY for this host's sessions (`RequestTTY` from `~/.ssh/config`).
    /// Every terminal session already requests one, so this records the intent and
    /// round-trips the setting; a configured [`Self::remote_command`] implies the
    /// forced TTY regardless (the command runs on the PTY channel).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force_tty: bool,
    /// When enabled, the stored host password may be auto-filled into remote
    /// `sudo` prompts in terminal tabs (issue #59). Phase 1 ships only this
    /// config knob — default-off, per-host opt-in; the PTY-side behavior is
    /// gated on the design review in `docs/design/sudo-autofill.md`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sudo_autofill: bool,

    // -----------------------------------------------------------------------
    // Auto SSH Key Setup metadata
    // -----------------------------------------------------------------------
    /// Date when SSH key was configured by OmnySSH (ISO 8601 format).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_setup_date: Option<String>,
    /// Whether password authentication has been disabled on the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_auth_disabled: Option<bool>,
}

/// Reads the forwards one by one, dropping an unreadable rule with a warning:
/// failing it would fail the whole file, and every manual host with it.
fn readable_forwards<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<LocalForward>, D::Error> {
    Ok(Vec::<String>::deserialize(d)?
        .into_iter()
        .filter_map(|spec| {
            spec.parse()
                .map_err(|e| tracing::warn!(error = %e, "port forward skipped"))
                .ok()
        })
        .collect())
}

fn default_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| String::from("root"))
}

fn default_port() -> u16 {
    22
}

impl Default for Host {
    fn default() -> Self {
        Self {
            name: String::new(),
            hostname: String::new(),
            addresses: Vec::new(),
            user: default_user(),
            port: default_port(),
            identity_file: None,
            certificate_file: None,
            identities_only: false,
            password: None,
            proxy_jump: None,
            tags: Vec::new(),
            environment: HostEnvironment::default(),
            read_only: false,
            default_tmux_session: None,
            notes: None,
            source: HostSource::default(),
            original_ssh_host: None,
            monitoring: MonitorMode::default(),
            monitor_port: None,
            local_forwards: Vec::new(),
            dynamic_forwards: Vec::new(),
            tunnel_autostart: false,
            forward_agent: false,
            remote_command: None,
            force_tty: false,
            sudo_autofill: false,
            key_setup_date: None,
            password_auth_disabled: None,
        }
    }
}

impl Host {
    /// The addresses to dial when connecting, in order (#60).
    ///
    /// A single-address entry — every `~/.ssh/config` import and every manual
    /// host written before `addresses` existed — yields just [`Self::hostname`],
    /// unchanged. An entry with an address list yields its declared addresses,
    /// trimmed and de-duplicated; a degenerate all-blank list falls back to the
    /// hostname so a malformed file never leaves the host unreachable-by-design.
    pub fn connect_candidates(&self) -> Vec<String> {
        let source: &[String] = if self.addresses.is_empty() {
            std::slice::from_ref(&self.hostname)
        } else {
            &self.addresses
        };
        let mut seen: Vec<&str> = Vec::with_capacity(source.len());
        let mut candidates: Vec<String> = Vec::with_capacity(source.len());
        for address in source {
            let trimmed = address.trim();
            if trimmed.is_empty() || seen.contains(&trimmed) {
                continue;
            }
            seen.push(trimmed);
            candidates.push(trimmed.to_string());
        }
        if candidates.is_empty() {
            candidates.push(self.hostname.clone());
        }
        candidates
    }
}

/// Runtime connection status for a host. Never serialised to disk.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ConnectionStatus {
    /// No connection attempt has been made yet.
    #[default]
    Unknown,
    /// A connection attempt is currently in progress.
    Connecting,
    /// The host is connected.
    Connected,
    /// The last connection attempt failed with the given message.
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An existing `hosts.toml` predates the monitoring fields, and writing one
    /// back must not add them — the file has to stay byte-identical for a host
    /// nobody changed.
    #[test]
    fn the_monitoring_default_round_trips_without_touching_the_file() {
        let host: Host = toml::from_str("name = \"web\"\nhostname = \"10.0.0.1\"\n")
            .expect("a host without the monitoring fields still parses");
        assert_eq!(host.monitoring, MonitorMode::Ssh);
        assert_eq!(host.monitor_port, None);

        let written = toml::to_string(&host).expect("serialize");
        assert!(!written.contains("monitoring"), "{written}");
        assert!(!written.contains("monitor_port"), "{written}");
    }

    /// The same guarantee for the issue #163 fields: a `hosts.toml` written before
    /// they existed must still parse, and saving an untouched host must not add
    /// `remote_command` or `force_tty` to the file.
    #[test]
    fn the_remote_command_default_round_trips_without_touching_the_file() {
        let host: Host = toml::from_str("name = \"web\"\nhostname = \"10.0.0.1\"\n")
            .expect("a host without the #163 fields still parses");
        assert_eq!(host.remote_command, None);
        assert!(!host.force_tty);

        let written = toml::to_string(&host).expect("serialize");
        assert!(!written.contains("remote_command"), "{written}");
        assert!(!written.contains("force_tty"), "{written}");
    }

    /// A host that sets both fields round-trips them through `hosts.toml`.
    #[test]
    fn remote_command_and_force_tty_round_trip_when_set() {
        let host = Host {
            name: String::from("kiosk"),
            hostname: String::from("10.0.0.7"),
            remote_command: Some(String::from("/bin/sh -l")),
            force_tty: true,
            ..Host::default()
        };
        let written = toml::to_string(&host).expect("serialize");
        let back: Host = toml::from_str(&written).expect("parse back");
        assert_eq!(back.remote_command.as_deref(), Some("/bin/sh -l"));
        assert!(back.force_tty);
    }

    /// Issue #59 (phase 1): a `hosts.toml` written before `sudo_autofill`
    /// existed still parses, an untouched host never gains the key on disk, and
    /// a set value round-trips.
    #[test]
    fn sudo_autofill_round_trips_and_stays_absent_when_unset() {
        let host: Host = toml::from_str("name = \"web\"\nhostname = \"10.0.0.1\"\n")
            .expect("a host without the #59 field still parses");
        assert!(!host.sudo_autofill);

        let written = toml::to_string(&host).expect("serialize");
        assert!(!written.contains("sudo_autofill"), "{written}");

        let host: Host =
            toml::from_str("name = \"box\"\nhostname = \"10.0.0.2\"\nsudo_autofill = true\n")
                .expect("sudo_autofill = true parses");
        assert!(host.sudo_autofill);

        let written = toml::to_string(&host).expect("serialize");
        let back: Host = toml::from_str(&written).expect("parse back");
        assert!(back.sudo_autofill);
    }

    /// Issue #148: a `hosts.toml` written before `certificate_file` existed still
    /// parses, an untouched host never gains the key on disk, and a set value
    /// round-trips.
    #[test]
    fn certificate_file_round_trips_and_stays_absent_when_unset() {
        let host: Host = toml::from_str("name = \"web\"\nhostname = \"10.0.0.1\"\n")
            .expect("a host without the #148 field still parses");
        assert_eq!(host.certificate_file, None);

        let written = toml::to_string(&host).expect("serialize");
        assert!(!written.contains("certificate_file"), "{written}");

        let host = Host {
            certificate_file: Some(String::from("~/.ssh/id_ed25519-cert.pub")),
            ..Host::default()
        };
        let written = toml::to_string(&host).expect("serialize");
        let back: Host = toml::from_str(&written).expect("parse back");
        assert_eq!(
            back.certificate_file.as_deref(),
            Some("~/.ssh/id_ed25519-cert.pub")
        );
    }

    /// The wire and the TUI form spell the mode differently, so a hand-edited
    /// file is likely to carry either — and a rejected value fails the whole
    /// file, taking every manual host with it.
    #[test]
    fn the_other_spellings_of_the_mode_are_accepted() {
        for spelling in ["tcp_port", "tcp", "tcpPort"] {
            let host: Host = toml::from_str(&format!(
                "name = \"fw\"\nhostname = \"10.0.0.9\"\nmonitoring = \"{spelling}\"\n"
            ))
            .unwrap_or_else(|e| panic!("'{spelling}' should parse: {e}"));
            assert_eq!(host.monitoring, MonitorMode::TcpPort);
        }
    }

    /// A hand-edited typo costs only the rule it is in, not the file.
    #[test]
    fn an_unreadable_forward_is_skipped_not_fatal() {
        let host: Host = toml::from_str(
            "name = \"nas\"\nhostname = \"10.0.0.5\"\n\
             local_forwards = [\"9443:localhost:9443\", \"94430:localhost\"]\n",
        )
        .expect("a bad rule must not fail the host");
        let specs: Vec<String> = host
            .local_forwards
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(specs, ["9443:localhost:9443"]);
    }

    #[test]
    fn a_reachability_host_persists_its_mode_and_probe_port() {
        let host = Host {
            name: String::from("fw"),
            hostname: String::from("10.0.0.9"),
            monitoring: MonitorMode::TcpPort,
            monitor_port: Some(8443),
            ..Host::default()
        };

        let written = toml::to_string(&host).expect("serialize");
        let read: Host = toml::from_str(&written).expect("deserialize");

        assert_eq!(read.monitoring, MonitorMode::TcpPort);
        assert_eq!(read.monitor_port, Some(8443));
    }

    #[test]
    fn multi_host_policy_enforces_production_confirmation_and_read_only() {
        let dev = Host {
            name: "dev-1".into(),
            environment: HostEnvironment::Development,
            ..Host::default()
        };
        let prod = Host {
            name: "prod-1".into(),
            environment: HostEnvironment::Production,
            ..Host::default()
        };
        let ro = Host {
            name: "ro-1".into(),
            read_only: true,
            ..Host::default()
        };

        assert!(check_multi_host_policy(std::slice::from_ref(&dev), false).is_ok());
        assert_eq!(
            check_multi_host_policy(&[dev.clone(), prod.clone()], false),
            Err(MultiHostPolicyError::ProductionConfirmationRequired(vec![
                "prod-1".into()
            ]))
        );
        assert!(check_multi_host_policy(&[dev.clone(), prod.clone()], true).is_ok());
        assert_eq!(
            check_multi_host_policy(&[prod, ro], true),
            Err(MultiHostPolicyError::ReadOnlyHosts(vec!["ro-1".into()]))
        );
    }

    /// Every entry written before `addresses` existed — manual hosts and ssh-config
    /// imports alike — must parse unchanged and keep single-address semantics.
    #[test]
    fn a_legacy_single_address_entry_parses_unchanged() {
        let host: Host = toml::from_str("name = \"web\"\nhostname = \"10.0.0.1\"\n")
            .expect("a host without the addresses field still parses");
        assert!(host.addresses.is_empty());
        assert_eq!(host.connect_candidates(), vec!["10.0.0.1".to_string()]);

        // Saving it back must not add the field to the file.
        let written = toml::to_string(&host).expect("serialize");
        assert!(!written.contains("addresses"), "{written}");
    }

    /// A multi-address entry round-trips through `hosts.toml` and its candidates
    /// come back in the declared order (#60).
    #[test]
    fn a_multi_address_entry_round_trips_in_declared_order() {
        let host: Host = toml::from_str(
            "name = \"gw\"\nhostname = \"gw.example.com\"\naddresses = [\"203.0.113.10\", \"203.0.113.11\", \"203.0.113.10\"]\n",
        )
        .expect("a multi-address host parses");
        assert_eq!(host.hostname, "gw.example.com");
        // Duplicates collapse; the declared order is kept.
        assert_eq!(
            host.connect_candidates(),
            vec!["203.0.113.10".to_string(), "203.0.113.11".to_string()]
        );

        let written = toml::to_string(&host).expect("serialize");
        let back: Host = toml::from_str(&written).expect("parse back");
        assert_eq!(back.addresses, host.addresses);
        assert_eq!(back.connect_candidates(), host.connect_candidates());
    }

    /// Whitespace is trimmed and a degenerate all-blank list falls back to the
    /// hostname rather than leaving nothing to dial.
    #[test]
    fn address_lists_are_trimmed_and_never_empty() {
        let host: Host = toml::from_str(
            "name = \"x\"\nhostname = \"10.0.0.9\"\naddresses = [\" 10.0.0.9 \", \"\", \"  \"]\n",
        )
        .expect("parses");
        assert_eq!(host.connect_candidates(), vec!["10.0.0.9".to_string()]);

        let blank: Host =
            toml::from_str("name = \"y\"\nhostname = \"h\"\naddresses = [\"\", \" \"]\n")
                .expect("parses");
        assert_eq!(blank.connect_candidates(), vec!["h".to_string()]);
    }
}
