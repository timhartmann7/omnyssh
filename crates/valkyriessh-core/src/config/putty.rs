//! Parser for PuTTY saved-session registry exports (issue #88).
//!
//! PuTTY's "Session → Saved Sessions → Export" writes a Windows Registry
//! Editor Version 5.00 file. Session keys live under
//! `HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\<Name>` and carry
//! the connection details as registry values: `"HostName"`, `"UserName"`, and
//! `"PortNumber"` (a `dword:` big-endian hex value, or a `hex:` little-endian
//! byte sequence). This module turns such a file into plain [`PuttySession`]
//! entries so the host list can adopt them; nothing here touches the registry.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// One session parsed from a PuTTY `.reg` export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PuttySession {
    /// Session name as shown in PuTTY's session list (the registry key name).
    pub name: String,
    /// Hostname or IP to connect to (`HostName` value).
    pub hostname: String,
    /// SSH port; `22` when the export did not record one.
    pub port: u16,
    /// Login user (`UserName` value); `None` when PuTTY left it blank.
    pub username: Option<String>,
}

/// Registry path prefix every session key shares. Compared case-insensitively.
const SESSIONS_PREFIX: &str = r"HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions";

/// PuTTY's own template session — not a real host, never imported.
const DEFAULT_SETTINGS: &str = "Default Settings";

/// Parse the contents of a PuTTY `.reg` export into session entries.
///
/// Sessions named "Default Settings" and keys outside the `Sessions` subtree
/// are skipped; a session without a usable `HostName` is dropped. CRLF line
/// endings, trailing commas, and `\\` escapes inside a session name are handled.
pub fn parse_putty_reg_file(contents: &str) -> Result<Vec<PuttySession>> {
    // A UTF-8 BOM (some exports carry one) would otherwise glue onto the first
    // line and poison the "Windows Registry Editor Version" header check.
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);

    let mut sessions: Vec<PuttySession> = Vec::new();
    // The session currently being accumulated, if any.
    let mut current: Option<(String, String, Option<u16>, Option<String>)> = None;

    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }

        // Registry key headers end with `]` or `],`.
        if line.starts_with('[') && (line.ends_with(']') || line.ends_with("],")) {
            // Flush the previous session before switching keys.
            flush(&mut current, &mut sessions);
            if let Some(name) = session_name(line) {
                current = Some((name, String::new(), None, None));
            }
            continue;
        }

        let Some((_, hostname, port, username)) = current.as_mut() else {
            continue; // Values before any session key: ignore.
        };

        if let Some(value) = quoted_value(line, "HostName") {
            *hostname = value;
        } else if let Some(value) = quoted_value(line, "UserName") {
            *username = (!value.is_empty()).then_some(value);
        } else if let Some(port_value) = numeric_value(line, "PortNumber") {
            *port = Some(port_value);
        }
    }
    flush(&mut current, &mut sessions);

    Ok(sessions)
}

/// Move a finished session into the result list when it is importable.
fn flush(
    current: &mut Option<(String, String, Option<u16>, Option<String>)>,
    sessions: &mut Vec<PuttySession>,
) {
    let Some((name, hostname, port, username)) = current.take() else {
        return;
    };
    if name == DEFAULT_SETTINGS || hostname.is_empty() {
        return;
    }
    sessions.push(PuttySession {
        name,
        hostname,
        port: port.unwrap_or(22),
        username,
    });
}

/// Extract the session name from a `[HKEY_...\Sessions\<Name>,]` header line,
/// or `None` when the key is not directly under `Sessions`.
fn session_name(header: &str) -> Option<String> {
    // Drop the brackets and any trailing comma (`[...]` or `[...],`).
    let inner = header[1..].trim_end_matches([']', ',']).trim();
    let prefix_lower = SESSIONS_PREFIX.to_ascii_lowercase();
    if !inner.to_ascii_lowercase().starts_with(&prefix_lower) {
        return None;
    }
    // The prefix is pure ASCII, so the byte offset equals the char count.
    let tail = &inner[SESSIONS_PREFIX.len()..];
    let mut chars = tail.chars().peekable();
    if chars.next()? != '\\' {
        return None; // Not directly under the Sessions key.
    }
    // Walk the remainder: `\\` is an escaped literal backslash (part of the
    // name); a lone `\` is a path separator, which would make this a subkey.
    let mut name = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if chars.peek() == Some(&'\\') {
                chars.next();
                name.push('\\');
            } else {
                return None; // Subkey of a session — not importable as one.
            }
        } else {
            name.push(ch);
        }
    }
    (!name.is_empty()).then_some(name)
}

