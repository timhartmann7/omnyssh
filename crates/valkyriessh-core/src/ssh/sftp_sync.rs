//! Previewable one-way SFTP directory comparison and sync planning (issue #11).
//!
//! Builds an immutable comparison plan first (grouping entries into New, Changed,
//! Unchanged, and TargetOnly) before any transfer writes occur. Deletion is
//! disabled by default — `TargetOnly` files are never deleted automatically.
//!
//! Directory trees are scanned with hard bounds (depth and entry caps) and a
//! cooperative cancel flag, so an unbounded tree can never be held in memory at
//! once. Relative paths are validated against Windows drive prefixes, NTFS ADS
//! (`:` syntax) and reserved device names before any local destination is built.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use std::{fs, io};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Hard bounds for a recursive directory scan (issue #11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanLimits {
    /// Deepest sub-directory level to descend into.
    pub max_depth: usize,
    /// Maximum number of file entries collected; further files mark the scan truncated.
    pub max_entries: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_entries: 5_000,
        }
    }
}

/// Files above this size are not hashed even when hash comparison is requested.
pub const MAX_HASH_BYTES: u64 = 32 * 1024 * 1024;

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
    /// Content hash (hex) when available; enables exact comparison for files
    /// whose size and mtime agree (issue #11 item c).
    pub hash: Option<String>,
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

/// True when a path segment is a Windows reserved device name (CON, NUL, COM1…,
/// LPT9…), compared case-insensitively after Win32's trailing dot/space stripping.
fn is_reserved_windows_name(segment: &str) -> bool {
    // Win32 reserves the name before the first dot regardless of extension.
    let trimmed = segment.trim_end_matches(['.', ' ']);
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let digit_suffix = |prefix: &str| -> bool {
        match stem.strip_prefix(prefix) {
            Some(rest) => rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9'),
            None => false,
        }
    };
    digit_suffix("COM") || digit_suffix("LPT")
}

/// Normalize a relative path to forward slashes and reject traversal (`..`), absolute
/// paths, Windows drive prefixes (`C:`/UNC), NTFS alternate data streams (`:…`) and
/// reserved device names (CON/NUL/COM1…/LPT1…) — anything the local destination could
/// not represent safely (issue #11 item e).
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
        // Drive prefixes ("C:…"), UNC remnants and ADS syntax all hide behind ':'.
        if seg.contains(':') {
            return None;
        }
        if is_reserved_windows_name(seg) {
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

/// Optional knobs for [`build_sync_plan_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncPlanOptions {
    /// When both sides carry a content hash, decide `Changed` vs `Unchanged` from the
    /// hashes instead of mtime — so equal-content files with drifted timestamps are
    /// not falsely reported as changed (issue #11 item c).
    pub compare_hashes: bool,
}

/// Whether two metadata records differ beyond tolerance. With `compare_hashes` and
/// hashes on both sides the hash decides; otherwise size and mtime decide.
fn metadata_differs(
    source: &SyncFileMeta,
    target: &SyncFileMeta,
    tolerance: i64,
    compare_hashes: bool,
) -> bool {
    if compare_hashes {
        if let (Some(a), Some(b)) = (&source.hash, &target.hash) {
            return a != b;
        }
    }
    if source.size != target.size {
        return true;
    }
    match (source.mtime, target.mtime) {
        (Some(s), Some(t)) => (s - t).abs() > tolerance,
        _ => false,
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
    build_sync_plan_with_options(
        direction,
        local_root,
        remote_root,
        local_files,
        remote_files,
        mtime_tolerance_secs,
        SyncPlanOptions::default(),
    )
}

/// [`build_sync_plan`] with explicit options (hash comparison, issue #11 item c).
pub fn build_sync_plan_with_options(
    direction: SyncDirection,
    local_root: impl Into<String>,
    remote_root: impl Into<String>,
    local_files: &[SyncFileMeta],
    remote_files: &[SyncFileMeta],
    mtime_tolerance_secs: i64,
    options: SyncPlanOptions,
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
                if metadata_differs(src, tgt, tolerance, options.compare_hashes) {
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

/// Why a confirmed transfer file could not be transferred safely (issue #11 item d).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncConflictKind {
    /// The source file disappeared between the scan and the transfer.
    SourceMissing,
    /// The source file's size/mtime (or hash) changed after it was confirmed.
    SourceChanged,
}

/// Per-file outcome of reconciling a confirmed plan against a fresh source scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOutcome {
    pub relative_path: String,
    /// `None` when the file is still safe to transfer; otherwise the conflict reason.
    pub conflict: Option<SyncConflictKind>,
}

/// Re-check every confirmed source file against a fresh scan of the source directory.
/// Files that vanished or changed since confirmation become per-file conflicts and are
/// left out of the transfer; the rest get `conflict: None` (issue #11 item d).
pub fn reconcile_for_transfer(
    confirmed_source: &[SyncFileMeta],
    fresh_source: &[SyncFileMeta],
    mtime_tolerance_secs: i64,
    options: SyncPlanOptions,
) -> Vec<SyncOutcome> {
    let mut fresh_map: BTreeMap<String, &SyncFileMeta> = BTreeMap::new();
    for f in fresh_source {
        if let Some(norm) = normalize_relative_path(&f.relative_path) {
            fresh_map.insert(norm, f);
        }
    }

    let tolerance = mtime_tolerance_secs.max(0);
    // Outcomes mirror the confirmed plan order so callers can zip them 1:1.
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let mut outcomes = Vec::new();
    for f in confirmed_source {
        let Some(path) = normalize_relative_path(&f.relative_path) else {
            continue; // invalid path: nothing was ever scheduled for it
        };
        if !seen.insert(path.clone()) {
            continue; // duplicate entries collapse to one outcome
        }
        match fresh_map.get(path.as_str()) {
            None => outcomes.push(SyncOutcome {
                relative_path: path.clone(),
                conflict: Some(SyncConflictKind::SourceMissing),
            }),
            Some(tgt) if metadata_differs(f, tgt, tolerance, options.compare_hashes) => {
                outcomes.push(SyncOutcome {
                    relative_path: path.to_string(),
                    conflict: Some(SyncConflictKind::SourceChanged),
                });
            }
            Some(_) => outcomes.push(SyncOutcome {
                relative_path: path.to_string(),
                conflict: None,
            }),
        }
    }
    outcomes
}

/// Outcome of one bounded local directory scan (issue #11 items a/b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalScanOutcome {
    /// Files with normalized relative paths, sorted.
    pub files: Vec<SyncFileMeta>,
    /// True when the depth or entry cap stopped the scan early.
    pub truncated: bool,
    /// True when the cancel flag stopped the scan.
    pub cancelled: bool,
}

