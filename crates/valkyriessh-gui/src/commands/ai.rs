//! AI assistant commands (#17 foundation, issue 107 provider controls). `ai_health`
//! is fully deterministic (no network); `ai_chat` performs at most one bounded request
//! to the user-configured endpoint and only when the assistant is explicitly enabled
//! with a model set — it never silently succeeds while disabled or unconfigured (#17's
//! typed-error obligation). The three additions here wire the settings panel:
//! `ai_save_config` persists the `[ai]` section (core `save_ai_config`, previously
//! uncalled), `ai_test_connection` runs one bounded provider probe, and
//! `ai_diagnostics` exposes the deterministic built-in help that needs no model.
//! This surface is keyless by design — there is no API-key parameter anywhere and
//! none is ever echoed back; keyless local-only is the supported shape (issue 107).

use valkyriessh_core::ai::{
    collect_diagnostics, endpoint_is_loopback, privacy_warning, provider_for, redact,
    CHAT_SYSTEM_PROMPT,
};
use valkyriessh_core::config::app_config::{
    load_app_config, save_ai_config as core_save_ai_config, AiConfig,
};

use crate::dto::{
    AiCapabilitiesDto, AiChatDto, AiCommandError, AiConnectionTestDto, AiDiagnosticsDto,
    AiErrorKindDto, AiHealthDto,
};
use crate::error::CommandError;

/// Pure mapping from the persisted `[ai]` section to the `ai_health` answer — testable
/// without a Tauri runtime. Deterministic: no socket is read and nothing is spawned.
pub fn health_dto(config: &AiConfig) -> AiHealthDto {
    let sanitized = config.sanitized();
    let configured = config.enabled && !config.model.trim().is_empty();
    AiHealthDto {
        enabled: config.enabled,
        endpoint_loopback: endpoint_is_loopback(&config.endpoint_url),
        privacy_warning: privacy_warning(config),
        capabilities: configured.then_some(AiCapabilitiesDto {
            chat: true,
            timeout_secs: sanitized.timeout_secs,
            max_output_tokens: sanitized.max_output_tokens,
        }),
    }
}

/// The chat path shared by the command and its tests: a typed error when disabled or
/// unconfigured; at most one bounded request otherwise (timeout-only cancellation).
pub async fn chat_with_config(
    config: &AiConfig,
    message: &str,
) -> Result<AiChatDto, AiCommandError> {
    if !config.enabled {
        return Err(AiCommandError::new(
            AiErrorKindDto::Disabled,
            "The AI assistant is disabled. Enable it before starting a chat.",
        ));
    }
    let provider = provider_for(config).map_err(AiCommandError::from)?;
    // Enforce privacy at the backend boundary; frontend callers must never be
    // able to bypass redaction by invoking ai_chat directly.
    let safe_message = redact(message);
    let reply = provider
        .chat(CHAT_SYSTEM_PROMPT, &safe_message)
        .await
        .map_err(AiCommandError::from)?;
    Ok(AiChatDto {
        reply,
        model: config.model.clone(),
    })
}

/// Health snapshot for the (future) assistant screen (#17). Deterministic — this never
/// touches the network, so it is safe to call at any time.
#[tauri::command]
#[specta::specta]
pub async fn ai_health() -> Result<AiHealthDto, CommandError> {
    let config = tauri::async_runtime::spawn_blocking(|| load_app_config(None))
        .await
        .map_err(|e| CommandError {
            message: format!("config load task failed: {e}"),
        })?
        .map_err(|e| CommandError {
            message: e.to_string(),
        })?;
    Ok(health_dto(&config.ai))
}

/// One chat turn (#17). Never silently succeeds while disabled or unconfigured — a
/// typed `AiCommandError` carries the reason instead. Empty input is rejected before
/// the config is even read.
#[tauri::command]
#[specta::specta]
pub async fn ai_chat(message: String) -> Result<AiChatDto, AiCommandError> {
    if message.trim().is_empty() {
        return Err(AiCommandError::new(
            AiErrorKindDto::InvalidInput,
            "Message is empty.",
        ));
    }
    let config = tauri::async_runtime::spawn_blocking(|| load_app_config(None))
        .await
        .map_err(|e| {
            AiCommandError::new(
                AiErrorKindDto::Provider,
                format!("config load task failed: {e}"),
            )
        })?
        .map_err(|e| AiCommandError::new(AiErrorKindDto::Provider, e.to_string()))?;
    chat_with_config(&config.ai, &message).await
}

