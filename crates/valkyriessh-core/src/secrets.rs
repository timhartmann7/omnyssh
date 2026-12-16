//! Platform-neutral secret storage — issue #96, phase 2.
//!
//! A small trait (`SecretStore`) plus two backends:
//!
//! - [`InMemorySecretStore`]: volatile, process-lifetime only. Used by tests and
//!   as the desktop fallback where no platform secure store is required. It never
//!   touches disk at all — that is a deliberate property of this phase, not a
//!   limitation to work around: **no private keys or sync secrets may ever be
//!   written to app preferences or plain files**, on mobile or anywhere else.
//! - `AndroidKeystoreStore` (only compiled under `cfg(target_os = "android")`):
//!   delegates to the reference Kotlin helper in
//!   `mobile/android/keystore/KeystoreBridge.kt`, which stores material inside an
//!   AndroidX `EncryptedSharedPreferences` sealed by a hardware-backed Keystore
//!   `MasterKey` (AES-256-GCM). The Rust side only moves bytes across JNI; the
//!   plaintext never reaches disk outside the encrypted container.
//!
//! ## Implementation contract (normative)
//!
//! 1. Implementations MUST NOT persist plaintext secret material to app
//!    preferences, config files, or any plain file on mobile — and in general not
//!    to any location readable without the platform secure store. Secrets belong
//!    exclusively inside the platform secure storage (Android Keystore / iOS
//!    Keychain) or in process memory with an explicit non-persistence guarantee.
//! 2. Implementations MUST NOT log secret material (no `Debug` output of key
//!    bytes, no tracing of values). Only names, lengths and success/failure may
//!    be logged.
//! 3. Errors must not include the secret itself. [`SecretStoreError`] carries only
//!    a backend description.
//! 4. `InMemorySecretStore` is intentionally volatile: losing secrets on restart
//!    is acceptable (and safe) by contract; persistence is the job of the
//!    platform store, never of this crate's fallback.
//!
//! ## What is proven here, and what is not (honest PARTIAL — issue #96)
//!
//! | Proof | Status in this phase |
//! |---|---|
//! | Trait + `InMemorySecretStore` compile and unit-tested on the host | **done** (tests below) |
//! | Android backend compiles for `aarch64-linux-android` (`cargo check`) | see PR body; local cross-check recorded there, plus CI once phase 1 (#142) is merged |
//! | Kotlin `KeystoreBridge.kt` compiles into the shipped debug APK | **done (JNI boundary hardening)** — android.yml installs the bridge into the scaffold and Gradle compiles it; a host-side test pins its signatures to [`SIG_STORE`]/[`SIG_LOAD`]/[`SIG_DELETE`] |
//! | Kotlin `KeystoreBridge.kt` behaviour against a real device Keystore | **NOT proven** — runtime proof on a physical device is phase 4 (issue #96) |
//! | Any production code path using `SecretStore` | **none yet, deliberately** — wiring lands with the sync/mobile work; PR #141 owns the sync files and must not be disturbed here. |

use std::collections::BTreeMap;
use std::sync::RwLock;

/// Errors returned by [`SecretStore`] operations.
///
/// Carries a backend description only — never the secret material itself
/// (contract point 3 above).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("secret store failure: {0}")]
pub struct SecretStoreError(pub String);

