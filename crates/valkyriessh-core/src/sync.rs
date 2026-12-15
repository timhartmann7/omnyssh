//! Cloud configuration sync (issue #66). See `docs/design/cloud-sync.md`.
//! Phase 1 shipped the local encrypted-blob engine; phase 2 adds the first
//! remote transport — [`WebDAVBackend`] — behind the same [`SyncBackend`]
//! trait. Sealing happens here ([`encrypt_blob`]) before any backend is
//! touched, so a remote store only ever receives opaque ciphertext.
//!
//! What ships: the whole point of syncing is that the cloud never sees
//! plaintext. Every payload is sealed as an opaque [`encrypt_blob`] envelope —
//! argon2id KDF (reused from the password vault, same OWASP-floor parameters)
//! plus AES-256-GCM through ring — so any backend behind [`SyncBackend`]
//! (WebDAV, S3, …) only ever stores ciphertext. The vault master password and
//! all host secrets are never synced; only *references* travel.
//!
//! Blob format `VSC1` = magic(4) ‖ salt(16) ‖ nonce(12) ‖ ciphertext‖tag(16),
//! structurally identical to the vault's `VSK1` envelope (crypto helpers are
//! shared via `pub(crate)` items in [`crate::config::vault`], never copied).
//!
//! Local state lives under the app config dir in a staging folder: a JSON
//! [`Manifest`] of {entry id, version timestamp, sha256 of the *plaintext*} —
//! hashes only, no secrets — and merge is newest-wins per entry with a
//! deterministic ordering so two machines converge to the same result.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::app_config::CloudSyncConfig;
use crate::config::vault;

/// Blob magic prefix: "VSC1" (ValkyrieSSH cloud sync, format version 1).
const MAGIC: [u8; 4] = *b"VSC1";
/// Header (magic ‖ salt ‖ nonce) plus the GCM tag over an empty payload.
const MIN_BLOB_LEN: usize = MAGIC.len() + vault::SALT_LEN + vault::NONCE_LEN + 16;

/// Filename of the persisted manifest inside a staging directory.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Everything that can go wrong sealing or opening a sync blob.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("sync blob rejected: wrong passphrase, tampered data, or corrupted envelope")]
    DecryptFailed,
    #[error("sync blob is structurally invalid")]
    Corrupted,
}

// ---------------------------------------------------------------------------
// Blob crypto — AES-256-GCM envelopes reusing the vault's helpers.
// ---------------------------------------------------------------------------

/// Seal `plaintext` into a self-describing `VSC1` envelope: fresh random salt
/// and nonce, key derived from `master` with the vault's argon2id parameters.
/// The returned bytes are opaque — safe to hand to any [`SyncBackend`].
pub fn encrypt_blob(plaintext: &[u8], master: &str) -> Result<Vec<u8>, SyncError> {
    let salt = vault::random_bytes::<{ vault::SALT_LEN }>();
    let key = vault::derive_key(master, &salt).map_err(|_| SyncError::Corrupted)?;
    let nonce_bytes = vault::random_bytes::<{ vault::NONCE_LEN }>();

    let aead_key = vault::ring_aead_key(&key).map_err(|_| SyncError::Corrupted)?;
    let nonce = vault::ring_nonce(&nonce_bytes).map_err(|_| SyncError::Corrupted)?;

    let mut buf = plaintext.to_vec(); // encrypted in place, tag appended after
    aead_key
        .seal_in_place_append_tag(nonce, ring::aead::Aad::empty(), &mut buf)
        .map_err(|_| SyncError::Corrupted)?;

    let mut out = Vec::with_capacity(MIN_BLOB_LEN + plaintext.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&buf); // ct ‖ tag
    Ok(out)
}

/// Open a `VSC1` envelope. A wrong passphrase, a flipped byte, or a truncated
/// blob all surface as [`SyncError::DecryptFailed`] / [`SyncError::Corrupted`]
/// — GCM makes tampering and a bad key indistinguishable.
pub fn decrypt_blob(blob: &[u8], master: &str) -> Result<Vec<u8>, SyncError> {
    if blob.len() < MIN_BLOB_LEN || !blob.starts_with(&MAGIC) {
        return Err(SyncError::Corrupted);
    }
    let salt = &blob[MAGIC.len()..MAGIC.len() + vault::SALT_LEN];
    let nonce_bytes =
        &blob[MAGIC.len() + vault::SALT_LEN..MAGIC.len() + vault::SALT_LEN + vault::NONCE_LEN];
    let ct = &blob[MAGIC.len() + vault::SALT_LEN + vault::NONCE_LEN..];

    let key = vault::derive_key(master, salt).map_err(|_| SyncError::Corrupted)?;
    let aead_key = vault::ring_aead_key(&key).map_err(|_| SyncError::Corrupted)?;
    let nonce = vault::ring_nonce(nonce_bytes).map_err(|_| SyncError::Corrupted)?;

    let mut buf = ct.to_vec();
    // `open_in_place` returns the plaintext sub-slice (tag stripped); the
    // buffer itself still holds ciphertext ‖ tag, so copy out the slice.
    let plaintext = aead_key
        .open_in_place(nonce, ring::aead::Aad::empty(), &mut buf)
        .map_err(|_| SyncError::DecryptFailed)?;
    Ok(plaintext.to_vec())
}

