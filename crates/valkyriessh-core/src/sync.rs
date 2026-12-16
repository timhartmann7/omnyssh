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
//!
//! Reliability (issue #85): every manifest and local-blob replacement is an
//! atomic temp-file + `fsync` + rename in the *same* directory, leftover temp
//! files from crashed writes are removed deterministically before the next
//! replacement, and each [`SyncEngine::push_entry`] runs as one serialized
//! transaction per staging root so overlapping syncs cannot interleave a
//! manifest read-modify-write or desynchronize blob and digest.
//!
//! Remote manifests (issue #97): every push additionally mirrors the merged
//! local manifest to the backend under the reserved entry id [`MANIFEST_ENTRY`],
//! sealed with the same sync key as ordinary blobs — the remote store only ever
//! sees ciphertext, so a server stays blind to ids, versions and digests.
//! [`SyncEngine::fetch_remote_manifest`] pulls that mirror back (absent,
//! undecryptable or malformed ⇒ `Ok(None)`, a first device never blocks a
//! second) and [`SyncEngine::sync_with_backend`] does fetch-merge-push in one
//! call: the preview→confirm flow then plans against *remote* state, not just
//! local staging. The mirror write is conflict-safe (issue #102): it reads the
//! remote manifest with a version token and writes back conditionally, so two
//! devices racing to mirror can never clobber each other's entries.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::config::app_config::CloudSyncConfig;
use crate::config::vault;

/// Blob magic prefix: "VSC1" (ValkyrieSSH cloud sync, format version 1).
const MAGIC: [u8; 4] = *b"VSC1";
/// Header (magic ‖ salt ‖ nonce) plus the GCM tag over an empty payload.
const MIN_BLOB_LEN: usize = MAGIC.len() + vault::SALT_LEN + vault::NONCE_LEN + 16;

/// Filename of the persisted manifest inside a staging directory.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Reserved entry id under which the merged manifest itself travels (issue #97).
/// Sealed like any blob, so the remote store never sees ids/versions/digests in
/// the clear. Passes [`crate::user_sync::validate_entry_id`] and is rejected as
/// a *payload* entry by the user-sync allowlist — it exists only for manifest
/// mirroring, never for user data.
pub const MANIFEST_ENTRY: &str = "manifest";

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

/// Cheap structural check: do these bytes look like a sealed `VSC1` envelope?
/// No key material is involved — listing surfaces use it to skip interrupted or
/// structurally corrupt writes without paying argon2 per candidate. It is not
/// an integrity proof; [`decrypt_blob`] remains the only way to trust contents.
pub fn is_sealed_blob(blob: &[u8]) -> bool {
    blob.len() >= MIN_BLOB_LEN && blob.starts_with(&MAGIC)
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
    /// Delete marker (phase 3, issue #66): this entry was removed on the
    /// machine that stamped it. A tombstone carries no digest — the empty
    /// string is a placeholder, never verified against a blob. Newest-wins
    /// merge treats a tombstone exactly like any newer version, so deletions
    /// propagate across devices; the remote ciphertext blob itself is left in
    /// place (the manifest is the authority on "deleted", not the object store).
    #[serde(default)]
    pub deleted: bool,
}

impl ManifestEntry {
    /// Build an entry from its plaintext; the digest and id are derived here.
    pub fn new(id: impl Into<String>, plaintext: &[u8], version_ms: i64) -> Self {
        let digest = Sha256::digest(plaintext);
        Self {
            id: id.into(),
            version_ms,
            sha256: hex_lower(&digest),
            deleted: false,
        }
    }

