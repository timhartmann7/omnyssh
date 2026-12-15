//! Server operations IPC commands: Docker/Podman containers (#9),
//! systemd services & journals (#10), and previewable SFTP sync planning (#11).

use serde::{Deserialize, Serialize};
use tauri::State;

use valkyriessh_core::ssh::containers::{
    self, ContainerAction, ContainerInfo, ContainerListResult, ContainerRuntime,
};
use valkyriessh_core::ssh::sftp_sync::{
    build_sync_plan_with_options, SyncDirection, SyncEntry, SyncEntryKind, SyncFileMeta, SyncPlan,
    SyncPlanOptions,
};
use valkyriessh_core::ssh::systemd::{self, SystemdAction, SystemdListResult, SystemdUnit};

use crate::error::CommandError;
use crate::state::GuiState;

// ── Containers (#9) ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ContainerInfoDto {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
}

impl From<ContainerInfo> for ContainerInfoDto {
    fn from(c: ContainerInfo) -> Self {
        Self {
            id: c.id,
            name: c.name,
            image: c.image,
            state: c.state,
            status: c.status,
            ports: c.ports,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ContainerListDto {
    pub runtime: String,
    pub containers: Vec<ContainerInfoDto>,
}

impl From<ContainerListResult> for ContainerListDto {
    fn from(r: ContainerListResult) -> Self {
        let runtime = match r.runtime {
            ContainerRuntime::Docker => "docker",
            ContainerRuntime::Podman => "podman",
            ContainerRuntime::None => "none",
        }
        .to_string();
        Self {
            runtime,
            containers: r.containers.into_iter().map(Into::into).collect(),
        }
    }
}

fn parse_runtime(raw: &str) -> Result<ContainerRuntime, CommandError> {
    match raw {
        "docker" => Ok(ContainerRuntime::Docker),
        "podman" => Ok(ContainerRuntime::Podman),
        other => Err(CommandError {
            message: format!("unsupported container runtime: {other}"),
        }),
    }
}

fn parse_container_action(raw: &str) -> Result<ContainerAction, CommandError> {
    match raw {
        "start" => Ok(ContainerAction::Start),
        "stop" => Ok(ContainerAction::Stop),
        "restart" => Ok(ContainerAction::Restart),
        other => Err(CommandError {
            message: format!("unsupported container action: {other}"),
        }),
    }
}

#[tauri::command]
#[specta::specta]
pub async fn list_containers(
    state: State<'_, GuiState>,
    host_name: String,
) -> Result<ContainerListDto, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("host '{host_name}' not found"),
    })?;
    containers::list_containers(&host)
        .await
        .map(Into::into)
        .map_err(|e| CommandError {
            message: format!("{e:#}"),
        })
}

#[tauri::command]
#[specta::specta]
pub async fn container_action(
    state: State<'_, GuiState>,
    host_name: String,
    runtime: String,
    container_id: String,
    action: String,
) -> Result<String, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("host '{host_name}' not found"),
    })?;
    let rt = parse_runtime(&runtime)?;
    let act = parse_container_action(&action)?;
    containers::run_container_action(&host, rt, &container_id, act)
        .await
        .map_err(|e| CommandError {
            message: format!("{e:#}"),
        })
}

#[tauri::command]
#[specta::specta]
pub async fn container_logs(
    state: State<'_, GuiState>,
    host_name: String,
    runtime: String,
    container_id: String,
    tail: u32,
) -> Result<String, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("host '{host_name}' not found"),
    })?;
    let rt = parse_runtime(&runtime)?;
    containers::fetch_container_logs(&host, rt, &container_id, tail)
        .await
        .map_err(|e| CommandError {
            message: format!("{e:#}"),
        })
}

// ── systemd (#10) ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SystemdUnitDto {
    pub name: String,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub description: String,
}

impl From<SystemdUnit> for SystemdUnitDto {
    fn from(u: SystemdUnit) -> Self {
        Self {
            name: u.name,
            load_state: u.load_state,
            active_state: u.active_state,
            sub_state: u.sub_state,
            description: u.description,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SystemdListDto {
    pub available: bool,
    pub units: Vec<SystemdUnitDto>,
}

impl From<SystemdListResult> for SystemdListDto {
    fn from(r: SystemdListResult) -> Self {
        Self {
            available: r.available,
            units: r.units.into_iter().map(Into::into).collect(),
        }
    }
}

fn parse_systemd_action(raw: &str) -> Result<SystemdAction, CommandError> {
    match raw {
        "start" => Ok(SystemdAction::Start),
        "stop" => Ok(SystemdAction::Stop),
        "restart" => Ok(SystemdAction::Restart),
        "enable" => Ok(SystemdAction::Enable),
        "disable" => Ok(SystemdAction::Disable),
        other => Err(CommandError {
            message: format!("unsupported systemd action: {other}"),
        }),
    }
}

#[tauri::command]
#[specta::specta]
pub async fn list_systemd_units(
    state: State<'_, GuiState>,
    host_name: String,
) -> Result<SystemdListDto, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("host '{host_name}' not found"),
    })?;
    systemd::list_units(&host)
        .await
        .map(Into::into)
        .map_err(|e| CommandError {
            message: format!("{e:#}"),
        })
}