fn hash_local_file(path: &Path) -> io::Result<Option<String>> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_HASH_BYTES {
        return Ok(None);
    }
    let bytes = fs::read(path)?;
    let digest = Sha256::digest(&bytes);
    Ok(Some(format!("{digest:x}")))
}

/// Recursively scan a local directory with hard depth/entry caps and a cooperative
/// cancel flag (issue #11 items a/b). Symlinks and unreadable entries are skipped;
/// the scan never fails wholesale on one bad entry. `root` itself is not reported.
pub fn scan_local_dir(
    root: &Path,
    limits: &ScanLimits,
    with_hashes: bool,
    cancel: &AtomicBool,
) -> LocalScanOutcome {
    let mut files: Vec<SyncFileMeta> = Vec::new();
    let mut truncated = false;
    // Stack of (directory, depth). Depth 0 is the root itself.
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return LocalScanOutcome {
                files,
                truncated: true,
                cancelled: true,
            };
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return LocalScanOutcome {
                    files,
                    truncated: true,
                    cancelled: true,
                };
            }
            if files.len() >= limits.max_entries {
                truncated = true;
                break;
            }
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            // Symlinks are skipped: downloads refuse them, so comparing their content
            // would plan transfers the engine itself rejects.
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth + 1 > limits.max_depth {
                    truncated = true;
                    continue;
                }
                stack.push((path, depth + 1));
                continue;
            }
            let meta = match fs::metadata(&path) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let Some(rel) = normalize_relative_path(&relative.to_string_lossy()) else {
                continue;
            };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            let hash = if with_hashes {
                hash_local_file(&path).unwrap_or(None)
            } else {
                None
            };
            files.push(SyncFileMeta {
                relative_path: rel,
                size: meta.len(),
                mtime,
                hash,
            });
        }
    }

    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    LocalScanOutcome {
        files,
        truncated,
        cancelled: false,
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
            hash: None,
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
    fn rejects_windows_drive_prefixes_ads_and_reserved_names() {
        // Drive prefixes (issue #11 item e).
        assert_eq!(normalize_relative_path("C:\\Users\\x.txt"), None);
        assert_eq!(normalize_relative_path(r"D:relative.txt"), None);
        assert_eq!(normalize_relative_path("//server/share/file.txt"), None);
        // NTFS alternate data streams.
        assert_eq!(normalize_relative_path("file.txt:hidden$"), None);
        assert_eq!(normalize_relative_path(r"sub\file.txt:::$DATA"), None);
        // Reserved device names, case-insensitive and trailing-dot/space variants.
        for name in [
            "CON", "con.txt", "NUL", "nul", "PRN", "AUX", "COM1", "com9.log", "LPT1", "CON.",
            "NUL ",
        ] {
            assert_eq!(
                normalize_relative_path(name),
                None,
                "reserved name must be rejected: {name}"
            );
        }
        // Legitimate names that merely start with those prefixes stay valid.
        assert_eq!(
            normalize_relative_path("console.txt").as_deref(),
            Some("console.txt")
        );
        assert_eq!(
            normalize_relative_path("my_con.file").as_deref(),
            Some("my_con.file")
        );
    }

    #[test]
    fn hash_comparison_resolves_same_size_mtime_drift() {
        let local = vec![SyncFileMeta {
            relative_path: "same.txt".into(),
            size: 200,
            mtime: Some(5000), // wildly different mtime, identical content
            hash: Some("abcd".into()),
        }];
        let remote = vec![SyncFileMeta {
            relative_path: "same.txt".into(),
            size: 200,
            mtime: Some(1000),
            hash: Some("abcd".into()),
        }];
        let plain = build_sync_plan(
            SyncDirection::LocalToRemote,
            "/local",
            "/remote",
            &local,
            &remote,
            2,
        );
        assert_eq!(plain.changed_count, 1); // mtime drift alone says Changed

        let with_hashes = build_sync_plan_with_options(
            SyncDirection::LocalToRemote,
            "/local",
            "/remote",
            &local,
            &remote,
            2,
            SyncPlanOptions {
                compare_hashes: true,
            },
        );
        assert_eq!(with_hashes.unchanged_count, 1); // identical hashes say Unchanged
    }

    #[test]
    fn reconcile_flags_missing_and_changed_sources_per_file() {
        let confirmed = vec![
            meta("kept.txt", 100, Some(1000)),
            meta("gone.txt", 200, Some(1000)),
            meta("edited.txt", 300, Some(1000)),
        ];
        let fresh = vec![
            meta("kept.txt", 100, Some(1000)),
            meta("edited.txt", 350, Some(1000)),
        ];
        let outcomes = reconcile_for_transfer(&confirmed, &fresh, 2, SyncPlanOptions::default());
        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes[0].relative_path, "kept.txt");
        assert_eq!(outcomes[0].conflict, None);
        // Outcomes mirror the confirmed plan order.
        assert_eq!(outcomes[1].relative_path, "gone.txt");
        assert_eq!(outcomes[1].conflict, Some(SyncConflictKind::SourceMissing));
        assert_eq!(outcomes[2].relative_path, "edited.txt");
        assert_eq!(outcomes[2].conflict, Some(SyncConflictKind::SourceChanged));
    }

    #[test]
    fn local_scan_is_bounded_and_cancellable() {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(root.path().join("a/b/c/d")).expect("mkdir");
        std::fs::write(root.path().join("top.txt"), b"top").expect("write");
        std::fs::write(root.path().join("a/b/c/deep.txt"), b"deep").expect("write");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path().join("top.txt"), root.path().join("link.txt"))
            .expect("symlink");

        let cancel = AtomicBool::new(false);
        let deep = scan_local_dir(
            root.path(),
            &ScanLimits {
                max_depth: 8,
                max_entries: 100,
            },
            false,
            &cancel,
        );
        assert!(!deep.cancelled);
        assert!(
            deep.files
                .iter()
                .any(|f| f.relative_path == "a/b/c/deep.txt"),
            "nested files keep relative paths: {:?}",
            deep.files
        );
        #[cfg(unix)]
        assert!(
            !deep.files.iter().any(|f| f.relative_path == "link.txt"),
            "symlinks are skipped"
        );

        let shallow = scan_local_dir(
            root.path(),
            &ScanLimits {
                max_depth: 0,
                max_entries: 100,
            },
            false,
            &cancel,
        );
        assert!(shallow.truncated);
        assert_eq!(shallow.files.len(), 1);
        assert_eq!(shallow.files[0].relative_path, "top.txt");

        let capped = scan_local_dir(
            root.path(),
            &ScanLimits {
                max_depth: 8,
                max_entries: 1,
            },
            false,
            &cancel,
        );
        assert!(capped.truncated);
        assert_eq!(capped.files.len(), 1);

        cancel.store(true, Ordering::Relaxed);
        let stopped = scan_local_dir(root.path(), &ScanLimits::default(), false, &cancel);
        assert!(stopped.cancelled);
    }

    #[test]
    fn local_scan_hashes_files_when_requested() {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::write(root.path().join("h.txt"), b"content").expect("write");
        let cancel = AtomicBool::new(false);
        let outcome = scan_local_dir(root.path(), &ScanLimits::default(), true, &cancel);
        assert_eq!(outcome.files.len(), 1);
        // SHA-256 of b"content" — the hash must be present and stable.
        let hash = outcome.files[0].hash.as_deref().expect("hash present");
        assert_eq!(
            hash,
            "ed7002b439e9ac845f22357d822bac1444730fbdb6016d3ec9432297b9ec9f73".to_string()
        );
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
