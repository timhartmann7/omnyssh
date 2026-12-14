//! Docker and Podman container inspection and lifecycle management over SSH (issue #9).
//!
//! Operates entirely over the existing SSH session with zero server-side agent.
//! Prefers `docker` when available and falls back to `podman` automatically.
//! All container identifiers are strictly validated and POSIX single-quoted before
//! reaching the remote shell.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

use crate::ssh::client::Host;
use crate::ssh::session::SshSession;

/// Detected container runtime on the remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContainerRuntime {
    Docker,
    Podman,
    None,
}

impl ContainerRuntime {
    pub fn binary(self) -> Option<&'static str> {
        match self {
            Self::Docker => Some("docker"),
            Self::Podman => Some("podman"),
            Self::None => None,
        }
    }
}

/// Lifecycle action supported on an individual container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
}

impl ContainerAction {
    pub fn subcommand(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

/// Summary of one container reported by `docker ps -a` / `podman ps -a`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
}

/// Result of listing containers on a remote host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerListResult {
    pub runtime: ContainerRuntime,
    pub containers: Vec<ContainerInfo>,
}

const MAX_LOG_LINES: u32 = 500;
const RUNTIME_PREFIX: &str = "__VALKYRIE_RUNTIME__=";

/// Validate a container ID or name before passing it to a remote CLI command.
pub fn validate_container_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        bail!("invalid container identifier");
    }
    if trimmed.starts_with('-') {
        bail!("container identifier cannot start with '-'");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        bail!("container identifier contains disallowed characters");
    }
    Ok(trimmed)
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Build a single remote command that detects Docker or Podman and lists all containers.
pub fn build_list_command() -> &'static str {
    "if command -v docker >/dev/null 2>&1; then \
       echo '__VALKYRIE_RUNTIME__=docker'; \
       docker ps -a --no-trunc=false --format '{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.State}}\t{{.Status}}\t{{.Ports}}'; \
     elif command -v podman >/dev/null 2>&1; then \
       echo '__VALKYRIE_RUNTIME__=podman'; \
       podman ps -a --format '{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.State}}\t{{.Status}}\t{{.Ports}}'; \
     else \
       echo '__VALKYRIE_RUNTIME__=none'; \
     fi"
}

/// Build a validated, argument-safe container lifecycle command.
pub fn build_action_command(
    runtime: ContainerRuntime,
    action: ContainerAction,
    container_id: &str,
) -> Result<String> {
    let bin = runtime
        .binary()
        .ok_or_else(|| anyhow!("no container runtime available on host"))?;
    let id = validate_container_id(container_id)?;
    Ok(format!(
        "{bin} {} -- {}",
        action.subcommand(),
        shell_single_quote(id)
    ))
}

/// Build a bounded `logs` command for one container.
pub fn build_logs_command(
    runtime: ContainerRuntime,
    container_id: &str,
    tail: u32,
) -> Result<String> {
    let bin = runtime
        .binary()
        .ok_or_else(|| anyhow!("no container runtime available on host"))?;
    let id = validate_container_id(container_id)?;
    let bounded = tail.clamp(1, MAX_LOG_LINES);
    Ok(format!(
        "{bin} logs --tail {bounded} --timestamps -- {} 2>&1",
        shell_single_quote(id)
    ))
}

/// Parse stdout from [`build_list_command`] into detected runtime + container records.
pub fn parse_list_output(output: &str) -> ContainerListResult {
    let mut runtime = ContainerRuntime::None;
    let mut containers = Vec::new();

    for line in output.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix(RUNTIME_PREFIX) {
            runtime = match rest.trim() {
                "docker" => ContainerRuntime::Docker,
                "podman" => ContainerRuntime::Podman,
                _ => ContainerRuntime::None,
            };
            continue;
        }
        if trimmed.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        containers.push(ContainerInfo {
            id: cols[0].trim().to_string(),
            name: cols[1].trim().to_string(),
            image: cols[2].trim().to_string(),
            state: cols[3].trim().to_ascii_lowercase(),
            status: cols[4].trim().to_string(),
            ports: cols.get(5).map(|s| s.trim()).unwrap_or("").to_string(),
        });
    }

    ContainerListResult {
        runtime,
        containers,
    }
}

/// Detect Docker/Podman and list containers on `host` over a fresh SSH session.
pub async fn list_containers(host: &Host) -> Result<ContainerListResult> {
    let session = SshSession::connect(host).await?;
    let out = session.run_command(build_list_command()).await;
    session.disconnect().await;
    Ok(parse_list_output(&out?))
}

/// Execute Start / Stop / Restart on a validated container ID.
pub async fn run_container_action(
    host: &Host,
    runtime: ContainerRuntime,
    container_id: &str,
    action: ContainerAction,
) -> Result<String> {
    let cmd = build_action_command(runtime, action, container_id)?;
    let session = SshSession::connect(host).await?;
    let out = session.run_command(&cmd).await;
    session.disconnect().await;
    out
}

/// Fetch bounded recent logs for a container (capped at 500 lines).
pub async fn fetch_container_logs(
    host: &Host,
    runtime: ContainerRuntime,
    container_id: &str,
    tail: u32,
) -> Result<String> {
    let cmd = build_logs_command(runtime, container_id, tail)?;
    let session = SshSession::connect(host).await?;
    let out = session.run_command(&cmd).await;
    session.disconnect().await;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_and_podman_output_and_skips_malformed_lines() {
        let raw = "__VALKYRIE_RUNTIME__=docker\n\
                   a1b2c3d4e5f6\tweb-api\tnginx:1.27\tRunning\tUp 3 hours (healthy)\t0.0.0.0:80->80/tcp\n\
                   malformed line without tabs\n\
                   f6e5d4c3b2a1\tworker\tpython:3.12\tExited\tExited (0) 2 minutes ago\t\n";
        let res = parse_list_output(raw);
        assert_eq!(res.runtime, ContainerRuntime::Docker);
        assert_eq!(res.containers.len(), 2);
        assert_eq!(res.containers[0].name, "web-api");
        assert_eq!(res.containers[0].state, "running");
        assert_eq!(res.containers[1].state, "exited");
        assert_eq!(res.containers[1].ports, "");
    }

    #[test]
    fn reports_missing_runtime_cleanly() {
        let res = parse_list_output("__VALKYRIE_RUNTIME__=none\n");
        assert_eq!(res.runtime, ContainerRuntime::None);
        assert!(res.containers.is_empty());
    }

    #[test]
    fn rejects_unsafe_container_ids_and_caps_log_tail() {
        assert!(validate_container_id("web_1.prod-2").is_ok());
        assert!(validate_container_id("bad; rm -rf /").is_err());
        assert!(validate_container_id("-flag").is_err());
        assert!(validate_container_id("").is_err());

        let cmd = build_logs_command(ContainerRuntime::Podman, "abc123", 9999).unwrap();
        assert!(cmd.starts_with("podman logs --tail 500 "));
        assert!(cmd.contains("'abc123'"));
    }
}