    /// A deletion marker for `entry_id` stamped at `version_ms`: no payload,
    /// no digest (phase 3 tombstone semantics — design doc §5).
    pub fn deleted(id: impl Into<String>, version_ms: i64) -> Self {
        Self {
            id: id.into(),
            version_ms,
            sha256: String::new(),
            deleted: true,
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

// ---------------------------------------------------------------------------
// Atomic replacement + transaction serialization (issue #85).
// ---------------------------------------------------------------------------

/// Deterministic temp-file path for atomically replacing `target`: same
/// directory, `<file name>.tmp` suffix. The fixed name means a leftover from
/// a crashed write is always found and removed before the next replacement —
/// cleanup never has to guess, and garbage can never accumulate.
fn temp_path_for(target: &Path) -> PathBuf {
    let mut name = target
        .file_name()
        .unwrap_or(target.as_os_str())
        .to_os_string();
    name.push(".tmp");
    target.with_file_name(name)
}

/// Best-effort removal, used for stale crash leftovers and failure cleanup:
/// it only ever touches the deterministic temp name of a known target, never
/// a live manifest or blob.
fn remove_quiet(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Restrictive permissions (0600) for files we are about to rename into place:
/// sync staging holds digests and ciphertext, so on unix it should never be
/// world-readable. No-op elsewhere (Windows inherits the user profile ACL).
fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Atomically replace `target` with `bytes`: write a same-directory temp file,
/// fsync it, then rename into place — atomic on every mainstream filesystem.
/// A crash or disk-full at any point leaves either the old content or the new
/// one intact, never a torn intermediate (issue #85); the temp handle is fully
/// dropped before the rename so Windows cannot hold it open.
/// Crate-visible (phase 3): [`crate::user_sync`] applies imported cloud state
/// to local files (`hosts.toml`, staging metadata) through the same atomic
/// replacement — an interrupted import can never leave a torn local file.
pub(crate) fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<()> {
    let dir = target
        .parent()
        .with_context(|| format!("sync file {} has no parent directory", target.display()))?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating staging dir {}", dir.display()))?;
    let tmp = temp_path_for(target);
    remove_quiet(&tmp); // stale leftover from a crashed write — safe to discard
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("writing sync temp file {}", tmp.display()))?;
    restrict_permissions(&tmp);
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?; // durability *before* the rename: no torn replacement
        Ok(())
    })();
    drop(file); // release the handle before cleanup/rename (Windows share rules)
    if let Err(e) = result {
        remove_quiet(&tmp);
        return Err(e).with_context(|| format!("writing sync temp file {}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        remove_quiet(&tmp);
        return Err(e).with_context(|| format!("replacing sync file {}", target.display()));
    }
    Ok(())
}

/// Per-root transaction locks (issue #85): one `tokio::sync::Mutex` per staging
/// directory, shared by every [`SyncEngine`] in the process that points at it.
/// Holding it across a whole push makes remote PUT + manifest read/merge/write
/// a single serialized transaction, so two overlapping syncs can never drop an
/// entry or interleave their digests with blobs. The registry is keyed by the
/// canonicalized path; entries are never evicted (bounded by distinct roots).
static ROOT_LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn transaction_lock(root: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let registry = ROOT_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    // Poison here is benign: the guard only protects a table of mutexes.
    let mut locks = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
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

/// Persist the manifest as pretty-printed JSON under `dir`, atomically:
/// temp file + fsync + rename (issue #85), so a failure can never leave an
/// invalid/partial manifest behind — readers always see the previous version.
pub fn save_manifest(dir: &Path, manifest: &Manifest) -> Result<()> {
    let text = serde_json::to_string_pretty(manifest).context("serializing sync manifest")?;
    atomic_write_file(&manifest_path(dir), text.as_bytes())
}

// ---------------------------------------------------------------------------
// Backend trait + local-directory implementation (tests / phase-1 dry runs).
// ---------------------------------------------------------------------------

/// Where blobs travel. The design keeps this generic so WebDAV and S3 backends
/// are drop-in later: implementations only ever see opaque ciphertext.
///
/// Issue #102: alongside plain [`SyncBackend::push`] / [`SyncBackend::pull`],
/// the trait carries *versioned* reads and conditional writes so the shared
/// manifest mirror can be merged without losing concurrent updates.
#[async_trait]
pub trait SyncBackend: Send + Sync {
    /// Store `blob` for `entry_id`, overwriting any previous version.
    async fn push(&self, entry_id: &str, blob: &[u8]) -> Result<()>;
    /// Fetch the stored blob for `entry_id`, or `Ok(None)` if absent.
    async fn pull(&self, entry_id: &str) -> Result<Option<Vec<u8>>>;
    /// Fetch the stored blob together with its version token (issue #102), or
    /// `Ok(None)` when no blob exists yet. The token is opaque backend state —
    /// a WebDAV `ETag`, or for [`LocalDirBackend`] the content hash — fed back
    /// to [`SyncBackend::push_conditional`]. `StoredBlob::etag` is `None` when
    /// the server exposes no versioning; callers then degrade to unconditional
    /// writes rather than pretending to detect races.
    async fn pull_versioned(&self, entry_id: &str) -> Result<Option<StoredBlob>>;
    /// Conditional write (issue #102): store `blob` only while the remote is
    /// still in the state the caller observed — `expected` is the token from
    /// [`SyncBackend::pull_versioned`], or `None` when nothing existed at
    /// observation time. Returns `Ok(true)` when the write landed, `Ok(false)`
    /// when another writer won the race (the caller must re-read and re-merge;
    /// a lost race is never reported as success). Backends whose server ignores
    /// preconditions overwrite unconditionally and return `Ok(true)`.
    async fn push_conditional(
        &self,
        entry_id: &str,
        blob: &[u8],
        expected: Option<&str>,
    ) -> Result<bool>;
}

/// A versioned view of a stored blob (issue #102): the bytes plus the opaque
/// token that identifies exactly this version on the backend. `etag == None`
/// means "present, but this backend/server exposes no versioning" — such a
/// backend cannot detect concurrent writers and degrades to last-writer-wins.
#[derive(Debug, Clone)]
pub struct StoredBlob {
    pub etag: Option<String>,
    pub bytes: Vec<u8>,
}

/// Plain-directory backend: one file per entry under a root folder. Used by
/// tests and as the phase-1 "offline dry run" target before real transports.
/// Blob writes are atomic (same-directory temp + fsync + rename, issue #85)
/// and serialized per instance, so concurrent pushes of the same entry can
/// never fight over the deterministic temp name.
pub struct LocalDirBackend {
    root: PathBuf,
    write_lock: tokio::sync::Mutex<()>,
}

impl LocalDirBackend {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            write_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Reject ids that are not safe path components — the same rule any remote
    /// backend will need (no traversal into sibling keys).
    fn blob_path(&self, entry_id: &str) -> Result<PathBuf> {
        validate_entry_id(entry_id)?;
        Ok(self.root.join(format!("{entry_id}.vsc1")))
    }

    /// Store atomically at `path` — callers must hold [`Self::write_lock`].
    /// Deterministic temp name in the same directory, fsync, then rename
    /// (issue #85): an interrupted write can never leave a truncated blob; the
    /// previous version survives any failure.
    async fn store_at(&self, path: &Path, blob: &[u8]) -> Result<()> {
        tokio::fs::create_dir_all(&self.root).await?;
        let tmp = temp_path_for(path);
        let _ = tokio::fs::remove_file(&tmp).await; // stale crash leftover: discard
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await
            .with_context(|| format!("writing sync blob temp file {}", tmp.display()))?;
        restrict_permissions(&tmp); // brief synchronous call: one metadata op
        let result = async {
            file.write_all(blob).await?;
            file.sync_all().await?; // durability before the rename
            Ok::<(), anyhow::Error>(())
        }
        .await;
        drop(file); // release the handle before cleanup/rename (Windows share rules)
        if let Err(e) = result {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e).with_context(|| format!("pushing sync blob to {}", path.display()));
        }
        if let Err(e) = tokio::fs::rename(&tmp, path).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e).context(format!("replacing sync blob {}", path.display()));
        }
        Ok(())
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
        let _write = self.write_lock.lock().await;
        self.store_at(&path, blob).await
    }

    async fn pull(&self, entry_id: &str) -> Result<Option<Vec<u8>>> {
        let path = self.blob_path(entry_id)?;
        match tokio::fs::read(&path).await {
            Ok(blob) => Ok(Some(blob)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context(format!("pulling sync blob {}", path.display())),
        }
    }

    /// Version token is the content hash (issue #102): two writers can only
    /// disagree about a version when the stored bytes actually differ.
    async fn pull_versioned(&self, entry_id: &str) -> Result<Option<StoredBlob>> {
        let Some(bytes) = self.pull(entry_id).await? else {
            return Ok(None);
        };
        Ok(Some(StoredBlob {
            etag: Some(hex_lower(&Sha256::digest(&bytes))),
            bytes,
        }))
    }

    /// Compare-and-store under the write lock that guards every other write, so
    /// the check and the replacement are one atomic step per backend instance.
    async fn push_conditional(
        &self,
        entry_id: &str,
        blob: &[u8],
        expected: Option<&str>,
    ) -> Result<bool> {
        let path = self.blob_path(entry_id)?;
        let _write = self.write_lock.lock().await;
        let observed: Option<String> = match tokio::fs::read(&path).await {
            Ok(bytes) => Some(hex_lower(&Sha256::digest(&bytes))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(e).context(format!("checking sync blob {}", path.display()));
            }
        };
        if observed.as_deref() != expected {
            return Ok(false); // lost the race: state changed since the caller's read
        }
        self.store_at(&path, blob).await?;
        Ok(true)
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
        let host = url
            .host_str()
            .context("cloud-sync URL must include a host")?;
        anyhow::ensure!(
            url.username().is_empty() && url.password().is_none(),
            "cloud-sync credentials must not be embedded in the URL; use the configured username and environment password"
        );
        // Basic authentication is reusable: never send it over cleartext HTTP
        // to a remote server. Plain HTTP is permitted only for local loopback
        // endpoints used by local deployments and tests.
        // URL::host_str() retains brackets around IPv6 literals on
        // supported url crate versions; strip them before parsing the address.
        let ip_host = host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(host);
        let is_loopback = host.eq_ignore_ascii_case("localhost")
            || ip_host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback());
        anyhow::ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && is_loopback),
            "cloud-sync remote endpoints must use HTTPS"
        );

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

