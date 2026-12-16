//! Cloud-sync IPC commands (#66, phase 3): status, configure, preview, apply and
//! push over the core `user_sync` orchestration (design doc §4-§5), plus the opt-in
//! background periodic task (#99). The session sync key is taken **per call** and
//! passed straight through to the core — never written to config, disk, or any log
//! line. Since #99 the key entered for a preview/apply/push is also held in `GuiState`
//! memory for the rest of the run (the vault precedent), strictly session-bounded, so
//! background rounds can seal without asking again; it dies with the process.
//! Everything else here is thin: validate input, call the core, return a DTO or a
//! plain-string error (the same discipline as `vault.rs`).

use serde::Serialize;
use tauri::{Manager, State};

use crate::state::GuiState;
use valkyriessh_core::config::app_config::{
    load_app_config, save_cloud_sync_config, CloudSyncConfig,
};
use valkyriessh_core::event::CoreEvent;
use valkyriessh_core::sync::{
    backend_from_config, load_manifest, staging_dir, Manifest, SyncBackend, SyncEngine,
};
use valkyriessh_core::user_sync::{
    apply_import, build_export_bundle, plan_import, pull_payloads, push_selected, ImportAction,
    ImportPaths, SyncedSettings,
};

/// The current `[cloud-sync]` configuration for the settings screen. The sync key
/// is never part of this — it exists only as a per-call argument below.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CloudSyncStatusDto {
    pub enabled: bool,
    /// `"local"` or `"webdav"`.
    pub backend: String,
    /// WebDAV base URL; empty for the local backend.
    pub url: String,
    /// Basic-auth username (not a secret); empty means anonymous access.
    pub username: String,
    /// Whether `VALKYRIESSH_WEBDAV_PASSWORD` is set in this process — a username
    /// without it makes every WebDAV call fail with an actionable message.
    pub webdav_password_available: bool,
    /// Which allowlisted entry ids this machine syncs (issue #98): a subset of
    /// `["hosts", "settings", "vault-refs"]`. Deselected entries stay local —
    /// they are never sealed or pushed.
    pub sync_entries: Vec<String>,
    /// Opt-in background periodic sync (issue #99): the timer's master switch.
    /// Dormant while `enabled` is false regardless of this value.
    pub background_sync: bool,
    /// Cadence of a background round in minutes, already clamped by
    /// [`CloudSyncConfig::sanitized`] — the UI never sees an out-of-range value.
    pub sync_interval_mins: u64,
}

/// One planned import change for the preview list — rendered verbatim from the
/// core's [`ImportAction::summary`]; nothing is written before the user has seen it.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncChangeDto {
    pub entry_id: String,
    /// Human-readable one-liner ("overwrite local copy with synced version", …).
    pub summary: String,
    /// True when the local copy drifted since the last sync and apply requires
    /// explicit confirmation before touching it.
    pub is_conflict: bool,
}

/// The full preview of an import: every allowlisted change plus whether any
/// conflict needs confirming ([`crate::user_sync::SyncPlan`] mapped to wire shape).
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncPreviewDto {
    pub changes: Vec<SyncChangeDto>,
    /// How many changes are conflicts requiring confirmation.
    pub conflict_count: usize,
    /// True when at least one change would modify local state.
    pub has_local_changes: bool,
}

/// Outcome of an applied import — reported to the user verbatim.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncImportReportDto {
    /// Entry ids whose local state changed.
    pub applied: Vec<String>,
    /// Entry ids intentionally left alone (unchanged / reference-only / unconfirmed).
    pub skipped: Vec<String>,
}

fn status_from_config(config: &CloudSyncConfig) -> CloudSyncStatusDto {
    CloudSyncStatusDto {
        enabled: config.enabled,
        backend: config.backend.clone(),
        url: config.url.clone(),
        username: config.username.clone(),
        webdav_password_available: valkyriessh_core::sync::webdav_password_from_env().is_some(),
        sync_entries: config.sync_entries.clone(),
        background_sync: config.background_sync,
        sync_interval_mins: config.sync_interval_mins,
    }
}

