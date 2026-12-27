//! Lightweight atomic persistence for the last active wallpaper so the daemon can restore it
//! on Windows startup without rewriting `config.toml`.

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::VelaError;
use crate::ipc::PlaybackParams;

pub const LAST_WALLPAPER_SCHEMA_VERSION: u32 = 1;
pub const LAST_WALLPAPER_FILE_NAME: &str = "last_wallpaper.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastWallpaperState {
    pub schema_version: u32,
    pub entry_id: Option<String>,
    pub source_path: PathBuf,
    pub params: PlaybackParams,
}

impl Default for LastWallpaperState {
    fn default() -> Self {
        Self {
            schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
            entry_id: None,
            source_path: PathBuf::new(),
            params: PlaybackParams::default(),
        }
    }
}

pub fn last_wallpaper_path(base_dir: &Path) -> PathBuf {
    base_dir.join(LAST_WALLPAPER_FILE_NAME)
}

/// Atomically writes `state` to `<path>.tmp`, flushes to disk, and renames over `path`.
pub fn save_last_wallpaper_atomic(
    path: &Path,
    state: &LastWallpaperState,
) -> Result<(), VelaError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| VelaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }
    let normalized = LastWallpaperState {
        schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
        entry_id: state.entry_id.clone(),
        source_path: state.source_path.clone(),
        params: state.params.sanitized(),
    };
    let bytes =
        serde_json::to_vec_pretty(&normalized).map_err(|source| VelaError::IpcJson { source })?;
    let tmp_path = path.with_extension("json.tmp");
    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)
    })();
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(VelaError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Safely loads `last_wallpaper.json`, returning `None` on missing, corrupt, empty, or wrong schema.
pub fn load_last_wallpaper(path: &Path) -> Option<LastWallpaperState> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed reading last_wallpaper.json");
            return None;
        }
    };
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let parsed: LastWallpaperState = match serde_json::from_str(trimmed) {
        Ok(state) => state,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "ignoring invalid last_wallpaper.json");
            return None;
        }
    };
    if parsed.schema_version != LAST_WALLPAPER_SCHEMA_VERSION {
        tracing::warn!(
            path = %path.display(),
            schema = parsed.schema_version,
            "ignoring last_wallpaper.json with unsupported schema_version"
        );
        return None;
    }
    if parsed.source_path.as_os_str().is_empty() {
        return None;
    }
    Some(LastWallpaperState {
        schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
        entry_id: parsed.entry_id.filter(|s| !s.trim().is_empty()),
        source_path: parsed.source_path,
        params: parsed.params.sanitized(),
    })
}

/// Removes `last_wallpaper.json`, treating `ErrorKind::NotFound` as success.
pub fn clear_last_wallpaper(path: &Path) -> Result<(), VelaError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(VelaError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::config::FitMode;

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_session_{label}_{}_{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_atomic_save_load_and_clear() {
        let dir = temp_dir("roundtrip");
        let path = last_wallpaper_path(&dir);
        assert_eq!(load_last_wallpaper(&path), None);
        clear_last_wallpaper(&path).unwrap();

        let state = LastWallpaperState {
            schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
            entry_id: Some("wp-1".to_string()),
            source_path: dir.join("wall.mp4"),
            params: PlaybackParams {
                speed: 1.5,
                brightness: 0.2,
                contrast: 1.1,
                saturation: 1.2,
                sharpness: 0.4,
                fit_mode: FitMode::Fit,
            },
        };
        save_last_wallpaper_atomic(&path, &state).unwrap();
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(load_last_wallpaper(&path), Some(state));

        clear_last_wallpaper(&path).unwrap();
        assert_eq!(load_last_wallpaper(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_partial_defaults_bom_corrupt_and_wrong_schema() {
        let dir = temp_dir("edges");
        let path = last_wallpaper_path(&dir);

        // Partial JSON missing `entry_id` and `params` uses `#[serde(default)]`.
        fs::write(&path, "\u{feff}{\"source_path\":\"C:/w.mp4\"}").unwrap();
        let loaded = load_last_wallpaper(&path).unwrap();
        assert_eq!(loaded.schema_version, LAST_WALLPAPER_SCHEMA_VERSION);
        assert_eq!(loaded.entry_id, None);
        assert_eq!(loaded.params, PlaybackParams::default());

        // Unsupported schema version returns None.
        fs::write(
            &path,
            "{\"schema_version\":99,\"source_path\":\"C:/w.mp4\"}",
        )
        .unwrap();
        assert_eq!(load_last_wallpaper(&path), None);

        // Corrupt JSON returns None without panic.
        fs::write(&path, "{broken json").unwrap();
        assert_eq!(load_last_wallpaper(&path), None);

        // Empty source_path returns None.
        fs::write(&path, "{\"schema_version\":1,\"source_path\":\"\"}").unwrap();
        assert_eq!(load_last_wallpaper(&path), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