/// Whether a settings-panel endpoint is acceptable: non-empty after trimming and an
/// explicit `http://`/`https://` scheme. Deterministic string check — no URL crate,
/// matching the core's deliberately conservative posture; anything it cannot
/// confidently accept is rejected here rather than guessed at later.
fn valid_endpoint(endpoint: &str) -> Option<&str> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(trimmed)
    } else {
        None
    }
}

/// Validate the panel input and clamp it into [`AiConfig::sanitized`]'s bounds, so an
/// out-of-range timeout/token can neither hang a request nor ask for an unbounded one.
/// Pure — asserted without a Tauri runtime or a filesystem write. Strings are trimmed;
/// there is no secret parameter to validate because none exists on this surface.
pub fn provider_settings(
    enabled: bool,
    endpoint: &str,
    model: &str,
    timeout_secs: u64,
    max_tokens: u32,
) -> Result<AiConfig, CommandError> {
    let endpoint = valid_endpoint(endpoint).ok_or_else(|| CommandError {
        message: String::from(
            "Endpoint must be a non-empty http:// or https:// URL (a loopback default like \
             http://127.0.0.1:8080/v1 keeps everything local).",
        ),
    })?;
    Ok(AiConfig {
        enabled,
        endpoint_url: endpoint.to_string(),
        model: model.trim().to_string(),
        timeout_secs,
        max_output_tokens: max_tokens,
    }
    .sanitized())
}

/// Build the throwaway config behind `ai_test_connection`. The probe is a read-only,
/// user-invoked bounded `GET /models` — it never chats and is never persisted, so it
/// deliberately carries `enabled = true` even while the assistant itself stays off on
/// disk. Chat stays gated by the enable flag; only the connectivity check bypasses it.
pub fn probe_config(
    endpoint: &str,
    model: &str,
    timeout_secs: u64,
) -> Result<AiConfig, AiCommandError> {
    let endpoint = valid_endpoint(endpoint).ok_or_else(|| {
        AiCommandError::new(
            AiErrorKindDto::InvalidInput,
            "Enter an http:// or https:// endpoint URL before testing.",
        )
    })?;
    if model.trim().is_empty() {
        return Err(AiCommandError::new(
            AiErrorKindDto::InvalidInput,
            "Enter a model name first — the probe needs one and the app never guesses.",
        ));
    }
    Ok(AiConfig {
        enabled: true,
        endpoint_url: endpoint.to_string(),
        model: model.trim().to_string(),
        timeout_secs,
        max_output_tokens: AiConfig::MIN_OUTPUT_TOKENS,
    }
    .sanitized())
}

/// Render a probe outcome for the settings panel. A failure detail rides through
/// [`redact`] first, so secret-looking material in a transport error message can
/// never reach the UI (issue 107's no-secrets obligation).
pub fn connection_test_outcome(
    result: Result<valkyriessh_core::ai::Capabilities, valkyriessh_core::ai::AiError>,
) -> AiConnectionTestDto {
    match result {
        Ok(caps) => AiConnectionTestDto {
            reachable: true,
            detail: format!(
                "Endpoint answered. Chat is ready with a {}s timeout and {} max tokens.",
                caps.timeout_secs, caps.max_output_tokens
            ),
        },
        Err(e) => AiConnectionTestDto {
            reachable: false,
            detail: redact(&e.to_string()),
        },
    }
}