/// Build the engine + backend pair every sync call needs. Fails with the core's
/// actionable message when the section is disabled, the backend is unknown, or a
/// WebDAV credential is missing.
fn sync_engine() -> Result<(SyncEngine, Box<dyn SyncBackend>), String> {
    let app = load_app_config(None).map_err(|e| e.to_string())?;
    let staging = staging_dir()
        .ok_or_else(|| "cannot locate the cloud-sync staging directory".to_string())?;
    let backend = backend_from_config(&app.cloud_sync).map_err(|e| e.to_string())?;
    Ok((SyncEngine::new(staging), backend))
}

// ---------------------------------------------------------------------------
// Opt-in background periodic sync (issue #99)
// ---------------------------------------------------------------------------

/// How often the task wakes to re-read the config and check whether a round is due.
/// The real cadence is `sync_interval_mins`; this only bounds how fast a config
/// change or a freshly entered session key is noticed.
const BG_TICK_SECS: u64 = 60;

/// Spawned once at setup (`main.rs`). While the user has opted in
/// (`background_sync = true` and cloud sync enabled), pushes this device's selected
/// entries every `sync_interval_mins`, reporting through the same `CoreEvent` channel
/// the pollers use — entry ids and an optional error only, never the key or blob
/// contents (§1 invariant 2).
///
/// Deliberately simple semantics:
/// - the config is re-read every tick, so toggling or retuning takes effect without
///   a restart; disabling resets the due timer so re-arming syncs promptly;
/// - **dormant and silent** until the session sync key was entered this run (via
///   Preview/Push/Apply): there is nothing to seal with, and no error spam for users
///   who never armed it. `last_round` stays unset so the first round fires within one
///   tick of a key arriving;
/// - the pull side stays interactive by design — preview→confirm is invariant 3, and
///   background must never silently import or overwrite local state.
pub async fn background_sync_loop(handle: tauri::AppHandle) {
    let mut last_round: Option<std::time::Instant> = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(BG_TICK_SECS)).await;

        // Re-read every tick: a hand-edited or stale config must not spin the timer.
        let app = match load_app_config(None) {
            Ok(app) => app,
            Err(_) => continue, // unreadable config: stay quiet, try again next tick
        };
        let cs = &app.cloud_sync;
        if !cs.enabled || !cs.background_sync {
            last_round = None;
            continue;
        }
        let interval_mins = cs.sync_interval_mins.clamp(
            CloudSyncConfig::MIN_SYNC_INTERVAL_MINS,
            CloudSyncConfig::MAX_SYNC_INTERVAL_MINS,
        );
        let due = match last_round {
            None => true,
            Some(t) => t.elapsed() >= std::time::Duration::from_secs(interval_mins * 60),
        };
        if !due {
            continue;
        }

        // Dormant until the session key is entered this run — see the doc comment.
        if handle.state::<GuiState>().sync_key_snapshot().is_none() {
            continue;
        }
        last_round = Some(std::time::Instant::now());

        let (pushed, error) = match run_background_round(&handle).await {
            Ok(pair) => pair,
            Err(err) => (Vec::new(), Some(err)),
        };
        // The bridge forwards CoreEvent to the frontend as `background-sync-done`;
        // a dropped receiver just means no UI is listening — nothing else to do.
        let sender = handle.state::<GuiState>().engine_sender();
        let _ = sender
            .send(CoreEvent::BackgroundSyncDone { pushed, error })
            .await;
    }
}

