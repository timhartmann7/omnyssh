//! Encrypted password vault (issues #100 and #149).
//!
//! `hosts.toml` never holds passwords: `Host::password` is marked
//! `skip_serializing`, so saving hosts scrubs legacy plaintext from disk. The
//! persistent home for secrets is this module — an AES-256-GCM encrypted blob
//! keyed by a master password stretched with argon2id (design decision #12304,
//! option B):
//!
//! - **Blob format** `VSK1` = magic(4) ‖ salt(16) ‖ nonce(12) ‖ ciphertext‖tag(16·N).
//!   The sealed payload is a TOML map of host name → secret. Every re-seal uses a
//!   fresh random nonce with the same per-vault salt; the master password itself
//!   never touches the disk, and a wrong master is indistinguishable from
//!   corruption (the GCM tag fails either way).
//! - **KDF**: argon2id, m=19 MiB, t=3, p=1, 32-byte output — OWASP-recommended
//!   floor, identical parameters on every platform.
//! - **Store slotability**: everything sits behind the [`SecretStore`] trait so a
//!   future keyring backend (OS credential manager) or a memory-only store can be
//!   swapped in without touching callers. [`MemoryStore`] is the mock for tests;
//!   [`FileVault`] is the production implementation at
//!   [`crate::utils::platform::vault_path()`] (`<config dir>/vault.bin`).
//!
//! Crypto crates are the ones russh already compiles (argon2 via ssh-key, ring as
//! the crypto backend), so no new compile units enter the workspace graph.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

/// Blob magic prefix: "VSK1" (ValkyrieSSH vault, format version 1).
const MAGIC: [u8; 4] = *b"VSK1";
pub(crate) const SALT_LEN: usize = 16;
/// AES-GCM nonce size (matches `ring::aead::NONCE_LEN`).
pub(crate) const NONCE_LEN: usize = 12;
/// Minimum blob length: header + at least the GCM tag over an empty payload.
const MIN_BLOB_LEN: usize = MAGIC.len() + SALT_LEN + NONCE_LEN + 16;

// KDF parameters — OWASP-recommended argon2id floor (see module docs).
const ARGON2_MIB_KB: u32 = 19 * 1024; // m_cost in KiB ≈ 19 MiB
const ARGON2_T_COST: u32 = 3;
const ARGON2_P_COST: u32 = 1;
pub(crate) const KEY_LEN: usize = 32;