/// Undo the registry string escaping (`\\` → `\`, `\"` → `"`, ...).
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            // Inside an escape only `"` and `\` are meaningful; keep them literal.
            if ch == '"' || ch == '\\' {
                out.push(ch);
            } else {
                out.push('\\');
                out.push(ch);
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Extract the quoted string of a `"Name"="value",` value line.
fn quoted_value(line: &str, key: &str) -> Option<String> {
    let (name, rest) = line.split_once('=')?;
    if !name.trim().trim_matches('"').eq_ignore_ascii_case(key) {
        return None;
    }
    let value = rest.trim().trim_end_matches(',').trim();
    let value = value.strip_prefix('"')?.strip_suffix('"')?;
    Some(unescape(value))
}

/// Extract a `dword:` / `hex:` numeric value for `key` (used for `PortNumber`).
///
/// `dword:00000016` is the standard big-endian hex form PuTTY writes; `hex:`
/// accepts a little-endian comma-separated byte sequence (`hex:16,00,00,00` →
/// 22). Values that do not fit a port are treated as absent (default 22), so a
/// garbled export degrades gracefully instead of failing the whole import.
fn numeric_value(line: &str, key: &str) -> Option<u16> {
    let (name, rest) = line.split_once('=')?;
    if !name.trim().trim_matches('"').eq_ignore_ascii_case(key) {
        return None;
    }
    let value = rest.trim().trim_end_matches(',').trim();
    let lowered = value.to_ascii_lowercase();
    if lowered.starts_with("dword:") {
        // "dword:" is ASCII, so byte offset 6 == char index; hex digits parse
        // case-insensitively.
        let parsed = u32::from_str_radix(value[6..].trim(), 16).ok()?;
        return u16::try_from(parsed).ok();
    }
    if lowered.starts_with("hex:") {
        let mut parsed: u32 = 0;
        for (i, byte) in value[4..].split(',').enumerate() {
            let byte = u32::from_str_radix(byte.trim(), 16).ok()?;
            if i > 3 {
                return None; // Wider than u32: not a port.
            }
            parsed |= byte << (8 * i); // Little-endian.
        }
        return u16::try_from(parsed).ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One fixture exercising CRLF endings, a dword port, a hex port, an
    /// escaped name, the skipped "Default Settings", and a session with no
    /// user/port.
    const FIXTURE: &str = "\u{feff}Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\web-prod-1],\r\n\
\"HostName\"=\"example.com\",\r\n\
\"UserName\"=\"deploy\",\r\n\
\"PortNumber\"=dword:00000016,\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\lab\\\\box],\r\n\
\"HostName\"=\"10.0.0.5\",\r\n\
\"PortNumber\"=hex:17,00,00,00,\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\Default Settings],\r\n\
\"HostName\"=\"should-be-skipped\",\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\no-host-name],\r\n\
\"UserName\"=\"root\",\r\n";

    #[test]
    fn parses_sessions_with_ports_and_users() {
        let sessions = parse_putty_reg_file(FIXTURE).expect("fixture parses");
        assert_eq!(
            sessions,
            vec![
                PuttySession {
                    name: "web-prod-1".to_string(),
                    hostname: "example.com".to_string(),
                    port: 22,
                    username: Some("deploy".to_string()),
                },
                PuttySession {
                    name: "lab\\box".to_string(), // `\\` unescaped in the key name.
                    hostname: "10.0.0.5".to_string(),
                    port: 23, // hex:17,00,00,00 little-endian → 23.
                    username: None,
                },
            ],
            "Default Settings and the host-less session are skipped"
        );
    }

    #[test]
    fn empty_and_garbage_inputs_yield_no_sessions() {
        assert!(parse_putty_reg_file("").expect("empty parses").is_empty());
        assert!(
            parse_putty_reg_file("Windows Registry Editor Version 5.00\n")
                .expect("header-only parses")
                .is_empty()
        );
        let stray = "[HKEY_LOCAL_MACHINE\\Software\\Example],\n\"HostName\"=\"x\",\n";
        assert!(parse_putty_reg_file(stray)
            .expect("stray parses")
            .is_empty());
    }

    #[test]
    fn odd_port_forms_fall_back_to_default() {
        let fixture = "[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\s],\n\
\"HostName\"=\"h\",\n\"PortNumber\"=dword:7fffffff,\n";
        let sessions = parse_putty_reg_file(fixture).expect("parses");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].port, 22, "out-of-range port falls back to 22");
    }

    #[test]
    fn quoted_values_unescape_backslashes() {
        let fixture = "[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\s],\n\
\"HostName\"=\"host\\\\name\",\n";
        let sessions = parse_putty_reg_file(fixture).expect("parses");
        assert_eq!(sessions[0].hostname, "host\\name");
    }

    #[test]
    fn subkeys_under_a_session_are_skipped() {
        let fixture = "[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\s\\sub],\n\
\"HostName\"=\"nested\",\n";
        assert!(parse_putty_reg_file(fixture).expect("parses").is_empty());
    }
}
