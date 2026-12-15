//! AI assistant commands (#17, Phase-2a slice). Deliberately unwired this wave: the
//! Svelte screen lands in a follow-up PR, so these two commands exist ahead of any
//! frontend caller. `ai_health` is fully deterministic (no network); `ai_chat` performs
//! at most one bounded request to the user-configured endpoint and only when the
//! assistant is explicitly enabled with a model set — it never silently succeeds while
//! disabled or unconfigured (#17's typed-error obligation).

use valkyriessh_core::ai::{
    endpoint_is_loopback, privacy_warning, provider_for, redact, CHAT_SYSTEM_PROMPT,
};
use valkyriessh_core::config::app_config::{load_app_config, AiConfig};

use crate::dto::{AiCapabilitiesDto, AiChatDto, AiCommandError, AiErrorKindDto, AiHealthDto};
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
}
