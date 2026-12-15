//! PuTTY migration commands (issue #88): preview a saved-session registry
//! export (`*.reg`) and adopt selected sessions as manual hosts. Commands are
//! thin: read + parse on a blocking task, then persist through the same
//! `load_hosts`/`save_hosts` path every other host mutation uses.

use valkyriessh_core::config::putty::{parse_putty_reg_file, PuttySession};
use valkyriessh_core::ssh::client::Host;

use crate::commands::hosts::persist;
use crate::dto::PuttySessionDto;
use crate::error::CommandError;

/// Parse a PuTTY `.reg` export and return its sessions for preview. Nothing is
/// written; the frontend shows name/host/port/user per row before import.
#[tauri::command]
#[specta::specta]
pub async fn import_putty_preview(path: String) -> Result<Vec<PuttySessionDto>, CommandError> {
    let sessions = read_and_parse(&path).await?;
    Ok(sessions.into_iter().map(PuttySessionDto::from).collect())
}

/// Adopt one session from a PuTTY `.reg` export as a manual host in
/// `hosts.toml`. A same-name host is replaced (the import wins, mirroring the
/// upsert semantics of `save_host`); otherwise it is appended. The frontend
/// calls `reloadHosts` afterwards so the merged cache and pollers pick it up.
/// No secret crosses this boundary: PuTTY exports carry no passwords or key
/// material, only hostname/port/user.
#[tauri::command]
#[specta::specta]
pub async fn import_putty_host(path: String, name: String) -> Result<(), CommandError> {
    let sessions = read_and_parse(&path).await?;
    let session = sessions
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| CommandError {
            message: format!("session \"{name}\" is not in {path}"),
        })?;
    persist(move |hosts| {
        upsert_session(hosts, session);
        Ok(())
    })
    .await
}

/// Read the file and parse it, off the async worker (blocking I/O).
async fn read_and_parse(path: &str) -> Result<Vec<PuttySession>, CommandError> {
    let path = path.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        let contents =
            std::fs::read_to_string(&path).map_err(|e| format!("failed to read {path}: {e}"))?;
        parse_putty_reg_file(&contents)
            .map_err(|e| format!("failed to parse {path} as a PuTTY export: {e}"))
    })
    .await
    .map_err(|e| CommandError {
        message: format!("PuTTY import task failed: {e}"),
    })?
    .map_err(|e| CommandError {
        message: e.to_string(),
    })
}

/// Append or replace the session as a manual host. Only the fields PuTTY records
/// are carried over; everything else keeps [`Host`]'s defaults (user falls back to
/// `root` when the export had no `UserName`).
fn upsert_session(hosts: &mut Vec<Host>, session: PuttySession) {
    let host = Host {
        name: session.name.clone(),
        hostname: session.hostname,
        user: session.username.unwrap_or_else(|| "root".to_string()),
        port: session.port,
        ..Host::default()
    };
    match hosts.iter().position(|h| h.name == host.name) {
        Some(i) => hosts[i] = host,
        None => hosts.push(host),
    }
}

impl From<PuttySession> for PuttySessionDto {
    fn from(session: PuttySession) -> Self {
        Self {
            name: session.name,
            hostname: session.hostname,
            port: session.port,
            username: session.username,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\web-prod-1],\r\n\
\"HostName\"=\"example.com\",\r\n\
\"UserName\"=\"deploy\",\r\n\
\"PortNumber\"=dword:00000016,\r\n";

    #[test]
    fn upsert_appends_then_replaces_by_name() {
        let mut hosts = Vec::new();
        let session = PuttySession {
            name: "web-prod-1".to_string(),
            hostname: "example.com".to_string(),
            port: 22,
            username: Some("deploy".to_string()),
        };
        upsert_session(&mut hosts, session.clone());
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].user, "deploy");
        assert_eq!(hosts[0].port, 22);

        // A second import of the same name replaces rather than duplicates.
        let changed = PuttySession {
            hostname: "new.example.com".to_string(),
            ..session.clone()
        };
        upsert_session(&mut hosts, changed);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].hostname, "new.example.com");
    }

    #[test]
    fn missing_user_defaults_to_root() {
        let mut hosts = Vec::new();
        upsert_session(
            &mut hosts,
            PuttySession {
                name: "s".to_string(),
                hostname: "h".to_string(),
                port: 2222,
                username: None,
            },
        );
        assert_eq!(hosts[0].user, "root");
        assert_eq!(hosts[0].port, 2222);
    }

    #[tokio::test]
    async fn preview_reports_missing_file() {
        let err = import_putty_preview("/definitely/not/a/putty/export.reg".to_string())
            .await
            .expect_err("missing file fails");
        assert!(err.message.contains("failed to read"), "{}", err.message);
    }

    #[tokio::test]
    async fn preview_parses_a_fixture_file() {
        let dir = std::env::temp_dir().join(format!("valkyriessh-putty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("export.reg");
        std::fs::write(&path, FIXTURE).unwrap();
        let sessions = import_putty_preview(path.display().to_string())
            .await
            .expect("fixture parses");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].name, "web-prod-1");
        assert_eq!(sessions[0].username.as_deref(), Some("deploy"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