impl SecretStoreError {
    fn backend(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

/// Platform-neutral secret storage.
///
/// Operations are blocking by design: every real backend (Android Keystore over
/// JNI, Keychain on iOS) is itself synchronous, and callers that need async
/// behaviour can wrap with `tokio::task::spawn_blocking`. Keeping the trait
/// blocking avoids forcing an executor choice into the core crate.
///
/// See the module-level contract for what implementations MUST NOT do (notably:
/// never persist plaintext secrets to app preferences or plain files).
pub trait SecretStore: Send + Sync {
    /// Store `secret` under `name`, replacing any previous value.
    fn store_secret(&self, name: &str, secret: &[u8]) -> Result<(), SecretStoreError>;

    /// Load the secret stored under `name`. `Ok(None)` means "no such secret";
    /// an error means the backend itself failed (never "corrupted but usable" —
    /// same discipline as the vault/sync layer).
    fn load_secret(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError>;

    /// Delete the secret stored under `name`. Idempotent: deleting a missing
    /// name is `Ok(())`, not an error.
    fn delete_secret(&self, name: &str) -> Result<(), SecretStoreError>;
}

/// Volatile in-process secret store — the test double and desktop fallback.
///
/// Holds secrets only in process memory; never touches disk, never logs values.
/// Secrets are lost on restart by design (module contract point 4). This type is
/// deliberately minimal: it exists so contract tests, unit tests of consumers,
/// and desktop builds have a safe store without any persistence dependency.
#[derive(Default)]
pub struct InMemorySecretStore {
    inner: RwLock<BTreeMap<String, Vec<u8>>>,
}

impl InMemorySecretStore {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

// Deliberately no `Debug` impl: it would print stored secret bytes (contract 2).

impl SecretStore for InMemorySecretStore {
    fn store_secret(&self, name: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| SecretStoreError::backend("in-memory secret store lock poisoned"))?;
        inner.insert(name.to_string(), secret.to_vec());
        Ok(())
    }

    fn load_secret(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let inner = self
            .inner
            .read()
            .map_err(|_| SecretStoreError::backend("in-memory secret store lock poisoned"))?;
        Ok(inner.get(name).cloned())
    }

    fn delete_secret(&self, name: &str) -> Result<(), SecretStoreError> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| SecretStoreError::backend("in-memory secret store lock poisoned"))?;
        inner.remove(name);
        Ok(())
    }
}

/// Android Keystore backend — compiled only on Android targets.
///
/// Talks to the reference Kotlin helper `dev.valkyruessh.mobile.KeystoreBridge`
/// (source: `mobile/android/keystore/KeystoreBridge.kt`) over JNI. The JVM and
/// Context must be supplied by the caller at construction time — captured once
/// at app start (e.g. from `MainActivity.onCreate`), because relying on
/// `ndk_context::android_context()` panics on current tao builds (documented in
/// `docs/design/mobile-companion.md` §3.1). The `jni` dependency is scoped to
/// `cfg(target_os = "android")` in Cargo.toml, so desktop builds are untouched.
///
/// NOT runtime-proven: this backend compiles for the Android target but has not
/// been exercised against a real device Keystore — that is phase 4 of issue #96.
/// JNI contract constants for the Android Keystore bridge — compiled on every
/// platform so host-side tests can keep them in sync with
/// `mobile/android/keystore/KeystoreBridge.kt` (see the sync test below). The
/// Android backend that uses them exists only under `cfg(target_os = "android")`.
///
/// `KEYSTORE_BRIDGE_JNI_CLASS` is the JVM internal name (slashes, not dots) of
/// Kotlin `package dev.valkyruessh.mobile` + `object KeystoreBridge`. The three
/// descriptors match the `@JvmStatic` methods' JVM signatures exactly; a change
/// on either side without the other fails `keystore_bridge_kotlin_matches_jni_contract`.
pub const KEYSTORE_BRIDGE_JNI_CLASS: &str = "dev/valkyruessh/mobile/KeystoreBridge";
pub const SIG_STORE: &str = "(Landroid/content/Context;Ljava/lang/String;[B)Z";
pub const SIG_LOAD: &str = "(Landroid/content/Context;Ljava/lang/String;)[B";
pub const SIG_DELETE: &str = "(Landroid/content/Context;Ljava/lang/String;)Z";

#[cfg(target_os = "android")]
pub mod android {
    use jni::errors::Error as JniError;
    use jni::objects::{GlobalRef, JByteArray, JObject, JValue};
    use jni::{JNIEnv, JavaVM};

    /// JNI name of the reference Kotlin helper (see mobile/android/keystore/KeystoreBridge.kt).
    pub const KEYSTORE_BRIDGE_CLASS: &str = super::KEYSTORE_BRIDGE_JNI_CLASS;

    /// `AndroidKeystoreStore` — SecretStore backed by AndroidX
    /// EncryptedSharedPreferences with a hardware-backed MasterKey.
    pub struct AndroidKeystoreStore {
        vm: JavaVM,
        context: GlobalRef,
    }

    impl AndroidKeystoreStore {
        /// Build the store from a JVM and app Context captured at startup.
        ///
        /// # Errors
        /// Returns [`SecretStoreError`] if the thread cannot be attached to the VM
        /// or the Context global reference cannot be created. The error never
        /// carries secret material.
        pub fn new(vm: JavaVM, context: &JObject<'_>) -> Result<Self, super::SecretStoreError> {
            // Scoped so the attach guard's borrow of `vm` ends before `Self` moves it.
            let context = {
                let guard = vm
                    .attach_current_thread()
                    .map_err(|e| from_jni("attach_current_thread", e))?;
                guard
                    .new_global_ref(context)
                    .map_err(|e| from_jni("new_global_ref(context)", e))?
            };
            Ok(Self { vm, context })
        }

