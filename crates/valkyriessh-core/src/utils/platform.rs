use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Rolling log files older than this many days are pruned at startup.
pub const LOG_RETENTION_DAYS: u64 = 7;

/// Prefix shared by every rolling log file (`valkyriessh.log`, `valkyriessh.log.YYYY-MM-DD`).
const LOG_FILE_PREFIX: &str = "valkyriessh.log";

/// Marker files that switch the app into portable mode (issue #62).
///
/// When either of these files exists next to the executable, all settings and
/// state (`config.toml`, `hosts.toml`, `snippets.toml`, `vault.bin` and the
/// rolling log) are stored beside the executable instead of in the platform
/// config directory — suitable for USB sticks and portable installs.
pub const PORTABLE_MARKER_FILES: [&str; 2] = ["VSK-PORTRABLE.txt", "Portable.dat"];

/// Returns the path to the user's SSH config file.
///
/// - Linux / macOS: `~/.ssh/config`
/// - Windows:       `%USERPROFILE%\.ssh\config`
///
/// Uses the `dirs` crate so we never hardcode `~`.
pub fn ssh_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh").join("config"))
}

/// Returns the application config directory.
///
/// - Linux:   `~/.config/valkyriessh/`
/// - macOS:   `~/Library/Application Support/valkyriessh/`
/// - Windows: `%APPDATA%\valkyriessh\`
///
/// Portable mode (issue #62): if a [`PORTABLE_MARKER_FILES`] marker sits next
/// to the executable, that directory is returned instead and the legacy
/// migration is skipped — all settings/state live beside the binary.
pub fn app_config_dir() -> Option<PathBuf> {
    if let Some(portable) = executable_dir().and_then(|d| portable_data_dir(&d)) {
        return Some(portable);
    }
    let base = dirs::config_dir()?;
    let target = base.join("valkyriessh");
    if !target.exists() {
        let legacy = base.join("omnyssh");
        if legacy.is_dir() && std::fs::create_dir_all(&target).is_ok() {
            for file in ["config.toml", "hosts.toml", "snippets.toml"] {
                let src = legacy.join(file);
                if src.is_file() {
                    let _ = std::fs::copy(&src, target.join(file));
                }
            }
        }
    }
    Some(target)
}

/// Returns the directory containing the current executable, if it can be found.
pub fn executable_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
}

/// Returns `Some(dir)` when a portable-mode marker file exists inside `dir`.
///
/// Pure filesystem check — unit-testable without touching real user dirs.
pub fn portable_data_dir(dir: &Path) -> Option<PathBuf> {
    let marked = PORTABLE_MARKER_FILES
        .iter()
        .any(|marker| dir.join(marker).is_file());
    marked.then(|| dir.to_path_buf())
}

/// Resolves the application data directory used by every settings/state path.
///
/// - Portable mode: a [`PORTABLE_MARKER_FILES`] marker next to the executable
///   wins, so everything is stored beside the binary (issue #62).
/// - Otherwise: `platform_config_base` joined with the app name (`valkyriessh`).
///
/// Takes both inputs as parameters so tests can exercise both modes with
/// temporary directories instead of real user dirs.
pub fn resolve_app_data_dir(
    exe_dir: &Path,
    platform_config_base: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(portable) = portable_data_dir(exe_dir) {
        return Some(portable);
    }
    platform_config_base.map(|base| base.join("valkyriessh"))
}

/// Returns the directory the rolling log files are written to.
///
/// Portable mode keeps logs beside the executable like everything else;
/// otherwise this stays on the platform config dir so existing behavior is
/// untouched (issue #62).
pub fn app_log_dir() -> PathBuf {
    if let Some(portable) = executable_dir().and_then(|d| portable_data_dir(&d)) {
        return portable;
    }
    dirs::config_dir()
        .map(|d| d.join("omnyssh"))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Returns the path to the main application config file.
pub fn app_config_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("config.toml"))
}

/// Returns the path to the hosts config file.
pub fn hosts_config_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("hosts.toml"))
}

/// Returns the path to the snippets config file.
pub fn snippets_config_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("snippets.toml"))
}

