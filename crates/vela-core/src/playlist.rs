use std::fs;
use std::io::ErrorKind;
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
    /// Optional weekdays (`0 = Sun ..= 6 = Sat`). Empty means every day (legacy compatible).
    #[serde(default)]
    pub days_of_week: Vec<u8>,
}

impl ScheduleRule {
    pub fn is_valid(&self) -> bool {
        self.start_minute < 1440
            && self.end_minute < 1440
            && self.days_of_week.iter().all(|&d| d <= 6)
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

    pub fn matches_local_time(&self, minute_of_day: u16, weekday_sun0: u8) -> bool {
        if !self.is_valid() || minute_of_day >= 1440 || weekday_sun0 > 6 {
            return false;
        }
        if !self.matches_minute(minute_of_day) {
            return false;
        }
        if self.days_of_week.is_empty() {
            return true;
        }
        // Overnight windows crossing midnight belong to the weekday on which they started.
        let effective_day =
            if self.start_minute > self.end_minute && minute_of_day < self.end_minute {
                (weekday_sun0 + 6) % 7
            } else {
                weekday_sun0
            };
        self.days_of_week.contains(&effective_day)
    }
}

/// Parses strict `HH:MM` local time (`00:00`..=`23:59`) into minutes since midnight.
pub fn parse_hhmm(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    let (h_str, m_str) = trimmed.split_once(':')?;
    if h_str.len() != 2 || m_str.len() != 2 {
        return None;
    }
    let h: u16 = h_str.parse().ok()?;
    let m: u16 = m_str.parse().ok()?;
    if h >= 24 || m >= 60 {
        return None;
    }
    Some(h * 60 + m)
}

/// Formats minutes since midnight (`0..1440`) as `HH:MM`.
pub fn format_hhmm(minute: u16) -> String {
    let m = minute.min(1439);
    format!("{:02}:{:02}", m / 60, m % 60)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistEditError {
    Invalid,
    Duplicate,
}

/// Validates and appends a `ScheduleRule`, rejecting invalid fields or duplicate label/window.
pub fn add_schedule_rule(
    playlist: &mut Playlist,
    mut rule: ScheduleRule,
) -> Result<(), PlaylistEditError> {
    rule.label = rule.label.trim().to_string();
    rule.entry_ids.retain(|id| !id.trim().is_empty());
    if rule.label.is_empty() || !rule.is_valid() || rule.entry_ids.is_empty() {
        return Err(PlaylistEditError::Invalid);
    }
    rule.days_of_week.sort_unstable();
    rule.days_of_week.dedup();
    let dup = playlist.schedules.iter().any(|existing| {
        existing.label.eq_ignore_ascii_case(&rule.label)
            || (existing.start_minute == rule.start_minute
                && existing.end_minute == rule.end_minute
                && existing.days_of_week == rule.days_of_week)
    });
    if dup {
        return Err(PlaylistEditError::Duplicate);
    }
    playlist.schedules.push(rule);
    Ok(())
}

/// Removes a schedule rule by index, returning `true` if removed.
pub fn remove_schedule_rule(playlist: &mut Playlist, index: usize) -> bool {
    if index >= playlist.schedules.len() {
        return false;
    }
    playlist.schedules.remove(index);
    true
}

/// Validates and appends a `MonitorAssignment`, rejecting empty/duplicate monitors or missing target.
pub fn add_monitor_assignment(
    store: &mut PlaylistStore,
    mut assign: MonitorAssignment,
) -> Result<(), PlaylistEditError> {
    assign.monitor_name = assign.monitor_name.trim().to_string();
    assign.playlist_id = assign
        .playlist_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    assign.entry_id = assign
        .entry_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if assign.monitor_name.is_empty() || (assign.playlist_id.is_none() && assign.entry_id.is_none())
    {
        return Err(PlaylistEditError::Invalid);
    }
    let dup = store.assignments.iter().any(|existing| {
        existing
            .monitor_name
            .eq_ignore_ascii_case(&assign.monitor_name)
    });
    if dup {
        return Err(PlaylistEditError::Duplicate);
    }
    store.assignments.push(assign);
    Ok(())
}

/// Removes a monitor assignment by index, returning `true` if removed.
pub fn remove_monitor_assignment(store: &mut PlaylistStore, index: usize) -> bool {
    if index >= store.assignments.len() {
        return false;
    }
    store.assignments.remove(index);
    true
}

/// Removes all references to a deleted library `entry_id` from playlists, schedules, and assignments.
pub fn remove_entry_references(store: &mut PlaylistStore, entry_id: &str) -> bool {
    let mut changed = false;
    for pl in &mut store.playlists {
        let before = pl.entry_ids.len();
        pl.entry_ids.retain(|id| id != entry_id);
        changed |= pl.entry_ids.len() != before;
        for rule in &mut pl.schedules {
            let r_before = rule.entry_ids.len();
            rule.entry_ids.retain(|id| id != entry_id);
            changed |= rule.entry_ids.len() != r_before;
        }
        let s_before = pl.schedules.len();
        pl.schedules.retain(|r| !r.entry_ids.is_empty());
        changed |= pl.schedules.len() != s_before;
    }
    for assign in &mut store.assignments {
        if assign.entry_id.as_deref() == Some(entry_id) {
            assign.entry_id = None;
            changed = true;
        }
    }
    let a_before = store.assignments.len();
    store
        .assignments
        .retain(|a| a.playlist_id.is_some() || a.entry_id.is_some());
    changed |= store.assignments.len() != a_before;
    changed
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

fn sanitize_store(store: &mut PlaylistStore) {
    for pl in &mut store.playlists {
        if let RotationInterval::Custom(m) = pl.interval {
            pl.interval = RotationInterval::Custom(m.clamp(1, MAX_ROTATION_MINUTES));
        }
    }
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
        let mut store: Self = serde_json::from_str(crate::config::strip_utf8_bom(&raw))
            .map_err(|source| VelaError::IpcJson { source })?;
        sanitize_store(&mut store);
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> Result<(), VelaError> {
        let mut sanitized = self.clone();
        sanitize_store(&mut sanitized);
        let bytes = serde_json::to_vec_pretty(&sanitized)
            .map_err(|source| VelaError::IpcJson { source })?;
        crate::config::atomic_write_bytes(path, &bytes)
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

fn filter_valid_entries<'a>(
    ids: &'a [String],
    library: &crate::library::LibraryIndex,
) -> Vec<&'a str> {
    ids.iter()
        .filter_map(|id| {
            library
                .get(id)
                .filter(|e| !e.missing && e.source_path.is_file())
                .map(|_| id.as_str())
        })
        .collect()
}

/// Returns valid, non-missing entry IDs and matching schedule label (if any) for local time.
///
/// Falls back to `playlist.entry_ids` when a matching schedule rule has no valid entries left.
pub fn active_valid_pool_with_schedule<'a>(
    playlist: &'a Playlist,
    now_minutes: u16,
    weekday_sun0: u8,
    library: &crate::library::LibraryIndex,
) -> (Option<&'a str>, Vec<&'a str>) {
    if let Some(rule) = playlist.schedules.iter().find(|rule| {
        rule.matches_local_time(now_minutes, weekday_sun0) && !rule.entry_ids.is_empty()
    }) {
        let valid = filter_valid_entries(&rule.entry_ids, library);
        if !valid.is_empty() {
            return (Some(rule.label.as_str()), valid);
        }
    }
    (None, filter_valid_entries(&playlist.entry_ids, library))
}

/// Resolves valid, non-missing wallpaper IDs for `(now_minutes, weekday_sun0)`.
pub fn resolve_active_wallpaper_filtered_local<'a>(
    playlist: &'a Playlist,
    now_minutes: u16,
    weekday_sun0: u8,
    current_index: usize,
    library: &crate::library::LibraryIndex,
) -> Option<&'a str> {
    let (_, valid) = active_valid_pool_with_schedule(playlist, now_minutes, weekday_sun0, library);
    if valid.is_empty() {
        return None;
    }
    valid.get(current_index % valid.len()).copied()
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
                    days_of_week: Vec::new(),
                },
                ScheduleRule {
                    label: "Night".to_string(),
                    start_minute: 20 * 60,
                    end_minute: 6 * 60,
                    entry_ids: vec!["night-1".to_string()],
                    days_of_week: Vec::new(),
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

    #[test]
    fn validates_hhmm_schedules_assignments_and_legacy_json_compat() {
        assert_eq!(parse_hhmm("00:00"), Some(0));
        assert_eq!(parse_hhmm("23:59"), Some(1439));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("12:60"), None);
        assert_eq!(parse_hhmm("9:05"), None);
        assert_eq!(format_hhmm(1439), "23:59");

        let legacy_json = r#"{
            "playlists": [{
                "id": "p1",
                "name": "Legacy",
                "entry_ids": ["a"],
                "schedules": [{
                    "label": "Night",
                    "start_minute": 1320,
                    "end_minute": 360,
                    "entry_ids": ["a"]
                }]
            }],
            "assignments": []
        }"#;
        let mut store: PlaylistStore = serde_json::from_str(legacy_json).unwrap();
        assert!(store.playlists[0].schedules[0].days_of_week.is_empty());
        assert!(store.playlists[0].schedules[0].matches_local_time(23 * 60, 1));

        let dup = ScheduleRule {
            label: "night".to_string(),
            start_minute: 100,
            end_minute: 200,
            entry_ids: vec!["a".to_string()],
            days_of_week: vec![],
        };
        assert_eq!(
            add_schedule_rule(&mut store.playlists[0], dup),
            Err(PlaylistEditError::Duplicate)
        );
        let bad = ScheduleRule {
            label: "  ".to_string(),
            start_minute: 1440,
            end_minute: 0,
            entry_ids: vec!["a".to_string()],
            days_of_week: vec![],
        };
        assert_eq!(
            add_schedule_rule(&mut store.playlists[0], bad),
            Err(PlaylistEditError::Invalid)
        );
        let wk = ScheduleRule {
            label: "Work".to_string(),
            start_minute: 9 * 60,
            end_minute: 17 * 60,
            entry_ids: vec!["a".to_string()],
            days_of_week: vec![5, 1, 1],
        };
        assert!(add_schedule_rule(&mut store.playlists[0], wk).is_ok());
        assert_eq!(store.playlists[0].schedules[1].days_of_week, vec![1, 5]);
        assert!(store.playlists[0].schedules[1].matches_local_time(10 * 60, 1));
        assert!(!store.playlists[0].schedules[1].matches_local_time(10 * 60, 0));

        let a1 = MonitorAssignment {
            monitor_name: r"\\.\DISPLAY1".to_string(),
            mode: DisplayMode::PerMonitor,
            playlist_id: Some("p1".to_string()),
            entry_id: None,
        };
        assert!(add_monitor_assignment(&mut store, a1.clone()).is_ok());
        assert_eq!(
            add_monitor_assignment(&mut store, a1),
            Err(PlaylistEditError::Duplicate)
        );
        let encoded = serde_json::to_string(&store).unwrap();
        let decoded: PlaylistStore = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, store);
        assert!(remove_monitor_assignment(&mut store, 0));
        assert!(remove_schedule_rule(&mut store.playlists[0], 1));

        // Verify removing a library entry cleans playlists, schedules, and zombie assignments.
        store.assignments.push(MonitorAssignment {
            monitor_name: r"\\.\DISPLAY2".to_string(),
            mode: DisplayMode::PerMonitor,
            playlist_id: None,
            entry_id: Some("a".to_string()),
        });
        assert!(remove_entry_references(&mut store, "a"));
        assert!(store.playlists[0].entry_ids.is_empty());
        assert!(store.playlists[0].schedules.is_empty());
        assert!(store.assignments.is_empty());
    }

    #[test]
    fn sl_r09_overnight_weekday_boundaries_and_invalid_day_rejection() {
        // Sat 22:00 -> 06:00 (days_of_week = [6]) must match Sun 01:00 and NOT match Sat 01:00.
        let sat_night = ScheduleRule {
            label: "SatNight".to_string(),
            start_minute: 22 * 60,
            end_minute: 6 * 60,
            entry_ids: vec!["night".to_string()],
            days_of_week: vec![6],
        };
        assert!(sat_night.matches_local_time(22 * 60, 6));
        assert!(sat_night.matches_local_time(23 * 60 + 59, 6));
        assert!(sat_night.matches_local_time(0, 0));
        assert!(sat_night.matches_local_time(5 * 60 + 59, 0));
        assert!(!sat_night.matches_local_time(6 * 60, 0));
        assert!(!sat_night.matches_local_time(60, 6));

        // Sun 22:00 -> 06:00 ([0]) must match Mon 01:00 ([1]).
        let sun_night = ScheduleRule {
            label: "SunNight".to_string(),
            start_minute: 22 * 60,
            end_minute: 6 * 60,
            entry_ids: vec!["night".to_string()],
            days_of_week: vec![0],
        };
        assert!(sun_night.matches_local_time(60, 1));
        assert!(!sun_night.matches_local_time(60, 0));

        // start == end is 24h all-day across both validator and evaluator.
        let all_day = ScheduleRule {
            label: "AllDay".to_string(),
            start_minute: 120,
            end_minute: 120,
            entry_ids: vec!["a".to_string()],
            days_of_week: vec![3],
        };
        assert!(all_day.is_valid());
        assert!(all_day.matches_local_time(0, 3));
        assert!(all_day.matches_local_time(1439, 3));
        assert!(!all_day.matches_local_time(120, 4));

        // 23:59 -> 00:00 (1-minute overnight window) and 00:00 -> 23:59 (exclusive end).
        let one_min = ScheduleRule {
            label: "OneMin".to_string(),
            start_minute: 1439,
            end_minute: 0,
            entry_ids: vec!["a".to_string()],
            days_of_week: vec![],
        };
        assert!(one_min.matches_local_time(1439, 2));
        assert!(!one_min.matches_local_time(0, 3));
        assert!(!one_min.matches_local_time(1439, 7));

        let almost_day = ScheduleRule {
            label: "Almost".to_string(),
            start_minute: 0,
            end_minute: 1439,
            entry_ids: vec!["a".to_string()],
            days_of_week: vec![],
        };
        assert!(almost_day.matches_local_time(0, 0));
        assert!(!almost_day.matches_local_time(1439, 0));

        // Invalid weekday values must be rejected instead of silently widening to daily.
        let mut pl = Playlist {
            id: "p1".to_string(),
            name: "P1".to_string(),
            entry_ids: vec!["a".to_string()],
            interval: RotationInterval::Custom(0),
            shuffle: false,
            schedules: Vec::new(),
        };
        assert_eq!(
            add_schedule_rule(
                &mut pl,
                ScheduleRule {
                    label: "BadDay".to_string(),
                    start_minute: 60,
                    end_minute: 120,
                    entry_ids: vec!["a".to_string()],
                    days_of_week: vec![9],
                }
            ),
            Err(PlaylistEditError::Invalid)
        );
        assert!(pl.schedules.is_empty());
        assert_eq!(parse_hhmm(""), None);
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("12:60"), None);
        assert_eq!(RotationInterval::Custom(0).as_minutes(), 1);
        assert_eq!(RotationInterval::Custom(999_999).as_minutes(), 10_080);
    }

    #[test]
    fn sl_r09_schedule_rule_overlap_priority_and_missing_fallback() {
        let dir = std::env::temp_dir().join(format!("vela_sl_r09_pl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let main_file = dir.join("main.png");
        let r2_file = dir.join("r2.png");
        fs::write(&main_file, b"png").unwrap();
        fs::write(&r2_file, b"png").unwrap();

        let mut lib = crate::library::LibraryIndex::default();
        for (id, path, missing) in [
            ("main", main_file, false),
            ("r2", r2_file, false),
            ("gone", dir.join("gone.png"), true),
        ] {
            lib.upsert(crate::library::LibraryEntry {
                id: id.to_string(),
                title: id.to_string(),
                author: String::new(),
                kind: crate::package::PackageKind::Image,
                source_path: path,
                package_dir: None,
                preview_path: None,
                tags: Vec::new(),
                favorite: false,
                volume: 0.0,
                speed: 1.0,
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                sharpness: 0.0,
                fit_mode: crate::config::FitMode::Fill,
                default_fps: 30,
                width: None,
                height: None,
                file_size_bytes: None,
                catalog_id: None,
                missing,
            });
        }
        let pl = Playlist {
            id: "p1".to_string(),
            name: "P1".to_string(),
            entry_ids: vec!["main".to_string()],
            interval: RotationInterval::Every1h,
            shuffle: false,
            schedules: vec![
                ScheduleRule {
                    label: "DeadFirst".to_string(),
                    start_minute: 60,
                    end_minute: 240,
                    entry_ids: vec!["gone".to_string()],
                    days_of_week: vec![],
                },
                ScheduleRule {
                    label: "LiveSecond".to_string(),
                    start_minute: 60,
                    end_minute: 240,
                    entry_ids: vec!["r2".to_string()],
                    days_of_week: vec![],
                },
            ],
        };
        // First matching rule has only missing entries, so active_valid_pool falls back safely.
        let (lbl, pool) = active_valid_pool_with_schedule(&pl, 120, 1, &lib);
        assert_eq!(lbl, None);
        assert_eq!(pool, vec!["main"]);

        // First matching rule with valid entries wins deterministically.
        let mut pl2 = pl;
        pl2.schedules.swap(0, 1);
        let (lbl2, pool2) = active_valid_pool_with_schedule(&pl2, 120, 1, &lib);
        assert_eq!(lbl2, Some("LiveSecond"));
        assert_eq!(pool2, vec!["r2"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
