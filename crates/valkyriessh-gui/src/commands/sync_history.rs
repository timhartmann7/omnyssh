//! GUI IPC commands for sync restore history (issue 106). A restore generation
//! is a sealed snapshot recorded after each successful push; these three thin
//! commands expose the core `sync_history` API to the settings screen: list,
//! preview and apply. Same discipline as `sync.rs` — validate input, call the
//! core, return a DTO or a plain-string error. Wrong-key and corrupt generations
//! surface the core's clean [`HistoryError`] text verbatim.
//! The session sync key is a per-call argument only (never written to config,
//! disk, or logs); listing needs no key at all because sidecars carry counts,
//! timestamps and ids — never payload bytes or key material. Preview and apply
//! run through the *same* import planner as a normal import, so restore diffs
//! render with exactly the summaries the import preview shows, and a destructive
//! plan is refused unless `confirmed` is true. Preview writes nothing: cancelling
//! afterwards leaves local state untouched (issue 106 acceptance).

use std::path::PathBuf;

use serde::Serialize;
use tauri::State;

use crate::commands::sync::{SyncChangeDto, SyncImportReportDto, SyncPreviewDto};
use crate::state::GuiState;
use valkyriessh_core::sync_history::{
    apply_restore, list_history, preview_restore, sync_history_dir, GenerationMeta,
};
use valkyriessh_core::user_sync::{ImportAction, ImportPaths};

/// One restore point for the settings list — the non-secret sidecar fields only.
/// `None` per category means that category was not part of the generation;
/// counts are entry counts (for `settings`, 0 or 1).
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GenerationMetaDto {
    /// Unique id; also the file-name stem under the history directory.
    pub generation_id: String,
    /// Creation time (unix milliseconds), stamped at record time.
    pub created_at_ms: i64,
    /// Synced host count in the sealed payload.
    pub hosts: Option<usize>,
    /// Present (1) or absent when the category is not part of this generation.
    pub settings: Option<usize>,
    /// Vault-reference name count in the sealed payload.
    pub vault_refs: Option<usize>,
}

impl From<&GenerationMeta> for GenerationMetaDto {
    fn from(meta: &GenerationMeta) -> Self {
        Self {
            generation_id: meta.generation_id.clone(),
            created_at_ms: meta.created_at_ms,
            hosts: meta.counts.hosts,
            settings: meta.counts.settings,
            vault_refs: meta.counts.vault_refs,
        }
    }
}

fn history_dir() -> Result<PathBuf, String> {
    sync_history_dir().ok_or_else(|| "cannot locate the sync history directory".to_string())
}

/// Map a planned import to the wire shape both the normal preview and the
/// restore preview share — same summaries, same conflict accounting.
fn preview_dto(plan: &valkyriessh_core::user_sync::SyncPlan) -> SyncPreviewDto {
    SyncPreviewDto {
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
    }
}

/// List every completed restore generation, newest semantics left to the caller.
/// Metadata only — no sync key needed, nothing decrypted, zero writes.
#[tauri::command]
#[specta::specta]
pub fn sync_history_list() -> Result<Vec<GenerationMetaDto>, String> {
    let dir = history_dir()?;
    Ok(list_history(&dir)
        .iter()
        .map(GenerationMetaDto::from)
        .collect())
}

/// Preview what restoring `generation_id` would do to current local state: the
/// sealed payload is decrypted with the session key and run through the import
/// planner against an empty manifest, so any drifted local file shows up as a
/// conflict instead of being silently clobbered. Pure — nothing is written.
#[tauri::command]
#[specta::specta]
pub async fn sync_history_preview(
    generation_id: String,
    master_key: String,
    state: State<'_, GuiState>,
) -> Result<SyncPreviewDto, String> {
    // Same session-memory treatment as `sync_preview` (issue #99 precedent): the
    // entered key is held for the run only, never persisted.
    state.set_sync_key(&master_key);
    let dir = history_dir()?;
    // Decryption + planning touch the disk — blocking work on a blocking task.
    tauri::async_runtime::spawn_blocking(move || {
        let paths = ImportPaths::from_platform().map_err(|e| e.to_string())?;
        let plan = preview_restore(&dir, &generation_id, &master_key, &paths)
            .map_err(|e| e.to_string())?;
        Ok::<SyncPreviewDto, String>(preview_dto(&plan))
    })
    .await
    .map_err(|e| format!("restore preview task failed: {e}"))?
}

/// Restore a generation through the same transaction engine path as an import.
/// `confirmed` must be true when the plan would remove or overwrite local
/// entries — apply then refuses outright otherwise, so an unconfirmed overwrite
/// can never happen silently (issue 106 acceptance). Wrong key or corrupted
/// generation fails before any write happens.
#[tauri::command]
#[specta::specta]
pub async fn sync_history_apply(
    generation_id: String,
    master_key: String,
    confirmed: bool,
    state: State<'_, GuiState>,
) -> Result<SyncImportReportDto, String> {
    state.set_sync_key(&master_key); // session memory only (issue #99 precedent)
    let dir = history_dir()?;
    tauri::async_runtime::spawn_blocking(move || {
        let paths = ImportPaths::from_platform().map_err(|e| e.to_string())?;
        let report = apply_restore(&dir, &generation_id, &master_key, &paths, confirmed)
            .map_err(|e| e.to_string())?;
        Ok::<SyncImportReportDto, String>(SyncImportReportDto {
            applied: report.applied,
            skipped: report.skipped,
        })
    })
    .await
    .map_err(|e| format!("restore apply task failed: {e}"))?
}