/// Persist the `[ai]` section from the settings panel (issue 107). This is the first
/// caller of core `save_ai_config`; input is validated and clamped deterministically
/// before anything is written, and the answer echoes the effective health snapshot —
/// never any credential, because none is accepted on this surface.
#[tauri::command]
#[specta::specta]
pub async fn ai_save_config(
    enabled: bool,
    endpoint: String,
    model: String,
    timeout_secs: u64,
    max_tokens: u32,
) -> Result<AiHealthDto, CommandError> {
    let config = provider_settings(enabled, &endpoint, &model, timeout_secs, max_tokens)?;
    let to_save = config.clone();
    tauri::async_runtime::spawn_blocking(move || core_save_ai_config(&to_save))
        .await
        .map_err(|e| CommandError {
            message: format!("config save task failed: {e}"),
        })?
        .map_err(|e| CommandError {
            message: format!("failed to save AI settings: {e}"),
        })?;
    Ok(health_dto(&config))
}

/// One bounded connectivity probe against the panel's endpoint (issue 107): the
/// provider's own health() check — a single `GET /models`, never retried or polled in
/// the background. Unreachable is a renderable outcome (`reachable = false` with the
/// redacted detail), not an IPC error; only invalid input returns a typed refusal.
#[tauri::command]
#[specta::specta]
pub async fn ai_test_connection(
    endpoint: String,
    model: String,
    timeout_secs: u64,
) -> Result<AiConnectionTestDto, AiCommandError> {
    let config = probe_config(&endpoint, &model, timeout_secs)?;
    let provider = provider_for(&config).map_err(AiCommandError::from)?;
    Ok(connection_test_outcome(provider.health().await))
}

