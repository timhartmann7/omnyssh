//! User-facing cloud configuration sync orchestration (issue #66, phase 3).
//!
//! The [`crate::sync`] module is the engine: crypto envelopes, backends, the
//! manifest, and atomic primitives. This module is the *user surface* on top of
//! it — what may leave the machine, what an import would change locally, and
//! how the per-session sync key is handled. Three invariants hold everywhere
//! here (design doc §1/§2):
//!
//! 1. **Allowlist only.** Exactly three entry ids exist — `hosts`, `settings`
//!    (a selected UI/confirmations subset), and `vault-refs` (host *names* that
//!    have a stored secret). Anything else is rejected. No payload builder here
//!    ever emits passwords, private-key material, tokens, or session data; the
//!    export tests prove host secrets never leave.
//! 2. **The sync key is per-session and in-memory only.** It is a `&str`
//!    parameter of push/pull calls — never stored, never persisted, never part
//!    of any struct that outlives the call. Failures surface as a clear
//!    "wrong sync key or corrupted data" error ([`decrypt_payload`]).
//! 3. **Preview before overwrite.** [`plan_import`] describes every local
//!    change (create/overwrite/delete/conflict) *before* anything is written;
//!    [`apply_import`] refuses to clobber drifted local state unless the caller
//!    explicitly confirmed the previewed conflicts. Local writes go through the
//!    atomic temp+rename primitives from PR #90, and deletions propagate via
//!    the phase-3 tombstones ([`crate::sync::ManifestEntry::deleted`]).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};

use crate::config::app_config::{persist_config_at, ConfirmationsConfig, UiConfig};
use crate::config::vault::SecretStore;
use crate::ssh::client::{Host, HostSource};
use crate::sync::{atomic_write_file, decrypt_blob, Manifest, SyncEngine};

/// The complete set of entry ids that may ever sync (design doc §1). Any id
/// outside this list is rejected by [`push_allowlisted`] and ignored on import.
pub const ENTRY_HOSTS: &str = "hosts";
pub const ENTRY_SETTINGS: &str = "settings";
pub const ENTRY_VAULT_REFS: &str = "vault-refs";

/// Every allowlisted entry id, in a stable order.
pub fn allowed_entry_ids() -> &'static [&'static str] {
    &[ENTRY_HOSTS, ENTRY_SETTINGS, ENTRY_VAULT_REFS]
}

// ---------------------------------------------------------------------------
// Payload builders — the allowlist filter (invariant 1)
// ---------------------------------------------------------------------------

/// The settings subset that may sync: UI preferences and confirmation prompts.
/// Deliberately a *selected* subset (design doc §1), never the whole config —
/// `[cloud-sync]` itself, security opt-ins, and anything secret-bearing stay
/// local.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncedSettings {
    pub ui: UiConfig,
    pub confirmations: ConfirmationsConfig,
}

impl SyncedSettings {
    /// Extract the syncable subset from a full config.
    pub fn from_config(config: &crate::config::app_config::AppConfig) -> Self {
        Self {
            ui: config.ui.clone(),
            confirmations: config.confirmations.clone(),
        }
    }
}

/// TOML container mirroring `hosts.toml`'s on-disk shape.
#[derive(Debug, Default, Serialize, Deserialize)]
struct HostsExport {
    #[serde(default)]
    hosts: Vec<Host>,
}

/// Serialise the host list for export.
///
/// Defence in depth: [`Host::password`] is already `skip_serializing`, but the
/// password field is *cleared* here as well so no future serde change can ever
/// leak it — only manually-added hosts sync, matching `save_hosts` semantics.
pub fn hosts_payload(hosts: &[Host]) -> Result<Vec<u8>> {
    let manual: Vec<Host> = hosts
        .iter()
        .filter(|h| h.source == HostSource::Manual)
        .map(|h| {
            let mut clean = h.clone();
            clean.password = None; // never leaves the machine, even defensively
            clean
        })
        .collect();
    let file = HostsExport { hosts: manual };
    Ok(toml::to_string_pretty(&file)
        .context("serializing hosts sync payload")?
        .into_bytes())
}

/// Serialise the settings subset for export (TOML, same discipline as config).
pub fn settings_payload(settings: &SyncedSettings) -> Result<Vec<u8>> {
    Ok(toml::to_string_pretty(settings)
        .context("serializing settings sync payload")?
        .into_bytes())
}