// ---------------------------------------------------------------------------
// Manifest — local JSON state: ids, versions, plaintext digests. No secrets.
// ---------------------------------------------------------------------------

/// One synced logical entry (e.g. `hosts`, `settings`). The digest covers the
/// **plaintext** so a pulled blob can be integrity-checked after decryption;
/// only the hash is persisted locally, never the payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Stable entry id, e.g. `"hosts"` or `"settings"`.
    pub id: String,
    /// Unix milliseconds — the moment this version was produced.
    pub version_ms: i64,
    /// Lowercase hex sha256 of the plaintext payload.
    pub sha256: String,
}

impl ManifestEntry {
    /// Build an entry from its plaintext; the digest and id are derived here.
    pub fn new(id: impl Into<String>, plaintext: &[u8], version_ms: i64) -> Self {
        let digest = Sha256::digest(plaintext);
        Self {
            id: id.into(),
            version_ms,
            sha256: hex_lower(&digest),
        }
    }
}

/// The staging manifest: every entry known to this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub entries: Vec<ManifestEntry>,
}

impl Manifest {
    /// Deterministic newest-wins merge (design doc §Merge policy): per entry
    /// id the higher `version_ms` wins; a tie keeps the *local* side so merges
    /// are stable and repeatable. Result is always sorted by id, so two
    /// machines merging the same two manifests converge to byte-identical JSON.
    pub fn merge(local: &Manifest, remote: &Manifest) -> Manifest {
        let mut merged: std::collections::BTreeMap<String, ManifestEntry> =
            std::collections::BTreeMap::new();
        for e in local.entries.iter().chain(remote.entries.iter()) {
            match merged.get(&e.id) {
                // Strictly newer replaces; equal timestamps keep what is there.
                Some(cur) if e.version_ms > cur.version_ms => {
                    merged.insert(e.id.clone(), e.clone());
                }
                _ => {
                    merged.entry(e.id.clone()).or_insert_with(|| e.clone());
                }
            }
        }
        Manifest {
            entries: merged.into_values().collect(), // BTreeMap ⇒ sorted by id
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        // `write!` on a String is infallible.
        let _ = write!(s, "{b:02x}");
    }
    s
}

// ---------------------------------------------------------------------------
// Local staging persistence (phase 1: everything stays on this machine).
// ---------------------------------------------------------------------------

/// Staging folder under the app config dir where the manifest and any locally
/// cached blobs live. Phase 2 will point [`SyncBackend`] at real cloud storage;
/// phase 1 only ever touches this directory.
pub fn staging_dir() -> Option<PathBuf> {
    crate::utils::platform::app_config_dir().map(|d| d.join("sync").join("staging"))
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

/// Load the manifest from `dir`; a missing file means "nothing staged yet".
pub fn load_manifest(dir: &Path) -> Result<Manifest> {
    let path = manifest_path(dir);
    if !path.exists() {
        return Ok(Manifest::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("reading sync manifest {}", path.display()))?;
    serde_json::from_str(&text).context("sync manifest is not valid JSON")
}

/// Persist the manifest as pretty-printed JSON under `dir`.
pub fn save_manifest(dir: &Path, manifest: &Manifest) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating staging dir {}", dir.display()))?;
    let text = serde_json::to_string_pretty(manifest).context("serializing sync manifest")?;
    std::fs::write(manifest_path(dir), text)
        .with_context(|| format!("writing sync manifest {}", dir.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Backend trait + local-directory implementation (tests / phase-1 dry runs).
// ---------------------------------------------------------------------------

/// Where blobs travel. The design keeps this generic so WebDAV and S3 backends
/// are drop-in later: implementations only ever see opaque ciphertext.
#[async_trait]
pub trait SyncBackend: Send + Sync {
    /// Store `blob` for `entry_id`, overwriting any previous version.
    async fn push(&self, entry_id: &str, blob: &[u8]) -> Result<()>;
    /// Fetch the stored blob for `entry_id`, or `Ok(None)` if absent.
    async fn pull(&self, entry_id: &str) -> Result<Option<Vec<u8>>>;
}

/// Plain-directory backend: one file per entry under a root folder. Used by
/// tests and as the phase-1 "offline dry run" target before real transports.
pub struct LocalDirBackend {
    root: PathBuf,
}

impl LocalDirBackend {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Reject ids that are not safe path components — the same rule any remote
    /// backend will need (no traversal into sibling keys).
    fn blob_path(&self, entry_id: &str) -> Result<PathBuf> {
        validate_entry_id(entry_id)?;
        Ok(self.root.join(format!("{entry_id}.vsc1")))
    }
}

/// Entry ids must be safe single path/URL components (design doc §3): remote
/// key namespaces behave exactly like local filenames, so no id may contain a
/// separator or escape its prefix via `..`. Shared by every [`SyncBackend`].
fn validate_entry_id(entry_id: &str) -> Result<()> {
    let valid = !entry_id.is_empty()
        && entry_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    anyhow::ensure!(
        valid && !entry_id.contains(".."),
        "invalid sync entry id {entry_id:?}"
    );
    Ok(())
}

#[async_trait]
impl SyncBackend for LocalDirBackend {
    async fn push(&self, entry_id: &str, blob: &[u8]) -> Result<()> {
        let path = self.blob_path(entry_id)?;
        tokio::fs::create_dir_all(&self.root).await?;
        tokio::fs::write(&path, blob)
            .await
            .with_context(|| format!("pushing sync blob to {}", path.display()))
    }

    async fn pull(&self, entry_id: &str) -> Result<Option<Vec<u8>>> {
        let path = self.blob_path(entry_id)?;
        match tokio::fs::read(&path).await {
            Ok(blob) => Ok(Some(blob)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context(format!("pulling sync blob {}", path.display())),
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 2 — remote transports: WebDAV over reqwest (already a core dependency,
// rustls TLS; no SDK crates enter the workspace — design doc §3/§6).
// ---------------------------------------------------------------------------

/// Environment variable the WebDAV HTTP password is read from at run time.
/// Credentials are never persisted in `config.toml`: the config carries only
/// the non-secret username, matching the vault's discipline of keeping masters
/// off disk (a future OS-keyring slot can slot into this lookup behind the
/// `vault::SecretStore` seam documented in `config::vault`).
pub const WEBDAV_PASSWORD_ENV: &str = "VALKYRIESSH_WEBDAV_PASSWORD";

/// The WebDAV password from the environment, if set and non-blank.
pub fn webdav_password_from_env() -> Option<String> {
    std::env::var(WEBDAV_PASSWORD_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// WebDAV backend: one object per entry under a base collection URL. The bytes
/// moved are always the opaque `VSC1` envelopes produced by [`encrypt_blob`] —
/// this backend has no knowledge of, and never sees, plaintext payloads.
/// A missing object pulls as `Ok(None)`; any other non-success HTTP status is
/// an error (404 means "no blob yet", nothing else is silently swallowed).
pub struct WebDAVBackend {
    client: reqwest::Client,
    base_url: String,
    creds: Option<(String, String)>, // (username, password), Basic auth
}

impl WebDAVBackend {
    /// Build a backend for `base_url` (trailing `/` is trimmed). Rejects
    /// non-`http(s)` or host-less URLs before any request is possible.
    pub fn new(base_url: &str, timeout_secs: u64, creds: Option<(String, String)>) -> Result<Self> {
        let url = reqwest::Url::parse(base_url.trim())
            .with_context(|| format!("invalid cloud-sync URL {base_url:?}"))?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https"),
            "cloud-sync URL must be http(s), got {:?}",
            url.scheme()
        );
        // `http`/`https` are special schemes: the parser already requires a
        // non-empty host, so `host()` presence is the whole check.
        anyhow::ensure!(url.host().is_some(), "cloud-sync URL must include a host");

        // Defensive clamp: a hand-edited config can neither disable (0) nor
        // unbind the per-request timeout.
        let timeout = timeout_secs.clamp(
            CloudSyncConfig::MIN_TIMEOUT_SECS,
            CloudSyncConfig::MAX_TIMEOUT_SECS,
        );
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout))
            .build()
            .context("failed to build cloud-sync HTTP client")?;

        Ok(Self {
            client,
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            creds,
        })
    }

    /// Object URL for an entry id — validated as a safe single component first,
    /// so a crafted id can never address a sibling key or escape the collection.
    fn object_url(&self, entry_id: &str) -> Result<String> {
        validate_entry_id(entry_id)?;
        Ok(format!("{}/{}.vsc1", self.base_url, entry_id))
    }

    fn with_basic_auth(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.creds {
            Some((user, pass)) => builder.basic_auth(user, Some(pass)),
            None => builder,
        }
    }
}

#[async_trait]
impl SyncBackend for WebDAVBackend {
    async fn push(&self, entry_id: &str, blob: &[u8]) -> Result<()> {
        let url = self.object_url(entry_id)?;
        let request = self
            .with_basic_auth(self.client.put(url.as_str()))
            .body(blob.to_vec());
        let response = request.send().await.context("cloud-sync push failed")?;
        let status = response.status();
        anyhow::ensure!(
            status.is_success(),
            "cloud-sync push to {url} returned HTTP {}",
            status.as_u16()
        );
        Ok(())
    }

    async fn pull(&self, entry_id: &str) -> Result<Option<Vec<u8>>> {
        let url = self.object_url(entry_id)?;
        let request = self.with_basic_auth(self.client.get(url.as_str()));
        let response = request.send().await.context("cloud-sync pull failed")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None); // "no blob for this entry yet" — not an error.
        }
        anyhow::ensure!(
            response.status().is_success(),
            "cloud-sync pull from {url} returned HTTP {}",
            response.status().as_u16()
        );
        let bytes = response
            .bytes()
            .await
            .context("reading cloud-sync response body")?;
        Ok(Some(bytes.to_vec()))
    }
}

/// Build the [`SyncBackend`] selected by a `[cloud-sync]` config section:
/// `"local"` → [`LocalDirBackend`] under `<config dir>/sync/blobs`,
/// `"webdav"` → [`WebDAVBackend`] for the configured URL (password read from
/// [`WEBDAV_PASSWORD_ENV`] at run time, never from disk).
/// Fails when the section is disabled, the backend name is unknown, or a
/// WebDAV setup is missing its URL/credentials.
pub fn backend_from_config(config: &CloudSyncConfig) -> Result<Box<dyn SyncBackend>> {
    backend_from_config_with_config_dir(config, crate::utils::platform::app_config_dir())
}

/// Testable backend factory: inject the platform config directory so backend
/// selection tests do not depend on runner-specific HOME/APPDATA environment.
fn backend_from_config_with_config_dir(
    config: &CloudSyncConfig,
    app_config_dir: Option<PathBuf>,
) -> Result<Box<dyn SyncBackend>> {
    let config = config.sanitized();
    anyhow::ensure!(
        config.enabled,
        "cloud sync is disabled — set [cloud-sync] enabled = true to opt in"
    );
    match config.backend.as_str() {
        "local" => {
            let root = app_config_dir
                .context("cannot locate the app config dir for the local sync backend")?
                .join("sync")
                .join("blobs");
            Ok(Box::new(LocalDirBackend::new(root)))
        }
        "webdav" => {
            anyhow::ensure!(
                !config.url.trim().is_empty(),
                "[cloud-sync] backend \"webdav\" requires a url"
            );
            let creds = if config.username.trim().is_empty() {
                None // anonymous endpoint
            } else {
                let password = webdav_password_from_env().with_context(|| {
                    format!(
                        "[cloud-sync] username is set but no WebDAV password — \
                         export {WEBDAV_PASSWORD_ENV} (credentials are never stored in the config file)"
                    )
                })?;
                Some((config.username.clone(), password))
            };
            Ok(Box::new(WebDAVBackend::new(
                &config.url,
                config.timeout_secs,
                creds,
            )?))
        }
        other => anyhow::bail!(
            "unknown [cloud-sync] backend {other:?} (expected \"local\" or \"webdav\")"
        ),
    }
}

/// Phase-1 engine: encrypt → push, pull → decrypt → integrity-check, with the
/// local manifest kept in `staging` and merged newest-wins. No network, no GUI.
pub struct SyncEngine {
    staging: PathBuf,
}

impl SyncEngine {
    pub fn new(staging: impl Into<PathBuf>) -> Self {
        Self {
            staging: staging.into(),
        }
    }

    pub fn staging_dir(&self) -> &Path {
        &self.staging
    }

    /// Seal `plaintext`, push it via `backend`, and record a manifest entry
    /// stamped with the current time. Merges newest-wins into any existing
    /// local manifest so concurrent edits from other machines survive.
    pub async fn push_entry(
        &self,
        backend: &dyn SyncBackend,
        entry_id: &str,
        plaintext: &[u8],
        master: &str,
    ) -> Result<()> {
        let blob = encrypt_blob(plaintext, master)?;
        backend.push(entry_id, &blob).await?;

        let version_ms = chrono::Utc::now().timestamp_millis();
        let entry = ManifestEntry::new(entry_id, plaintext, version_ms);
        let remote = Manifest {
            entries: vec![entry],
        };
        let local = load_manifest(&self.staging)?;
        save_manifest(&self.staging, &Manifest::merge(&local, &remote))?;
        Ok(())
    }

    /// Pull `entry_id`, decrypt with `master`, and verify the plaintext digest
    /// against the manifest. Returns `Ok(None)` when the backend has no blob.
    pub async fn pull_entry(
        &self,
        backend: &dyn SyncBackend,
        entry_id: &str,
        master: &str,
    ) -> Result<Option<Vec<u8>>> {
        let Some(blob) = backend.pull(entry_id).await? else {
            return Ok(None);
        };
        let plaintext = decrypt_blob(&blob, master)?;

        // Integrity check against the manifest when we have an entry for it.
        let manifest = load_manifest(&self.staging)?;
        if let Some(expected) = manifest.entries.iter().find(|e| e.id == entry_id) {
            let digest = hex_lower(&Sha256::digest(&plaintext));
            anyhow::ensure!(
                digest == expected.sha256,
                "synced blob for {entry_id:?} fails plaintext integrity check"
            );
        }
        Ok(Some(plaintext))
    }

    /// Fetch a remote manifest-shaped view and merge it into local staging.
    /// Phase 1 has no remote manifests yet; this is the hook phase 2 uses.
    pub fn merge_remote(&self, remote: &Manifest) -> Result<Manifest> {
        let local = load_manifest(&self.staging)?;
        let merged = Manifest::merge(&local, remote);
        save_manifest(&self.staging, &merged)?;
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::{BufRead, Read, Write};
    use std::sync::{Arc, Mutex};

    const MASTER: &str = "correct-horse-battery-staple";

    #[test]
    fn blob_roundtrip_is_opaque_and_reversible() {
        let plaintext = b"[hosts]\nname = \"srv1\"\nport = 22\n";
        let blob = encrypt_blob(plaintext, MASTER).expect("seal");

        // The envelope is opaque: no plaintext substring may appear.
        assert!(blob.starts_with(&MAGIC));
        assert!(!blob
            .windows(plaintext.len())
            .any(|w| w == plaintext.as_slice()));

        let opened = decrypt_blob(&blob, MASTER).expect("open");
        assert_eq!(opened, plaintext);

        // A wrong passphrase is rejected like corruption (GCM tag fails).
        assert!(decrypt_blob(&blob, "wrong-master").is_err());
    }

    #[test]
    fn tampered_ciphertext_is_detected_by_the_gcm_tag() {
        let blob = encrypt_blob(b"payload-bytes", MASTER).expect("seal");

        // Flip one bit in the ciphertext region (past magic‖salt‖nonce).
        let ct_start = MAGIC.len() + vault::SALT_LEN + vault::NONCE_LEN;
        let mut tampered = blob.clone();
        tampered[ct_start] ^= 0x01;

        match decrypt_blob(&tampered, MASTER) {
            Err(SyncError::DecryptFailed) => {} // expected
            other => panic!("tamper must be rejected, got {other:?}"),
        }

        // Truncated / foreign blobs are structural corruption.
        assert!(matches!(
            decrypt_blob(&blob[..MIN_BLOB_LEN - 1], MASTER),
            Err(SyncError::Corrupted)
        ));
        assert!(matches!(
            decrypt_blob(b"not-a-vsc1-envelope-at-all!!", MASTER),
            Err(SyncError::Corrupted)
        ));
    }

    #[test]
    fn manifest_merge_is_newest_wins_and_deterministic() {
        let local = Manifest {
            entries: vec![
                ManifestEntry::new("hosts", b"local-hosts-v2", 200),
                ManifestEntry::new("settings", b"local-settings-v1", 300),
            ],
        };
        let remote = Manifest {
            entries: vec![
                ManifestEntry::new("hosts", b"remote-hosts-v3", 150), // older: loses
                ManifestEntry::new("settings", b"remote-settings-v2", 400), // newer: wins
                ManifestEntry::new("vault-refs", b"ref-only", 900),   // new entry
            ],
        };

        let merged = Manifest::merge(&local, &remote);
        assert_eq!(
            merged
                .entries
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["hosts", "settings", "vault-refs"], // sorted by id
        );
        assert_eq!(
            merged.entries[0].sha256,
            ManifestEntry::new("hosts", b"local-hosts-v2", 200).sha256
        );
        assert_eq!(merged.entries[1].version_ms, 400);

        // Tie on version: local wins, deterministically (order of inputs swaps
        // without changing the result for strictly-newer cases; for ties the
        // first-seen side — local — is kept).
        let tie = Manifest::merge(&local, &local);
        assert_eq!(tie, local.clone());

        // Merge is commutative in *content*: swapping which manifest is remote
        // only matters through timestamps, never iteration order.
        let swapped = Manifest::merge(&remote, &local);
        let mut a = merged.entries.clone();
        let mut b = swapped.entries.clone();
        a.sort_by(|x, y| x.id.cmp(&y.id).then(x.version_ms.cmp(&y.version_ms)));
        b.sort_by(|x, y| x.id.cmp(&y.id).then(x.version_ms.cmp(&y.version_ms)));
        assert_eq!(a, b);
    }

    #[test]
    fn manifest_persists_as_json_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();

        let manifest = Manifest {
            entries: vec![ManifestEntry::new("hosts", b"payload", 42)],
        };
        save_manifest(path, &manifest).expect("save");

        let raw = std::fs::read_to_string(manifest_path(path)).expect("read raw");
        assert!(raw.contains("\"id\"")); // it really is JSON

        assert_eq!(load_manifest(path).expect("load"), manifest);
        // Missing dir ⇒ default manifest, not an error.
        let empty = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            load_manifest(empty.path()).expect("load"),
            Manifest::default()
        );
    }

    #[tokio::test]
    async fn local_dir_backend_push_pull_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());

        assert!(backend.pull("hosts").await.expect("pull").is_none());

        let blob = encrypt_blob(b"secret-ish bytes", MASTER).expect("seal");
        backend.push("hosts", &blob).await.expect("push");
        assert_eq!(backend.pull("hosts").await.expect("pull"), Some(blob));

        // Unsafe ids are rejected — no path traversal into siblings.
        assert!(backend.push("../evil", b"x").await.is_err());
    }

    #[tokio::test]
    async fn engine_push_then_pull_verifies_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        let backend_dir = dir.path().join("backend");
        let backend = LocalDirBackend::new(backend_dir);
        let engine = SyncEngine::new(&staging);

        engine
            .push_entry(&backend, "hosts", b"hostname = srv\n", MASTER)
            .await
            .expect("push_entry");

        let manifest = load_manifest(&staging).expect("load");
        assert_eq!(manifest.entries.len(), 1);
        assert_eq!(manifest.entries[0].id, "hosts");

        let pulled = engine
            .pull_entry(&backend, "hosts", MASTER)
            .await
            .expect("pull_entry")
            .expect("blob present");
        assert_eq!(pulled, b"hostname = srv\n");

        // Wrong master ⇒ decrypt failure surfaces as an error, not garbage.
        assert!(engine.pull_entry(&backend, "hosts", "wrong").await.is_err());
    }

    // -----------------------------------------------------------------------
    // Phase 2 — WebDAV backend tests. Fully network-independent: a minimal
    // HTTP/1.1 mock server runs on a loopback TcpListener in-process (std only,
    // no test-only crates), so the round trip exercises the real reqwest code
    // path against `127.0.0.1`.
    // -----------------------------------------------------------------------

    /// In-process mock WebDAV store: PUT stores an object under its path, GET
    /// serves it (404 when absent). Optionally requires Basic auth and/or
    /// answers every request with a fixed error status.
    struct MockWebDAV {
        base_url: String,
        store: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    }

    fn spawn_mock_webdav(
        user: Option<&str>,
        pass: Option<&str>,
        fail_with: Option<u16>,
    ) -> MockWebDAV {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock WebDAV on loopback");
        let port = listener.local_addr().expect("mock port").port();
        let store: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let expected_auth = match (user, pass) {
            (Some(u), Some(p)) => Some(format!(
                "Basic {}",
                b64_encode(format!("{u}:{p}").as_bytes())
            )),
            _ => None,
        };
        let accept_store = Arc::clone(&store);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let store = Arc::clone(&accept_store);
                let auth = expected_auth.clone();
                std::thread::spawn(move || {
                    handle_mock_connection(stream, &store, auth.as_deref(), fail_with)
                });
            }
        });
        MockWebDAV {
            base_url: format!("http://127.0.0.1:{port}"),
            store,
        }
    }

