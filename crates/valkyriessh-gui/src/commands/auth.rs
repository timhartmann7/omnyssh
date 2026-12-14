//! Unlock passphrase-protected identity files and answer login-password
//! prompts (in-memory only).

use crate::error::CommandError;

/// Decrypt `key_path` with `passphrase` and remember it for this process. Only a
/// key the core reported in `key-passphrase-required` is accepted; connections
/// waiting on it retry at once.
#[tauri::command]
#[specta::specta]
pub async fn unlock_identity(key_path: String, passphrase: String) -> Result<(), CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        valkyriessh_core::ssh::identity::unlock(&key_path, &passphrase)
    })
    .await
    .map_err(|e| CommandError {
        message: format!("unlock task failed: {e}"),
    })?
    .map_err(|e| CommandError {
        message: e.to_string(),
    })
}

/// Answer the `password-required` prompt `request_id`: a password to try, or
/// `null` to cancel that login. The connection checks it with the server and
/// asks again if it is refused.
#[tauri::command]
#[specta::specta]
pub fn answer_password(request_id: u64, password: Option<String>) -> Result<(), CommandError> {
    valkyriessh_core::ssh::password::answer(request_id, password).map_err(|e| CommandError {
        message: e.to_string(),
    })
}

/// Answer the `kbd-challenge-required` prompt `request_id` (#47): the code, or
/// other answer, to send to the server, or `null` to cancel that login. The
/// server's own prompt text was shown verbatim; only the answer crosses inbound.
#[tauri::command]
#[specta::specta]
pub fn answer_kbd_challenge(request_id: u64, answer: Option<String>) -> Result<(), CommandError> {
    valkyriessh_core::ssh::password::answer_kbd_challenge(request_id, answer).map_err(|e| {
        CommandError {
            message: e.to_string(),
        }
    })
}

/// Answer an unknown SSH host-key verification prompt (`trust_save`, `trust_once`, or `reject`).
#[tauri::command]
#[specta::specta]
pub fn answer_host_key(request_id: u64, decision: String) -> Result<(), CommandError> {
    let parsed = match decision.as_str() {
        "trust_save" => valkyriessh_core::ssh::host_key::HostKeyDecision::TrustAndSave,
        "trust_once" => valkyriessh_core::ssh::host_key::HostKeyDecision::TrustOnce,
        "reject" => valkyriessh_core::ssh::host_key::HostKeyDecision::Reject,
        other => {
            return Err(CommandError {
                message: format!("invalid host-key decision: {other}"),
            });
        }
    };
    valkyriessh_core::ssh::host_key::answer(request_id, parsed).map_err(|e| CommandError {
        message: e.to_string(),
    })
}