/// Everything that can go wrong talking to a vault.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("vault is not initialized — call `initialize` with a new master password first")]
    Uninitialized,
    #[error("vault is locked — unlock it with the master password before use")]
    Locked,
    #[error("unlock failed: wrong master password or corrupted vault")]
    UnlockFailed,
    #[error("vault already initialized")]
    AlreadyInitialized,
    #[error("vault file is corrupt")]
    Corrupted,
    #[error("vault file could not be written")]
    Write(#[source] anyhow::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Where host secrets live. Implementors must be usable from the GUI and TUI,
/// hence `Send + Sync`; [`FileVault`] keeps its own interior state behind
/// `&mut self` methods only.
pub trait SecretStore: Send + Sync {
    /// The secret stored for `host`, if any.
    fn lookup(&self, host: &str) -> Result<Option<String>, VaultError>;
    /// Store (or overwrite) the secret for `host`.
    fn store(&mut self, host: &str, secret: &str) -> Result<(), VaultError>;
    /// Drop the secret for `host`; returns whether one existed.
    fn remove(&mut self, host: &str) -> Result<bool, VaultError>;
    /// Host names that have a secret stored — **names only, never secrets**
    /// (issue #98: the vault enumeration API cloud-sync's `vault-refs` rides on).
    /// Locked/uninitialized stores surface [`VaultError::Locked`] /
    /// [`VaultError::Uninitialized`] like every other operation.
    fn enumerate(&self) -> Result<Vec<String>, VaultError>;
}

/// In-memory vault — the mock used by tests and by callers that deliberately
/// keep secrets only for the session (no disk persistence).
#[derive(Debug, Default)]
pub struct MemoryStore {
    map: BTreeMap<String, String>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemoryStore {
    fn lookup(&self, host: &str) -> Result<Option<String>, VaultError> {
        Ok(self.map.get(host).cloned())
    }

    fn store(&mut self, host: &str, secret: &str) -> Result<(), VaultError> {
        self.map.insert(host.to_string(), secret.to_string());
        Ok(())
    }

    fn remove(&mut self, host: &str) -> Result<bool, VaultError> {
        Ok(self.map.remove(host).is_some())
    }

    fn enumerate(&self) -> Result<Vec<String>, VaultError> {
        Ok(self.map.keys().cloned().collect())
    }
}

/// File-backed encrypted vault. One blob per instance at [`Self::path`];
/// created lazily by [`Self::initialize`] with a caller-chosen master password.
pub struct FileVault {
    path: PathBuf,
    /// Raw blob bytes as last written to disk (`None` until initialized).
    blob: Option<Vec<u8>>,
    /// Derived key while unlocked; salt lives inside the blob header.
    key: Option<[u8; KEY_LEN]>,
}

impl FileVault {
    /// Open (or notice the absence of) the vault file at `path`. A missing file
    /// is not an error — the vault is simply uninitialized until
    /// [`Self::initialize`] runs.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let blob = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(VaultError::Io(err).into()),
        };
        Ok(Self {
            path,
            blob,
            key: None,
        })
    }

    /// Default production location: `<config dir>/vault.bin` (None when the
    /// config dir cannot be determined, e.g. no home directory).
    pub fn default_location() -> Option<PathBuf> {
        crate::utils::platform::vault_path()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether an initialized vault blob exists on disk.
    pub fn is_initialized(&self) -> bool {
        self.blob.is_some()
    }

    /// Whether the master-password key is currently derived and usable.
    pub fn is_unlocked(&self) -> bool {
        self.key.is_some()
    }

    /// Create a fresh vault: derive the key from `master`, seal an empty map,
    /// write the blob with private permissions (0600 via
    /// [`crate::config::write_private_file`]). Fails if already initialized —
    /// re-initializing would silently orphan existing secrets.
    pub fn initialize(&mut self, master: &str) -> Result<(), VaultError> {
        if self.is_initialized() {
            return Err(VaultError::AlreadyInitialized);
        }
        let salt = random_bytes::<SALT_LEN>();
        let key = derive_key(master, &salt)?;
        let blob = seal_blob(&key, &salt, &BTreeMap::new())?;
        // Create parent dir + write atomically with 0600 permissions.
        crate::config::write_private_file(&self.path, &blob).map_err(VaultError::Write)?;
        self.blob = Some(blob);
        self.key = Some(key);
        Ok(())
    }

    /// Derive the key from `master` and verify it against the stored blob (the
    /// GCM tag is the verification). Wrong master and corruption both surface as
    /// [`VaultError::UnlockFailed`] — by design, so an attacker cannot probe.
    pub fn unlock(&mut self, master: &str) -> Result<(), VaultError> {
        let blob = self.blob.clone().ok_or(VaultError::Uninitialized)?;
        // Header slots are (salt, ciphertext‖tag); the KDF input is the salt.
        let (salt, _) = split_header(&blob)?;
        let key = derive_key(master, salt)?;
        // Verify by actually opening the payload.
        open_blob(&key, &blob)?;
        self.key = Some(key);
        Ok(())
    }

    /// Drop the derived key; the blob stays on disk.
    pub fn lock(&mut self) {
        self.key = None;
    }

    fn require_key(&self) -> Result<[u8; KEY_LEN], VaultError> {
        self.key.ok_or(VaultError::Locked)
    }

    /// Decrypt the whole map (small data by design: it is a password list).
    fn unlocked_map(&self) -> Result<BTreeMap<String, String>, VaultError> {
        // Blob absence means never initialized — a different state than
        // "locked"; callers branch on it (first-run vault setup).
        let blob = self.blob.clone().ok_or(VaultError::Uninitialized)?;
        let key = self.require_key()?;
        open_blob(&key, &blob)
    }

    /// Re-seal the given map with a fresh nonce and persist it.
    fn write_map(&mut self, map: &BTreeMap<String, String>) -> Result<(), VaultError> {
        let key = self.require_key()?;
        // Salt stays fixed for the vault's lifetime (it is in the header);
        // only the nonce changes per write.
        let blob = self.blob.clone().ok_or(VaultError::Uninitialized)?;
        let (salt, _) = split_header(&blob)?;
        let sealed = seal_blob(&key, salt, map)?;
        crate::config::write_private_file(&self.path, &sealed).map_err(VaultError::Write)?;
        self.blob = Some(sealed);
        Ok(())
    }
}

impl SecretStore for FileVault {
    fn lookup(&self, host: &str) -> Result<Option<String>, VaultError> {
        Ok(self.unlocked_map()?.get(host).cloned())
    }

    fn store(&mut self, host: &str, secret: &str) -> Result<(), VaultError> {
        let mut map = self.unlocked_map()?;
        map.insert(host.to_string(), secret.to_string());
        self.write_map(&map)
    }

    fn remove(&mut self, host: &str) -> Result<bool, VaultError> {
        let mut map = self.unlocked_map()?;
        let existed = map.remove(host).is_some();
        if existed {
            self.write_map(&map)?;
        }
        Ok(existed)
    }

    fn enumerate(&self) -> Result<Vec<String>, VaultError> {
        // Decrypt the whole map (it is a password list by design) and keep the
        // keys only — secrets never leave this method.
        Ok(self.unlocked_map()?.keys().cloned().collect())
    }
}

/// argon2id KDF: master password + per-vault salt → 32-byte AES key.
pub(crate) fn derive_key(master: &str, salt: &[u8]) -> Result<[u8; KEY_LEN], VaultError> {
    let params = argon2::Params::new(ARGON2_MIB_KB, ARGON2_T_COST, ARGON2_P_COST, Some(KEY_LEN))
        .map_err(|_| VaultError::UnlockFailed)?;
    let argon2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = [0u8; KEY_LEN];
    argon2
        .hash_password_into(master.as_bytes(), salt, &mut key)
        .map_err(|_| VaultError::UnlockFailed)?;
    Ok(key)
}

/// magic ‖ salt ‖ nonce ‖ AES-256-GCM(payload), payload = TOML map.
fn seal_blob(
    key: &[u8; KEY_LEN],
    salt: &[u8],
    map: &BTreeMap<String, String>,
) -> Result<Vec<u8>, VaultError> {
    let payload = toml::to_string(map).map_err(|_| VaultError::Corrupted)?;
    let nonce_bytes = random_bytes::<NONCE_LEN>();
    let aead_key = ring_aead_key(key)?;
    let nonce = ring_nonce(&nonce_bytes)?;

    let mut buf = payload.as_bytes().to_vec(); // plaintext, encrypted in place…
    aead_key
        .seal_in_place_append_tag(nonce, ring::aead::Aad::empty(), &mut buf)
        .map_err(|_| VaultError::Corrupted)?;
    // …and the tag was appended to `buf` (ct ‖ tag).

    let mut out = Vec::with_capacity(MIN_BLOB_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(salt);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&buf);
    Ok(out)
}

/// Decrypt and parse the sealed payload. A wrong key surfaces as
/// [`VaultError::UnlockFailed`]; a structurally broken blob as Corrupted.
fn open_blob(key: &[u8; KEY_LEN], blob: &[u8]) -> Result<BTreeMap<String, String>, VaultError> {
    let (_, ct) = split_header(blob)?;
    let aead_key = ring_aead_key(key)?;

    // Nonce lives in the header just past the salt.
    let nonce_bytes = &blob[MAGIC.len() + SALT_LEN..MAGIC.len() + SALT_LEN + NONCE_LEN];
    let nonce = ring_nonce(nonce_bytes)?;

    let mut buf = ct.to_vec();
    let plaintext = aead_key
        .open_in_place(nonce, ring::aead::Aad::empty(), &mut buf)
        .map_err(|_| VaultError::UnlockFailed)?;
    let text = std::str::from_utf8(plaintext).map_err(|_| VaultError::Corrupted)?;
    toml::from_str(text).map_err(|_| VaultError::Corrupted)
}

/// Validate and split the blob header. Returns (salt, ciphertext‖tag).
fn split_header(blob: &[u8]) -> Result<(&[u8], &[u8]), VaultError> {
    if blob.len() < MIN_BLOB_LEN || !blob.starts_with(&MAGIC) {
        return Err(VaultError::Corrupted);
    }
    let salt = &blob[MAGIC.len()..MAGIC.len() + SALT_LEN];
    let ct = &blob[MAGIC.len() + SALT_LEN + NONCE_LEN..];
    Ok((salt, ct))
}

pub(crate) fn ring_aead_key(key: &[u8; KEY_LEN]) -> Result<ring::aead::LessSafeKey, VaultError> {
    let unbound = ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key)
        .map_err(|_| VaultError::Corrupted)?;
    Ok(ring::aead::LessSafeKey::new(unbound))
}

