use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::DisplayMode;
use crate::error::VelaError;

pub const MAX_ROTATION_MINUTES: u32 = 10_080; // 7 days

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", content = "minutes", rename_all = "snake_case")]
pub enum RotationInterval {
    Every15m,
    #[default]
    Every1h,
    Daily,
    Custom(u32),
}

impl RotationInterval {
    pub fn as_minutes(self) -> u32 {
        match self {
            Self::Every15m => 15,
            Self::Every1h => 60,
            Self::Daily => 24 * 60,
            Self::Custom(m) => m.clamp(1, MAX_ROTATION_MINUTES),
        }
    }
}

/// Time-of-day schedule window using minutes since midnight (`0..1440`).
///
/// Supports both regular ranges (e.g. `06:00 -> 18:00`) and overnight ranges (`20:00 -> 06:00`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRule {
    pub label: String,
    pub start_minute: u16,
    pub end_minute: u16,
    pub entry_ids: Vec<String>,
}

impl ScheduleRule {
    pub fn is_valid(&self) -> bool {
        self.start_minute < 1440 && self.end_minute < 1440
    }

    pub fn matches_minute(&self, minute_of_day: u16) -> bool {
        if !self.is_valid() || minute_of_day >= 1440 {
            return false;
        }
        let now = minute_of_day;
        let start = self.start_minute;
        let end = self.end_minute;
        if start == end {
            return true;
        }
        if start < end {
            now >= start && now < end
        } else {
            now >= start || now < end
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorAssignment {
    pub monitor_name: String,
    pub mode: DisplayMode,
    pub playlist_id: Option<String>,
    pub entry_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub entry_ids: Vec<String>,
    #[serde(default)]
    pub interval: RotationInterval,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub schedules: Vec<ScheduleRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistStore {
    pub playlists: Vec<Playlist>,
    pub assignments: Vec<MonitorAssignment>,
}

impl PlaylistStore {
    pub fn load(path: &Path) -> Result<Self, VelaError> {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(VelaError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let mut store: Self =
            serde_json::from_str(&raw).map_err(|source| VelaError::IpcJson { source })?;
        for pl in &mut store.playlists {
            if let RotationInterval::Custom(m) = pl.interval {
                pl.interval = RotationInterval::Custom(m.clamp(1, MAX_ROTATION_MINUTES));
            }
        }
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> Result<(), VelaError> {
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|source| VelaError::IpcJson { source })?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| VelaError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }
        let tmp = path.with_extension("json.tmp");
        let write_res = (|| -> std::io::Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(source) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(VelaError::Io { path: tmp, source });
        }
        fs::rename(&tmp, path).map_err(|source| {
            let _ = fs::remove_file(&tmp);
            VelaError::Io {
                path: path.to_path_buf(),
                source,
            }
        })
    }
}

/// Deterministic next index for sequential or shuffled playlist rotation.
pub fn next_index(len: usize, current: usize, shuffle: bool, seed: u64) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if len == 1 {
        return Some(0);
    }
    if !shuffle {
        return Some(((current % len) + 1) % len);
    }

    // Simple deterministic xorshift-like step avoiding any extra RNG dependency.
    let cur = current % len;
    let mut x = seed.wrapping_add((cur as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    let mixed = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) as usize) % len;
    if mixed == cur {
        Some((cur + 1) % len)
    } else {
        Some(mixed)
    }
}

/// Resolves the active wallpaper entry ID from schedule rules (if matching) or main rotation.
pub fn resolve_active_wallpaper(
    playlist: &Playlist,
    now_minutes: u16,
    current_index: usize,
) -> Option<&str> {
    let pool = playlist
        .schedules
        .iter()
        .find(|rule| rule.matches_minute(now_minutes) && !rule.entry_ids.is_empty())
        .map(|rule| rule.entry_ids.as_slice())
        .unwrap_or(playlist.entry_ids.as_slice());

    if pool.is_empty() {
        return None;
    }
    pool.get(current_index % pool.len()).map(String::as_str)
}

/// Resolves valid, non-missing wallpaper IDs for `now_minutes` using `library` to filter stale IDs.
pub fn resolve_active_wallpaper_filtered<'a>(
    playlist: &'a Playlist,
    now_minutes: u16,
    current_index: usize,
    library: &crate::library::LibraryIndex,
) -> Option<&'a str> {
    let raw_pool = playlist
        .schedules
        .iter()
        .find(|rule| rule.matches_minute(now_minutes) && !rule.entry_ids.is_empty())
        .map(|rule| rule.entry_ids.as_slice())
        .unwrap_or(playlist.entry_ids.as_slice());

    let valid: Vec<&str> = raw_pool
        .iter()
        .filter_map(|id| {
            library
                .get(id)
                .filter(|e| !e.missing && e.source_path.is_file())
                .map(|_| id.as_str())
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    valid.get(current_index % valid.len()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_intervals_map_to_minutes() {
        assert_eq!(RotationInterval::Every15m.as_minutes(), 15);
        assert_eq!(RotationInterval::Every1h.as_minutes(), 60);
        assert_eq!(RotationInterval::Daily.as_minutes(), 1440);
        assert_eq!(RotationInterval::Custom(0).as_minutes(), 1);
        assert_eq!(RotationInterval::Custom(45).as_minutes(), 45);
    }

    #[test]
    fn handles_regular_and_overnight_schedules() {
        let playlist = Playlist {
            id: "daily".to_string(),
            name: "Daily".to_string(),
            entry_ids: vec!["fallback".to_string()],
            interval: RotationInterval::Every1h,
            shuffle: false,
            schedules: vec![
                ScheduleRule {
                    label: "Day".to_string(),
                    start_minute: 6 * 60,
                    end_minute: 18 * 60,
                    entry_ids: vec!["day-1".to_string(), "day-2".to_string()],
                },
                ScheduleRule {
                    label: "Night".to_string(),
                    start_minute: 20 * 60,
                    end_minute: 6 * 60,
                    entry_ids: vec!["night-1".to_string()],
                },
            ],
        };

        assert_eq!(
            resolve_active_wallpaper(&playlist, 9 * 60, 0),
            Some("day-1")
        );
        assert_eq!(
            resolve_active_wallpaper(&playlist, 9 * 60, 1),
            Some("day-2")
        );
        assert_eq!(
            resolve_active_wallpaper(&playlist, 23 * 60, 0),
            Some("night-1")
        );
        assert_eq!(
            resolve_active_wallpaper(&playlist, 3 * 60, 0),
            Some("night-1")
        );
        assert_eq!(
            resolve_active_wallpaper(&playlist, 19 * 60, 0),
            Some("fallback")
        );
    }

    #[test]
    fn next_index_supports_sequential_and_deterministic_shuffle() {
        assert_eq!(next_index(0, 0, false, 1), None);
        assert_eq!(next_index(1, 0, true, 99), Some(0));
        assert_eq!(next_index(3, 2, false, 0), Some(0));

        let a = next_index(5, 1, true, 42).unwrap();
        let b = next_index(5, 1, true, 42).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, 1);
        assert!(a < 5);
    }
}
