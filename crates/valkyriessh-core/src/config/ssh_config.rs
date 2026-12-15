//! Parser for `~/.ssh/config`.
//!
//! Supported directives: `Host`, `HostName`, `User`, `Port`,
//! `IdentityFile`, `IdentitiesOnly`, `ProxyJump`, `LocalForward`, `ForwardAgent`,
//! `RemoteCommand`, `RequestTTY`, `Include`.
//!
//! Wildcard `Host` blocks (`Host *`, `Host *.internal`, …) apply, as in ssh(1):
//! parsing runs in two phases — blocks are collected in file order, then every
//! concrete host resolves against all of them. For each directive the **first
//! value obtained from a matching block wins** (OpenSSH first-obtained-wins),
//! so a `Host *` block placed BEFORE a concrete host shadows it for any keyword
//! set there — the classic ssh ordering footgun, intended here because it is
//! what ssh(1) does. `LocalForward` is the exception: forwards accumulate from
//! every matching block, as ssh appends them. Directives in the leading global
//! section (before any `Host` line) form a block that matches every host.
//!
//! Caveats:
//! - `!negation` patterns are out of scope for v1: a pattern starting with `!`
//!   is skipped (with a warning) and contributes nothing to matching. A block
//!   whose patterns are all negations simply never matches.
//! - Patterns are matched against the host alias case-insensitively (ssh(1)
//!   matches the host argument), not against a resolved canonical name.
//! - `Match` blocks stay skipped: their directives apply by condition, which is
//!   not evaluated here. A `ForwardAgent no` inside one still keeps the agent
//!   from every host after it, as before.
//! - An `Include` is read in place: the blocks it brings in keep include order,
//!   and blocks from a later Include cannot win first-obtained values of an
//!   earlier block — the same class of ordering limitation ssh has.
//!
//! The original file is **never modified**.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::ssh::client::{Host, HostSource};
use crate::ssh::tunnel::LocalForward;

/// Parses the text of an SSH config file and returns all hosts.
///
/// Wildcard `Host` blocks contribute their directives to the hosts they match;
/// they do not themselves become entries. `Include` recursion is limited to 3
/// levels to prevent cycles; relative patterns resolve against `~/.ssh`, as
/// `ssh_config(5)` specifies for a user configuration.
pub fn parse_ssh_config(content: &str) -> Vec<Host> {
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut agent_barred = false;
    let blocks = collect_blocks(
        content,
        default_include_base().as_deref(),
        0,
        &mut visited,
        &mut agent_barred,
    );
    resolve_hosts(&blocks, agent_barred)
}

/// Loads and parses an SSH config file from disk.
///
/// # Errors
/// Returns an error if the file cannot be read.
pub fn load_from_file(path: &Path) -> anyhow::Result<Vec<Host>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
    let base = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(default_include_base, |p| Some(p.to_path_buf()));
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut agent_barred = false;
    let blocks = collect_blocks(
        &content,
        base.as_deref(),
        0,
        &mut visited,
        &mut agent_barred,
    );
    Ok(resolve_hosts(&blocks, agent_barred))
}

/// `~/.ssh` — where `ssh_config(5)` resolves a relative `Include` in a user
/// configuration. Never the process working directory.
fn default_include_base() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh"))
}

// ---------------------------------------------------------------------------
// Phase 1: collect blocks in file order
// ---------------------------------------------------------------------------

/// What a collected [`ConfigBlock`] applies to and whether it emits entries.
enum BlockKind {
    /// The leading global section (before any `Host` line): matches every host,
    /// never emits an entry.
    Global,
    /// A `Host` block. Every concrete pattern becomes one entry; wildcard
    /// patterns only contribute directives to the hosts they match.
    Host { patterns: Vec<String> },
}

