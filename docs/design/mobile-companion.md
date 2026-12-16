# Mobile companion & cloud sync — roadmap (issue #67)

Upstream request from timhartmann7/omnyssh #116: Android/iOS apps, cross-device
sync, and (bonus) self-hosted sync storage. This issue is an umbrella; this
document splits it into a **finished track** and a **tracked remainder**, so the
vision becomes workable without committing to app stores yet.

## 1. What already exists (do not rebuild)

- **Cloud sync engine, phases 1–3 shipped** (`docs/design/cloud-sync.md`, issue
  #66 — closed): `sync.rs` / `user_sync.rs` in `valkyriessh-core`, `VSC1`
  AES-256-GCM envelopes reusing the vault crypto helpers, manifest with plaintext
  digests, tombstones, newest-wins merge, WebDAV backend behind the `SyncBackend`
  trait, HTTPS-only remote guard (#84), atomic concurrency-safe updates (#90),
  preview→confirm import UI in GUI and TUI status (#91). Self-hosted storage is
  already the design: any WebDAV endpoint (Nextcloud, own server) *is* the "own
  cloud controller".
- **Portable core**: SSH via `russh 0.65` with the `ring` backend, TLS via
  `rustls`, KDF/GCM via `argon2`/`ring` — all pure Rust with no cmake/NASM
  dependency (deliberate, see core Cargo.toml). This stack compiles for Android
  and iOS targets in principle; that is exactly what the Phase-A spike must prove.
- **GUI**: Tauri 2 (`tauri` 2.12.7 in the lockfile) + Svelte + tauri-specta DTOs.

## 2. Scope ladder (what "mobile app" means, cheapest first)

| Step | Capability | Data source | New risk |
|---|---|---|---|
| v0 — host browser | read-only list of synced hosts on a phone | existing `hosts` sync blob via WebDAV + sync passphrase | none new; blobs are already secret-free by allowlist |
| v1 — connect | interactive SSH sessions from the device | core `russh` compiled for mobile targets; device keys in platform secure storage (Keychain / Keystore) | session handling on mobile OS lifecycle, key import UX |
| v2 — convenience | background reachability checks, reconnect, notifications | sync blobs + metrics allowlist | battery/OS backgrounding limits |

v0 ships with no app-store dependency at all if it is built as a Tauri-2-mobile
sideload build or even reused from the existing GUI on Android via Termux-era
tooling — Phase A decides.

## 3. Phase A — framework decision spike (gate for everything below)

Options, in repo-fit order:

| Option | Pros | Cons / unknowns |
|---|---|---|
| **A1. Tauri 2 mobile** (recommended to try first, Android-first) | GUI Svelte + specta DTOs port directly; one Rust core for SSH+sync+vault; workspace stays single-language | mobile build chain (Android SDK/NDK, later Xcode); app distribution requirements; Tauri mobile targets still require per-platform setup |
| A2. Native shells (Kotlin/Swift) over `valkyriessh-core` via FFI/UniFFI | native lifecycle handling, smaller binaries | second UI codebase; FFI surface to design and keep in sync; loses Svelte reuse |
| A3. Companion web app served by the desktop app | zero store friction | couples phone to a running desktop; not "mobile apps" as asked |

**Spike scope (tracked sub-issue):** prove `valkyriessh-core` builds for
`aarch64-linux-android`, list hosts from a decrypted sync blob, open one session
with a keystore-held key. Outcome decides A1 vs A2; if both fail on iOS build
constraints, the umbrella stays parked with v0-only documented — no half-built
app ships.

### 3.1 Prior art: Voltius (VoltiusApp/voltius) — studied 2026-12-16

[Voltius](https://github.com/VoltiusApp/voltius) is an AGPL-3.0 Rust/Tauri-2 SSH/SFTP/RDP/VNC
client (Termius alternative, ~900 stars) that **already ships a working Android app** — the same
framework option A1 we are gating on. It is not code we can take (license differs, architecture
differs), but its published Android findings de-risk our spike directly:

- **Same core stack compiles for Android**: they run `russh 0.66` with the `ring` backend under
  Tauri 2 on `aarch64-linux-android` — independent confirmation that our russh/ring/rustls/argon2
  choice is mobile-viable (our own spike proved it too, PR against #96).
- **Keystore pattern to copy (Phase C)**: hardware-backed Android Keystore via AndroidX
  `EncryptedSharedPreferences` (`MasterKey`), exposed to Rust as a `keyring-core` store over JNI
  (`VoltiusKeychain.kt` + `keychain_android.rs`). That is exactly our "device keys in platform
  secure storage" invariant, already proven on-device.
- **Landmine to avoid**: tao 0.35 no longer populates `ndk_context`, so `ndk_context::android_context()`
  panics — and a panic across the JNI boundary SIGABRTs the app. Their fix: capture VM + Context once
  at startup via an explicit `nativeInit(context)` JNI call from `MainActivity.onCreate` and route all
  JNI consumers through it (`android_ctx.rs`). Any Tauri-mobile work here must do the same.
- **Android runtime gaps are a known checklist, not surprises**: their `docs/android-feature-gaps.md`
  triages what compiles-but-breaks-at-runtime under the sandbox — unwritable `dirs::config_dir()`
  (pin config to `app_data_dir()`), no PTY/shell spawn (local terminal must be gated off), restricted
  `/proc`, no serial ports. Our v0/v1 only needs remote SSH + sync blobs, so most gaps are moot — but
  the config-dir and keychain items apply to us directly.
- **Build-chain reality**: their NDK builds run in Docker (`Dockerfile.android`); note the Android NDK
  has no Linux-arm64 toolchain (aarch64 hosts build under QEMU, ~1 h clean) — our spike built natively
  on x86_64 with NDK r27, which is the fast path.

**Effect on the gate:** A1 (Tauri 2 mobile) now has a shipped, on-device precedent with the same
dependency stack; the remaining unknowns shrink to build ergonomics and our own UI port. The spike's
keystore gate can be implemented as the Voltius pattern rather than invented.

## 4. Security invariants (inherited from cloud-sync.md §2, non-negotiable)

- Vault **master password never syncs**; vault **secrets never sync** — only
  reference *names* ride the allowlist, already enforced and test-proven at the
  only exit to a backend. A phone gets hosts and settings, nothing more.
- Sync payloads stay sealed client-side (`VSC1`); remote endpoints (including a
  phone) see opaque blobs only; HTTPS-only guard applies to every backend (#84).
- Device SSH keys live in the platform secure storage — never in synced blobs,
  never in config files, never logged.
- Same discipline as the vault: wrong sync key is indistinguishable from
  corruption at the GCM layer; no "corrupted but usable" fallback.

## 5. Phase plan

| Phase | Scope | Status |
|---|---|---|
| A — framework spike | Android-first PoC per §3; decision recorded here | open (tracked sub-issue) |
| B — v0 host browser | phone lists synced hosts read-only, decrypt locally with sync passphrase | gated on A |
| C — v1 connect | interactive sessions via core russh; keystore keys; orientation/keyboard UX | gated on A+B |
| D — v2 convenience | background checks, reconnect, notifications | gated on C; explicitly speculative |

## 6. Cloud-sync remainder (deferred follow-ups from cloud-sync.md §6)

Tracked as their own sub-issues so this umbrella can stop carrying them:

1. Remote-manifest fetch over WebDAV — previews currently merge against the
   *local* staging manifest; a true remote preview needs the remote manifest read.
2. Selective per-entry sync + a vault enumeration API (vault-refs ride on
   `GuiState` lookup today).
3. Opt-in background periodic sync.

## 7. Issue lifecycle

Issue #67 stays **open** as the umbrella until a mobile app ships (or the owner
decides to park it); the cloud-sync half is already delivered under #66. Progress
on each phase is tracked by the sub-issues listed above, which reference this doc.