        fn with_env<R>(
            &self,
            op: &str,
            f: impl FnOnce(&mut JNIEnv<'_>) -> Result<R, JniError>,
        ) -> Result<R, super::SecretStoreError> {
            let mut guard = self
                .vm
                .attach_current_thread()
                .map_err(|e| from_jni(op, e))?;
            let env = &mut *guard;
            f(env).map_err(|e| from_jni(op, e))
        }

        /// Store `secret` under `name` in the Keystore-encrypted container.
        pub fn store(&self, name: &str, secret: &[u8]) -> Result<(), super::SecretStoreError> {
            self.with_env("storeSecret", |env| {
                let class = Self::bridge_class(env)?;
                let jname: JObject<'_> = env.new_string(name)?.into();
                let jsecret: JObject<'_> = env.byte_array_from_slice(secret)?.into();
                let ctx = self.context.as_obj();
                let args: Vec<JValue<'_, '_>> =
                    vec![(&ctx).into(), (&jname).into(), (&jsecret).into()];
                let ok: bool = env
                    .call_static_method(&class, "storeSecret", super::SIG_STORE, &args)?
                    .z()?;
                if ok {
                    Ok(())
                } else {
                    Err(JniError::JavaException)
                }
            })
        }

        /// Load the secret stored under `name`; `Ok(None)` if absent.
        pub fn load(&self, name: &str) -> Result<Option<Vec<u8>>, super::SecretStoreError> {
            self.with_env("loadSecret", |env| {
                let class = Self::bridge_class(env)?;
                let jname: JObject<'_> = env.new_string(name)?.into();
                let ctx = self.context.as_obj();
                let args: Vec<JValue<'_, '_>> = vec![(&ctx).into(), (&jname).into()];
                let ret = env.call_static_method(&class, "loadSecret", super::SIG_LOAD, &args)?;
                // Kotlin `ByteArray?` -> byte[] or null. Distinguish absent from empty.
                let obj: JObject<'_> = ret.l()?;
                if obj.as_raw().is_null() {
                    return Ok(None);
                }
                // SAFETY: `obj` is the byte[] this closure just received from the
                // JVM in this local frame; no other JByteArray represents it, and
                // it does not outlive `env`. Consuming the raw pointer here keeps
                // exactly one wrapper alive (JObject was moved into this call).
                let bytes = unsafe { JByteArray::from_raw(obj.as_raw()) };
                let len = env.get_array_length(&bytes)? as usize;
                let mut raw: Vec<jni::sys::jbyte> = vec![0; len];
                if len > 0 {
                    env.get_byte_array_region(&bytes, 0, &mut raw)?;
                }
                Ok(Some(raw.into_iter().map(|b| b as u8).collect()))
            })
        }

        /// Delete the secret stored under `name`; idempotent.
        pub fn delete(&self, name: &str) -> Result<(), super::SecretStoreError> {
            self.with_env("deleteSecret", |env| {
                let class = Self::bridge_class(env)?;
                let jname: JObject<'_> = env.new_string(name)?.into();
                let ctx = self.context.as_obj();
                let args: Vec<JValue<'_, '_>> = vec![(&ctx).into(), (&jname).into()];
                env.call_static_method(&class, "deleteSecret", super::SIG_DELETE, &args)?;
                Ok(())
            })
        }

        fn bridge_class<'local>(
            env: &mut JNIEnv<'local>,
        ) -> Result<jni::objects::JClass<'local>, JniError> {
            env.find_class(KEYSTORE_BRIDGE_CLASS)
        }
    }

    impl super::SecretStore for AndroidKeystoreStore {
        fn store_secret(&self, name: &str, secret: &[u8]) -> Result<(), super::SecretStoreError> {
            self.store(name, secret)
        }

        fn load_secret(&self, name: &str) -> Result<Option<Vec<u8>>, super::SecretStoreError> {
            self.load(name)
        }

        fn delete_secret(&self, name: &str) -> Result<(), super::SecretStoreError> {
            self.delete(name)
        }
    }

