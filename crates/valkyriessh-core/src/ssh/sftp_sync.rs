//! Previewable one-way SFTP directory comparison and sync planning (issue #11).
//!
//! Builds an immutable comparison plan first (grouping entries into New, Changed,
//! Unchanged, and TargetOnly) before any transfer writes occur. Deletion is
//! disabled by default — `TargetOnly` files are never deleted automatically.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Direction of a one-way directory sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncDirection {
    LocalToRemote,
    RemoteToLocal,
}

/// Classification of one relative file entry in a sync diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncEntryKind {
    /// Exists on source, missing on target (will be created).
    New,
    /// Exists on both sides, but size or mtime differs beyond tolerance (would overwrite).
    Changed,
    /// Same size and within timestamp tolerance (skipped).
    Unchanged,
    /// Exists only on target (preserved by default; never deleted automatically).
    TargetOnly,
}

/// Minimal file metadata used to compare two directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncFileMeta {
    pub relative_path: String,
    pub size: u64,
    pub mtime: Option<i64>,
}

/// One entry in a previewable sync plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEntry {
    pub relative_path: String,
    pub kind: SyncEntryKind,
    pub source_size: Option<u64>,
    pub target_size: Option<u64>,
    pub source_mtime: Option<i64>,
    pub target_mtime: Option<i64>,
}

/// Immutable dry-run comparison plan between a local and remote directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPlan {
    pub direction: SyncDirection,
    pub local_root: String,
    pub remote_root: String,
    pub entries: Vec<SyncEntry>,
    pub new_count: u32,
    pub changed_count: u32,
    pub unchanged_count: u32,
    pub target_only_count: u32,
}

/// Normalize a relative path to forward slashes and reject traversal (`..`) or absolute paths.
pub fn normalize_relative_path(raw: &str) -> Option<String> {
    let replaced = raw.replace('\\', "/");
    let trimmed = replaced.trim().trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Build an immutable dry-run sync plan comparing `local_files` and `remote_files`.
///
/// `mtime_tolerance_secs` accounts for cross-filesystem timestamp granularity
/// (e.g. 2 seconds for FAT/SMB/SFTP rounding).
pub fn build_sync_plan(
    direction: SyncDirection,
    local_root: impl Into<String>,
    remote_root: impl Into<String>,
    local_files: &[SyncFileMeta],
    remote_files: &[SyncFileMeta],
    mtime_tolerance_secs: i64,
) -> SyncPlan {
    let (source_slice, target_slice) = match direction {
        SyncDirection::LocalToRemote => (local_files, remote_files),
        SyncDirection::RemoteToLocal => (remote_files, local_files),
    };

    let mut source_map: BTreeMap<String, &SyncFileMeta> = BTreeMap::new();
    for f in source_slice {
        if let Some(norm) = normalize_relative_path(&f.relative_path) {
            source_map.insert(norm, f);
        }
    }

    let mut target_map: BTreeMap<String, &SyncFileMeta> = BTreeMap::new();
    for f in target_slice {
        if let Some(norm) = normalize_relative_path(&f.relative_path) {
            target_map.insert(norm, f);
        }
    }

    let mut entries = Vec::new();
    let mut new_count = 0u32;
    let mut changed_count = 0u32;
    let mut unchanged_count = 0u32;
    let mut target_only_count = 0u32;

    let tolerance = mtime_tolerance_secs.max(0);

    for (path, src) in &source_map {
        match target_map.get(path) {
            None => {
                new_count += 1;
                entries.push(SyncEntry {
                    relative_path: path.clone(),
                    kind: SyncEntryKind::New,
                    source_size: Some(src.size),
                    target_size: None,
                    source_mtime: src.mtime,
                    target_mtime: None,
                });
            }
            Some(tgt) => {
                let size_differs = src.size != tgt.size;
                let mtime_differs = match (src.mtime, tgt.mtime) {
                    (Some(s), Some(t)) => (s - t).abs() > tolerance,
                    _ => false,
                };
                if size_differs || mtime_differs {
                    changed_count += 1;
                    entries.push(SyncEntry {
                        relative_path: path.clone(),
                        kind: SyncEntryKind::Changed,
                        source_size: Some(src.size),
                        target_size: Some(tgt.size),
                        source_mtime: src.mtime,
                        target_mtime: tgt.mtime,
                    });
                } else {
                    unchanged_count += 1;
                    entries.push(SyncEntry {
                        relative_path: path.clone(),
                        kind: SyncEntryKind::Unchanged,
                        source_size: Some(src.size),
                        target_size: Some(tgt.size),
                        source_mtime: src.mtime,
                        target_mtime: tgt.mtime,
                    });
                }
            }
        }
    }

    for (path, tgt) in &target_map {
        if !source_map.contains_key(path) {
            target_only_count += 1;
            entries.push(SyncEntry {
                relative_path: path.clone(),
                kind: SyncEntryKind::TargetOnly,
                source_size: None,
                target_size: Some(tgt.size),
                source_mtime: None,
                target_mtime: tgt.mtime,
            });
        }
    }

    SyncPlan {
        direction,
        local_root: local_root.into(),
        remote_root: remote_root.into(),
        entries,
        new_count,
        changed_count,
        unchanged_count,
        target_only_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(path: &str, size: u64, mtime: Option<i64>) -> SyncFileMeta {
        SyncFileMeta {
            relative_path: path.to_string(),
            size,
            mtime,
        }
    }

    #[test]
    fn normalizes_paths_and_rejects_traversal() {
        assert_eq!(
            normalize_relative_path(r".\sub\file.txt").as_deref(),
            Some("sub/file.txt")
        );
        assert_eq!(normalize_relative_path("../escape.txt"), None);
        assert_eq!(normalize_relative_path("/etc/passwd"), None);
    }

    #[test]
    fn classifies_new_changed_unchanged_and_target_only_with_mtime_tolerance() {
        let local = vec![
            meta("new.txt", 100, Some(1000)),
            meta("same.txt", 200, Some(1001)), // 1s diff <= 2s tolerance -> Unchanged
            meta("edited_size.txt", 250, Some(1000)),
            meta("edited_time.txt", 300, Some(1050)), // same size, newer mtime -> Changed
            meta("../evil.txt", 10, Some(1000)),      // rejected
        ];
        let remote = vec![
            meta("same.txt", 200, Some(1000)),
            meta("edited_size.txt", 200, Some(1000)),
            meta("edited_time.txt", 300, Some(1000)),
            meta("remote_only.txt", 50, Some(1000)),
        ];

        let plan = build_sync_plan(
            SyncDirection::LocalToRemote,
            "/local",
            "/remote",
            &local,
            &remote,
            2,
        );
        assert_eq!(plan.new_count, 1);
        assert_eq!(plan.changed_count, 2);
        assert_eq!(plan.unchanged_count, 1);
        assert_eq!(plan.target_only_count, 1);
        assert_eq!(plan.entries.len(), 5);
    }
}