/// Returns the path to the encrypted password vault (issues #100/#149).
/// The blob is written atomically with 0600 permissions by
/// [`crate::config::vault::FileVault`].
pub fn vault_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("vault.bin"))
}

/// Returns the path to the optional AI assistant API-key store (#149). The key
/// lives OUTSIDE `config.toml` in its own owner-only (0600) file so it is never
/// persisted with — or synced alongside — the rest of the config.
pub fn ai_api_key_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("ai_api_key"))
}

/// Removes rolling log files in `log_dir` older than `max_age_days`.
///
/// Best-effort and fault-tolerant: a missing directory, an unreadable entry,
/// or a failed delete is skipped rather than propagated, so log cleanup never
/// blocks application startup. File age is taken from the filesystem
/// modification time, which keeps the logic identical on every OS. Only files
/// whose name starts with `valkyriessh.log` are considered, so config and other
/// data files in the same directory are never touched.
///
/// Returns the number of files removed.
pub fn cleanup_old_logs(log_dir: &Path, max_age_days: u64) -> usize {
    let entries = match std::fs::read_dir(log_dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };

    let max_age = Duration::from_secs(max_age_days * 24 * 60 * 60);
    let now = SystemTime::now();
    let mut removed = 0;

    for entry in entries.flatten() {
        let path = entry.path();

        let is_log_file = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.starts_with(LOG_FILE_PREFIX))
            .unwrap_or(false);
        if !is_log_file {
            continue;
        }

        let modified = match entry.metadata().and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(_) => continue,
        };

        // `duration_since` errors on files dated in the future (clock skew);
        // treat those as recent and keep them.
        if let Ok(age) = now.duration_since(modified) {
            if age > max_age && std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }

    removed
}

#[cfg(test)]
mod portable_mode_tests {
    use super::*;
    use std::fs::File;

    fn make_dir(path: &std::path::Path) -> PathBuf {
        std::fs::create_dir_all(path).unwrap();
        path.to_path_buf()
    }

    #[test]
    fn without_marker_resolves_to_platform_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exe_dir = make_dir(&tmp.path().join("exe"));
        let platform_base = tmp.path().join("platform");
        std::fs::create_dir_all(&platform_base).unwrap();

        // No marker next to the executable: current behavior — platform dirs.
        assert_eq!(
            resolve_app_data_dir(&exe_dir, Some(platform_base.clone())),
            Some(platform_base.join("valkyriessh"))
        );
    }

    #[test]
    fn with_marker_resolves_beside_executable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exe_dir = make_dir(&tmp.path().join("exe"));
        File::create(exe_dir.join(PORTABLE_MARKER_FILES[0])).unwrap();
        let platform_base = tmp.path().join("platform");
        std::fs::create_dir_all(&platform_base).unwrap();

        // Marker present: everything lives beside the executable.
        assert_eq!(
            resolve_app_data_dir(&exe_dir, Some(platform_base)),
            Some(exe_dir.clone())
        );
    }

    #[test]
    fn alternate_marker_also_enables_portable_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exe_dir = make_dir(&tmp.path().join("exe"));
        File::create(exe_dir.join(PORTABLE_MARKER_FILES[1])).unwrap();

        assert_eq!(portable_data_dir(&exe_dir), Some(exe_dir.clone()));
    }

    #[test]
    fn marker_must_be_a_file_not_a_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exe_dir = make_dir(&tmp.path().join("exe"));
        make_dir(&exe_dir.join(PORTABLE_MARKER_FILES[1]));

        assert_eq!(portable_data_dir(&exe_dir), None);
    }

    #[test]
    fn portable_mode_wins_without_platform_base() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exe_dir = make_dir(&tmp.path().join("exe"));
        File::create(exe_dir.join(PORTABLE_MARKER_FILES[0])).unwrap();

        assert_eq!(resolve_app_data_dir(&exe_dir, None), Some(exe_dir));
    }

    #[test]
    fn unmarked_without_platform_base_returns_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let exe_dir = make_dir(&tmp.path().join("exe"));

        assert_eq!(resolve_app_data_dir(&exe_dir, None), None);
    }
}