    /// Map a jni error to our neutral error type. Never includes secret bytes —
    /// jni errors describe JNI-level failures only (contract 3).
    fn from_jni(op: &str, e: JniError) -> super::SecretStoreError {
        super::SecretStoreError::backend(format!("{op}: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract suite, parameterised over any `SecretStore` implementation.
    /// Both the in-memory backend and (on Android) the Keystore backend must pass.
    fn secret_store_contract(store: &dyn SecretStore) {
        // Round trip: store then load returns identical bytes.
        store
            .store_secret("host/id_ed25519", b"secret-material")
            .expect("store");
        assert_eq!(
            store.load_secret("host/id_ed25519").expect("load"),
            Some(b"secret-material".to_vec())
        );

        // Missing name is Ok(None), not an error.
        assert_eq!(
            store.load_secret("does-not-exist").expect("load missing"),
            None
        );

        // Overwrite replaces the value; old material is gone.
        store
            .store_secret("host/id_ed25519", b"rotated")
            .expect("overwrite");
        assert_eq!(
            store
                .load_secret("host/id_ed25519")
                .expect("load overwritten"),
            Some(b"rotated".to_vec())
        );

        // Delete removes; load afterwards is Ok(None).
        store.delete_secret("host/id_ed25519").expect("delete");
        assert_eq!(
            store
                .load_secret("host/id_ed25519")
                .expect("load after delete"),
            None
        );

        // Delete is idempotent — deleting a missing name succeeds.
        store
            .delete_secret("never-stored")
            .expect("idempotent delete");

        // Empty secrets are stored and returned as empty, not collapsed to None.
        store.store_secret("empty", b"").expect("store empty");
        assert_eq!(
            store.load_secret("empty").expect("load empty"),
            Some(vec![])
        );
    }

    #[test]
    fn in_memory_store_passes_contract() {
        secret_store_contract(&InMemorySecretStore::new());
    }

    /// A third-party-style backend: proves the trait is usable outside this crate
    /// and that a mock can record calls for consumer tests. Mirrors what a real
    /// platform adapter would look like structurally.
    #[derive(Default)]
    struct RecordingMockStore {
        calls: std::sync::atomic::AtomicUsize,
        inner: InMemorySecretStore,
    }

    impl SecretStore for RecordingMockStore {
        fn store_secret(&self, name: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.store_secret(name, secret)
        }
        fn load_secret(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
            self.inner.load_secret(name)
        }
        fn delete_secret(&self, name: &str) -> Result<(), SecretStoreError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.delete_secret(name)
        }
    }

    #[test]
    fn mock_backend_passes_contract() {
        let store = RecordingMockStore::default();
        secret_store_contract(&store);
        assert!(store.calls.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    }

    #[test]
    fn stores_are_isolated_between_instances() {
        let a = InMemorySecretStore::new();
        let b = InMemorySecretStore::new();
        a.store_secret("k", b"v").expect("store");
        assert_eq!(b.load_secret("k").expect("load"), None);
    }

    #[test]
    fn error_type_never_carries_secrets() {
        // SecretStoreError is a backend description only; its Debug output must
        // not be able to include key material beyond what the backend itself put
        // in the message (our backends only ever format names/op codes).
        let err = SecretStoreError::backend("synthetic");
        assert!(format!("{err:?}").contains("synthetic"));
        assert!(!format!("{err:?}").contains("secret-material"));
    }

    /// Phase-2 honesty gate: the Android backend is cfg-gated and must NOT be
    /// required (or referenced) by host builds. On non-Android hosts this test
    /// only documents/locks that gating; the positive compile proof for the
    /// Android path is `cargo check --target aarch64-linux-android` (PR body +
    /// CI via the phase-1 workflow once #142 is in effect).
    // `cfg!` does not remove code from compilation, so the two sides of this
    // gate are separate cfg-gated test functions rather than one runtime branch.
    #[cfg(not(target_os = "android"))]
    #[test]
    // The assertion is deliberately constant: its whole job is to prove the
    // cfg-gate compiles out on host targets.
    #[allow(clippy::assertions_on_constants)]
    fn android_backend_is_cfg_gated_off_host() {
        // On host: the android module must not exist, so nothing here can even
        // name AndroidKeystoreStore — cfg!(...) documents the expectation and
        // the trait tests above run regardless of platform.
        // Host builds must never pull in jni: the dependency is scoped under
        // [target.'cfg(target_os = "android")'.dependencies] in Cargo.toml.
        assert!(!cfg!(target_os = "android"));
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_backend_exists_on_android_target() {
        // On an Android build the Keystore backend must be nameable. Runtime proof
        // against a real device is deferred to phase 4 (issue #96) — this test
        // intentionally does not attempt any JNI call here.
        assert_eq!(
            android::KEYSTORE_BRIDGE_CLASS,
            "dev/valkyruessh/mobile/KeystoreBridge"
        );
    }

    /// The Kotlin helper the Android backend calls over JNI (phase 2 reference).
    /// Embedded so host CI can verify it stays in sync with the Rust side.
    const KEYSTORE_BRIDGE_KT: &str =
        include_str!("../../../mobile/android/keystore/KeystoreBridge.kt");

    /// Map a Kotlin type from the bridge's signatures to its JNI descriptor.
    /// Only the small closed set the bridge uses is legal; anything else fails
    /// loudly so a new parameter type cannot silently desync the contract.
    fn kotlin_type_to_jni(ty: &str) -> &'static str {
        match ty.trim().trim_end_matches('?') {
            "Context" => "Landroid/content/Context;",
            "String" => "Ljava/lang/String;",
            "ByteArray" => "[B",
            "Boolean" => "Z",
            other => panic!("unmapped Kotlin type in KeystoreBridge signature: {other}"),
        }
    }

    /// Phase-3 JNI boundary sync gate: the Rust constants are meaningless unless
    /// they match the Kotlin helper that ships beside them. This derives the JVM
    /// class name and method descriptors from `KeystoreBridge.kt` *independently*
    /// of the constants, then compares — so changing either side without the
    /// other fails host CI (and PR checks), before any device is involved.
    #[test]
    fn keystore_bridge_kotlin_matches_jni_contract() {
        // 1) Class identity: `package X` + top-level `object Y` must produce
        //    exactly KEYSTORE_BRIDGE_JNI_CLASS (slashes, not dots).
        let mut package = None;
        let mut object_name = None;
        for line in KEYSTORE_BRIDGE_KT.lines() {
            if let Some(p) = line.strip_prefix("package ") {
                package = Some(p.trim().to_string());
            } else if let Some(o) = line.strip_prefix("object ") {
                object_name = Some(o.trim().trim_end_matches('{').trim().to_string());
            }
        }
        let pkg = package.expect("KeystoreBridge.kt declares a package");
        let obj = object_name.expect("KeystoreBridge.kt declares an object");
        let derived_class = format!("{}/{}", pkg.replace('.', "/"), obj);
        assert_eq!(derived_class, KEYSTORE_BRIDGE_JNI_CLASS);

        // 2) Method descriptors: parse each `fun NAME(a: T, ...): R` that is
        //    @JvmStatic-annotated and rebuild its JVM descriptor.
        let lines: Vec<&str> = KEYSTORE_BRIDGE_KT.lines().collect();
        let mut funs = std::collections::BTreeMap::new();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix("fun ") else {
                continue;
            };
            // The bridge's public API must be static: Rust calls call_static_method.
            assert!(
                i > 0 && lines[i - 1].trim_start().starts_with("@JvmStatic"),
                "{} must carry @JvmStatic — the Rust side calls it statically",
                rest.split('(').next().unwrap_or("?")
            );
            let open = rest.find('(').expect("parameter list");
            let name = &rest[..open];
            let after = &rest[open..];
            let close = after.find(')').expect("closing paren");
            let params = &after[1..close];
            let ret = after[close + 1..]
                .trim_start()
                .strip_prefix(':')
                .expect("return type")
                .split_whitespace()
                .next()
                .expect("return type token");
            let mut desc = String::from("(");
            for p in params.split(',').filter(|p| !p.trim().is_empty()) {
                let ty = p.split(':').nth(1).expect("param has a type").trim();
                desc.push_str(kotlin_type_to_jni(ty));
            }
            desc.push(')');
            desc.push_str(kotlin_type_to_jni(ret));
            funs.insert(name.to_string(), desc);
        }

        assert_eq!(funs.get("storeSecret").map(String::as_str), Some(SIG_STORE));
        assert_eq!(funs.get("loadSecret").map(String::as_str), Some(SIG_LOAD));
        assert_eq!(
            funs.get("deleteSecret").map(String::as_str),
            Some(SIG_DELETE)
        );
        // Exactly these three static functions — no undeclared surface crossing
        // the JNI boundary.
        assert_eq!(
            funs.len(),
            3,
            "KeystoreBridge exposes only store/load/delete"
        );
    }
}
