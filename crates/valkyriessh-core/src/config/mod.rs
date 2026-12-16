//! Application configuration modules.
//!
//! - [`app_config`]  — main `~/.config/valkyriessh/config.toml`
//! - [`ssh_config`]  — parser for `~/.ssh/config`
//! - [`snippets`]    — `~/.config/valkyriessh/snippets.toml`
//!
//! Top-level functions in this module handle loading and persisting the
//! host list (`hosts.toml`).

pub mod app_config;
/// PuTTY saved-session registry exports (`*.reg`, issue #88): parse the
/// `Sessions` keys into plain entries the host list can adopt.
pub mod putty;
pub mod snippets;
pub mod ssh_config;
/// Encrypted password vault (issues #100/#149): argon2id + AES-256-GCM blob,
/// behind the [`vault::SecretStore`] trait so a keyring backend can slot in later.
pub mod vault;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::ssh::client::{Host, HostSource};
use crate::utils::platform;

/// In-process mutex serializing read-modify-write config transactions
/// (issue #38). Held for the whole disk-read → mutate → write cycle so two
/// transactions in one process cannot interleave a stale read with a write.
static CONFIG_TX_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

/// Acquires the in-process config transaction lock.
///
/// A poisoned lock (a mutator panicked earlier) is recovered via `into_inner`
/// so one bad transaction cannot wedge every later save.
pub(crate) fn config_transaction_lock() -> std::sync::MutexGuard<'static, ()> {
    CONFIG_TX_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Cross-process exclusive lock on a sibling `<config>.lock` file, held for the
/// duration of a read-modify-write transaction (issue #38).
///
/// Unix: `flock(2)` with `LOCK_EX`; `libc` is already a dependency, so no new
/// crates are pulled in. Windows has no `flock(2)` — the guard is a no-op
/// there and concurrent *processes* fall back to unique temp names plus the
/// atomic rename (which prevents corruption but not last-writer-wins races on
/// the read-modify-write itself); the issue scopes this "where supported".
#[cfg(unix)]
pub(crate) struct ConfigFileLock {
    file: std::fs::File,
}

#[cfg(unix)]
impl ConfigFileLock {
    pub(crate) fn acquire(config_path: &std::path::Path) -> anyhow::Result<Self> {
        use std::os::unix::io::AsRawFd;

        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create directory {}", parent.display()))?;
        }

        let lock_path = config_path.with_extension("lock");
        // The lock file carries no payload — its existence is the coordination
        // point — so truncation semantics are irrelevant here.
        #[allow(clippy::suspicious_open_options)]
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .open(&lock_path)
            .with_context(|| format!("Failed to create config lock {}", lock_path.display()))?;

        // SAFETY: `file` owns the fd for as long as the borrow lives.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("Failed to lock config file {}", lock_path.display()));
        }
        Ok(Self { file })
    }
}

#[cfg(unix)]
impl Drop for ConfigFileLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // Best-effort explicit unlock; dropping the fd releases it regardless.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// No-op stand-in on Windows: uniqueness of temp names plus the atomic rename
/// keep concurrent writers from corrupting each other's output, but there is
/// no `flock(2)` equivalent used here (see [`ConfigFileLock`] docs above).
#[cfg(not(unix))]
pub(crate) struct ConfigFileLock;

#[cfg(not(unix))]
impl ConfigFileLock {
    pub(crate) fn acquire(_config_path: &std::path::Path) -> anyhow::Result<Self> {
        Ok(Self)
    }
}

// ---------------------------------------------------------------------------
// hosts.toml I/O
// ---------------------------------------------------------------------------

/// TOML container for the hosts list.
#[derive(Debug, Default, Serialize, Deserialize)]
struct HostsFile {
    #[serde(default)]
    hosts: Vec<Host>,
}