    fn handle_mock_connection(
        mut stream: std::net::TcpStream,
        store: &Mutex<BTreeMap<String, Vec<u8>>>,
        expected_auth: Option<&str>,
        fail_with: Option<u16>,
    ) {
        let mut reader =
            std::io::BufReader::new(stream.try_clone().expect("clone mock connection"));
        loop {
            let mut request_line = String::new();
            match reader.read_line(&mut request_line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let mut content_length = 0usize;
            let mut authorization: Option<String> = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end();
                if trimmed.is_empty() {
                    break; // end of headers
                }
                if let Some((name, value)) = trimmed.split_once(':') {
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => content_length = value.trim().parse().unwrap_or(0),
                        "authorization" => authorization = Some(value.trim().to_string()),
                        _ => {}
                    }
                }
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 && reader.read_exact(&mut body).is_err() {
                break;
            }

            let (status, payload): (u16, Vec<u8>) = if let Some(code) = fail_with {
                (code, Vec::new()) // simulate an outage / server error
            } else if expected_auth.is_some() && authorization.as_deref() != expected_auth {
                (401, Vec::new())
            } else {
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");
                let key = path.trim_start_matches('/').to_string();
                match method {
                    "PUT" => {
                        store.lock().expect("mock store").insert(key, body);
                        (201, Vec::new())
                    }
                    "GET" => match store.lock().expect("mock store").get(&key).cloned() {
                        Some(bytes) => (200, bytes),
                        None => (404, Vec::new()),
                    },
                    _ => (405, Vec::new()),
                }
            };
            if write_mock_response(&mut stream, status, &payload).is_err() {
                break;
            }
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    fn write_mock_response(
        stream: &mut std::net::TcpStream,
        status: u16,
        body: &[u8],
    ) -> std::io::Result<()> {
        let reason = match status {
            200 => "OK",
            201 => "Created",
            401 => "Unauthorized",
            404 => "Not Found",
            405 => "Method Not Allowed",
            503 => "Service Unavailable",
            _ => "Status",
        };
        write!(
            stream,
            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        stream.flush()
    }

    /// Tiny standard base64 encoder — the mock only needs it to build the one
    /// expected `Authorization` header, so no new crate enters for a test.
    fn b64_encode(input: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in input.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
            let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[n as usize & 63] as char);
            }
        }
        match input.len() % 3 {
            1 => out.push_str("=="),
            2 => out.push('='),
            _ => {}
        }
        out
    }

