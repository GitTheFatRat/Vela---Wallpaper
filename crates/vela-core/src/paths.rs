use std::path::{Path, PathBuf};

pub const PORTABLE_FLAG_FILE: &str = "portable.flag";
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LIBRARY_DIR_NAME: &str = "library";
pub const CACHE_DIR_NAME: &str = "cache";
pub const ADDONS_DIR_NAME: &str = "tools";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub base_dir: PathBuf,
    pub portable: bool,
    pub config_file: PathBuf,
    pub library_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub addons_dir: PathBuf,
}

/// Returns the directory containing `exe_path`, falling back to `.` for bare filenames.
pub fn exe_parent_dir(exe_path: &Path) -> PathBuf {
    match exe_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Resolves application storage paths without touching global environment directories.
///
/// Uses `exe_dir` whenever `portable.flag` exists alongside the executable or
/// `portable_setting` is enabled; otherwise uses `app_data_dir`.
pub fn resolve_app_paths(exe_dir: &Path, app_data_dir: &Path, portable_setting: bool) -> AppPaths {
    let flag_exists = exe_dir.join(PORTABLE_FLAG_FILE).is_file();
    let portable = flag_exists || portable_setting;
    let base_dir = if portable {
        exe_dir.to_path_buf()
    } else {
        app_data_dir.to_path_buf()
    };

    AppPaths {
        config_file: base_dir.join(CONFIG_FILE_NAME),
        library_dir: base_dir.join(LIBRARY_DIR_NAME),
        cache_dir: base_dir.join(CACHE_DIR_NAME),
        addons_dir: base_dir.join(ADDONS_DIR_NAME),
        base_dir,
        portable,
    }
}

fn resolve_custom_subdir(base_dir: &Path, raw: &str, default_name: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return base_dir.join(default_name);
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_absolute() {
        return candidate;
    }
    let has_parent_ref = candidate
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir));
    if has_parent_ref {
        return base_dir.join(default_name);
    }
    base_dir.join(candidate)
}

/// Resolves app paths giving highest priority to `portable.flag`, then `exe_dir/config.toml`,
/// then `app_data_dir/config.toml` (`storage.portable_mode`).
///
/// Honors custom `storage.addons_dir` and `storage.cache_dir` only when NOT in portable mode.
pub fn resolve_app_paths_with_config(
    exe_dir: &Path,
    app_data_dir: &Path,
    force_portable: bool,
) -> AppPaths {
    if force_portable || exe_dir.join(PORTABLE_FLAG_FILE).is_file() {
        return resolve_app_paths(exe_dir, app_data_dir, true);
    }
    let exe_cfg_portable = crate::config::load_config(&exe_dir.join(CONFIG_FILE_NAME))
        .ok()
        .is_some_and(|c| c.storage.portable_mode);
    if exe_cfg_portable {
        return resolve_app_paths(exe_dir, app_data_dir, true);
    }
    let app_cfg = crate::config::load_config(&app_data_dir.join(CONFIG_FILE_NAME)).ok();
    let app_cfg_portable = app_cfg.as_ref().is_some_and(|c| c.storage.portable_mode);
    let mut paths = resolve_app_paths(exe_dir, app_data_dir, app_cfg_portable);
    if !paths.portable {
        if let Some(cfg) = app_cfg {
            paths.addons_dir =
                resolve_custom_subdir(&paths.base_dir, &cfg.storage.addons_dir, ADDONS_DIR_NAME);
            paths.cache_dir =
                resolve_custom_subdir(&paths.base_dir, &cfg.storage.cache_dir, CACHE_DIR_NAME);
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempPair {
        exe_dir: PathBuf,
        app_data_dir: PathBuf,
        root: PathBuf,
    }

    impl TempPair {
        fn new(label: &str) -> Self {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "vela_core_paths_test_{label}_{}_{seq}",
                std::process::id()
            ));
            let exe_dir = root.join("exe");
            let app_data_dir = root.join("appdata");
            fs::create_dir_all(&exe_dir).unwrap();
            fs::create_dir_all(&app_data_dir).unwrap();
            Self {
                exe_dir,
                app_data_dir,
                root,
            }
        }
    }

    impl Drop for TempPair {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn uses_app_data_in_standard_mode() {
        let pair = TempPair::new("standard");
        let paths = resolve_app_paths(&pair.exe_dir, &pair.app_data_dir, false);

        assert!(!paths.portable);
        assert_eq!(paths.base_dir, pair.app_data_dir);
        assert_eq!(paths.config_file, pair.app_data_dir.join("config.toml"));
        assert_eq!(paths.library_dir, pair.app_data_dir.join("library"));
        assert_eq!(paths.cache_dir, pair.app_data_dir.join("cache"));
        assert_eq!(paths.addons_dir, pair.app_data_dir.join("tools"));
    }

    #[test]
    fn uses_exe_dir_when_portable_setting_is_true() {
        let pair = TempPair::new("setting");
        let paths = resolve_app_paths(&pair.exe_dir, &pair.app_data_dir, true);

        assert!(paths.portable);
        assert_eq!(paths.base_dir, pair.exe_dir);
        assert_eq!(paths.config_file, pair.exe_dir.join("config.toml"));
        assert_eq!(paths.library_dir, pair.exe_dir.join("library"));
        assert_eq!(paths.cache_dir, pair.exe_dir.join("cache"));
        assert_eq!(paths.addons_dir, pair.exe_dir.join("tools"));
    }

    #[test]
    fn uses_exe_dir_when_portable_flag_exists() {
        let pair = TempPair::new("flag");
        fs::write(pair.exe_dir.join(PORTABLE_FLAG_FILE), "").unwrap();

        let paths = resolve_app_paths(&pair.exe_dir, &pair.app_data_dir, false);

        assert!(paths.portable);
        assert_eq!(paths.base_dir, pair.exe_dir);
        assert_eq!(paths.config_file, pair.exe_dir.join("config.toml"));
    }
}
