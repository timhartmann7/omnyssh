//! Vault lifecycle commands (issues #100/#149, tech-gui.md §4.2): report state on
//! startup, create on first run, unlock per session, lock on demand, and record a
//! declined prompt. The master password never crosses back out, and no error path
//! or log line carries it.

use serde::Serialize;
use tauri::State;

use crate::state::GuiState;

/// What the frontend's vault prompt renders from: does a vault file exist on disk,
/// and is it unlocked in this session.
#[derive(Debug, Clone, Serialize, specta::Type)]
pub struct VaultStatus {
    pub exists: bool,
    pub unlocked: bool,
}

impl From<(bool, bool)> for VaultStatus {
    fn from((exists, unlocked): (bool, bool)) -> Self {
        Self { exists, unlocked }
    }
}

/// Minimum master-password length enforced at create time.
const MIN_MASTER_LEN: usize = 8;

/// Current vault state — safe to call before the prompt decides anything.
#[tauri::command]
#[specta::specta]
pub fn vault_state(state: State<'_, GuiState>) -> VaultStatus {
    state.vault_status().into()
}

/// Unlock this session's vault with `master`. The argon2 KDF is blocking work — it
/// runs on a blocking task so the async workers and the event bridge keep flowing
/// (§3.4). A wrong master surfaces as the vault's opaque unlock failure.
#[tauri::command]
#[specta::specta]
pub async fn vault_unlock(
    master: String,
    state: State<'_, GuiState>,
) -> Result<VaultStatus, String> {
    let vault = state.vault_handle();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut slot = vault.lock().expect("vault lock poisoned");
        match slot.as_mut() {
            Some(vault) => vault.unlock(&master).map_err(|e| e.to_string()),
            None => Err("Vault unavailable: cannot determine the config directory".to_string()),
        }
    })
    .await;
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(message)) => return Err(message),
        Err(e) => return Err(format!("vault unlock task failed: {e}")),
    }
    Ok(state.vault_status().into())
}

/// Create the vault with a new `master` and leave it unlocked. Creation happens
/// exactly once — a second attempt is rejected by the core (`AlreadyInitialized`).
#[tauri::command]
#[specta::specta]
pub async fn vault_create(
    master: String,
    state: State<'_, GuiState>,
) -> Result<VaultStatus, String> {
    if master.chars().count() < MIN_MASTER_LEN {
        return Err("Master password must be at least 8 characters".to_string());
    }
    let vault = state.vault_handle();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut slot = vault.lock().expect("vault lock poisoned");
        match slot.as_mut() {
            Some(vault) => vault.initialize(&master).map_err(|e| e.to_string()),
            None => Err("Vault unavailable: cannot determine the config directory".to_string()),
        }
    })
    .await;
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(message)) => return Err(message),
        Err(e) => return Err(format!("vault create task failed: {e}")),
    }
    Ok(state.vault_status().into())
}

/// Lock the session vault; the blob stays on disk and the next use needs `master`
/// again.
#[tauri::command]
#[specta::specta]
pub fn vault_lock(state: State<'_, GuiState>) -> VaultStatus {
    state.vault_lock();
    state.vault_status().into()
}

/// Record that the frontend declined the vault-setup prompt for this session — the
/// prompt stays suppressed until the app restarts.
#[tauri::command]
#[specta::specta]
pub fn vault_decline(state: State<'_, GuiState>) {
    state.mark_vault_declined();
}