/// Loads manually-added hosts from `~/.config/valkyriessh/hosts.toml`.
///
/// Returns an empty `Vec` if the file does not exist yet.
///
/// # Errors
/// Returns an error if the file exists but cannot be read or parsed.
pub fn load_hosts() -> anyhow::Result<Vec<Host>> {
    let path = platform::hosts_config_path().context("Cannot determine hosts config path")?;

    if !path.exists() {
        return Ok(Vec::new());
    }

    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;

    let file: HostsFile =
        toml::from_str(&content).with_context(|| format!("Failed to parse {}", path.display()))?;

    Ok(file.hosts)
}

/// Persists the manually-added hosts (source == `Manual`) to
/// `~/.config/valkyriessh/hosts.toml`.
///
/// SSH-config-derived hosts are intentionally **not** written — they are
/// re-imported from `~/.ssh/config` on every startup.
///
/// # Errors
/// Returns an error if the directory cannot be created or the file cannot
/// be written.
pub fn save_hosts(hosts: &[Host]) -> anyhow::Result<()> {
    let dir = platform::app_config_dir().context("Cannot determine app config directory")?;
    let path = dir.join("hosts.toml");

    let manual: Vec<Host> = hosts
        .iter()
        .filter(|h| h.source == HostSource::Manual)
        .cloned()
        .collect();

    let file = HostsFile { hosts: manual };
    let content = toml::to_string_pretty(&file).context("Failed to serialise hosts")?;

    write_private_file(&path, content.as_bytes())
}

/// Save hosts with their passwords routed into `store` instead of the TOML.
///
/// `Host::password` is `skip_serializing`, so this is the *only* way to persist
/// a password across sessions: it lands in the vault (issue #100) while
/// `hosts.toml` keeps the host list without secrets.
pub fn save_hosts_with_vault(
    hosts: &[Host],
    store: &mut dyn vault::SecretStore,
) -> anyhow::Result<()> {
    for host in hosts {
        if let Some(password) = &host.password {
            store.store(&host.name, password)?;
        }
    }
    save_hosts(hosts)
}

/// Load hosts and re-hydrate secrets from `store` (vault entries win over any
/// legacy plaintext that is still on disk).
pub fn load_hosts_with_vault(store: &dyn vault::SecretStore) -> anyhow::Result<Vec<Host>> {
    let mut hosts = load_hosts()?;
    for host in hosts.iter_mut() {
        if let Some(secret) = store.lookup(&host.name)? {
            host.password = Some(secret);
        }
    }
    Ok(hosts)
}

/// First-run migration: move every plaintext password out of the in-memory host
/// list into `store` and rewrite `hosts.toml` secret-free. Returns how many
/// passwords were migrated (hosts without a password are left alone). Callers
/// use this to detect the first run after the vault feature shipped.
pub fn migrate_hosts_to_vault(
    hosts: &[Host],
    store: &mut dyn vault::SecretStore,
) -> anyhow::Result<usize> {
    let mut migrated = 0;
    for host in hosts {
        if let Some(password) = &host.password {
            store.store(&host.name, password)?;
            migrated += 1;
        }
    }
    if migrated > 0 {
        // Rewrite the file so the plaintext bytes never persist (they are still
        // in memory on `hosts`, but `save_hosts` skips them via serde).
        save_hosts(hosts)?;
    }
    Ok(migrated)
}

/// Writes `content` atomically to `path` with owner-only permissions from the
/// moment the temporary file is created, avoiding any window where sensitive
/// config files (`hosts.toml`, `config.toml`, `snippets.toml`) are readable by
/// other local users.
///
/// Issue #38: every writer gets its own uniquely-named temp file (pid + epoch
/// nanos + sequence counter, the same scheme as the GUI's external-edit temp)
/// opened with `create_new`, so concurrent writers to the same path can no
/// longer share and truncate one temp; a name collision retries once with a
/// fresh name instead. The write → fsync → atomic rename contract is unchanged.
///
/// Also used by the AI API-key store (#149): the optional endpoint key lives in its
/// own owner-only file outside `config.toml`, so it never rides along with the config.
pub fn write_private_file(path: &std::path::Path, content: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder
                .create(parent)
                .with_context(|| format!("Failed to create directory {}", parent.display()))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create directory {}", parent.display()))?;
        }
    }

    static TMP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    // Two attempts: the second only runs if `create_new` collided (nanos +
    // counter make that vanishingly rare, but the retry keeps it harmless).
    for attempt in 0..=1u32 {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path =
            path.with_extension(format!("toml.tmp.{}.{}-{}", stamp, std::process::id(), seq));

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }

        let mut file = match opts.open(&tmp_path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt == 0 => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("Failed to create {}", tmp_path.display()));
            }
        };

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }

        if let Err(e) = file.write_all(content).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e).with_context(|| format!("Failed to write {}", tmp_path.display()));
        }
        drop(file);

        if let Err(e) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e).with_context(|| {
                format!(
                    "Failed to rename {} to {}",
                    tmp_path.display(),
                    path.display()
                )
            });
        }

        return Ok(());
    }

    unreachable!("the create_new retry loop always returns")
}

