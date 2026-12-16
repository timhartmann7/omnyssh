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
// STATUS (honest PARTIAL — phase 2): this file is a reference implementation.
// It was written originally for this repo following the published AndroidX
// security-crypto pattern; no code was copied from third-party apps (their
// licenses are under review). It has NOT been compiled against the Android SDK
// or exercised on a device in this phase — JNI boundary verification is phase 3
// of issue #96 and device runtime proof is phase 4.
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
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey
import java.util.HashMap

/**
 * Minimal JNI bridge: store / load / delete named secrets in
 * EncryptedSharedPreferences, sealed by a hardware-backed MasterKey.
 *
 * Optional user-auth gate: set [BIOMETRIC_GATE_ENABLED] to true to require
 * USER_AUTHENTICATED_OR_BIOMETRIC (strong biometric or device credential)
 * before the key can be used. Default false keeps v0/v1 flows unblocked;
 * tighten when the app handles production-grade credentials (phase 5 scope
 * decision).
 */
object KeystoreBridge {

    private const val PREFS_FILE = "valkyruessh_secrets"
    private const val BIOMETRIC_GATE_ENABLED = false

    // Prefs instances keyed by application context; EncryptedSharedPreferences
    // creation is not free (keystore key generation), so cache per app.
    private val prefsCache = HashMap<Context, EncryptedSharedPreferences>()
    private val lock = Any()

    /** Store [secret] under [name]; returns true on success. Never logs the value. */
    @JvmStatic
    fun storeSecret(context: Context, name: String, secret: ByteArray): Boolean {
        return try {
            prefs(context).edit().putBytes(name, secret).commit()
        } catch (e: Exception) {
            false // backend failure only — never propagate secret material
        }
    }

    /** Load the secret stored under [name]; null when absent. */
    @JvmStatic
    fun loadSecret(context: Context, name: String): ByteArray? {
        return try {
            prefs(context).getBytes(name)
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

    private fun prefs(context: Context): EncryptedSharedPreferences = synchronized(lock) {
        prefsCache.getOrPut(context.applicationContext) {
            val masterKeyBuilder = MasterKey.Builder(context.applicationContext)
                .setKeyScheme(MasterKey.KeyScheme.AES256_GCM)
            if (BIOMETRIC_GATE_ENABLED) {
                masterKeyBuilder.setUserAuthenticationParameters(
                    30, // 30 s validity window; re-auth beyond that
                    KeyGenParameterSpec.USER_AUTHENTICATION_BIOMETRIC_STRONG or
                        KeyGenParameterSpec.USER_AUTHENTICATION_DEVICE_CREDENTIAL,
                )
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