/// Names of hosts that have a secret in the vault — *names only* (design doc
/// §1). The secrets themselves never travel. A locked or unavailable store
/// yields an empty list rather than an error: refs are informational.
pub fn vault_reference_names(hosts: &[Host], store: Option<&dyn SecretStore>) -> Vec<String> {
    let Some(store) = store else {
        return Vec::new();
    };
    hosts
        .iter()
        .filter(|h| h.source == HostSource::Manual)
        .filter(|h| matches!(store.lookup(&h.name), Ok(Some(_))))
        .map(|h| h.name.clone())
        .collect()
}

/// Serialise the vault *reference* list (host names only).
pub fn vault_refs_payload(names: &[String]) -> Result<Vec<u8>> {
    #[derive(Serialize)]
    struct Refs {
        hosts_with_secret: Vec<String>,
    }
    let refs = Refs {
        hosts_with_secret: names.to_vec(),
    };
    Ok(serde_json::to_string_pretty(&refs)
        .context("serializing vault-refs payload")?
        .into_bytes())
}

/// Build the full export bundle: entry id → sealed-later plaintext payload.
/// Only allowlisted ids can appear; `settings`/`vault-refs` are optional.
pub fn build_export_bundle(
    hosts: &[Host],
    settings: Option<&SyncedSettings>,
    vault_ref_names: Option<&[String]>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut bundle = BTreeMap::new();
    bundle.insert(ENTRY_HOSTS.to_string(), hosts_payload(hosts)?);
    if let Some(settings) = settings {
        bundle.insert(ENTRY_SETTINGS.to_string(), settings_payload(settings)?);
    }
    if let Some(names) = vault_ref_names {
        bundle.insert(ENTRY_VAULT_REFS.to_string(), vault_refs_payload(names)?);
    }
    Ok(bundle)
}

