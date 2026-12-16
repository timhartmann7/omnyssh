// ValkyrieSSH mobile companion — issue #96, phase 2 (REFERENCE implementation).
//
// JNI helper for the Rust `secrets::android::AndroidKeystoreStore` backend in
// crates/valkyriessh-core/src/secrets.rs. Secret material is stored ONLY inside
// an AndroidX EncryptedSharedPreferences container sealed by a hardware-backed
// Keystore MasterKey (AES-256-GCM). Nothing here writes plaintext keys or sync
// secrets to app preferences files, plain files, or logs — that invariant is
// enforced by the Keystore itself: the prefs file on disk is ciphertext whose
// decryption key never leaves the Android Keystore hardware/TEE.
//
// STATUS (JNI boundary hardening): this file now COMPILES as part of the build —
// CI installs it into the Tauri android scaffold source set (gen/android, plus
// the security-crypto dependency) and Gradle compiles it during `tauri android
// build --debug`. The host-side test in crates/valkyriessh-core/src/secrets.rs
// pins these signatures to the Rust JNI constants. NOT exercised on a device —
// runtime proof is phase 4 of issue #96.
//
// Integration notes for whoever builds the actual app (phase 3+):
//   - Gradle dependency: `implementation("androidx.security:security-crypto:1.1.0")`
//   - The Rust side looks up class `dev/valkyruessh/mobile/KeystoreBridge` and
//     calls the @JvmStatic methods below; keep names/signatures in sync with
//     KEYSTORE_BRIDGE_CLASS / SIG_* constants in secrets.rs.
//   - Pass the application Context captured once at startup (MainActivity.onCreate);
//     do NOT rely on ndk_context — see docs/design/mobile-companion.md §3.1.

package dev.valkyruessh.mobile

import android.content.Context
import android.content.SharedPreferences
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.util.Base64
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey
import java.util.HashMap

/**
 * Minimal JNI bridge: store / load / delete named secrets in
 * EncryptedSharedPreferences, sealed by a hardware-backed MasterKey.
 *
 * Optional user-auth gate: set [BIOMETRIC_GATE_ENABLED] to true to require
 * user authentication (30 s validity window) before the key can be used.
 * Default false keeps v0/v1 flows unblocked;
 * tighten when the app handles production-grade credentials (phase 5 scope
 * decision).
 */
object KeystoreBridge {

    private const val PREFS_FILE = "valkyruessh_secrets"
    private const val BIOMETRIC_GATE_ENABLED = false

    // Prefs instances keyed by application context; EncryptedSharedPreferences
    // creation is not free (keystore key generation), so cache per app.
    private val prefsCache = HashMap<Context, SharedPreferences>()
    private val lock = Any()

    /** Store [secret] under [name]; returns true on success. Never logs the value. */
    @JvmStatic
    fun storeSecret(context: Context, name: String, secret: ByteArray): Boolean {
        return try {
            // EncryptedSharedPreferences stores strings only; the secret rides as
            // base64 INSIDE the encrypted container — plaintext never touches disk.
            prefs(context)
                .edit()
                .putString(name, Base64.encodeToString(secret, Base64.NO_WRAP))
                .commit()
        } catch (e: Exception) {
            false // backend failure only — never propagate secret material
        }
    }

    /** Load the secret stored under [name]; null when absent. */
    @JvmStatic
    fun loadSecret(context: Context, name: String): ByteArray? {
        return try {
            // Absent -> null; a stored empty secret round-trips to an empty array,
            // keeping the absent-vs-empty distinction the Rust backend relies on.
            // (API 37 dropped the one-arg getString; the two-arg form with a null
            // default behaves identically and compiles against current stubs.)
            prefs(context).getString(name, null)?.let { Base64.decode(it, Base64.NO_WRAP) }
        } catch (e: KeyPermanentlyInvalidatedException) {
            // Keystore key was invalidated (e.g. biometric re-enrolment once the
            // user-auth gate is on). Treat as "absent": callers must re-store.
            null
        } catch (e: Exception) {
            null
        }
    }

    /** Delete the secret stored under [name]; idempotent. */
    @JvmStatic
    fun deleteSecret(context: Context, name: String): Boolean {
        return try {
            prefs(context).edit().remove(name).commit()
        } catch (e: Exception) {
            false
        }
    }

    // EncryptedSharedPreferences.create() hands back the SharedPreferences
    // interface — that is what this cache stores and what callers see.
    private fun prefs(context: Context): SharedPreferences = synchronized(lock) {
        prefsCache.getOrPut(context.applicationContext) {
            val masterKeyBuilder = MasterKey.Builder(context.applicationContext)
                .setKeyScheme(MasterKey.KeyScheme.AES256_GCM)
            if (BIOMETRIC_GATE_ENABLED) {
                // setUserAuthenticationParameters' auth-type constants are not in the
                // SDK stubs; security-crypto's public equivalent requires user auth
                // with a 30 s validity window (re-auth beyond that).
                masterKeyBuilder.setUserAuthenticationRequired(true, 30)
            }
            EncryptedSharedPreferences.create(
                context.applicationContext,
                PREFS_FILE,
                masterKeyBuilder.build(),
                EncryptedSharedPreferences.PrefKeyEncryptionScheme.AES256_SIV,
                EncryptedSharedPreferences.PrefValueEncryptionScheme.AES256_GCM,
            )
        }
    }
}