/// One background round: seal and push this device's selected entries with the
/// session key. Same bundle construction as `sync_push`, so a scheduled round pushes
/// exactly what "Push this device" would have pushed. Returns the ids that reached
/// the backend plus an optional warning (issue #122): a partial push or a missed
/// restore point must reach the UI banner, not be swallowed as success.
async fn run_background_round(
    handle: &tauri::AppHandle,
) -> Result<(Vec<String>, Option<String>), String> {
    let app = load_app_config(None).map_err(|e| e.to_string())?;
    let key = handle
        .state::<GuiState>()
        .sync_key_snapshot()
        .ok_or_else(|| "no session sync key entered this run".to_string())?;

    // Gather state-backed inputs synchronously, then drop the state guard before any
    // await so no lock is held across the network round.
    let (hosts, references) = {
        let state = handle.state::<GuiState>();
        (state.host_records(), state.vault_reference_names())
    };
    let settings = SyncedSettings::from_config(&app);
    let bundle = build_export_bundle(&hosts, Some(&settings), Some(&references))
        .map_err(|e| format!("building the sync export bundle: {e}"))?;

    let (engine, backend) = sync_engine()?;
    let outcome = push_selected(
        &engine,
        backend.as_ref(),
        &key,
        &app.cloud_sync.sync_entries,
        &bundle,
    )
    .await
    .map_err(|e| format!("background sync could not reach the backend: {e}"))?;
    // Issue #122: divergence (partial push, unsealed restore point) rides the
    // event's warning channel — the banner fires on it exactly like a failure.
    let warnings = outcome.warnings();
    Ok((
        outcome.pushed,
        (!warnings.is_empty()).then(|| warnings.join("; ")),
    ))
}

/// Current cloud-sync configuration. Safe to call at any time; never touches the
/// network and never needs the sync key (the manifest carries digests only).
#[tauri::command]
#[specta::specta]
pub fn sync_status() -> Result<CloudSyncStatusDto, String> {
    let app = load_app_config(None).map_err(|e| e.to_string())?;
    Ok(status_from_config(&app.cloud_sync))
}

/// Persist the `[cloud-sync]` preferences (settings screen). The timeout is not
/// exposed here — it stays whatever the config already carries, clamped by
/// [`CloudSyncConfig::sanitized`]. A WebDAV backend without a URL is rejected
/// before anything is written.
#[tauri::command]
#[specta::specta]
pub fn sync_configure(
    enabled: bool,
    backend: String,
    url: String,
    username: String,
    sync_entries: Vec<String>,
    background_sync: bool,
    sync_interval_mins: u64,
) -> Result<CloudSyncStatusDto, String> {
    match backend.as_str() {
        "local" | "webdav" => {}
        other => {
            return Err(format!(
                "unknown cloud-sync backend {other:?} (expected \"local\" or \"webdav\")"
            ))
        }
    }
    if backend == "webdav" && url.trim().is_empty() {
        return Err("the webdav backend requires a URL".to_string());
    }
    let app = load_app_config(None).map_err(|e| e.to_string())?;
    let next = CloudSyncConfig {
        enabled,
        backend,
        url: url.trim().to_string(),
        username: username.trim().to_string(),
        timeout_secs: app.cloud_sync.timeout_secs,
        // Selective per-entry sync (issue #98): the caller sends exactly the
        // ids it wants; `sanitized()` filters them down to the core allowlist.
        sync_entries,
        // Background periodic sync (issue #99): the switch rides through as set;
        // `sanitized()` clamps the cadence so a hand-edited config or a stray UI
        // value can never spin the timer. Turning background sync on while cloud
        // sync itself is off is allowed — it simply stays dormant until `enabled`.
        background_sync,
        sync_interval_mins,
    }
    .sanitized();
    save_cloud_sync_config(&next).map_err(|e| e.to_string())?;
    Ok(status_from_config(&next))
}