/// Push every allowlisted payload through the engine as one shared sync round
/// trip (issue #102): fetch → merge → push entries → conflict-safe manifest
/// mirror. Every manual push from any surface (the GUI push button, TUI) rides
/// this exit, so it publishes the encrypted remote manifest other devices
/// preview against instead of leaving their previews stale. Ids outside the
/// allowlist are rejected with a typed error — the export filter is enforced
/// here, at the only exit to a backend, not just in the builders above; the
/// reserved mirror id stays engine-internal and never travels as a payload.
pub async fn push_allowlisted(
    engine: &SyncEngine,
    backend: &dyn crate::sync::SyncBackend,
    master_key: &str,
    payloads: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<String>> {
    for id in payloads.keys() {
        anyhow::ensure!(
            allowed_entry_ids().contains(&id.as_str()),
            "sync entry {id:?} is not allowlisted — refusing to push"
        );
    }
    engine
        .sync_with_backend(backend, master_key, payloads)
        .await?;
    // Issue 106: seal a local encrypted restore point now that the remote push
    // succeeded — one hook call, recorded after durability on the backend.
    crate::sync_history::record_after_push(engine, master_key, payloads)?;
    Ok(payloads.keys().cloned().collect())
}

/// Push only the entries this machine selected for sync (issue #98). `selected`
/// is the sanitized [`crate::config::app_config::CloudSyncConfig::sync_entries`]
/// list; ids in `payloads` that are not selected are skipped *before* any blob
/// is sealed or sent — an unselected entry never leaves the machine, and its
/// manifest entry stays untouched (other devices keep their copy). Ids outside
/// the core allowlist are still rejected outright: selection narrows the
/// allowlist, it never widens it.
pub async fn push_selected(
    engine: &SyncEngine,
    backend: &dyn crate::sync::SyncBackend,
    master_key: &str,
    selected: &[String],
    payloads: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<String>> {
    let mut recorded = BTreeMap::new();
    for (id, plaintext) in payloads {
        anyhow::ensure!(
            allowed_entry_ids().contains(&id.as_str()),
            "sync entry {id:?} is not allowlisted — refusing to push"
        );
        if selected.iter().any(|s| s == id) {
            // Narrow the allowlist before sealing or sending anything.
            recorded.insert(id.clone(), plaintext.clone());
        }
    }

    if recorded.is_empty() {
        return Ok(Vec::new());
    }

    // Use the shared fetch → merge → push → conditional-mirror round trip.
    // Calling push_entry directly updates only this machine's local manifest;
    // it leaves the encrypted remote mirror stale for every other device.
    engine
        .sync_with_backend(backend, master_key, &recorded)
        .await?;

    // Issue 106: seal a restore point of exactly what went remote. Deselecting
    // an entry keeps it out of both the backend and this local history snapshot.
    crate::sync_history::record_after_push(engine, master_key, &recorded)?;
    Ok(recorded.keys().cloned().collect())
}

// ---------------------------------------------------------------------------
// Session-key handling (invariant 2)
// ---------------------------------------------------------------------------

/// Decrypt a pulled payload with the per-session sync key. The key is only
/// ever a caller-held `&str`; nothing here stores it. A wrong key and corrupted
/// data are indistinguishable at the GCM layer by design, so both surface as
/// one clear, actionable error naming neither secret nor blob contents.
pub fn decrypt_payload(blob: &[u8], master_key: &str) -> Result<Vec<u8>> {
    decrypt_blob(blob, master_key).map_err(|e| {
        anyhow::anyhow!(
            "sync data could not be opened — the sync key is wrong or the stored \
             blob is corrupted ({e}). Re-enter this session's sync key; it is \
             never saved to disk."
        )
    })
}

// ---------------------------------------------------------------------------
// Preview & confirm (invariants 3 + tombstones, issue #66 phase 3)
// ---------------------------------------------------------------------------

/// What an import would do to one entry's local state. Rendered verbatim in
/// the GUI preview and the TUI status line — nothing is written before the
/// user has seen these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportAction {
    /// No local file exists yet; it would be created.
    Create,
    /// Local content matches the incoming payload byte-for-byte: no-op.
    Unchanged,
    /// Local content differs and is *not* drifted since the last sync — a plain overwrite.
    Overwrite,
    /// Local content differs from what the manifest last recorded (edited on this
    /// machine after the last sync). Requires explicit confirmation before apply.
    Conflict { local_digest: String },
    /// The merged manifest carries a tombstone for this id: the local copy is removed.
    Delete,
    /// `vault-refs` is reference information — shown, never written to disk.
    ReferenceOnly,
}

impl ImportAction {
    /// One-line human-readable summary for preview surfaces.
    pub fn summary(&self) -> String {
        match self {
            Self::Create => "create local file".to_string(),
            Self::Unchanged => "already up to date".to_string(),
            Self::Overwrite => "overwrite local copy with synced version".to_string(),
            Self::Conflict { local_digest } => format!(
                "CONFLICT — local copy was edited since the last sync (digest {local_digest}); \
                 confirmation required to overwrite"
            ),
            Self::Delete => "delete local copy (deleted on another device)".to_string(),
            Self::ReferenceOnly => "reference info only — nothing written".to_string(),
        }
    }
}

/// One planned change, entry id + action + short reason.
#[derive(Debug, Clone)]
pub struct PlannedChange {
    pub entry_id: String,
    pub action: ImportAction,
}

/// The full preview of an import: every allowlisted change plus the conflicts
/// that would need confirmation. `conflicts` is exactly the subset of changes
/// whose action is [`ImportAction::Conflict`].
#[derive(Debug, Clone, Default)]
pub struct SyncPlan {
    pub changes: Vec<PlannedChange>,
}

impl SyncPlan {
    /// Conflicts requiring explicit confirmation before [`apply_import`] will touch them.
    pub fn conflicts(&self) -> Vec<&PlannedChange> {
        self.changes
            .iter()
            .filter(|c| matches!(c.action, ImportAction::Conflict { .. }))
            .collect()
    }

    /// True when any change would modify local state (create/overwrite/delete).
    pub fn has_local_changes(&self) -> bool {
        self.changes.iter().any(|c| {
            !matches!(
                c.action,
                ImportAction::Unchanged | ImportAction::ReferenceOnly
            )
        })
    }
}

/// Lowercase hex sha256 — same digest vocabulary as the sync manifest.
fn hex_sha256(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let digest = digest(&SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in digest.as_ref() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Local files an import writes. Injected so tests point at temp dirs; the
/// frontends build this from [`crate::utils::platform`].
#[derive(Debug, Clone)]
pub struct ImportPaths {
    pub hosts_toml: PathBuf,
    pub config_toml: PathBuf,
}

impl ImportPaths {
    /// Platform default locations (`hosts.toml` + `config.toml` in the app dir).
    pub fn from_platform() -> Result<Self> {
        let dir = crate::utils::platform::app_config_dir()
            .context("cannot determine the app config directory for sync import")?;
        Ok(Self {
            hosts_toml: dir.join("hosts.toml"),
            config_toml: dir.join("config.toml"),
        })
    }
}

/// Decide, per allowlisted entry, what an import would do locally. Pure — no
/// writes happen here, which is exactly what makes the preview trustworthy.
///
/// `payloads` are the decrypted incoming payloads (allowlisted ids only; other
/// ids are ignored). Tombstoned ids in `manifest` (merged newest-wins) become
/// [`ImportAction::Delete`]; entries whose local file differs from the digest
/// the manifest last recorded become [`ImportAction::Conflict`].
pub fn plan_import(
    manifest: &Manifest,
    payloads: &BTreeMap<String, Vec<u8>>,
    paths: &ImportPaths,
) -> SyncPlan {
    let mut plan = SyncPlan::default();
    for id in allowed_entry_ids().iter() {
        let entry_id = *id;
        // Vault references are informational only: they never map to a local
        // file, even when a remote manifest contains a tombstone for them.
        // Handle them before tombstones so they can never resolve to config.toml.
        if entry_id == ENTRY_VAULT_REFS {
            if payloads.contains_key(entry_id) {
                plan.changes.push(PlannedChange {
                    entry_id: entry_id.to_string(),
                    action: ImportAction::ReferenceOnly,
                });
            }
            continue;
        }
        // Tombstones win over payloads for entries that have a local file.
        if manifest
            .entries
            .iter()
            .any(|e| e.id == entry_id && e.deleted)
        {
            plan.changes.push(PlannedChange {
                entry_id: entry_id.to_string(),
                action: ImportAction::Delete,
            });
            continue;
        }
        let Some(payload) = payloads.get(entry_id) else {
            continue; // nothing synced for this id — leave local state alone
        };
        let target = local_target(entry_id, paths);
        let local = std::fs::read(&target).ok();
        let action = match local {
            None => ImportAction::Create,
            Some(bytes) if bytes == *payload => ImportAction::Unchanged,
            Some(bytes) => {
                let local_digest = hex_sha256(&bytes);
                match manifest
                    .entries
                    .iter()
                    .find(|e| e.id == entry_id && !e.deleted)
                {
                    // Local file matches what we last synced → a clean overwrite.
                    Some(entry) if entry.sha256 == local_digest => ImportAction::Overwrite,
                    // Local file drifted since the last sync → confirm first.
                    _ => ImportAction::Conflict { local_digest },
                }
            }
        };
        plan.changes.push(PlannedChange {
            entry_id: entry_id.to_string(),
            action,
        });
    }
    plan
}

fn local_target(entry_id: &str, paths: &ImportPaths) -> PathBuf {
    match entry_id {
        ENTRY_HOSTS => paths.hosts_toml.clone(),
        _ => paths.config_toml.clone(),
    }
}

/// Outcome of an applied import — reported to the user verbatim.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// Entry ids whose local state changed.
    pub applied: Vec<String>,
    /// Entry ids intentionally left alone (unchanged / reference-only / unconfirmed conflicts).
    pub skipped: Vec<String>,
}

/// Apply a previewed plan. `confirm_conflicts` must be true when the plan
/// contains [`ImportAction::Conflict`] entries — apply then refuses outright,
/// so an un-confirmed overwrite can never happen silently (invariant 3).
///
/// Writes go through [`atomic_write_file`] (temp + rename, PR #90) for
/// `hosts.toml` and through the config transaction lock for the settings
/// subset; tombstoned entries remove their local copy. `vault-refs` is never
/// written — it carries only host names as reference information.
pub fn apply_import(
    plan: &SyncPlan,
    payloads: &BTreeMap<String, Vec<u8>>,
    paths: &ImportPaths,
    confirm_conflicts: bool,
) -> Result<ImportReport> {
    if !confirm_conflicts && !plan.conflicts().is_empty() {
        let names: Vec<&str> = plan
            .conflicts()
            .iter()
            .map(|c| c.entry_id.as_str())
            .collect();
        anyhow::bail!(
            "sync import blocked: {} local entry(ies) were edited since the last sync \
             ({}) — review the preview and confirm the overwrite to proceed",
            names.len(),
            names.join(", ")
        );
    }
    let mut report = ImportReport::default();
    for change in &plan.changes {
        match &change.action {
            ImportAction::Unchanged | ImportAction::ReferenceOnly => {
                report.skipped.push(change.entry_id.clone());
            }
            ImportAction::Delete => {
                let target = local_target(&change.entry_id, paths);
                if target.exists() {
                    std::fs::remove_file(&target)
                        .with_context(|| format!("removing tombstoned {}", target.display()))?;
                }
                report.applied.push(change.entry_id.clone());
            }
            ImportAction::Create | ImportAction::Overwrite | ImportAction::Conflict { .. } => {
                let payload = payloads
                    .get(&change.entry_id)
                    .with_context(|| format!("no synced payload for {}", change.entry_id))?;
                write_local(&change.entry_id, payload, paths)?;
                report.applied.push(change.entry_id.clone());
            }
        }
    }
    Ok(report)
}

fn write_local(entry_id: &str, payload: &[u8], paths: &ImportPaths) -> Result<()> {
    match entry_id {
        ENTRY_HOSTS => atomic_write_file(&paths.hosts_toml, payload),
        ENTRY_SETTINGS => {
            let text =
                std::str::from_utf8(payload).context("synced settings payload is not UTF-8")?;
            let settings: SyncedSettings =
                toml::from_str(text).context("synced settings payload is not valid TOML")?;
            persist_config_at(&paths.config_toml, |config| {
                config.ui = settings.ui.clone();
                config.confirmations = settings.confirmations.clone();
            })
        }
        other => anyhow::bail!("refusing to write non-file sync entry {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Convenience: pull + plan in one call (used by the Tauri/TUI surfaces)
// ---------------------------------------------------------------------------

/// Pull every allowlisted entry through `engine`/`backend` and return the
/// decrypted payloads. The per-session sync key is only borrowed here; absent
/// blobs are simply skipped; wrong keys surface as pull_entry's decrypt error.
pub async fn pull_payloads(
    engine: &SyncEngine,
    backend: &dyn crate::sync::SyncBackend,
    master_key: &str,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut payloads = BTreeMap::new();
    for id in allowed_entry_ids() {
        if let Some(plaintext) = engine.pull_entry(backend, id, master_key).await? {
            payloads.insert((*id).to_string(), plaintext);
        }
    }
    Ok(payloads)
}

/// Record a deletion so other devices see it: tombstone under the engine's
/// transaction lock, then drop the local copy (design doc §5, phase 3).
pub async fn delete_entry(engine: &SyncEngine, paths: &ImportPaths, entry_id: &str) -> Result<()> {
    // Only entries backed by local files can be deleted here. In particular,
    // vault-refs is informational and must never fall through local_target's
    // config.toml fallback.
    anyhow::ensure!(
        entry_id == ENTRY_HOSTS || entry_id == ENTRY_SETTINGS,
        "sync entry {entry_id:?} has no deletable local file"
    );
    engine.push_tombstone(entry_id).await?;
    let target = local_target(entry_id, paths);
    if target.exists() {
        std::fs::remove_file(&target)
            .with_context(|| format!("removing local {} after delete", target.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests — the allowlist filter proves secrets never leave (issue #66 §1/§2)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::app_config::AppConfig;
    use crate::ssh::client::HostSource;
    use crate::sync::SyncBackend;

    const SECRET_PASSWORD: &str = "sup3r-s3cret-passphrase-never-sync";

    fn test_host(name: &str) -> Host {
        Host {
            name: name.to_string(),
            hostname: format!("{name}.example.org"),
            user: String::from("deploy"),
            password: Some(SECRET_PASSWORD.to_string()),
            source: HostSource::Manual,
            ..Default::default()
        }
    }

    fn temp_paths(tag: &str) -> ImportPaths {
        let dir = std::env::temp_dir().join(format!("vsk-user-sync-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        ImportPaths {
            hosts_toml: dir.join("hosts.toml"),
            config_toml: dir.join("config.toml"),
        }
    }

    #[test]
    fn export_allowlist_never_carries_secrets() {
        let hosts = vec![test_host("web-prod-1")];
        let bundle = build_export_bundle(
            &hosts,
            Some(&SyncedSettings::from_config(&AppConfig::default())),
            None,
        )
        .expect("bundle builds");

        // Only allowlisted ids exist in the bundle.
        for id in bundle.keys() {
            assert!(
                allowed_entry_ids().contains(&id.as_str()),
                "{id:?} not allowlisted"
            );
        }
        // The secret appears nowhere in any payload — plaintext or otherwise.
        for (id, payload) in &bundle {
            let text = String::from_utf8_lossy(payload);
            assert!(
                !text.contains(SECRET_PASSWORD),
                "secret leaked into entry {id:?}: {text}"
            );
        }
        // Hosts survive the round trip minus the password.
        let hosts_json = String::from_utf8_lossy(bundle.get(ENTRY_HOSTS).unwrap());
        assert!(hosts_json.contains("web-prod-1"), "{hosts_json}");
        assert!(hosts_json.contains("deploy"), "{hosts_json}");
    }

    #[test]
    fn vault_refs_carry_names_only() {
        let hosts = vec![test_host("web-prod-1"), test_host("db-1")];
        let mut store = crate::config::vault::MemoryStore::new();
        store.store("web-prod-1", SECRET_PASSWORD).expect("store");
        // db-1 has no vault entry.
        let names = vault_reference_names(&hosts, Some(&store));
        assert_eq!(names, vec![String::from("web-prod-1")]);
        let refs_bytes = vault_refs_payload(&names).expect("payload");
        let payload = String::from_utf8_lossy(&refs_bytes);
        assert!(payload.contains("web-prod-1"));
        assert!(!payload.contains(SECRET_PASSWORD));
        assert!(!payload.contains("db-1")); // hosts without a secret are not refs either
    }

    #[tokio::test]
    async fn push_rejects_non_allowlisted_ids() {
        let dir = std::env::temp_dir().join(format!("vsk-push-reject-{}", std::process::id()));
        let staging = dir.join("staging");
        let backend_root = dir.join("backend");
        std::fs::create_dir_all(&staging).expect("staging");
        let engine = SyncEngine::new(&staging);
        let backend = crate::sync::LocalDirBackend::new(&backend_root);

        let mut payloads = BTreeMap::new();
        payloads.insert(String::from("id_tokens"), vec![0u8; 4]); // not allowlisted
        let err = push_allowlisted(&engine, &backend, "session-key", &payloads)
            .await
            .expect_err("must reject");
        assert!(err.to_string().contains("not allowlisted"));

        // The reserved manifest mirror id (issue #97) is engine-internal: it may
        // never travel as a *payload* entry through the user surface.
        let mut payloads = BTreeMap::new();
        payloads.insert(crate::sync::MANIFEST_ENTRY.to_string(), b"{}".to_vec());
        let err = push_allowlisted(&engine, &backend, "session-key", &payloads)
            .await
            .expect_err("manifest id must not be a payload entry");
        assert!(err.to_string().contains("not allowlisted"));
    }

    /// Issue #102 — the shared exit every manual push rides (the GUI `sync_push`
    /// button included) publishes the encrypted manifest mirror, so another
    /// device's preview sees what was pushed instead of stale local state.
    #[tokio::test]
    async fn push_allowlisted_publishes_the_manifest_mirror() {
        let dir = std::env::temp_dir().join(format!(
            "vsk-push-mirror-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("epoch")
                .as_millis()
        ));
        let staging = dir.join("staging");
        let backend_root = dir.join("backend");
        std::fs::create_dir_all(&staging).expect("staging");
        let engine = SyncEngine::new(&staging);
        let backend = crate::sync::LocalDirBackend::new(&backend_root);

        let mut payloads = BTreeMap::new();
        payloads.insert(
            ENTRY_HOSTS.to_string(),
            hosts_payload(&[test_host("web-prod-1")]).expect("payload"),
        );
        let pushed = push_allowlisted(&engine, &backend, "session-key", &payloads)
            .await
            .expect("allowlisted push");
        assert_eq!(pushed, vec![ENTRY_HOSTS.to_string()]);

        // The entry itself is on the backend...
        assert!(backend
            .pull(ENTRY_HOSTS)
            .await
            .expect("pull hosts")
            .is_some());
        // ...and the mirror is there too: another device can fetch and open it.
        let stored = backend
            .pull(crate::sync::MANIFEST_ENTRY)
            .await
            .expect("pull mirror")
            .expect("mirror must be published by a manual push");
        assert_eq!(
            &stored[..4],
            b"VSC1",
            "mirror must be sealed like every blob"
        );
        let mirror = engine
            .fetch_remote_manifest(&backend, "session-key")
            .await
            .expect("fetch mirror")
            .expect("mirror present");
        assert!(mirror.entries.iter().any(|entry| entry.id == ENTRY_HOSTS));
    }

    /// Selective per-entry sync (issue #98): a deselected entry is skipped
    /// before sealing — nothing about it reaches the backend or the manifest —
    /// while selected entries push exactly as before. An unselected id that is
    /// also *not* allowlisted still errors: selection narrows, never widens.
    #[tokio::test]
    async fn push_selected_skips_deselected_entries() {
        let dir = std::env::temp_dir().join(format!("vsk-push-selected-{}", std::process::id()));
        let staging = dir.join("staging");
        let backend_root = dir.join("backend");
        std::fs::create_dir_all(&staging).expect("staging");
        let engine = SyncEngine::new(&staging);
        let backend = crate::sync::LocalDirBackend::new(&backend_root);

        let mut payloads = BTreeMap::new();
        payloads.insert(ENTRY_HOSTS.to_string(), b"hosts v1".to_vec());
        payloads.insert(ENTRY_SETTINGS.to_string(), b"settings v1".to_vec());
        payloads.insert(ENTRY_VAULT_REFS.to_string(), b"refs v1".to_vec());

        // Only hosts is selected: settings and vault-refs stay local.
        let selected = vec![ENTRY_HOSTS.to_string()];
        let pushed = push_selected(&engine, &backend, "session-key", &selected, &payloads)
            .await
            .expect("push succeeds");
        assert_eq!(pushed, vec![ENTRY_HOSTS.to_string()]);

        // The backend holds exactly the hosts blob — no settings/refs blob was sealed.
        let stored: Vec<String> = std::fs::read_dir(&backend_root)
            .expect("backend readable")
            .map(|e| e.expect("entry").file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            stored.iter().any(|f| f.contains(ENTRY_HOSTS)),
            "hosts blob missing: {stored:?}"
        );
        assert!(
            !stored.iter().any(|f| f.contains(ENTRY_SETTINGS)),
            "settings must not sync when deselected: {stored:?}"
        );
        assert!(
            !stored.iter().any(|f| f.contains(ENTRY_VAULT_REFS)),
            "vault-refs must not sync when deselected: {stored:?}"
        );

        // The manifest records only the pushed entry.
        let manifest = crate::sync::load_manifest(&staging).expect("manifest loads");
        let ids: Vec<&str> = manifest.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec![ENTRY_HOSTS]);

        // Selective pushes must also update the encrypted remote manifest
        // mirror, otherwise another device's preview remains stale.
        let mirror = engine
            .fetch_remote_manifest(&backend, "session-key")
            .await
            .expect("fetch remote mirror")
            .expect("selective push must publish remote mirror");
        let mirrored_ids: Vec<&str> = mirror.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(mirrored_ids, vec![ENTRY_HOSTS]);

        // Selection never widens the allowlist.
        let mut bad = BTreeMap::new();
        bad.insert(String::from("secrets"), vec![0u8; 4]);
        let err = push_selected(&engine, &backend, "session-key", &selected, &bad)
            .await
            .expect_err("non-allowlisted id must still be rejected");
        assert!(err.to_string().contains("not allowlisted"));
    }

    #[test]
    fn preview_before_overwrite_and_conflicts_are_reported() {
        let paths = temp_paths("preview");
        std::fs::write(&paths.hosts_toml, b"local v1").expect("seed local");
        let mut payloads = BTreeMap::new();
        payloads.insert(ENTRY_HOSTS.to_string(), b"remote v2".to_vec());

        // No manifest entry → the local file counts as drifted → conflict.
        let empty = Manifest::default();
        let plan = plan_import(&empty, &payloads, &paths);
        let hosts_change = plan
            .changes
            .iter()
            .find(|c| c.entry_id == ENTRY_HOSTS)
            .expect("hosts planned");
        assert!(matches!(hosts_change.action, ImportAction::Conflict { .. }));
        assert_eq!(plan.conflicts().len(), 1);

        // Un-confirmed apply is refused outright.
        let err = apply_import(&plan, &payloads, &paths, false).expect_err("must block");
        assert!(err.to_string().contains("confirm"), "{err}");
        assert_eq!(std::fs::read(&paths.hosts_toml).unwrap(), b"local v1"); // untouched

        // Confirmed apply overwrites atomically.
        let report = apply_import(&plan, &payloads, &paths, true).expect("apply");
        assert_eq!(report.applied, vec![ENTRY_HOSTS.to_string()]);
        assert_eq!(std::fs::read(&paths.hosts_toml).unwrap(), b"remote v2");

        // Re-planning now sees the synced state as up to date.
        let manifest = Manifest {
            entries: vec![crate::sync::ManifestEntry::new(
                ENTRY_HOSTS,
                b"remote v2",
                1_700_000_000_000,
            )],
        };
        let plan2 = plan_import(&manifest, &payloads, &paths);
        assert!(matches!(
            plan2
                .changes
                .iter()
                .find(|c| c.entry_id == ENTRY_HOSTS)
                .unwrap()
                .action,
            ImportAction::Unchanged
        ));
        std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("vsk-user-sync-preview-{}", std::process::id())),
        )
        .ok();
    }

    #[test]
    fn tombstone_deletes_local_copy_on_import() {
        let paths = temp_paths("tombstone");
        std::fs::write(&paths.hosts_toml, b"local copy").expect("seed local");
        let manifest = Manifest {
            entries: vec![crate::sync::ManifestEntry::deleted(
                ENTRY_HOSTS,
                1_700_000_000_000,
            )],
        };
        let plan = plan_import(&manifest, &BTreeMap::new(), &paths);
        assert!(matches!(
            plan.changes
                .iter()
                .find(|c| c.entry_id == ENTRY_HOSTS)
                .unwrap()
                .action,
            ImportAction::Delete
        ));
        let report = apply_import(&plan, &BTreeMap::new(), &paths, false).expect("apply");
        assert_eq!(report.applied, vec![ENTRY_HOSTS.to_string()]);
        assert!(!paths.hosts_toml.exists());
        std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("vsk-user-sync-tombstone-{}", std::process::id())),
        )
        .ok();
    }

    #[test]
    fn vault_reference_tombstone_never_deletes_local_config() {
        let paths = temp_paths("vault-refs-tombstone");
        let original_config = b"[ui]\ntheme = \"dark\"\n".to_vec();
        std::fs::write(&paths.config_toml, &original_config).expect("seed config");
        let manifest = Manifest {
            entries: vec![crate::sync::ManifestEntry::deleted(
                ENTRY_VAULT_REFS,
                1_700_000_000_000,
            )],
        };

        let plan = plan_import(&manifest, &BTreeMap::new(), &paths);
        assert!(plan
            .changes
            .iter()
            .all(|change| change.entry_id != ENTRY_VAULT_REFS));
        apply_import(&plan, &BTreeMap::new(), &paths, false).expect("apply");

        assert_eq!(
            std::fs::read(&paths.config_toml).expect("config must survive"),
            original_config
        );
        std::fs::remove_dir_all(std::env::temp_dir().join(format!(
            "vsk-user-sync-vault-refs-tombstone-{}",
            std::process::id()
        )))
        .ok();
    }

    #[tokio::test]
    async fn delete_entry_rejects_vault_refs_without_touching_config() {
        let paths = temp_paths("delete-vault-refs");
        let original_config = b"[ui]\ntheme = \"dark\"\n".to_vec();
        std::fs::write(&paths.config_toml, &original_config).expect("seed config");
        let staging = paths.config_toml.parent().unwrap().join("staging");
        let engine = SyncEngine::new(staging);

        let err = delete_entry(&engine, &paths, ENTRY_VAULT_REFS)
            .await
            .expect_err("vault-refs has no local file to delete");
        assert!(err.to_string().contains("no deletable local file"));
        assert_eq!(
            std::fs::read(&paths.config_toml).expect("config must survive"),
            original_config
        );
        std::fs::remove_dir_all(paths.config_toml.parent().unwrap()).ok();
    }

    #[test]
    fn settings_subset_round_trips_through_config_file() {
        let paths = temp_paths("settings");
        let mut config = AppConfig::default();
        config.ui.theme = String::from("nord");
        config.confirmations.confirm_close_tab = false;
        let payload = settings_payload(&SyncedSettings::from_config(&config)).expect("payload");
        let plan_payloads: BTreeMap<String, Vec<u8>> = [(ENTRY_SETTINGS.to_string(), payload)]
            .into_iter()
            .collect();
        let manifest = Manifest::default();
        let plan = plan_import(&manifest, &plan_payloads, &paths);
        assert!(matches!(
            plan.changes
                .iter()
                .find(|c| c.entry_id == ENTRY_SETTINGS)
                .unwrap()
                .action,
            ImportAction::Create
        ));
        apply_import(&plan, &plan_payloads, &paths, false).expect("apply");
        let written = std::fs::read_to_string(&paths.config_toml).expect("config written");
        assert!(written.contains("nord"));
        assert!(written.contains("confirm_close_tab = false"));
        // The untouched [cloud-sync] section keeps its defaults — sync config
        // itself never travels (design doc §1).
        std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("vsk-user-sync-settings-{}", std::process::id())),
        )
        .ok();
    }

    #[test]
    fn decrypt_error_is_clear_and_key_free() {
        let sealed = crate::sync::encrypt_blob(b"payload", "right-key").expect("seal");
        let err = decrypt_payload(&sealed, "wrong-key").expect_err("must fail");
        let msg = err.to_string();
        assert!(msg.contains("sync key"), "{msg}");
        assert!(
            !msg.contains("right-key") && !msg.contains("payload"),
            "error must not carry secrets: {msg}"
        );
    }
}