    async fn pull_versioned(&self, entry_id: &str) -> Result<Option<StoredBlob>> {
        let url = self.object_url(entry_id)?;
        let request = self.with_basic_auth(self.client.get(url.as_str()));
        let response = request
            .send()
            .await
            .context("cloud-sync versioned pull failed")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None); // "no blob for this entry yet" — not an error.
        }
        anyhow::ensure!(
            response.status().is_success(),
            "cloud-sync versioned pull from {url} returned HTTP {}",
            response.status().as_u16()
        );
        // Servers that send no ETag expose no versioning: report `None` and let
        // callers degrade to unconditional writes instead of fake race detection.
        // Read headers before the body consumes the response.
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let bytes = response
            .bytes()
            .await
            .context("reading cloud-sync response body")?;
        Ok(Some(StoredBlob {
            etag,
            bytes: bytes.to_vec(),
        }))
    }

    async fn push_conditional(
        &self,
        entry_id: &str,
        blob: &[u8],
        expected: Option<&str>,
    ) -> Result<bool> {
        let url = self.object_url(entry_id)?;
        // RFC 4915 preconditions (issue #102): `If-Match` carries the observed
        // version token; nothing observed means create-only-if-absent. Servers
        // that ignore preconditions overwrite unconditionally — a documented
        // degradation, never a false conflict signal.
        let builder = match expected {
            Some(etag) => self
                .client
                .put(url.as_str())
                .header(reqwest::header::IF_MATCH, etag),
            None => self
                .client
                .put(url.as_str())
                .header(reqwest::header::IF_NONE_MATCH, "*"),
        };
        let response = self
            .with_basic_auth(builder)
            .body(blob.to_vec())
            .send()
            .await
            .context("cloud-sync conditional push failed")?;
        if response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Ok(false); // another writer landed first — re-read and re-merge
        }
        anyhow::ensure!(
            response.status().is_success(),
            "cloud-sync conditional push to {url} returned HTTP {}",
            response.status().as_u16()
        );
        Ok(true)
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
/// Each [`Self::push_entry`] is one serialized transaction per staging root
/// (issue #85): remote PUT and manifest read/merge/write happen under a
/// per-root lock shared by every engine instance in the process, so two
/// overlapping syncs can neither drop entries nor interleave digests with
/// blobs. [`Self::pull_entry`] needs no lock: the manifest is replaced by an
/// atomic rename, so a read always sees exactly one complete version.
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
    /// Runs as one serialized transaction per staging root (issue #85): the
    /// remote PUT and the manifest read/merge/write cannot interleave with
    /// another push, and a failed manifest commit surfaces as an error rather
    /// than silently disagreeing with the stored blob.
    pub async fn push_entry(
        &self,
        backend: &dyn SyncBackend,
        entry_id: &str,
        plaintext: &[u8],
        master: &str,
    ) -> Result<()> {
        // Sealing is pure CPU work — keep it outside the transaction lock.
        let blob = encrypt_blob(plaintext, master)?;
        let lock = transaction_lock(&self.staging);
        let _transaction = lock.lock().await;
        backend.push(entry_id, &blob).await?;

        let local = load_manifest(&self.staging)?;
        // Strictly newer than any existing entry for this id, even when two
        // pushes land in the same millisecond — the newest-wins merge then
        // always picks *this* push's digest, matching the blob just stored.
        let version_ms = next_version_ms(&local, entry_id);
        let entry = ManifestEntry::new(entry_id, plaintext, version_ms);
        let remote = Manifest {
            entries: vec![entry],
        };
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
    /// Serialized under the same per-root transaction lock as [`Self::push_entry`]
    /// (issue #85), so it cannot interleave with a concurrent push.
    pub async fn merge_remote(&self, remote: &Manifest) -> Result<Manifest> {
        let lock = transaction_lock(&self.staging);
        let _transaction = lock.lock().await;
        let local = load_manifest(&self.staging)?;
        let merged = Manifest::merge(&local, remote);
        save_manifest(&self.staging, &merged)?;
        Ok(merged)
    }

    /// Record a deletion (phase 3 tombstones, issue #66): the local manifest's
    /// entry for `entry_id` is *replaced* by a delete marker stamped strictly
    /// newer than any existing version, under the same per-root transaction
    /// lock as [`Self::push_entry`]. The remote blob is deliberately left in
    /// place — newest-wins merge propagates the tombstone, and other devices
    /// apply it by clearing their local copy ([`crate::user_sync`]).
    pub async fn push_tombstone(&self, entry_id: &str) -> Result<()> {
        validate_entry_id(entry_id)?;
        let lock = transaction_lock(&self.staging);
        let _transaction = lock.lock().await;
        let local = load_manifest(&self.staging)?;
        let version_ms = next_version_ms(&local, entry_id);
        let mut entries: Vec<ManifestEntry> = local
            .entries
            .into_iter()
            .filter(|e| e.id != entry_id)
            .collect();
        entries.push(ManifestEntry::deleted(entry_id, version_ms));
        save_manifest(&self.staging, &Manifest { entries })?;
        Ok(())
    }

    /// Mirror the current merged local manifest to the backend under
    /// [`MANIFEST_ENTRY`], sealed with `master` like every other blob (issue
    /// #97). Conflict-safe (issue #102): each attempt re-reads the remote
    /// mirror with its version token, merges newest-wins into local staging,
    /// and writes back *only if* the remote is unchanged since that read — two
    /// devices racing to mirror can never clobber each other's entries. A lost
    /// race re-reads and retries (bounded). Best-effort by contract: a failed
    /// mirror push is reported as an error to the caller, but ordinary entry
    /// pushes never depend on it — the mirror is what makes *other devices'*
    /// previews true, so its loss degrades freshness, never correctness.
    /// Public for the tracked push exits in [`crate::user_sync`] (issue #122):
    /// they publish the mirror themselves after per-entry tracking instead of
    /// riding [`Self::sync_with_backend`].
    pub async fn push_manifest_mirror(
        &self,
        backend: &dyn SyncBackend,
        master: &str,
    ) -> Result<()> {
        const MAX_RACES: u32 = 6;
        for attempt in 1..=MAX_RACES {
            // 1. Read the remote mirror together with its version token.
            let seen = backend.pull_versioned(MANIFEST_ENTRY).await?;

            // 2. Merge newest-wins into local staging under the per-root lock.
            //    Fail-closed: a remote mirror that cannot be decrypted or parsed
            //    (wrong session key, corruption, malformed JSON) is *never*
            //    overwritten — losing a mirror degrades freshness (contract),
            //    but clobbering one would silently destroy the other device's
            //    entries.
            let mut unreadable_remote = false;
            let merged = {
                let lock = transaction_lock(&self.staging);
                let _transaction = lock.lock().await;
                let local = load_manifest(&self.staging)?;
                match seen.as_ref() {
                    None => local, // first device: seed the mirror from local state
                    Some(stored) => match decrypt_blob(&stored.bytes, master) {
                        Ok(plaintext) => match serde_json::from_slice::<Manifest>(&plaintext) {
                            Ok(remote) => Manifest::merge(&local, &remote),
                            Err(_) => {
                                unreadable_remote = true;
                                local
                            }
                        },
                        Err(_) => {
                            unreadable_remote = true;
                            local
                        }
                    },
                }
            };
            if unreadable_remote {
                return Ok(()); // degrade: skip mirroring this round, never clobber
            }

            let plaintext = serde_json::to_vec(&merged).context("serializing manifest mirror")?;
            // Sealing is pure CPU work — keep it outside the transaction lock.
            let blob = encrypt_blob(&plaintext, master)?;
            let expected = seen.as_ref().and_then(|stored| stored.etag.as_deref());
            if backend
                .push_conditional(MANIFEST_ENTRY, &blob, expected)
                .await?
            {
                return Ok(()); // written without losing a race
            }

            // 3. Lost the race: another device mirrored between our read and our
            //    write. Back off briefly and retry against the fresh remote state.
            tokio::time::sleep(std::time::Duration::from_millis(10 * u64::from(attempt))).await;
        }
        anyhow::bail!(
            "manifest mirror lost {MAX_RACES} consecutive write races — run the sync again"
        );
    }

    /// Pull the remote manifest mirror and decrypt it (issue #97). `Ok(None)`
    /// means "no mirror yet, or nothing usable behind this key" — absent, wrong
    /// session key, corruption *and* malformed plaintext all degrade to
    /// `None` with one fail-closed contract (issue #102): a first device never
    /// blocks a second, and preview simply falls back to local staging state.
    /// The plaintext is the JSON [`Manifest`] another machine last mirrored; it
    /// is *not* trusted as more than a merge candidate (newest-wins per entry
    /// keeps it honest).
    pub async fn fetch_remote_manifest(
        &self,
        backend: &dyn SyncBackend,
        master: &str,
    ) -> Result<Option<Manifest>> {
        let Some(blob) = backend.pull(MANIFEST_ENTRY).await? else {
            return Ok(None); // no mirror stored yet — nothing to fetch
        };
        let plaintext = match decrypt_blob(&blob, master) {
            Ok(plaintext) => plaintext,
            Err(_) => return Ok(None), // wrong key or corrupt mirror: degrade, don't block
        };
        match serde_json::from_slice::<Manifest>(&plaintext) {
            Ok(remote) => Ok(Some(remote)),
            // Malformed plaintext (issue #102): the documented fallback is total —
            // degrade to local-only preview exactly like corruption, never error.
            Err(_) => Ok(None),
        }
    }

    /// One-call sync round trip (issue #97): fetch the remote manifest mirror,
    /// merge it newest-wins into local staging, then push this machine's
    /// entries *and* re-mirror the merged manifest. Returns the merged manifest
    /// so callers can preview against true remote state instead of only local
    /// staging. The fetch runs before any lock is taken; the merge and mirror
    /// ride the same per-root transaction discipline as [`Self::push_entry`].
    pub async fn sync_with_backend(
        &self,
        backend: &dyn SyncBackend,
        master: &str,
        entries: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Manifest> {
        // 1. Remote state first — so the merge below sees what other devices did.
        if let Some(remote) = self.fetch_remote_manifest(backend, master).await? {
            self.merge_remote(&remote).await?;
        }
        // 2. This machine's entries (each push_entry merges newest-wins locally).
        for (id, plaintext) in entries {
            self.push_entry(backend, id, plaintext, master).await?;
        }
        // 3. Mirror the merged manifest so the next device's preview is true.
        self.push_manifest_mirror(backend, master).await?;
        load_manifest(&self.staging)
    }
}

/// Next `version_ms` for `entry_id`: the current time, but strictly newer than
/// any existing local entry with the same id (issue #85 — two pushes inside one
/// millisecond must still order deterministically so newest-wins picks the
/// blob that was actually stored last).
fn next_version_ms(current: &Manifest, entry_id: &str) -> i64 {
    let now = chrono::Utc::now().timestamp_millis();
    let bumped = current
        .entries
        .iter()
        .filter(|e| e.id == entry_id)
        .map(|e| e.version_ms.saturating_add(1))
        .max();
    bumped.map_or(now, |v| now.max(v))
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
        assert!(WebDAVBackend::new("http://dav.example.org/valkyrie", 30, None).is_err());
        assert!(
            WebDAVBackend::new("https://alice:secret@dav.example.org/valkyrie", 30, None).is_err()
        );
        assert!(WebDAVBackend::new("not a url", 30, None).is_err());
        assert!(WebDAVBackend::new("", 30, None).is_err());
        // Loopback HTTP remains available for local deployments/tests.
        assert!(WebDAVBackend::new("http://localhost:8080/dav", 30, None).is_ok());
        assert!(WebDAVBackend::new("http://127.0.0.1:8080/dav", 30, None).is_ok());
        assert!(WebDAVBackend::new("http://[::1]:8080/dav", 30, None).is_ok());
        assert!(WebDAVBackend::new("https://dav.example.org/valkyrie", 30, None).is_ok());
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

    // -----------------------------------------------------------------------
    // Issue #85 — atomic replacement and concurrency-safe manifest updates.
    // -----------------------------------------------------------------------

    /// Two overlapping `push_entry` calls for *different* ids (two separate
    /// engine instances on the same staging root, released together by a
    /// barrier over the mock WebDAV server) must both land: the serialized
    /// transaction can no longer let one manifest write clobber the other.
    #[tokio::test]
    async fn concurrent_pushes_for_different_ids_never_lose_entries() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = Arc::new(WebDAVBackend::new(&mock.base_url, 30, None).expect("backend"));
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        // Two independent engine instances — the lock is per *root*, not
        // per instance, so they still serialize against each other.
        let engine_a = Arc::new(SyncEngine::new(&staging));
        let engine_b = Arc::new(SyncEngine::new(&staging));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));

        let payload_hosts: &[u8] = b"[hosts]\nname = \"srv-a\"\n";
        let payload_settings: &[u8] = b"[settings]\ntheme = \"obsidian\"\n";

        let mut tasks = Vec::new();
        for (engine, id, payload) in [
            (Arc::clone(&engine_a), "hosts", payload_hosts),
            (Arc::clone(&engine_b), "settings", payload_settings),
        ] {
            let backend = Arc::clone(&backend);
            let barrier = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                barrier.wait().await; // both pushes enter the engine together
                engine.push_entry(&*backend, id, payload, MASTER).await
            }));
        }
        for task in tasks {
            task.await.expect("push task").expect("push_entry");
        }

        // Neither entry was lost: both ids and their exact digests are present.
        let manifest = load_manifest(&staging).expect("load");
        assert_eq!(
            manifest
                .entries
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["hosts", "settings"],
            "concurrent pushes must not clobber each other's manifest entry"
        );
        for (id, payload) in [("hosts", payload_hosts), ("settings", payload_settings)] {
            let expected_digest = ManifestEntry::new(id, payload, 0).sha256;
            let entry = manifest.entries.iter().find(|e| e.id == id).expect("entry");
            assert_eq!(
                entry.sha256, expected_digest,
                "digest of {id} must match its payload"
            );
            // And the remote blob round-trips with a passing integrity check.
            let pulled = engine_a
                .pull_entry(&*backend, id, MASTER)
                .await
                .expect("pull_entry")
                .expect("blob present");
            assert_eq!(pulled, payload);
        }
    }

    /// Two overlapping pushes for the *same* id: whichever version wins last,
    /// the stored blob and the manifest digest must describe the same payload —
    /// serialization removes the PUT/manifest interleaving that used to desync
    /// them, and the monotonic version keeps newest-wins deterministic.
    #[tokio::test]
    async fn concurrent_same_id_pushes_keep_blob_and_digest_consistent() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = Arc::new(WebDAVBackend::new(&mock.base_url, 30, None).expect("backend"));
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        let engine = Arc::new(SyncEngine::new(&staging));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));

        let payload_one: &[u8] = b"version-one-payload\n";
        let payload_two: &[u8] = b"version-two-payload\n";

        let mut tasks = Vec::new();
        for payload in [payload_one, payload_two] {
            let engine = Arc::clone(&engine);
            let backend = Arc::clone(&backend);
            let barrier = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                engine.push_entry(&*backend, "hosts", payload, MASTER).await
            }));
        }
        for task in tasks {
            task.await.expect("push task").expect("push_entry");
        }

        // The pull integrity check passes ⇒ blob and manifest agree; the result
        // is whichever serialized push landed last (either payload is valid).
        let pulled = engine
            .pull_entry(&*backend, "hosts", MASTER)
            .await
            .expect("pull_entry must pass the digest check")
            .expect("blob present");
        assert!(
            pulled == payload_one || pulled == payload_two,
            "pulled blob must be one of the two pushed versions"
        );
    }

    /// Fault injection: a failed manifest replacement (the deterministic temp
    /// name is blocked by a directory, so `create_new` can never succeed)
    /// leaves the previous manifest byte-for-byte intact — the old file only
    /// ever disappears at the atomic rename step.
    #[test]
    fn failed_manifest_write_leaves_previous_manifest_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path();
        let v1 = Manifest {
            entries: vec![ManifestEntry::new("hosts", b"payload-v1", 42)],
        };
        save_manifest(staging, &v1).expect("first save");

        std::fs::create_dir(temp_path_for(&manifest_path(staging)))
            .expect("block the deterministic temp path");
        let v2 = Manifest {
            entries: vec![ManifestEntry::new("hosts", b"payload-v2", 43)],
        };
        assert!(
            save_manifest(staging, &v2).is_err(),
            "replacement must fail loudly"
        );

        // The old manifest survived and still parses.
        assert_eq!(load_manifest(staging).expect("load"), v1);
    }

    /// Same guarantee for local blob replacement: a failed push (temp name
    /// blocked) leaves the previously stored blob untouched.
    #[tokio::test]
    async fn failed_blob_write_leaves_previous_blob_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());
        let blob_a = encrypt_blob(b"blob-a", MASTER).expect("seal");
        backend.push("hosts", &blob_a).await.expect("first push");

        std::fs::create_dir(temp_path_for(&dir.path().join("hosts.vsc1")))
            .expect("block the deterministic temp path");
        let blob_b = encrypt_blob(b"blob-b", MASTER).expect("seal");
        assert!(
            backend.push("hosts", &blob_b).await.is_err(),
            "push must fail loudly"
        );

        assert_eq!(
            backend.pull("hosts").await.expect("pull"),
            Some(blob_a),
            "previous blob must survive a failed replacement"
        );
    }

    /// Leftover temp files from a crashed write are cleaned up deterministically:
    /// the next replacement of the same target removes the stale temp (fixed
    /// name predicate) and renames the fresh content into place.
    #[test]
    fn stale_temp_file_is_cleaned_on_next_manifest_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path();
        let tmp = temp_path_for(&manifest_path(staging));
        std::fs::write(&tmp, b"torn write from a crashed process").expect("stale temp");

        let manifest = Manifest {
            entries: vec![ManifestEntry::new("hosts", b"payload", 7)],
        };
        save_manifest(staging, &manifest).expect("save over stale temp");
        assert!(!tmp.exists(), "stale temp must not survive the replacement");
        assert_eq!(load_manifest(staging).expect("load"), manifest);
    }

    #[tokio::test]
    async fn stale_blob_temp_file_is_cleaned_on_next_push() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());
        let tmp = temp_path_for(&dir.path().join("hosts.vsc1"));
        std::fs::write(&tmp, b"torn blob from a crashed process").expect("stale temp");

        let blob = encrypt_blob(b"fresh-blob", MASTER).expect("seal");
        backend
            .push("hosts", &blob)
            .await
            .expect("push over stale temp");
        assert!(!tmp.exists(), "stale temp must not survive the replacement");
        assert_eq!(backend.pull("hosts").await.expect("pull"), Some(blob));
    }

    // -----------------------------------------------------------------------
    // Issue #97 — remote manifest mirror: engine-level sync + backend ops.
    // -----------------------------------------------------------------------

    /// The manifest mirror is sealed exactly like a blob: what lands on the
    /// server carries the magic envelope and no plaintext entry ids, and the
    /// full push/fetch round-trip reproduces the map byte-for-byte.
    #[tokio::test]
    async fn manifest_mirror_roundtrip_over_webdav_is_server_blind() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = WebDAVBackend::new(&mock.base_url, 30, None).expect("backend");

        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        let engine = SyncEngine::new(&staging);

        // One-call sync: push the entry and mirror the merged manifest.
        let mut entries = BTreeMap::new();
        entries.insert(String::from("hosts"), b"srv1\n".to_vec());
        engine
            .sync_with_backend(&backend, MASTER, &entries)
            .await
            .expect("sync_with_backend");

        let stored = mock
            .store
            .lock()
            .expect("store")
            .get(&format!("{MANIFEST_ENTRY}.vsc1"))
            .cloned()
            .expect("manifest object");
        assert!(
            stored.starts_with(&MAGIC),
            "mirror must be a sealed envelope"
        );
        let text = String::from_utf8_lossy(&stored);
        assert!(!text.contains("hosts"), "plaintext entry ids must not leak");

        let fetched = engine
            .fetch_remote_manifest(&backend, MASTER)
            .await
            .expect("fetch_remote_manifest")
            .expect("mirror present");
        assert_eq!(fetched.entries.len(), 1);
        assert_eq!(fetched.entries[0].id, "hosts");
    }

    /// A wrong sync key on the mirror degrades to `None` (preview falls back to
    /// local staging) — it must never surface as garbage or block the caller.
    #[tokio::test]
    async fn manifest_mirror_wrong_key_is_an_error() {
        let mock = spawn_mock_webdav(None, None, None);
        let backend = WebDAVBackend::new(&mock.base_url, 30, None).expect("backend");
        let dir = tempfile::tempdir().expect("tempdir");
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        let engine = SyncEngine::new(&staging);

        let mut entries = BTreeMap::new();
        entries.insert(String::from("hosts"), b"x\n".to_vec());
        engine
            .sync_with_backend(&backend, MASTER, &entries)
            .await
            .expect("sync_with_backend");

        assert!(engine
            .fetch_remote_manifest(&backend, "wrong-master")
            .await
            .expect("degrades to None, not an error")
            .is_none());
    }

    /// Absent mirror ⇒ `None`, not an error — a fresh account has no manifest yet.
    #[tokio::test]
    async fn manifest_mirror_absent_is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        let engine = SyncEngine::new(&staging);

        assert!(engine
            .fetch_remote_manifest(&backend, MASTER)
            .await
            .expect("absent fetch")
            .is_none());
    }

    // -----------------------------------------------------------------------
    // Issue #102 — conflict-safe mirror protocol: versioned reads, conditional
    // writes, and the fail-closed malformed-mirror contract.
    // -----------------------------------------------------------------------

    /// Conditional-write semantics of a versioned backend: a write carrying a
    /// stale version token must conflict instead of clobbering, and create-only-
    /// if-absent must refuse once the object exists.
    #[tokio::test]
    async fn conditional_writes_detect_concurrent_overwrites() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());

        assert!(backend
            .pull_versioned("hosts")
            .await
            .expect("pull")
            .is_none());
        // Create-if-absent: the "saw nothing" write only succeeds while still absent.
        assert!(backend
            .push_conditional("hosts", b"v1", None)
            .await
            .expect("conditional create"));

        let seen = backend
            .pull_versioned("hosts")
            .await
            .expect("versioned pull")
            .expect("present");
        let etag = seen.etag.expect("local backend versions by content hash");

        // A rival writer lands between our read and our write...
        backend.push("hosts", b"v2").await.expect("rival write");
        assert!(
            !backend
                .push_conditional("hosts", b"mine", Some(&etag))
                .await
                .expect("conditional write"),
            "a stale version token must conflict, never clobber"
        );

        // ...and the retry against the fresh version succeeds.
        let fresh = backend
            .pull_versioned("hosts")
            .await
            .expect("pull")
            .expect("present");
        assert!(backend
            .push_conditional("hosts", b"mine", fresh.etag.as_deref())
            .await
            .expect("conditional retry"));
        assert_eq!(
            backend.pull("hosts").await.expect("pull"),
            Some(b"mine".to_vec())
        );

        // A write that expected absence must also conflict once the object exists.
        assert!(!backend
            .push_conditional("hosts", b"clobber", None)
            .await
            .expect("conditional absent"));
    }

    /// Issue #102 regression — the concurrent-writer race: two devices with
    /// their own staging roots sync into one shared remote at the same time.
    /// Whichever mirror write lands second must re-read, merge and write again,
    /// so *both* entry ids survive in the final remote manifest.
    #[tokio::test]
    async fn two_writers_race_never_lose_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());

        let staging_a = dir.path().join("staging-a");
        let staging_b = dir.path().join("staging-b");
        std::fs::create_dir_all(&staging_a).expect("staging a");
        std::fs::create_dir_all(&staging_b).expect("staging b");
        let engine_a = SyncEngine::new(&staging_a);
        let engine_b = SyncEngine::new(&staging_b);

        let mut entries_a = BTreeMap::new();
        entries_a.insert(String::from("hosts"), b"srv-a\n".to_vec());
        let mut entries_b = BTreeMap::new();
        entries_b.insert(String::from("settings"), b"[thresholds]\n".to_vec());

        // Both round trips run concurrently: each fetches the (initially empty)
        // remote state, pushes its entry, then mirrors — exactly the interleaving
        // that used to let the second mirror PUT clobber the first device's entry.
        let (result_a, result_b) = tokio::join!(
            engine_a.sync_with_backend(&backend, MASTER, &entries_a),
            engine_b.sync_with_backend(&backend, MASTER, &entries_b),
        );
        result_a.expect("device A sync");
        result_b.expect("device B sync");

        let stored = backend
            .pull(MANIFEST_ENTRY)
            .await
            .expect("pull mirror")
            .expect("mirror present");
        let mirror: Manifest =
            serde_json::from_slice(&decrypt_blob(&stored, MASTER).expect("open mirror"))
                .expect("mirror JSON");
        let ids: Vec<&str> = mirror
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert!(
            ids.contains(&"hosts") && ids.contains(&"settings"),
            "final remote manifest lost a device's entries: {ids:?}"
        );
    }

    /// Issue #102 — the documented fallback is total: a mirror that decrypts but
    /// is *not* valid manifest JSON degrades to `Ok(None)` exactly like corruption,
    /// so preview falls back to local staging instead of surfacing an error.
    #[tokio::test]
    async fn manifest_mirror_malformed_json_degrades_to_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());
        let blob = encrypt_blob(b"{ not a manifest: [", MASTER).expect("seal");
        backend
            .push(MANIFEST_ENTRY, &blob)
            .await
            .expect("store malformed mirror");

        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        let engine = SyncEngine::new(&staging);
        assert!(engine
            .fetch_remote_manifest(&backend, MASTER)
            .await
            .expect("malformed mirror must degrade, not error")
            .is_none());
    }

    /// Issue #102 — the mirror write path is fail-closed too: when the remote
    /// mirror exists but cannot be opened with this session key, a sync round
    /// skips mirroring instead of overwriting another device's manifest. Mirror
    /// loss degrades freshness (documented); clobbering would lose entries.
    #[tokio::test]
    async fn mirror_push_never_clobbers_an_unreadable_remote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LocalDirBackend::new(dir.path());
        // A device with a *different* session key already mirrored here.
        let foreign = encrypt_blob(
            &serde_json::to_vec(&Manifest::default()).expect("serialize"),
            "other-session-key",
        )
        .expect("seal");
        backend
            .push(MANIFEST_ENTRY, &foreign)
            .await
            .expect("store foreign mirror");

        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).expect("staging dir");
        let engine = SyncEngine::new(&staging);
        let mut entries = BTreeMap::new();
        entries.insert(String::from("hosts"), b"srv\n".to_vec());
        engine
            .sync_with_backend(&backend, MASTER, &entries)
            .await
            .expect("sync round");

        // The foreign mirror survived untouched — still openable only by its own key.
        let stored = backend
            .pull(MANIFEST_ENTRY)
            .await
            .expect("pull")
            .expect("mirror present");
        assert!(
            decrypt_blob(&stored, "other-session-key").is_ok(),
            "foreign mirror must not be clobbered by a device that cannot read it"
        );
    }
}
