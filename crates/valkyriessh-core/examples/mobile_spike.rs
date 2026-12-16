//! Phase-1 mobile spike (#96, umbrella #67 — see docs/design/mobile-companion.md §3.2).
//!
//! **Status: PARTIAL gate.** This example is a compile/data-path spike only:
//! it proves `valkyriessh-core` compiles and links for `aarch64-linux-android`
//! (NDK clang env vars; see `.github/workflows/android.yml`) and that the sync
//! blob data path works off public API. It does NOT prove a working Android app.
//! In particular, `session` mode uses a local identity file as a stand-in for a
//! platform-keystore key — there is no real Keystore integration yet. Secure
//! keystore adapter (phase 2), JNI/runtime boundary (phase 3), physical-device
//! proof (phase 4) and the framework scope decision (phase 5) all remain open.
//!
//! Using only `valkyriessh-core` public API — the surface a Tauri-2-mobile or
//! native shell would ride on:
//!
//! 1. **Portable core** — this binary compiles for `aarch64-linux-android`. No
//!    desktop-only API leaks into the sync/ssh path. Everything below is plain
//!    portable Rust, so it also builds on host targets (Windows/macOS/Linux);
//!    CI's `--all-targets` clippy pass includes it.
//! 2. **Host list from a decrypted VSC1 blob** — seal a hosts payload with the
//!    session sync key, "upload" it, then pull + decrypt + parse it back, which
//!    is the v0 read-only host browser's data path.
//! 3. **One live session (host stand-in only)** — connect to `--host` and run
//!    one command. On a real device the SSH key lives in the platform keystore;
//!    here the identity file stands in for it (the keystore call is the Android
//!    layer's job, not the core's).
//!
//! Usage:
//!   mobile_spike seal <sync-key> <hosts.toml> <out.vsc1>   # produce a blob
//!   mobile_spike list <sync-key> <blob.vsc1>               # decrypt + list hosts
//!   mobile_spike session <name> [identity-file]            # connect + run `uname`
//!
//! `session` reads the host entry named `<name>` from `$HOSTS_TOML`
//! (default: `hosts.toml` in the working directory).

use std::path::PathBuf;

use valkyriessh_core::ssh::client::Host;
use valkyriessh_core::ssh::session::SshSession;
use valkyriessh_core::sync::{decrypt_blob, encrypt_blob};
use valkyriessh_core::user_sync::decrypt_payload;

/// Shape of the synced hosts payload — mirrors the export side in `user_sync`.
#[derive(serde::Deserialize)]
struct HostsExport {
    #[serde(default)]
    hosts: Vec<Host>,
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| {
        eprintln!("usage: mobile_spike <seal|list|session> ...");
        std::process::exit(2);
    });

    match mode.as_str() {
        "seal" => {
            let sync_key = arg(&mut args, "<sync-key>")?;
            let hosts_path = arg(&mut args, "<hosts.toml>")?;
            let out_path = arg(&mut args, "<out.vsc1>")?;
            let plaintext = std::fs::read(&hosts_path)
                .map_err(|e| anyhow::anyhow!("reading {hosts_path}: {e}"))?;
            let blob = encrypt_blob(&plaintext, &sync_key)
                .map_err(|e| anyhow::anyhow!("sealing hosts payload: {e}"))?;
            std::fs::write(&out_path, &blob)
                .map_err(|e| anyhow::anyhow!("writing {out_path}: {e}"))?;
            println!("sealed {} bytes into {} (VSC1)", blob.len(), out_path);
        }
        "list" => {
            let sync_key = arg(&mut args, "<sync-key>")?;
            let blob_path = arg(&mut args, "<blob.vsc1>")?;
            let blob = std::fs::read(&blob_path)
                .map_err(|e| anyhow::anyhow!("reading {blob_path}: {e}"))?;
            // Same two steps a phone would run: open the envelope with the
            // session key, then parse the hosts payload.
            let plaintext = decrypt_payload(&blob, &sync_key)?;
            let export: HostsExport = toml::from_str(&String::from_utf8_lossy(&plaintext))
                .map_err(|e| anyhow::anyhow!("hosts payload is not valid TOML: {e}"))?;
            println!("{} host(s) from decrypted blob:", export.hosts.len());
            for host in &export.hosts {
                let targets = if host.addresses.is_empty() {
                    host.hostname.clone()
                } else {
                    host.addresses.join(", ")
                };
                println!(
                    "  {:<20} {}@{}:{}",
                    host.name, host.user, targets, host.port
                );
            }
        }
        "session" => {
            let name = arg(&mut args, "<host-name>")?;
            let identity = args.next();
            let hosts_path = std::env::var_os("HOSTS_TOML")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("hosts.toml"));
            let text = std::fs::read_to_string(&hosts_path)
                .map_err(|e| anyhow::anyhow!("reading {hosts_path:?}: {e}"))?;
            let export: HostsExport = toml::from_str(&text)
                .map_err(|e| anyhow::anyhow!("hosts file is not valid TOML: {e}"))?;
            let mut host = export
                .hosts
                .into_iter()
                .find(|h| h.name == name)
                .ok_or_else(|| anyhow::anyhow!("no host named {name:?} in {hosts_path:?}"))?;
            if let Some(identity) = identity {
                host.identity_file = Some(identity);
            }
            // The keystore-held key on a real device is the Android layer's
            // job (phase 2/3, still open); here the identity file stands in for
            // it — this mode proves the data path, not keystore-backed auth.
            // One runtime for both steps: a fresh block_on per call would drop the
            // connection's spawned tasks between connect and channel-open.
            let output = tokio_runtime::block_on(async {
                let session = SshSession::connect(&host).await?;
                session.run_command("uname -a").await
            })?;
            println!(
                "connected to {} — remote says: {}",
                host.name,
                output.trim()
            );
        }
        other => anyhow::bail!("unknown mode {other:?} (seal | list | session)"),
    }
    Ok(())
}

fn arg(
    args: &mut impl Iterator<Item = String>,
    placeholder: &str,
) -> Result<String, anyhow::Error> {
    args.next()
        .ok_or_else(|| anyhow::anyhow!("missing argument {placeholder}"))
}

/// Minimal block_on so the example needs no tokio feature flags beyond what
/// core already pulls in — a mobile shell would call these from its own runtime.
mod tokio_runtime {
    pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(future)
    }
}

// Keep `decrypt_blob` referenced so the example doubles as a compile check of
// the raw crypto surface too (the payload path above goes through user_sync).
#[allow(dead_code)]
fn _crypto_surface_check(blob: &[u8], key: &str) -> Result<(), valkyriessh_core::sync::SyncError> {
    decrypt_blob(blob, key).map(|_| ())
}