    /// Round trip through the remote backend over the mock server: a missing
    /// entry pulls as `None`, a push lands, and the *server-side* bytes are
    /// exactly the opaque envelope — plaintext never appears (design doc §2).
    #[tokio::test]
    async fn webdav_backend_push_pull_roundtrip_over_mock_server() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = WebDAVBackend::new(&mock.base_url, 30, None).expect("backend");

        // Absent entry ⇒ Ok(None), like LocalDirBackend.
        assert!(backend.pull("hosts").await.expect("pull").is_none());

        let blob = encrypt_blob(b"opaque-ciphertext-stand-in", MASTER).expect("seal");
        backend.push("hosts", &blob).await.expect("push");
        assert_eq!(backend.pull("hosts").await.expect("pull"), Some(blob));

        // Last push wins (design doc §5: one blob per entry, newest replaces).
        let blob2 = encrypt_blob(b"newer-version", MASTER).expect("seal");
        backend.push("hosts", &blob2).await.expect("re-push");
        assert_eq!(
            backend.pull("hosts").await.expect("pull"),
            Some(blob2.clone())
        );

        // The server holds exactly the ciphertext envelope — never plaintext.
        let stored = mock.store.lock().expect("store").get("hosts.vsc1").cloned();
        let stored = stored.expect("stored object");
        assert_eq!(stored, blob2);
        assert!(stored.starts_with(&MAGIC));
    }

    /// The full engine path over the remote transport: seal → PUT → GET →
    /// decrypt → digest check, and a wrong sync key is rejected like corruption.
    #[tokio::test]
    async fn engine_roundtrip_over_webdav_keeps_server_blind() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = WebDAVBackend::new(&mock.base_url, 30, None).expect("backend");

        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        let engine = SyncEngine::new(&staging);

        let plaintext = b"[hosts]\nname = \"srv1\"\nport = 22\n";
        engine
            .push_entry(&backend, "hosts", plaintext, MASTER)
            .await
            .expect("push_entry");

        // What landed on the "server" is opaque: magic envelope, no plaintext.
        let stored = mock
            .store
            .lock()
            .expect("store")
            .get("hosts.vsc1")
            .cloned()
            .expect("object");
        assert!(stored.starts_with(&MAGIC));
        assert!(!stored.windows(plaintext.len()).any(|w| w == plaintext));

        let pulled = engine
            .pull_entry(&backend, "hosts", MASTER)
            .await
            .expect("pull_entry")
            .expect("blob present");
        assert_eq!(pulled, plaintext);

        // Wrong sync key ⇒ decrypt failure surfaces as an error, not garbage.
        assert!(engine
            .pull_entry(&backend, "hosts", "wrong-master")
            .await
            .is_err());
    }

    /// Basic auth is enforced when the endpoint demands it: anonymous access
    /// fails on both push and pull; correct credentials round-trip.
    #[tokio::test]
    async fn webdav_backend_enforces_basic_auth() {
        let mock = spawn_mock_webdav(Some("syncuser"), Some("s3cret"), None);

        let anon = WebDAVBackend::new(&mock.base_url, 30, None).expect("anon backend");
        assert!(anon.push("hosts", b"x").await.is_err()); // 401 → error
        assert!(anon.pull("hosts").await.is_err());

        let authed = WebDAVBackend::new(
            &mock.base_url,
            30,
            Some((String::from("syncuser"), String::from("s3cret"))),
        )
        .expect("auth backend");
        authed
            .push("hosts", b"blob")
            .await
            .expect("push with creds");
        assert_eq!(
            authed.pull("hosts").await.expect("pull"),
            Some(b"blob".to_vec())
        );
    }

    /// Non-404 HTTP failures surface as errors — a server outage is never
    /// mistaken for "no blob present".
    #[tokio::test]
    async fn webdav_backend_server_errors_surface() {
        let mock = spawn_mock_webdav(None, None, Some(503));
        let backend = WebDAVBackend::new(&mock.base_url, 30, None).expect("backend");

        let err = backend
            .push("hosts", b"x")
            .await
            .expect_err("push must fail on 503");
        assert!(
            err.to_string().contains("503"),
            "error should carry the status: {err:#}"
        );
        assert!(backend.pull("hosts").await.is_err());
    }

    /// Malformed endpoints are rejected at construction, and unsafe entry ids
    /// are rejected before any request leaves — the same namespace rule as
    /// LocalDirBackend (design doc §3).
    #[test]
    fn webdav_backend_rejects_invalid_urls_at_construction() {
        assert!(WebDAVBackend::new("ftp://files.example/dav", 30, None).is_err());
        assert!(WebDAVBackend::new("not a url", 30, None).is_err());
        assert!(WebDAVBackend::new("", 30, None).is_err());
    }

    #[tokio::test]
    async fn webdav_backend_rejects_unsafe_entry_ids_before_network() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = WebDAVBackend::new(&mock.base_url, 30, None).expect("backend");

        // Traversal and foreign ids never reach the server.
        assert!(backend.push("../evil", b"x").await.is_err());
        assert!(backend.pull("../evil").await.is_err());
        assert!(backend.push("a..b", b"x").await.is_err());
        assert!(backend.push("", b"x").await.is_err());
        assert!(mock.store.lock().expect("store").is_empty());
    }

    /// The `[cloud-sync]` factory: disabled ⇒ refused, unknown backend ⇒
    /// refused, webdav without a URL ⇒ refused, username without the env
    /// password ⇒ refused (credentials never come from the config file).
    #[test]
    fn backend_from_config_selection_and_guards() {
        let mut cfg = CloudSyncConfig::default();
        assert!(backend_from_config(&cfg).is_err()); // disabled by default

        cfg.enabled = true;
        cfg.backend = "s3".to_string(); // not implemented in this phase
        assert!(backend_from_config(&cfg).is_err());

        cfg.backend = "webdav".to_string();
        assert!(backend_from_config(&cfg).is_err()); // missing url
        cfg.url = "http://127.0.0.1:9/valkyrie".to_string();
        cfg.username = "alice".to_string();
        std::env::set_var(WEBDAV_PASSWORD_ENV, ""); // deterministic: no password set
        assert!(backend_from_config(&cfg).is_err()); // username needs the env password

        // The offline local backend constructs without touching the network.
        // Inject a temporary config root: CI runners (notably Windows) are not
        // guaranteed to expose HOME/APPDATA to the test process.
        let temp = tempfile::tempdir().expect("temporary config root");
        cfg.backend = "local".to_string();
        assert!(backend_from_config_with_config_dir(&cfg, Some(temp.path().to_path_buf())).is_ok());
    }
}