pub(crate) fn ring_nonce(bytes: &[u8]) -> Result<ring::aead::Nonce, VaultError> {
    // Our own bytes; length is fixed at NONCE_LEN by construction.
    ring::aead::Nonce::try_assume_unique_for_key(bytes).map_err(|_| VaultError::Corrupted)
}

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    // getrandom's Error is a raw-OS-error wrapper, not a std error; a failure
    // here means the OS entropy source is gone and nothing sane can proceed.
    getrandom::fill(&mut buf).expect("OS randomness unavailable — cannot run the vault safely");
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::client::Host;

    fn temp_vault(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "valkyriessh-vault-test-{}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("vault.bin")
    }

    /// A Host parsed from a minimal TOML snippet with the given extra lines.
    fn host_from_extra_toml(extra: &str) -> Host {
        let src = format!(
            "name = \"srv\"\nhostname = \"example.com\"\nuser = \"testuser\"\nport = 22\n{extra}\n"
        );
        toml::from_str(&src).expect("sample host TOML must parse")
    }

    #[test]
    fn memory_store_roundtrip() {
        let mut store = MemoryStore::new();
        assert!(store.lookup("srv").unwrap().is_none());
        store.store("srv", "hunter2").unwrap();
        assert_eq!(store.lookup("srv").unwrap().as_deref(), Some("hunter2"));
        assert!(store.remove("srv").unwrap());
        assert!(!store.remove("srv").unwrap());
    }

    #[test]
    fn file_vault_initialize_unlock_roundtrip() {
        let path = temp_vault("roundtrip");
        let mut vault = FileVault::load(&path).unwrap();
        assert!(!vault.is_initialized());
        // Locked-operations must fail before initialize.
        assert!(matches!(vault.lookup("x"), Err(VaultError::Uninitialized)));

        vault.initialize("correct horse battery staple").unwrap();
        assert!(vault.is_initialized() && vault.is_unlocked());

        vault.store("alpha", "secret-one").unwrap();
        vault.store("beta", "s3cret: two").unwrap(); // punctuation must survive TOML round-trip
        assert_eq!(
            vault.lookup("alpha").unwrap().as_deref(),
            Some("secret-one")
        );

        // Reopen from disk and unlock with the same master.
        let mut reopened = FileVault::load(&path).unwrap();
        assert!(matches!(reopened.lookup("alpha"), Err(VaultError::Locked)));
        reopened.unlock("correct horse battery staple").unwrap();
        assert_eq!(
            reopened.lookup("alpha").unwrap().as_deref(),
            Some("secret-one")
        );
        assert_eq!(
            reopened.lookup("beta").unwrap().as_deref(),
            Some("s3cret: two")
        );

        // remove persists across reopen.
        reopened.remove("alpha").unwrap();
        let mut third = FileVault::load(&path).unwrap();
        third.unlock("correct horse battery staple").unwrap();
        assert!(third.lookup("alpha").unwrap().is_none());
        assert_eq!(
            third.lookup("beta").unwrap().as_deref(),
            Some("s3cret: two")
        );

        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn wrong_master_is_rejected() {
        let path = temp_vault("wrong-master");
        let mut vault = FileVault::load(&path).unwrap();
        vault.initialize("master-a").unwrap();
        vault.store("srv", "pw").unwrap();
        vault.lock();

        let mut wrong = FileVault::load(&path).unwrap();
        assert!(matches!(
            wrong.unlock("master-b"),
            Err(VaultError::UnlockFailed)
        ));
        // A failed unlock must not leave the vault usable.
        assert!(!wrong.is_unlocked());

        let mut right = FileVault::load(&path).unwrap();
        right.unlock("master-a").unwrap();
        assert_eq!(right.lookup("srv").unwrap().as_deref(), Some("pw"));

        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn tampering_with_the_blob_fails_open() {
        let path = temp_vault("tamper");
        let mut vault = FileVault::load(&path).unwrap();
        vault.initialize("master").unwrap();
        vault.store("srv", "pw").unwrap();

        // Flip a ciphertext byte (first byte after magic+salt+nonce).
        let mut bytes = std::fs::read(&path).unwrap();
        let idx = MAGIC.len() + SALT_LEN + NONCE_LEN;
        bytes[idx] ^= 0x01;
        std::fs::write(&path, &bytes).unwrap();

        let mut victim = FileVault::load(&path).unwrap();
        assert!(matches!(
            victim.unlock("master"),
            Err(VaultError::UnlockFailed)
        ));

        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn reinitializing_is_refused() {
        let path = temp_vault("reinit");
        let mut vault = FileVault::load(&path).unwrap();
        vault.initialize("master").unwrap();
        assert!(matches!(
            vault.initialize("other"),
            Err(VaultError::AlreadyInitialized)
        ));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn every_write_uses_a_fresh_nonce() {
        let path = temp_vault("nonce");
        let mut vault = FileVault::load(&path).unwrap();
        vault.initialize("master").unwrap();
        vault.store("srv", "same-secret").unwrap();
        let first = std::fs::read(&path).unwrap();
        vault.store("srv", "same-secret").unwrap(); // identical plaintext, new write
        let second = std::fs::read(&path).unwrap();
        assert_ne!(first, second, "nonce must differ on every seal");

        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    #[cfg(unix)]
    fn vault_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_vault("mode");
        let mut vault = FileVault::load(&path).unwrap();
        vault.initialize("master").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn host_password_is_never_serialized() {
        let host = host_from_extra_toml("password = \"topsecret\"");
        assert_eq!(
            host.password.as_deref(),
            Some("topsecret"),
            "legacy parse must work"
        );
        let rendered = toml::to_string(&host).unwrap();
        assert!(
            !rendered.contains("topsecret"),
            "password must not leak into TOML"
        );
        assert!(!rendered.contains("password"));

        // Round-trip: no password key survives a save.
        let back: Host = toml::from_str(&rendered).unwrap();
        assert!(back.password.is_none());
    }

    #[test]
    fn legacy_plaintext_password_still_parses() {
        let host = host_from_extra_toml("password = \"plaintext-on-disk\"");
        assert_eq!(host.password.as_deref(), Some("plaintext-on-disk"));
        // …but re-saving scrubs it (issue #100 migration guarantee).
        let scrubbed = toml::to_string(&host).unwrap();
        assert!(!scrubbed.contains("plaintext-on-disk"));
    }
}