/// Pull every allowlisted entry and describe what an import would do locally.
/// Pure preview: no writes happen here, which is what makes it trustworthy. The
/// session sync key decrypts the pulled blobs and is dropped when this returns.
#[tauri::command]
#[specta::specta]
pub async fn sync_preview(
    master_key: String,
    state: State<'_, GuiState>,
) -> Result<SyncPreviewDto, String> {
    // Issue #99: the entered key is held in session memory so the opt-in background
    // task can seal rounds without asking again — never persisted (§1 invariant 2).
    state.set_sync_key(&master_key);
    let (engine, backend) = sync_engine()?;
    // Issue #97: plan against the *merged* state — local staging plus whatever
    // the remote manifest mirror says other devices did. The fetch degrades to
    // None on a wrong key or corruption, so preview still works offline.
    let remote = engine
        .fetch_remote_manifest(backend.as_ref(), &master_key)
        .await
        .map_err(|e| e.to_string())?;
    let local = load_manifest(engine.staging_dir()).map_err(|e| e.to_string())?;
    let manifest = match remote {
        Some(remote) => Manifest::merge(&local, &remote),
        None => local,
    };
    let payloads = pull_payloads(&engine, backend.as_ref(), &master_key)
        .await
        .map_err(|e| e.to_string())?;
    let paths = ImportPaths::from_platform().map_err(|e| e.to_string())?;
    let plan = plan_import(&manifest, &payloads, &paths);
    Ok(SyncPreviewDto {
        changes: plan
            .changes
            .iter()
            .map(|change| SyncChangeDto {
                entry_id: change.entry_id.clone(),
                summary: change.action.summary(),
                is_conflict: matches!(change.action, ImportAction::Conflict { .. }),
            })
            .collect(),
        conflict_count: plan.conflicts().len(),
        has_local_changes: plan.has_local_changes(),
    })
}

/// Apply a previewed import. `confirm_conflicts` must be true when the plan
/// carries conflicts — apply then refuses outright otherwise, so an unconfirmed
/// overwrite can never happen silently (design doc invariant 3). The key is only
/// borrowed for decryption and dropped on return.
#[tauri::command]
#[specta::specta]
pub async fn sync_apply(
    master_key: String,
    confirm_conflicts: bool,
    state: State<'_, GuiState>,
) -> Result<SyncImportReportDto, String> {
    state.set_sync_key(&master_key); // session memory only (issue #99)
    let (engine, backend) = sync_engine()?;
    let payloads = pull_payloads(&engine, backend.as_ref(), &master_key)
        .await
        .map_err(|e| e.to_string())?;
    // Planning and applying touch the disk (atomic writes + the config
    // transaction lock) — blocking work on a blocking task (§3.4).
    let report = tauri::async_runtime::spawn_blocking(move || {
        let manifest = load_manifest(engine.staging_dir()).map_err(|e| e.to_string())?;
        let paths = ImportPaths::from_platform().map_err(|e| e.to_string())?;
        let plan = plan_import(&manifest, &payloads, &paths);
        let report =
            apply_import(&plan, &payloads, &paths, confirm_conflicts).map_err(|e| e.to_string())?;
        Ok::<SyncImportReportDto, String>(SyncImportReportDto {
            applied: report.applied,
            skipped: report.skipped,
        })
    })
    .await
    .map_err(|e| format!("sync apply task failed: {e}"))??;
    Ok(report)
}

/// What one manual push achieved, split so the UI can show a clean success, a
/// partial success with warnings, or an error — and whether a local restore
/// point was sealed for what landed (issue #122). `Err` means nothing reached
/// the backend; diverged-but-durable outcomes come back as warnings instead.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncPushReportDto {
    /// Entry ids that reached the backend.
    pub pushed: Vec<String>,
    /// Partial-success and restore-point warnings; empty on a clean push.
    pub warnings: Vec<String>,
    /// Whether a sealed restore generation covers `pushed`.
    pub history_recorded: bool,
}

