//! systemd service inspection, lifecycle controls, and bounded journal viewing over SSH (issue #10).
//!
//! Uses machine-readable `systemctl` and bounded `journalctl` commands with strict
//! unit-name validation. Clearly distinguishes unsupported systems, permission errors,
//! and failed units without requiring any server-side agent.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::ssh::client::Host;
use crate::ssh::session::SshSession;

/// Action supported on a systemd service unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SystemdAction {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
}

impl SystemdAction {
    pub fn subcommand(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }
}

/// One systemd service unit parsed from `systemctl list-units`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemdUnit {
    pub name: String,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub description: String,
}

/// Result of querying systemd services on a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemdListResult {
    pub available: bool,
    pub units: Vec<SystemdUnit>,
}

const MAX_JOURNAL_LINES: u32 = 500;
const SYSTEMD_MARKER: &str = "__VALKYRIE_SYSTEMD__=";

/// Validate a systemd unit name before passing it to `systemctl` or `journalctl`.
pub fn validate_unit_name(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        bail!("invalid systemd unit name");
    }
    if trimmed.starts_with('-') {
        bail!("systemd unit name cannot start with '-'");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'_' | b'.' | b':' | b'-'))
    {
        bail!("systemd unit name contains disallowed characters");
    }
    Ok(trimmed)
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Build the probe + machine-readable unit listing command.
pub fn build_list_units_command() -> &'static str {
    "if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then \
       echo '__VALKYRIE_SYSTEMD__=yes'; \
       systemctl list-units --type=service --all --no-pager --no-legend --plain; \
     else \
       echo '__VALKYRIE_SYSTEMD__=no'; \
     fi"
}

/// Build a validated `systemctl` action command.
pub fn build_unit_action_command(unit_name: &str, action: SystemdAction) -> Result<String> {
    let unit = validate_unit_name(unit_name)?;
    Ok(format!(
        "systemctl {} -- {} 2>&1",
        action.subcommand(),
        shell_single_quote(unit)
    ))
}

/// Build a bounded `journalctl` command with optional severity priority (`0`..`7` or `err`/`warning`/`info`).
pub fn build_journal_command(
    unit_name: &str,
    lines: u32,
    priority: Option<&str>,
) -> Result<String> {
    let unit = validate_unit_name(unit_name)?;
    let bounded = lines.clamp(1, MAX_JOURNAL_LINES);
    let mut cmd = format!(
        "journalctl -u {} -n {bounded} --no-pager -o short-iso",
        shell_single_quote(unit)
    );
    if let Some(prio) = priority.map(str::trim).filter(|p| !p.is_empty()) {
        if !matches!(
            prio,
            "emerg" | "alert" | "crit" | "err" | "warning" | "notice" | "info" | "debug"
        ) {
            bail!("unsupported journal priority: {prio}");
        }
        cmd.push_str(" -p ");
        cmd.push_str(prio);
    }
    cmd.push_str(" 2>&1");
    Ok(cmd)
}

/// Parse stdout from [`build_list_units_command`].
pub fn parse_units_output(output: &str) -> SystemdListResult {
    let mut available = false;
    let mut units = Vec::new();

    for line in output.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix(SYSTEMD_MARKER) {
            available = rest.trim() == "yes";
            continue;
        }
        let s = trimmed.trim();
        if s.is_empty() {
            continue;
        }
        // `systemctl list-units --plain --no-legend` format:
        // UNIT LOAD ACTIVE SUB DESCRIPTION...
        let mut parts = s.split_whitespace();
        let (Some(name), Some(load), Some(active), Some(sub)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let description = parts.collect::<Vec<_>>().join(" ");
        units.push(SystemdUnit {
            name: name.to_string(),
            load_state: load.to_string(),
            active_state: active.to_string(),
            sub_state: sub.to_string(),
            description,
        });
    }

    SystemdListResult { available, units }
}

/// Classify common permission/privilege errors so the UI shows a clear explanation.
pub fn classify_systemd_error(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    if lower.contains("interactive authentication required")
        || lower.contains("access denied")
        || lower.contains("permission denied")
        || lower.contains("not privileged")
    {
        return Some(
            "Permission denied: this action requires root or polkit/sudo privileges on the host."
                .to_string(),
        );
    }
    None
}

/// List systemd services on `host`.
pub async fn list_units(host: &Host) -> Result<SystemdListResult> {
    let session = SshSession::connect(host).await?;
    let out = session.run_command(build_list_units_command()).await;
    session.disconnect().await;
    Ok(parse_units_output(&out?))
}

/// Run a `systemctl` action on `unit_name`.
pub async fn run_unit_action(
    host: &Host,
    unit_name: &str,
    action: SystemdAction,
) -> Result<String> {
    let cmd = build_unit_action_command(unit_name, action)?;
    let session = SshSession::connect(host).await?;
    let out = session.run_command(&cmd).await;
    session.disconnect().await;
    let text = out?;
    if let Some(perm) = classify_systemd_error(&text) {
        bail!("{perm}");
    }
    Ok(text)
}

/// Fetch bounded recent journal entries for `unit_name`.
pub async fn fetch_journal(
    host: &Host,
    unit_name: &str,
    lines: u32,
    priority: Option<&str>,
) -> Result<String> {
    let cmd = build_journal_command(unit_name, lines, priority)?;
    let session = SshSession::connect(host).await?;
    let out = session.run_command(&cmd).await;
    session.disconnect().await;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_systemctl_plain_output() {
        let raw = "__VALKYRIE_SYSTEMD__=yes\n\
                   nginx.service loaded active running A high performance web server\n\
                   broken.service loaded failed failed Broken worker daemon\n";
        let res = parse_units_output(raw);
        assert!(res.available);
        assert_eq!(res.units.len(), 2);
        assert_eq!(res.units[0].name, "nginx.service");
        assert_eq!(res.units[0].description, "A high performance web server");
        assert_eq!(res.units[1].active_state, "failed");
    }

    #[test]
    fn reports_non_systemd_hosts_cleanly() {
        let res = parse_units_output("__VALKYRIE_SYSTEMD__=no\n");
        assert!(!res.available);
        assert!(res.units.is_empty());
    }

    #[test]
    fn validates_unit_names_and_journal_priority() {
        assert!(validate_unit_name("docker.service").is_ok());
        assert!(validate_unit_name("app@worker-1.service").is_ok());
        assert!(validate_unit_name("bad;id").is_err());
        assert!(validate_unit_name("-bad").is_err());

        let cmd = build_journal_command("nginx.service", 900, Some("err")).unwrap();
        assert!(cmd.contains("-n 500"));
        assert!(cmd.contains("-p err"));
        assert!(build_journal_command("nginx.service", 50, Some("bad;prio")).is_err());
    }

    #[test]
    fn detects_permission_errors() {
        assert!(classify_systemd_error(
            "Failed to restart nginx.service: Interactive authentication required."
        )
        .is_some());
        assert!(classify_systemd_error("").is_none());
    }
}