/// One `Host` or global section as collected, before resolution.
struct ConfigBlock {
    kind: BlockKind,
    /// Keyword/value pairs in file order; keywords are lower-cased.
    directives: Vec<(String, String)>,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// `agent_barred` is set by a `ForwardAgent no` inside a `Match` block — the one
/// place this parser still does not read hosts from, so ssh(1) may take that `no`
/// first for any host after it. Shared with the files an `Include` pulls in,
/// which ssh(1) reads in place. Wildcard and global sections no longer need this
/// carve-out: their blocks match concretely and win by file order instead.
fn collect_blocks(
    content: &str,
    base: Option<&Path>,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    agent_barred: &mut bool,
) -> Vec<ConfigBlock> {
    if depth > 3 {
        return Vec::new();
    }

    let mut blocks: Vec<ConfigBlock> = Vec::new();
    // The leading global section collects into a block matching every host.
    let mut current = Some(ConfigBlock {
        kind: BlockKind::Global,
        directives: Vec::new(),
    });
    // Blocks pulled in by an Include inside a Host block. Appended once the
    // enclosing block flushes, so entries keep the config's own order.
    let mut deferred: Vec<ConfigBlock> = Vec::new();

    for raw_line in content.lines() {
        let line = strip_comment(raw_line).trim().to_string();
        if line.is_empty() {
            continue;
        }

        let Some((keyword, value)) = split_kv(&line) else {
            continue;
        };

        match keyword.to_lowercase().as_str() {
            "host" => {
                flush(&mut blocks, &mut current, &mut deferred);
                let patterns = host_patterns(value);
                current = Some(ConfigBlock {
                    kind: BlockKind::Host { patterns },
                    directives: Vec::new(),
                });
            }
            // A Match block's directives apply by condition, not to the host
            // above it; they are collected nowhere and skipped during
            // resolution. A `ForwardAgent no` there still counts — see
            // `agent_barred`.
            "match" => {
                flush(&mut blocks, &mut current, &mut deferred);
                current = None;
            }
            // Lending the agent inside a Match block is never read from a host's
            // own section, so a `no` there still counts: which host it covers is
            // not worked out, and it covers every host after it. Everywhere else
            // the directive is collected like any other and resolved in order.
            "forwardagent" if current.is_none() => {
                let off = matches!(value.to_ascii_lowercase().as_str(), "no" | "false");
                if off {
                    *agent_barred = true;
                }
            }
            // An Include may sit inside a Host block; the enclosing block keeps
            // collecting directives after it. The included blocks are deferred
            // until the flush point, matching the order ssh reads them in.
            "include" => {
                for pattern in split_include_patterns(value) {
                    let Some(resolved) = resolve_include(&pattern, base) else {
                        tracing::warn!(pattern, "relative Include with no home directory");
                        continue;
                    };
                    let matched = expand_include_glob(&resolved);
                    if matched.is_empty() {
                        tracing::warn!(pattern = resolved, "Include matched no files");
                    }
                    for path in matched {
                        // Canonicalise to catch cycles (symlinks, etc.).
                        let canonical = path.canonicalize().unwrap_or_else(|e| {
                            tracing::warn!(
                                path = %path.display(),
                                error = %e,
                                "canonicalize failed; symlink-cycle detection disabled for this path"
                            );
                            path.clone()
                        });
                        if !visited.insert(canonical) {
                            continue; // already visited — break cycle
                        }
                        match std::fs::read_to_string(&path) {
                            Ok(sub) => deferred.extend(collect_blocks(
                                &sub,
                                base,
                                depth + 1,
                                visited,
                                agent_barred,
                            )),
                            Err(e) => {
                                tracing::warn!(path = %path.display(), error = %e, "Include file unreadable")
                            }
                        }
                    }
                }
            }
            // Every other keyword is collected verbatim into the current block;
            // resolution decides what it means. Unknown keywords are ignored.
            _ => {
                if let Some(ref mut block) = current {
                    block
                        .directives
                        .push((keyword.to_lowercase(), value.to_string()));
                }
            }
        }
    }

    // Flush the last pending block, then anything its Include pulled in.
    flush(&mut blocks, &mut current, &mut deferred);

    blocks
}

/// Pushes the current block, then anything an earlier Include deferred behind it.
fn flush(
    blocks: &mut Vec<ConfigBlock>,
    current: &mut Option<ConfigBlock>,
    deferred: &mut Vec<ConfigBlock>,
) {
    if let Some(block) = current.take() {
        // An empty global section carries nothing; dropping it keeps the block
        // list tidy. Any other block, even patternless (all-negation), stays.
        if !(matches!(block.kind, BlockKind::Global) && block.directives.is_empty()) {
            blocks.push(block);
        }
    }
    blocks.append(deferred);
}

/// Splits a `Host` value into its patterns. A pattern starting with `!` is
/// skipped: negations are out of scope for v1 (see the module docs).
fn host_patterns(value: &str) -> Vec<String> {
    value
        .split_whitespace()
        .filter_map(|p| {
            if p.starts_with('!') {
                tracing::warn!(pattern = %p, "negated Host pattern skipped");
                None
            } else {
                Some(p.to_string())
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Phase 2: resolve hosts against the collected blocks
// ---------------------------------------------------------------------------

/// Match options for host patterns: ssh(1) matches case-insensitively, and a
/// leading `.` or `/` in an alias is literal.
const PATTERN_OPTIONS: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: false,
    require_literal_separator: false,
    require_literal_leading_dot: false,
};

/// Whether a collected block contributes to the host entry called `alias`.
fn block_applies(block: &ConfigBlock, alias: &str) -> bool {
    match &block.kind {
        BlockKind::Global => true,
        BlockKind::Host { patterns } => patterns.iter().any(|p| pattern_matches(p, alias)),
    }
}

/// One glob(7) pattern against one host alias, case-insensitively like ssh(1).
/// A malformed pattern falls back to literal equality rather than crashing.
fn pattern_matches(pattern: &str, alias: &str) -> bool {
    match glob::Pattern::new(pattern) {
        Ok(p) => p.matches_with(alias, PATTERN_OPTIONS),
        Err(_) => {
            tracing::warn!(pattern, "invalid Host pattern; matched literally");
            pattern.eq_ignore_ascii_case(alias)
        }
    }
}

/// Builds the host entries: one per concrete pattern of every `Host` block,
/// each resolved against all blocks in file order with first-obtained-wins
/// semantics (`LocalForward` accumulating across matching blocks).
fn resolve_hosts(blocks: &[ConfigBlock], agent_barred: bool) -> Vec<Host> {
    let mut hosts: Vec<Host> = Vec::new();

    for block in blocks {
        let BlockKind::Host { patterns } = &block.kind else {
            continue; // global sections and Match blocks emit no entries
        };
        for pattern in patterns {
            if pattern.contains('*') || pattern.contains('?') {
                continue; // a wildcard pattern is not an entry of its own
            }
            let mut host = Host {
                name: pattern.clone(),
                source: HostSource::SshConfig,
                ..Host::default()
            };
            // Keywords whose first value wins; `localforward` accumulates and
            // `dynamicforward` accumulate and are not tracked here.
            let mut applied: Vec<&str> = Vec::new();

            for candidate in blocks {
                if !block_applies(candidate, pattern) {
                    continue;
                }
                for (keyword, value) in &candidate.directives {
                    if keyword == "localforward" {
                        // ssh appends forwards from every matching block.
                        match parse_local_forward(value) {
                            Ok(forward) => host.local_forwards.push(forward),
                            Err(e) => tracing::warn!(
                                host = %host.name,
                                error = %e,
                                "LocalForward skipped"
                            ),
                        }
                        continue;
                    }
                    if keyword == "dynamicforward" {
                        // ssh appends dynamic forwards from every matching block.
                        match value.parse::<u16>() {
                            Ok(port) => host.dynamic_forwards.push(port),
                            Err(e) => tracing::warn!(
                                host = %host.name,
                                error = %e,
                                "DynamicForward skipped"
                            ),
                        }
                        continue;
                    }
                    if applied.contains(&keyword.as_str()) {
                        continue; // first-obtained-wins, as in ssh(1)
                    }
                    applied.push(keyword.as_str());
                    apply_directive(&mut host, keyword, value, agent_barred);
                }
            }

            // Fallback: if HostName was never set, use the alias as the address.
            if host.hostname.is_empty() {
                host.hostname = host.name.clone();
            }
            hosts.push(host);
        }
    }

    hosts
}

/// Applies one resolved directive to a host entry. First-obtained-wins is
/// handled by the caller; invalid values are skipped with a warning.
fn apply_directive(host: &mut Host, keyword: &str, value: &str, agent_barred: bool) {
    match keyword {
        "hostname" => host.hostname = value.to_string(),
        "user" => host.user = value.to_string(),
        "port" => {
            if let Ok(p) = value.parse::<u16>() {
                host.port = p;
            }
        }
        "identityfile" => host.identity_file = Some(expand_tilde(value)),
        // Issue #148: the OpenSSH certificate that authenticates with the identity
        // key. Unset, OmnySSH auto-discovers `<identity>-cert.pub` like ssh(1).
        "certificatefile" => host.certificate_file = Some(expand_tilde(value)),
        "identitiesonly" => match value.to_ascii_lowercase().as_str() {
            "yes" | "true" => host.identities_only = true,
            "no" | "false" => {}
            _ => tracing::warn!(host = %host.name, value, "IdentitiesOnly skipped"),
        },
        "proxyjump" => host.proxy_jump = Some(value.to_string()),
        // The command a terminal runs instead of the shell. The value is kept
        // verbatim — inner spaces are part of it — and `none` clears it; like
        // every other directive here, the first one obtained wins.
        "remotecommand" => host.remote_command = (value != "none").then(|| value.to_string()),
        // Whether the session gets a PTY (`ssh -t` semantics). `force` is the
        // spelling that keeps the TTY even without a command; first-wins.
        "requesttty" => match value.to_ascii_lowercase().as_str() {
            "yes" | "force" => host.force_tty = true,
            "no" => {}
            _ => tracing::warn!(host = %host.name, value, "RequestTTY skipped"),
        },
        // ForwardAgent is first-wins too: a later `yes` must not turn on what an
        // earlier `no` kept off. A `no` from a Match block (`agent_barred`) still
        // keeps the agent home even where this directive says `yes`.
        "forwardagent" => match value.to_ascii_lowercase().as_str() {
            "yes" | "true" => host.forward_agent = !agent_barred,
            "no" | "false" => host.forward_agent = false,
            _ => tracing::warn!(host = %host.name, value, "ForwardAgent skipped"),
        },
        _ => {} // Unknown directive — silently ignore.
    }
}

/// Parses a `LocalForward` value: `[bind_address:]port host:hostport`, the two
/// arguments `ssh_config(5)` takes, joined into the `ssh -L` notation.
fn parse_local_forward(value: &str) -> Result<LocalForward, String> {
    match value.split_whitespace().collect::<Vec<_>>().as_slice() {
        [listen, target] => format!("{listen}:{target}").parse(),
        _ => Err(format!(
            "expected '[bind_address:]port host:hostport', got '{value}'"
        )),
    }
}

/// Removes everything from the first `#` onwards (inline comments).
fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(pos) => &line[..pos],
        None => line,
    }
}

/// Splits `"Keyword Value"` or `"Keyword=Value"` into `("Keyword", "Value")`.
fn split_kv(line: &str) -> Option<(&str, &str)> {
    // Split on the first whitespace or '='.
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let keyword = line[..idx].trim();
    let value = line[idx + 1..].trim_start_matches('=').trim();
    if keyword.is_empty() || value.is_empty() {
        None
    } else {
        Some((keyword, value))
    }
}

/// Expands a leading `~/` to the user's home directory.
fn expand_tilde(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    if s == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.to_string_lossy().into_owned();
        }
    }
    s.to_string()
}

