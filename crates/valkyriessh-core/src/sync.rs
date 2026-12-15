//! Cloud configuration sync — phase 1 (issue #66). Local, encrypted-blob
//! engine; **no network yet**. See `docs/design/cloud-sync.md`.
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
        let valid = !entry_id.is_empty()
            && entry_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
        if !valid || entry_id.contains("..") {
            anyhow::bail!("invalid sync entry id {entry_id:?}");
        }
        Ok(self.root.join(format!("{entry_id}.vsc1")))
    }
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
}