#[tauri::command]
#[specta::specta]
pub async fn systemd_unit_action(
    state: State<'_, GuiState>,
    host_name: String,
    unit_name: String,
    action: String,
) -> Result<String, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("host '{host_name}' not found"),
    })?;
    let act = parse_systemd_action(&action)?;
    systemd::run_unit_action(&host, &unit_name, act)
        .await
        .map_err(|e| CommandError {
            message: format!("{e:#}"),
        })
}

#[tauri::command]
#[specta::specta]
pub async fn fetch_systemd_journal(
    state: State<'_, GuiState>,
    host_name: String,
    unit_name: String,
    lines: u32,
    priority: Option<String>,
) -> Result<String, CommandError> {
    let host = state.host_by_name(&host_name).ok_or_else(|| CommandError {
        message: format!("host '{host_name}' not found"),
    })?;
    systemd::fetch_journal(&host, &unit_name, lines, priority.as_deref())
        .await
        .map_err(|e| CommandError {
            message: format!("{e:#}"),
        })
}

// ── SFTP sync planner (#11) ──────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncFileInputDto {
    pub relative_path: String,
    pub size: u64,
    #[serde(default)]
    pub mtime: Option<i64>,
    /// Content hash (hex) when available; lets the planner compare content exactly
    /// instead of trusting mtime (issue #11 item c). Absent for flat listings.
    #[serde(default)]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncEntryDto {
    pub relative_path: String,
    pub kind: String,
    pub source_size: Option<u64>,
    pub target_size: Option<u64>,
    pub source_mtime: Option<i64>,
    pub target_mtime: Option<i64>,
}

impl From<SyncEntry> for SyncEntryDto {
    fn from(e: SyncEntry) -> Self {
        let kind = match e.kind {
            SyncEntryKind::New => "new",
            SyncEntryKind::Changed => "changed",
            SyncEntryKind::Unchanged => "unchanged",
            SyncEntryKind::TargetOnly => "targetOnly",
        }
        .to_string();
        Self {
            relative_path: e.relative_path,
            kind,
            source_size: e.source_size,
            target_size: e.target_size,
            source_mtime: e.source_mtime,
            target_mtime: e.target_mtime,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncPlanDto {
    pub direction: String,
    pub local_root: String,
    pub remote_root: String,
    pub entries: Vec<SyncEntryDto>,
    pub new_count: u32,
    pub changed_count: u32,
    pub unchanged_count: u32,
    pub target_only_count: u32,
}

impl From<SyncPlan> for SyncPlanDto {
    fn from(p: SyncPlan) -> Self {
        let direction = match p.direction {
            SyncDirection::LocalToRemote => "localToRemote",
            SyncDirection::RemoteToLocal => "remoteToLocal",
        }
        .to_string();
        Self {
            direction,
            local_root: p.local_root,
            remote_root: p.remote_root,
            entries: p.entries.into_iter().map(Into::into).collect(),
            new_count: p.new_count,
            changed_count: p.changed_count,
            unchanged_count: p.unchanged_count,
            target_only_count: p.target_only_count,
        }
    }
}

#[tauri::command]
#[specta::specta]
pub fn sftp_plan_sync(
    direction: String,
    local_root: String,
    remote_root: String,
    local_files: Vec<SyncFileInputDto>,
    remote_files: Vec<SyncFileInputDto>,
    compare_hashes: Option<bool>,
) -> Result<SyncPlanDto, CommandError> {
    let dir = match direction.as_str() {
        "localToRemote" => SyncDirection::LocalToRemote,
        "remoteToLocal" => SyncDirection::RemoteToLocal,
        other => {
            return Err(CommandError {
                message: format!("invalid sync direction: {other}"),
            });
        }
    };
    let local: Vec<SyncFileMeta> = local_files
        .into_iter()
        .map(|f| SyncFileMeta {
            relative_path: f.relative_path,
            size: f.size,
            mtime: f.mtime,
            hash: f.hash,
        })
        .collect();
    let remote: Vec<SyncFileMeta> = remote_files
        .into_iter()
        .map(|f| SyncFileMeta {
            relative_path: f.relative_path,
            size: f.size,
            mtime: f.mtime,
            hash: f.hash,
        })
        .collect();
    // Hash comparison is opt-in: it only changes verdicts when BOTH sides carry a
    // hash, so flat listings (hash absent) keep the size/mtime behaviour exactly.
    let options = SyncPlanOptions {
        compare_hashes: compare_hashes.unwrap_or(false),
    };
    Ok(
        build_sync_plan_with_options(dir, local_root, remote_root, &local, &remote, 2, options)
            .into(),
    )
}