/// Loads all hosts: manually-added (`hosts.toml`) merged with hosts
/// imported from `~/.ssh/config`.
///
/// Manual entries take priority over SSH-config entries with the same name.
/// SSH-config entries are appended after all manual ones.
///
/// # Errors
/// Returns an error if `hosts.toml` exists but is unreadable/malformed.
/// A missing or unreadable `~/.ssh/config` is silently ignored.
pub fn load_all_hosts() -> anyhow::Result<Vec<Host>> {
    // 1. Manual hosts (from hosts.toml).
    let manual = load_hosts()?;

    // 2. Hosts from ~/.ssh/config.
    let mut ssh_hosts: Vec<Host> = Vec::new();
    if let Some(ssh_path) = platform::ssh_config_path() {
        if ssh_path.exists() {
            match ssh_config::load_from_file(&ssh_path) {
                Ok(h) => ssh_hosts = h,
                Err(e) => tracing::warn!("SSH config parse error: {}", e),
            }
        }
    }

    // 3. Merge: manual names take priority.
    Ok(merge_hosts(manual, ssh_hosts))
}

/// Merges manually-added hosts with hosts imported from `~/.ssh/config`.
///
/// Manual entries come first and take priority: an SSH-config host is dropped
/// when a manual host already uses its name, or when a manual host records it
/// as a renamed original (via `original_ssh_host`). Such a copy still takes
/// `IdentitiesOnly` from the entry it stands in for: neither editor has a field
/// for it, so a snapshot would be frozen for good.
pub(crate) fn merge_hosts(manual: Vec<Host>, ssh_hosts: Vec<Host>) -> Vec<Host> {
    let manual_names: std::collections::HashSet<String> =
        manual.iter().map(|h| h.name.clone()).collect();

    // Original SSH-config names of hosts that have since been renamed.
    let renamed_ssh_hosts: std::collections::HashSet<String> = manual
        .iter()
        .filter_map(|h| h.original_ssh_host.clone())
        .collect();

    let mut all = manual;
    for copy in &mut all {
        let source = copy.original_ssh_host.as_deref().unwrap_or(&copy.name);
        if let Some(import) = ssh_hosts.iter().find(|h| h.name == source) {
            copy.identities_only = import.identities_only;
        }
    }
    for h in ssh_hosts {
        if !manual_names.contains(&h.name) && !renamed_ssh_hosts.contains(&h.name) {
            all.push(h);
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str, source: HostSource) -> Host {
        Host {
            name: name.to_string(),
            source,
            ..Host::default()
        }
    }

    /// A manual host renamed from an SSH-config entry named `original`.
    fn renamed(name: &str, original: &str) -> Host {
        Host {
            name: name.to_string(),
            source: HostSource::Manual,
            original_ssh_host: Some(original.to_string()),
            ..Host::default()
        }
    }

    fn names(hosts: &[Host]) -> Vec<&str> {
        hosts.iter().map(|h| h.name.as_str()).collect()
    }

    // --- merge_hosts (P0.3) -----------------------------------------------

    #[test]
    fn merge_empty_both() {
        assert!(merge_hosts(vec![], vec![]).is_empty());
    }

    #[test]
    fn merge_manual_only() {
        let out = merge_hosts(vec![host("a", HostSource::Manual)], vec![]);
        assert_eq!(names(&out), ["a"]);
    }

    #[test]
    fn merge_ssh_only() {
        let out = merge_hosts(vec![], vec![host("a", HostSource::SshConfig)]);
        assert_eq!(names(&out), ["a"]);
    }

    #[test]
    fn merge_manual_listed_before_ssh() {
        let out = merge_hosts(
            vec![host("m", HostSource::Manual)],
            vec![host("s", HostSource::SshConfig)],
        );
        assert_eq!(names(&out), ["m", "s"]);
    }

    #[test]
    fn merge_name_collision_manual_wins() {
        let out = merge_hosts(
            vec![host("web", HostSource::Manual)],
            vec![host("web", HostSource::SshConfig)],
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source, HostSource::Manual);
    }

    #[test]
    fn merge_renamed_ssh_host_excluded() {
        let out = merge_hosts(
            vec![renamed("new", "old")],
            vec![host("old", HostSource::SshConfig)],
        );
        assert_eq!(names(&out), ["new"]);
    }

    #[test]
    fn merge_renamed_and_collision_combined() {
        // Manual "a" was renamed from ssh "b"; ssh has both "a" and "b".
        let out = merge_hosts(
            vec![renamed("a", "b")],
            vec![
                host("a", HostSource::SshConfig),
                host("b", HostSource::SshConfig),
            ],
        );
        assert_eq!(names(&out), ["a"]);
    }

    #[test]
    fn a_copy_follows_identities_only_in_the_ssh_config() {
        let mut only = host("app01", HostSource::SshConfig);
        only.identities_only = true;
        let mut pinned = renamed("renamed", "db");
        pinned.identities_only = true;
        let out = merge_hosts(
            vec![host("app01", HostSource::Manual), pinned],
            vec![only, host("db", HostSource::SshConfig)],
        );
        assert!(out[0].identities_only, "the line added to ~/.ssh/config");
        assert!(
            !out[1].identities_only,
            "the line removed from ~/.ssh/config"
        );
    }

    #[test]
    fn merge_multiple_ssh_distinct_names_kept() {
        let out = merge_hosts(
            vec![],
            vec![
                host("a", HostSource::SshConfig),
                host("b", HostSource::SshConfig),
                host("c", HostSource::SshConfig),
            ],
        );
        assert_eq!(names(&out), ["a", "b", "c"]);
    }

    #[test]
    fn merge_rename_keeps_unrelated_ssh_host() {
        let out = merge_hosts(
            vec![renamed("a", "b")],
            vec![
                host("b", HostSource::SshConfig),
                host("c", HostSource::SshConfig),
            ],
        );
        assert_eq!(names(&out), ["a", "c"]);
    }

    // --- HostsFile serialization (P0.4) -----------------------------------

    #[test]
    fn hostsfile_roundtrip_preserves_fields() {
        let mut h = host("web", HostSource::Manual);
        h.hostname = "10.0.0.1".to_string();
        h.user = "deploy".to_string();
        h.port = 2222;
        h.tags = vec!["prod".to_string()];
        let toml_str = toml::to_string_pretty(&HostsFile { hosts: vec![h] }).unwrap();
        let parsed: HostsFile = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.hosts.len(), 1);
        let g = &parsed.hosts[0];
        assert_eq!(g.name, "web");
        assert_eq!(g.hostname, "10.0.0.1");
        assert_eq!(g.user, "deploy");
        assert_eq!(g.port, 2222);
        assert_eq!(g.tags, vec!["prod"]);
    }

    #[test]
    fn hostsfile_save_filter_keeps_only_manual() {
        // Replicates the `source == Manual` filter applied by save_hosts.
        let hosts = [
            host("m", HostSource::Manual),
            host("s", HostSource::SshConfig),
        ];
        let manual: Vec<Host> = hosts
            .iter()
            .filter(|h| h.source == HostSource::Manual)
            .cloned()
            .collect();
        assert_eq!(names(&manual), ["m"]);
    }

    #[test]
    fn hostsfile_empty_input_parses_to_empty() {
        let parsed: HostsFile = toml::from_str("").unwrap();
        assert!(parsed.hosts.is_empty());
    }

    #[test]
    fn hostsfile_omits_none_optional_fields() {
        let toml_str = toml::to_string_pretty(&HostsFile {
            hosts: vec![host("a", HostSource::Manual)],
        })
        .unwrap();
        assert!(!toml_str.contains("identity_file"));
        assert!(!toml_str.contains("password"));
    }

    #[test]
    fn hostsfile_never_serializes_password() {
        // Issue #100: secrets live in the vault, never in `hosts.toml`.
        let mut h = host("a", HostSource::Manual);
        h.password = Some("secret".to_string());
        let toml_str = toml::to_string_pretty(&HostsFile { hosts: vec![h] }).unwrap();
        assert!(!toml_str.contains("secret"));

        // Legacy files that still carry a plaintext password keep parsing, so
        // the first-run migration (`migrate_hosts_to_vault`) can scrub them.
        let legacy = "\
[[hosts]]\nname = \"a\"\nhostname = \"h\"\nuser = \"u\"\nport = 22\npassword = \"secret\"\n";
        let parsed: HostsFile = toml::from_str(legacy).unwrap();
        assert_eq!(parsed.hosts[0].password.as_deref(), Some("secret"));
    }

    // --- concurrent private writes (issue #38) -----------------------------

    /// Two threads racing `write_private_file` at the same path must each get
    /// their own temp (unique name + `create_new`); the published file is one
    /// writer's content intact — never an interleaving of both — and no temp
    /// leaks into the directory. Under the old shared `{file}.toml.tmp.{pid}`
    /// temp with create+truncate this could publish mixed/truncated bytes.
    #[test]
    fn concurrent_writers_publish_one_intact_payload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        // Payloads sized so a write spans beyond any single buffer flush.
        let payload_a: String =
            "[ui]\ntheme = \"a\"\nnote = \"".to_string() + &"x".repeat(4096) + "\"\n";
        let payload_b: String = "[update]\ncheck_on_startup = false\nnote = \"".to_string()
            + &"y".repeat(4096)
            + "\"\n";

        for _ in 0..25 {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

            let b1 = std::sync::Arc::clone(&barrier);
            let p1 = path.clone();
            let a1 = payload_a.clone();
            let h1 = std::thread::spawn(move || {
                b1.wait();
                write_private_file(&p1, a1.as_bytes())
            });

            let b2 = std::sync::Arc::clone(&barrier);
            let p2 = path.clone();
            let a2 = payload_b.clone();
            let h2 = std::thread::spawn(move || {
                b2.wait();
                write_private_file(&p2, a2.as_bytes())
            });

            h1.join().unwrap().expect("writer A failed");
            h2.join().unwrap().expect("writer B failed");

            let content = std::fs::read_to_string(&path).unwrap();
            assert!(
                content == payload_a || content == payload_b,
                "published file must be one writer's intact payload, got {} bytes",
                content.len()
            );
            toml::from_str::<toml::Value>(&content)
                .unwrap_or_else(|e| panic!("final file must parse as TOML: {e}"));

            // Exactly the published file remains — no leaked temps.
            let entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            assert_eq!(entries, vec![path.clone()]);
        }
    }

    /// A failed write removes its temp file. The rename target is made an
    /// existing directory so `rename` fails deterministically after the temp
    /// was fully written — exercising the post-write cleanup path (gated to
    /// unix where that contract is well defined; Windows CI skips it).
    #[cfg(unix)]
    #[test]
    fn failed_write_cleans_up_its_temp() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("config.toml");
        std::fs::create_dir(&blocker).unwrap();

        write_private_file(&blocker, b"payload").expect_err("rename onto a directory must fail");

        let entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            entries,
            vec![blocker],
            "the failed write must leave no temp behind"
        );
    }
}