/// Splits an `Include` value into its pathnames.
///
/// `ssh_config(5)` allows several pathnames on one line, and a path containing
/// spaces may be double-quoted.
fn split_include_patterns(value: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    let mut current = String::new();
    let mut quoted = false;

    for c in value.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    patterns.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        patterns.push(current);
    }
    patterns
}

/// Anchors an `Include` pattern: absolute and `~/` patterns stand alone, a
/// relative one resolves against `base` — never the process working directory.
///
/// `None` when the pattern is relative and there is no base to anchor it to;
/// dropping the include is the only honest option, since resolving it would
/// silently read the process working directory.
fn resolve_include(pattern: &str, base: Option<&Path>) -> Option<String> {
    let expanded = expand_tilde(pattern);
    if Path::new(&expanded).is_absolute() {
        return Some(expanded);
    }
    // The base is a real path, not a pattern: escape it so a home directory
    // containing `[` or `*` cannot swallow the include.
    let base = glob::Pattern::escape(base?.to_str()?);
    Some(format!("{}/{}", base.trim_end_matches('/'), expanded))
}

/// Resolves an Include pattern to the files it matches, in a stable order.
///
/// Full glob(7) syntax, as `ssh_config(5)` specifies. Directories that match
/// are skipped.
fn expand_include_glob(pattern: &str) -> Vec<PathBuf> {
    match glob::glob(pattern) {
        // `glob` yields matches in sorted order, so the host list is stable.
        Ok(paths) => paths.flatten().filter(|p| p.is_file()).collect(),
        Err(e) => {
            tracing::warn!(pattern, error = %e, "invalid Include pattern");
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_input() {
        assert!(parse_ssh_config("").is_empty());
        assert!(parse_ssh_config("   \n  \n").is_empty());
    }

    #[test]
    fn test_comments_only() {
        let cfg = "# This is a comment\n# Another comment\n";
        assert!(parse_ssh_config(cfg).is_empty());
    }

    #[test]
    fn test_minimal_config() {
        let cfg = "\
Host myserver
    HostName 192.168.1.100
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "myserver");
        assert_eq!(hosts[0].hostname, "192.168.1.100");
        // default_user() falls back to $USER / $LOGNAME / "root"
        let expected_user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| String::from("root"));
        assert_eq!(hosts[0].user, expected_user);
        assert_eq!(hosts[0].port, 22); // default
    }

    #[test]
    fn test_hostname_fallback_to_name() {
        // If HostName is omitted, hostname should equal the alias.
        let cfg = "\
Host myalias
    User admin
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].hostname, "myalias");
    }

    #[test]
    fn test_full_config_all_fields() {
        let cfg = "\
Host web-prod-1
    HostName 192.168.1.10
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_ed25519
    ProxyJump bastion
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        let h = &hosts[0];
        assert_eq!(h.name, "web-prod-1");
        assert_eq!(h.hostname, "192.168.1.10");
        assert_eq!(h.user, "deploy");
        assert_eq!(h.port, 2222);
        assert!(h
            .identity_file
            .as_deref()
            .unwrap_or("")
            .contains("id_ed25519"));
        assert_eq!(h.proxy_jump.as_deref(), Some("bastion"));
    }

    /// Issue #148: `CertificateFile` parses like `IdentityFile` — first-wins, and
    /// the path is tilde-expanded just like every other file keyword.
    #[test]
    fn test_certificate_file_keyword_with_tilde_expansion() {
        let cfg = "\
Host certbox
    HostName 10.0.0.9
    User deploy
    IdentityFile ~/.ssh/id_ed25519
    CertificateFile /etc/ssh/users/alice-cert.pub
    CertificateFile /ignored/second-cert.pub
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        let h = &hosts[0];
        // First-obtained-wins, as with every directive here.
        assert_eq!(
            h.certificate_file.as_deref(),
            Some("/etc/ssh/users/alice-cert.pub")
        );
        // The tilde form never reaches the host unexpanded.
        let identity = h.identity_file.clone().expect("identity file parsed");
        assert!(
            !identity.starts_with('~'),
            "tilde left unexpanded: {identity}"
        );
        // Compare as path components: the separator is `\` on Windows, so a
        // string suffix like "/.ssh/…" would spuriously fail there.
        assert!(
            std::path::Path::new(&identity).ends_with(".ssh/id_ed25519"),
            "{identity}"
        );
    }

    #[test]
    fn test_multiple_hosts() {
        let cfg = "\
Host web
    HostName 10.0.0.1
    User ubuntu

Host db
    HostName 10.0.0.2
    User postgres
    Port 5432
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].name, "web");
        assert_eq!(hosts[1].name, "db");
        assert_eq!(hosts[1].port, 5432);
    }

    #[test]
    fn test_wildcard_host_applies_to_concrete_host() {
        let cfg = "\
Host *
    User ubuntu
    ServerAliveInterval 60

Host realhost
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        // Only the concrete host is an entry; the wildcard contributes to it.
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "realhost");
        assert_eq!(hosts[0].user, "ubuntu");
    }

    #[test]
    fn test_wildcard_before_concrete_wins_after_loses() {
        // First-obtained-wins, exactly like ssh(1): a `Host *` block ahead of
        // the concrete host shadows its User; one behind it does not.
        let wins = "\
Host *
    User star
Host web
    User webuser
";
        let hosts = parse_ssh_config(wins);
        assert_eq!(hosts[0].user, "star", "wildcard ahead should win");

        let loses = "\
Host web
    User webuser
Host *
    User star
";
        let hosts = parse_ssh_config(loses);
        assert_eq!(hosts[0].user, "webuser", "wildcard behind should lose");
    }

    #[test]
    fn test_wildcard_pattern_matching_is_selective_and_case_insensitive() {
        let cfg = "\
Host *.internal
    User internal-user

Host web
    HostName 10.0.0.1

Host DB.INTERNAL
    HostName 10.0.0.2
";
        let hosts = parse_ssh_config(cfg);
        let web = hosts.iter().find(|h| h.name == "web").unwrap();
        let db = hosts.iter().find(|h| h.name == "DB.INTERNAL").unwrap();
        assert_ne!(web.user, "internal-user", "pattern does not match 'web'");
        assert_eq!(db.user, "internal-user", "matching is case-insensitive");
    }

    #[test]
    fn test_multi_pattern_host_block() {
        let cfg = "\
Host a b c
    User multi
";
        let hosts = parse_ssh_config(cfg);
        let names: Vec<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert!(hosts.iter().all(|h| h.user == "multi"));
    }

    #[test]
    fn test_global_section_applies_to_every_host() {
        let cfg = "\
User globaluser
Port 2200

Host one
    HostName 10.0.0.1

Host two
    HostName 10.0.0.2
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 2);
        assert!(hosts.iter().all(|h| h.user == "globaluser"));
        assert!(hosts.iter().all(|h| h.port == 2200));
    }

    #[test]
    fn test_negated_pattern_skipped_not_crashing() {
        // `!negation` is out of scope: the pattern is dropped, so a block made
        // only of negations matches nothing and emits no entry.
        let cfg = "\
Host !secret
    User nope

Host web
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "web");
        assert_ne!(hosts[0].user, "nope");

        // A mixed line keeps its usable patterns.
        let cfg = "Host web !ftp\n    User mixed\n";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].user, "mixed");
    }

    #[test]
    fn test_proxy_jump() {
        let cfg = "\
Host bastion
    HostName jump.example.com
    User ops

Host internal
    HostName 192.168.100.50
    User admin
    ProxyJump bastion
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 2);
        let internal = hosts.iter().find(|h| h.name == "internal").unwrap();
        assert_eq!(internal.proxy_jump.as_deref(), Some("bastion"));
    }

    #[test]
    fn test_nonstandard_port() {
        let cfg = "Host custom\n    HostName 1.2.3.4\n    Port 22022\n";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].port, 22022);
    }

    #[test]
    fn test_case_insensitive_keywords() {
        // OpenSSH config is case-insensitive for keywords.
        let cfg = "\
host server1
    hostname 10.0.0.1
    user admin
    port 2222
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].hostname, "10.0.0.1");
        assert_eq!(hosts[0].user, "admin");
        assert_eq!(hosts[0].port, 2222);
    }

    #[test]
    fn test_inline_comment() {
        let cfg = "Host srv # this is a comment\n    HostName 1.2.3.4\n";
        let hosts = parse_ssh_config(cfg);
        // "srv # this is a comment" — name should be trimmed
        // Note: our strip_comment removes '#' and after, so name = "srv"
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "srv");
    }

    #[test]
    fn test_source_is_ssh_config() {
        let cfg = "Host test\n    HostName 1.2.3.4\n";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].source, crate::ssh::client::HostSource::SshConfig);
    }

    #[test]
    fn test_local_forwards() {
        let cfg = "\
Host nas
    HostName 10.0.0.5
    LocalForward 9443 127.0.0.1:9443
    LocalForward localhost:5432 db.internal:5432
    LocalForward [::1]:8080 [fe80::1]:80
";
        let hosts = parse_ssh_config(cfg);
        let specs: Vec<String> = hosts[0]
            .local_forwards
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            specs,
            [
                "9443:127.0.0.1:9443",
                "localhost:5432:db.internal:5432",
                "[::1]:8080:[fe80::1]:80",
            ]
        );
    }

    #[test]
    fn test_unusable_local_forward_skipped() {
        // A Unix-socket forward, a missing target and a bad port are dropped
        // one by one; the host and its good forward survive.
        let cfg = "\
Host nas
    LocalForward /tmp/local.sock /run/remote.sock
    LocalForward 9443
    LocalForward 99999 localhost:80
    LocalForward 3000 localhost:3000
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].local_forwards.len(), 1);
        assert_eq!(
            hosts[0].local_forwards[0].to_string(),
            "3000:localhost:3000"
        );
    }

    #[test]
    fn test_match_block_not_attached_to_previous_host() {
        let cfg = "\
Host web
    HostName 10.0.0.1

Match host db*
    User postgres
    LocalForward 0.0.0.0:3306 db:3306

Host api
    HostName 10.0.0.2
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 2);
        assert!(hosts[0].local_forwards.is_empty());
        assert_ne!(hosts[0].user, "postgres");
        assert_eq!(hosts[1].name, "api");
        assert_eq!(hosts[1].hostname, "10.0.0.2");
    }

    #[test]
    fn test_wildcard_local_forward_applies() {
        let cfg = "\
Host *
    LocalForward 8080 localhost:80

Host web
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].local_forwards.len(), 1);
        assert_eq!(hosts[0].local_forwards[0].to_string(), "8080:localhost:80");
    }

    #[test]
    fn test_local_forward_accumulates_across_matching_blocks() {
        // ssh appends forwards from every matching block; neither one wins.
        let cfg = "\
Host *
    LocalForward 8080 localhost:80

Host web
    HostName 10.0.0.1
    LocalForward 9090 localhost:90
";
        let hosts = parse_ssh_config(cfg);
        let specs: Vec<String> = hosts[0]
            .local_forwards
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(specs, ["8080:localhost:80", "9090:localhost:90"]);
    }

    #[test]
    fn test_dynamic_forwards() {
        let cfg = "\
Host socks
    HostName 10.0.0.9
    DynamicForward 1080
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].dynamic_forwards, [1080]);
    }

    #[test]
    fn test_dynamic_forward_accumulates_across_matching_blocks() {
        // ssh appends dynamic forwards from every matching block; neither wins.
        let cfg = "\
Host *
    DynamicForward 1080

Host socks
    HostName 10.0.0.9
    DynamicForward 1081
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].dynamic_forwards, [1080, 1081]);
    }

    #[test]
    fn test_unusable_dynamic_forward_skipped() {
        // A bad port is dropped with a warning; the host and its good ports survive.
        let cfg = "\
Host socks
    DynamicForward not-a-port
    DynamicForward 70000
    DynamicForward 1080
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].dynamic_forwards, [1080]);
    }

    #[test]
    fn test_forward_agent() {
        let cfg = "\
Host bastion
    ForwardAgent yes
Host lab
    ForwardAgent True
Host web
    ForwardAgent no
Host plain
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        let forwarding: Vec<bool> = hosts.iter().map(|h| h.forward_agent).collect();
        assert_eq!(forwarding, [true, true, false, false]);
    }

    #[test]
    fn test_forward_agent_first_value_wins() {
        let cfg = "\
Host web
    ForwardAgent no
    ForwardAgent yes
Host db
    ForwardAgent yes
";
        let hosts = parse_ssh_config(cfg);
        assert!(
            !hosts[0].forward_agent,
            "a later yes overrode an earlier no"
        );
        assert!(hosts[1].forward_agent, "the next block starts afresh");
    }

    #[test]
    fn test_identities_only_first_value_wins() {
        let cfg = "\
Host app01
    IdentityFile ~/.ssh/app01-admin.pub
    IdentitiesOnly yes
    IdentitiesOnly no
Host db
    IdentitiesOnly no
    IdentitiesOnly yes
Host *
    IdentitiesOnly yes
Host web
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        let only: Vec<bool> = hosts.iter().map(|h| h.identities_only).collect();
        // app01 and db take their own first value; the `Host *` block ahead of
        // `web` now applies like it does in ssh(1), so web gets `yes` too.
        assert_eq!(only, [true, false, true]);
    }

    #[test]
    fn test_forward_agent_to_another_socket_skipped() {
        // A path or `$VAR` names a different agent; lending the default one
        // instead would hand out keys the config never meant to.
        let cfg = "\
Host a
    ForwardAgent /run/user/1000/other.sock
Host b
    ForwardAgent $OTHER_SOCK
";
        let hosts = parse_ssh_config(cfg);
        assert!(hosts.iter().all(|h| !h.forward_agent));
    }

    #[test]
    fn test_wildcard_forward_agent_applies() {
        let cfg = "\
Host *
    ForwardAgent yes

Host web
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        assert!(hosts[0].forward_agent, "the wildcard block now applies");
    }

    #[test]
    fn test_an_earlier_general_no_keeps_the_agent_home() {
        // ssh(1) takes the first value that applies, so a `no` in the global
        // section, a matching wildcard block or a Match block ahead of a host
        // wins over the host's own `yes`. (A non-matching wildcard pattern no
        // longer does — see test_wildcard_pattern_matching_is_selective….)
        for general in [
            "ForwardAgent no\n",
            "Host *\n    ForwardAgent no\n",
            "Match all\n    ForwardAgent no\n",
        ] {
            let cfg = format!("{general}Host web\n    ForwardAgent yes\n");
            let hosts = parse_ssh_config(&cfg);
            assert!(!hosts[0].forward_agent, "{general:?} did not win");
        }
    }

    #[test]
    fn test_a_later_general_no_leaves_an_earlier_yes() {
        let cfg = "\
Host web
    ForwardAgent yes

Host *
    ForwardAgent no
";
        let hosts = parse_ssh_config(cfg);
        assert!(hosts[0].forward_agent);
    }

    #[test]
    fn test_equals_separator() {
        // Some configs use '=' instead of space.
        let cfg = "Host=myhost\n    HostName=10.0.0.1\n    User=admin\n";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].hostname, "10.0.0.1");
        assert_eq!(hosts[0].user, "admin");
    }

    #[test]
    fn test_request_tty() {
        let cfg = "\
Host kiosk
    RequestTTY yes
Host forced
    RequestTty force
Host plain
    RequestTTY no
Host silent
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        let forced: Vec<bool> = hosts.iter().map(|h| h.force_tty).collect();
        assert_eq!(forced, [true, true, false, false]);
    }

    #[test]
    fn test_request_tty_first_value_wins() {
        let cfg = "\
Host a
    RequestTTY yes
    RequestTTY no
Host b
    RequestTTY no
    RequestTTY yes
";
        let hosts = parse_ssh_config(cfg);
        assert!(hosts[0].force_tty, "a later 'no' overrode an earlier 'yes'");
        assert!(!hosts[1].force_tty, "the next block starts afresh");
    }

    #[test]
    fn test_request_tty_unknown_value_left_off() {
        let cfg = "Host a\n    RequestTTY perhaps\n";
        let hosts = parse_ssh_config(cfg);
        assert!(!hosts[0].force_tty);
    }

    #[test]
    fn test_remote_command_kept_verbatim() {
        // Inner spaces belong to the command; only the surrounding whitespace the
        // line splitter trims is dropped.
        let cfg = "\
Host kiosk
    RemoteCommand /bin/sh -l
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].remote_command.as_deref(), Some("/bin/sh -l"));
    }

    #[test]
    fn test_remote_command_none_clears() {
        let cfg = "Host a\n    RemoteCommand none\n";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].remote_command, None);
    }

    #[test]
    fn test_remote_command_first_value_wins() {
        // ssh(1) takes the first value: a later command must not replace `none`,
        // and each block starts afresh.
        let cfg = "\
Host a
    RemoteCommand none
    RemoteCommand top
Host b
    RemoteCommand htop
    RemoteCommand top
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(
            hosts[0].remote_command, None,
            "a later command overrode 'none'"
        );
        assert_eq!(hosts[1].remote_command.as_deref(), Some("htop"));
    }

    #[test]
    fn test_remote_command_and_tty_apply_from_wildcard_block() {
        // Issue #98 / #163 tie-in: a `Host *` block ahead of the concrete host
        // now supplies RemoteCommand and RequestTTY like ssh(1) does.
        let cfg = "\
Host *
    RemoteCommand top
    RequestTTY yes

Host web
    HostName 10.0.0.1
";
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts[0].remote_command.as_deref(), Some("top"));
        assert!(hosts[0].force_tty);
    }
}