/// The deterministic built-in help (issue 107): every check derives from the
/// filesystem/environment/config and needs no model — exactly what the assistant
/// screen renders while none is configured. Never touches the network.
#[tauri::command]
#[specta::specta]
pub async fn ai_diagnostics() -> Result<AiDiagnosticsDto, CommandError> {
    let report = tauri::async_runtime::spawn_blocking(|| collect_diagnostics(None))
        .await
        .map_err(|e| CommandError {
            message: format!("diagnostics task failed: {e}"),
        })?;
    Ok(AiDiagnosticsDto::from(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default state the UI must render before the user touches anything: off,
    /// loopback-only, no warning, no capabilities (#17's "nothing enabled by default").
    #[test]
    fn health_dto_reports_disabled_default_state() {
        let dto = health_dto(&AiConfig::default());
        assert!(!dto.enabled);
        assert!(dto.endpoint_loopback);
        assert!(dto.privacy_warning.is_none());
        assert!(
            dto.capabilities.is_none(),
            "a disabled assistant reports no capabilities"
        );
    }

    #[test]
    fn health_dto_flags_remote_endpoints_and_omits_capabilities_without_model() {
        let remote = AiConfig {
            enabled: true,
            endpoint_url: "https://example.com/v1".to_string(),
            ..AiConfig::default()
        };
        let dto = health_dto(&remote);
        assert!(!dto.endpoint_loopback);
        assert!(dto.privacy_warning.is_some());
        // Enabled but no model configured: still no capabilities.
        assert!(dto.capabilities.is_none());

        let configured = AiConfig {
            model: "llama3".to_string(),
            ..remote
        };
        let dto = health_dto(&configured);
        let caps = dto
            .capabilities
            .expect("configured assistant reports capabilities");
        assert!(caps.chat);
        assert_eq!(caps.timeout_secs, 30);
        assert_eq!(caps.max_output_tokens, 2048);
    }

    /// #17's core obligation: `ai_chat` while disabled returns a typed error and never
    /// silently succeeds (same harness style as the state.rs unit tests — no Tauri app).
    #[tokio::test]
    async fn chat_fails_typed_when_disabled() {
        let err = chat_with_config(&AiConfig::default(), "why is ssh failing?")
            .await
            .expect_err("a disabled assistant must never silently succeed");
        assert_eq!(err.kind, AiErrorKindDto::Disabled);
    }

    #[tokio::test]
    async fn chat_fails_typed_when_model_missing() {
        let enabled = AiConfig {
            enabled: true,
            ..AiConfig::default()
        };
        let err = chat_with_config(&enabled, "hello")
            .await
            .expect_err("no model means a typed error, never a guessed model");
        assert_eq!(err.kind, AiErrorKindDto::NotConfigured);
    }

    // -- issue 107 provider controls ----------------------------------------

    /// Panel input clamps deterministically into the core bounds — an absurd timeout
    /// or token count is corrected, never persisted as-is (the `sanitized` contract).
    #[test]
    fn provider_settings_clamp_out_of_range_bounds() {
        let config = provider_settings(true, "http://127.0.0.1:8080/v1", "llama3", 999_999, 1)
            .expect("a loopback endpoint with a model is valid");
        assert_eq!(config.timeout_secs, AiConfig::MAX_TIMEOUT_SECS);
        assert_eq!(config.max_output_tokens, AiConfig::MIN_OUTPUT_TOKENS);
        assert!(config.enabled);
        // Strings are trimmed before persistence.
        let config = provider_settings(true, "  http://localhost:11434/v1  ", "  llama3 ", 30, 512)
            .expect("padded input trims cleanly");
        assert_eq!(config.endpoint_url, "http://localhost:11434/v1");
        assert_eq!(config.model, "llama3");
    }

    /// A missing or non-http(s) endpoint is rejected before anything is written — the
    /// message locks the guidance the settings panel shows.
    #[test]
    fn provider_settings_reject_empty_and_non_http_endpoints() {
        for bad in ["", "   ", "ftp://127.0.0.1:21", "127.0.0.1:8080/v1"] {
            let err = provider_settings(true, bad, "llama3", 30, 512)
                .expect_err("an unusable endpoint must be rejected");
            assert!(err.message.contains("http://"), "{}", err.message);
        }
    }

    /// The probe config carries `enabled = true` purely as a read-only carrier (the
    /// persisted `[ai]` section stays untouched by the probe), clamps its bounds, and
    /// refuses input with typed kinds rather than guessing.
    #[test]
    fn probe_config_requires_endpoint_and_model_with_typed_kinds() {
        let err = probe_config("", "llama3", 30).unwrap_err();
        assert_eq!(err.kind, AiErrorKindDto::InvalidInput);

        let err = probe_config("http://127.0.0.1:8080/v1", "  ", 30).unwrap_err();
        assert_eq!(err.kind, AiErrorKindDto::InvalidInput);
        assert!(
            err.message.contains("never guesses"),
            "the refusal must say the app refuses to guess a model: {}",
            err.message
        );

        let config = probe_config("https://example.com/v1", "llama3", 999_999)
            .expect("a valid probe config builds");
        assert!(
            config.enabled,
            "the probe carrier is enabled for the client build only"
        );
        assert_eq!(config.timeout_secs, AiConfig::MAX_TIMEOUT_SECS);
    }

    /// A failed probe renders as `reachable = false` with a redacted detail — secret
    /// material in a transport message can never ride into the UI (issue 107).
    #[test]
    fn connection_outcome_renders_unreachable_with_redacted_detail() {
        let dto = connection_test_outcome(Err(valkyriessh_core::ai::AiError::Transport(
            String::from("connect failed password=hunter2"),
        )));
        assert!(!dto.reachable);
        assert!(dto.detail.contains("[REDACTED]"), "{}", dto.detail);
        assert!(!dto.detail.contains("hunter2"), "{}", dto.detail);
    }

    #[test]
    fn connection_outcome_renders_reachable_with_effective_bounds() {
        let caps = valkyriessh_core::ai::Capabilities {
            chat: true,
            timeout_secs: 45,
            max_output_tokens: 1024,
        };
        let dto = connection_test_outcome(Ok(caps));
        assert!(dto.reachable);
        assert!(dto.detail.contains("45s"), "{}", dto.detail);
        assert!(dto.detail.contains("1024"), "{}", dto.detail);
    }

    /// The diagnostics mapping passes every deterministic field through untouched —
    /// the built-in help renders from this with no model configured.
    #[test]
    fn diagnostics_dto_maps_every_check() {
        let report = valkyriessh_core::ai::AiDiagnostics {
            ssh_available: true,
            agent_available: false,
            config_ok: false,
            config_error: Some(String::from("parse error at line 3")),
        };
        let dto = AiDiagnosticsDto::from(report);
        assert!(dto.ssh_available);
        assert!(!dto.agent_available);
        assert!(!dto.config_ok);
        assert_eq!(dto.config_error.as_deref(), Some("parse error at line 3"));
    }
}