/// Push this machine's allowlisted state (hosts, settings subset, vault host-name
/// references) through the engine. Only ids in the core allowlist can ever be
/// pushed; host secrets and vault secrets are filtered out upstream
/// (`crate::user_sync`), and this command never sees a plaintext secret it
/// could store — the sync key is borrowed for sealing only.
/// The push rides the shared fetch-merge-push-mirror round trip (issue #102):
/// it publishes the encrypted manifest mirror conflict-safely, so other
/// devices preview against true remote state instead of stale local merges.
/// Remote-side and restore-point divergence is reported per half (issue #122)
/// via [`SyncPushReportDto::warnings`] rather than a masked all-or-nothing bit.
#[tauri::command]
#[specta::specta]
pub async fn sync_push(
    master_key: String,
    state: State<'_, GuiState>,
) -> Result<SyncPushReportDto, String> {
    state.set_sync_key(&master_key); // session memory only (issue #99)
    let hosts = state.host_records();
    let app = load_app_config(None).map_err(|e| e.to_string())?;
    let settings = SyncedSettings::from_config(&app);
    // Issue #98: vault refs come from the enumeration API (names only), and the
    // push honors this machine's selective per-entry config — a deselected entry
    // is never sealed or sent.
    let refs = state.vault_reference_names();
    let bundle =
        build_export_bundle(&hosts, Some(&settings), Some(&refs)).map_err(|e| e.to_string())?;
    let (engine, backend) = sync_engine()?;
    let outcome = push_selected(
        &engine,
        backend.as_ref(),
        &master_key,
        &app.cloud_sync.sync_entries,
        &bundle,
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(SyncPushReportDto {
        warnings: outcome.warnings(),
        pushed: outcome.pushed,
        history_recorded: outcome.history_recorded,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use valkyriessh_core::sync::{LocalDirBackend, SyncBackend};
    use valkyriessh_core::user_sync::{push_selected, ENTRY_HOSTS};

    /// Issue #127 — `sync_push` delegates its backend interaction to
    /// [`push_selected`], so exercising that exit proves the real selective GUI
    /// path publishes the encrypted manifest mirror (conflict-safely) instead
    /// of leaving other devices' previews stale.
    /// Only the `State<GuiState>` host extraction is left to the live app — the
    /// bundle it builds feeds this same exit unchanged.
    #[tokio::test]
    async fn sync_push_path_publishes_the_manifest_mirror() {
        let dir = std::env::temp_dir().join(format!(
            "vsk-gui-push-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("epoch")
                .as_millis()
        ));
        let staging = dir.join("staging");
        std::fs::create_dir_all(&staging).expect("staging");
        let engine = valkyriessh_core::sync::SyncEngine::new(&staging);
        let backend = LocalDirBackend::new(dir.join("backend"));

        // Exactly what sync_push hands to the exit: an allowlisted bundle.
        let mut bundle = BTreeMap::new();
        bundle.insert(
            ENTRY_HOSTS.to_string(),
            b"[[hosts]]\nname = \"gui\"".to_vec(),
        );
        let selected = vec![ENTRY_HOSTS.to_string()];
        let outcome = push_selected(&engine, &backend, "gui-session-key", &selected, &bundle)
            .await
            .map_err(|e| e.to_string())
            .expect("selective GUI push");
        assert_eq!(outcome.pushed, vec![ENTRY_HOSTS.to_string()]);
        assert!(
            outcome.is_clean(),
            "clean GUI push: {:?}",
            outcome.warnings()
        );

        // The mirror is published and openable with the session key — other
        // devices' `sync_preview` now plans against this remote state.
        let stored = backend
            .pull(valkyriessh_core::sync::MANIFEST_ENTRY)
            .await
            .expect("pull mirror")
            .expect("mirror must be published by the GUI push path");
        assert_eq!(&stored[..4], b"VSC1", "mirror stays sealed ciphertext");
        let mirror = engine
            .fetch_remote_manifest(&backend, "gui-session-key")
            .await
            .expect("fetch mirror")
            .expect("mirror present");
        assert!(mirror.entries.iter().any(|entry| entry.id == ENTRY_HOSTS));

        std::fs::remove_dir_all(&dir).ok(); // best-effort cleanup
    }
}
