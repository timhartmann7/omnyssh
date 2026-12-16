//! User-triggered connection diagnostics (#105): thin, headless-safe wrappers
//! around `valkyriessh_core::diagnostics`. Nothing here schedules probes — every
//! run happens because the UI asked once. Reports cross IPC as flat camelCase
//! DTOs; failure classes travel as label + hint strings so the UI never
//! re-derives remediation text and raw error chains never reach the frontend.

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::error::CommandError;
use crate::state::GuiState;
use valkyriessh_core::diagnostics::{DiagnosticOptions, DiagnosticReport, Stage, StageOutcome};
use valkyriessh_core::ssh::client::Host;

/// One probe's outcome as the UI wants it: a boolean verdict plus the two extra
/// shapes an outcome can carry (a classified failure, or the skip reason).
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StageOutcomeDto {
    /// True when the check passed.
    pub ok: bool,
    /// Set when the stage was skipped; why it did not apply.
    pub skipped_reason: Option<String>,
    /// Failure class label (e.g. `connection-refused`) when the check failed.
    pub failure_label: Option<String>,
    /// One-line remediation for the failure, if any.
    pub failure_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsStageDto {
    /// `dns` | `tcp` | `handshake` | `host-key` | `auth`.
    pub stage: String,
    /// Which candidate address this result is about; null for host-level stages.
    pub address: Option<String>,
    pub outcome: StageOutcomeDto,
    pub elapsed_ms: u64,
    /// Already-redacted detail line from the core classifier.
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsReportDto {
    pub host_name: String,
    pub duration_ms: u64,
    /// Ordered; one group per candidate address tried.
    pub stages: Vec<DiagnosticsStageDto>,
    /// Headline verdict label when something failed; null when reachable/auth OK.
    pub verdict_label: Option<String>,
    pub verdict_hint: Option<String>,
    /// RTT this run measured (first sample); null when nothing completed.
    pub rtt_ms: Option<u32>,
    /// The shareable redacted text — safe for clipboard and issue reports.
    pub redacted_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AddressProbeDto {
    pub address: String,
    pub dns: StageOutcomeDto,
    /// Resolved public addresses as strings; safe to render.
    pub resolved: Vec<String>,
    pub tcp: StageOutcomeDto,
    pub elapsed_ms: u64,
}

fn stage_name(stage: &Stage) -> &'static str {
    match stage {
        Stage::Dns => "dns",
        Stage::Tcp => "tcp",
        Stage::Handshake => "handshake",
        Stage::HostKey => "host-key",
        Stage::Auth => "auth",
    }
}

fn outcome_dto(outcome: &StageOutcome) -> StageOutcomeDto {
    match outcome {
        StageOutcome::Ok => StageOutcomeDto {
            ok: true,
            skipped_reason: None,
            failure_label: None,
            failure_hint: None,
        },
        StageOutcome::Failed(class) => StageOutcomeDto {
            ok: false,
            skipped_reason: None,
            failure_label: Some(class.label().to_string()),
            failure_hint: Some(class.hint().to_string()),
        },
        StageOutcome::Skipped(why) => StageOutcomeDto {
            ok: false,
            skipped_reason: Some(why.clone()),
            failure_label: None,
            failure_hint: None,
        },
    }
}

fn report_dto(report: &DiagnosticReport) -> DiagnosticsReportDto {
    DiagnosticsReportDto {
        host_name: report.host_name.clone(),
        duration_ms: report.duration.as_millis() as u64,
        stages: report
            .results
            .iter()
            .map(|r| DiagnosticsStageDto {
                stage: stage_name(&r.stage).to_string(),
                address: r.address.clone(),
                outcome: outcome_dto(&r.outcome),
                elapsed_ms: r.elapsed.as_millis() as u64,
                detail: r.detail.clone(),
            })
            .collect(),
        verdict_label: report.verdict.as_ref().map(|c| c.label().to_string()),
        verdict_hint: report.verdict.as_ref().map(|c| c.hint().to_string()),
        rtt_ms: report.latency_samples.first().map(|s| s.rtt_ms),
        redacted_text: report.redacted_text(),
    }
}

fn lookup_host(state: &State<'_, GuiState>, host_name: &str) -> Result<Host, CommandError> {
    state.host_by_name(host_name).ok_or_else(|| CommandError {
        message: format!("no saved host named '{host_name}'"),
    })
}

/// Full connection health check for a saved host (#105). Runs DNS, TCP
/// (every candidate address), handshake and auth as far as it can without
/// prompting; records one RTT sample because the user explicitly asked.
#[tauri::command]
#[specta::specta]
pub async fn test_connection(
    host_name: String,
    state: State<'_, GuiState>,
) -> Result<DiagnosticsReportDto, CommandError> {
    let host = lookup_host(&state, &host_name)?;
    // Depth::Full is the default; interactive stays false so a shell or CI run
    // can never park on a passphrase prompt.
    let opts = DiagnosticOptions {
        record_latency: true,
        ..Default::default()
    };
    let report = valkyriessh_core::diagnostics::diagnose(&host, &opts).await;
    Ok(report_dto(&report))
}

/// Reachability-only pre-flight: DNS + TCP per candidate address, never
/// authenticates (#105). Cheap enough to run on a detail view open.
#[tauri::command]
#[specta::specta]
pub async fn quick_check(
    host_name: String,
    state: State<'_, GuiState>,
) -> Result<Vec<AddressProbeDto>, CommandError> {
    let host = lookup_host(&state, &host_name)?;
    let probes = valkyriessh_core::diagnostics::quick_check(&host, None).await;
    Ok(probes
        .into_iter()
        .map(|p| AddressProbeDto {
            address: p.address.clone(),
            dns: outcome_dto(&p.dns),
            resolved: p.resolved.iter().map(|a| a.to_string()).collect(),
            tcp: outcome_dto(&p.tcp),
            elapsed_ms: p.elapsed.as_millis() as u64,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ok_outcome_carries_no_failure_fields() {
        let dto = outcome_dto(&StageOutcome::Ok);
        assert!(dto.ok && dto.failure_label.is_none() && dto.skipped_reason.is_none());
    }

    #[test]
    fn failed_outcome_carries_label_and_hint() {
        use valkyriessh_core::diagnostics::FailureClass;
        let dto = outcome_dto(&StageOutcome::Failed(FailureClass::ConnectionRefused));
        assert!(!dto.ok);
        assert!(dto.failure_label.is_some() && dto.failure_hint.is_some());
    }

    #[test]
    fn stage_names_are_lowercase_snake_case() {
        assert_eq!(stage_name(&Stage::HostKey), "host-key");
        assert_eq!(stage_name(&Stage::Dns), "dns");
    }
}
