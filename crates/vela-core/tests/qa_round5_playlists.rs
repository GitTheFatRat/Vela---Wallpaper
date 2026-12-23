#![allow(clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vela_core::playlist::{
    next_index, resolve_active_wallpaper, Playlist, PlaylistStore, RotationInterval, ScheduleRule,
    MAX_ROTATION_MINUTES,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct IsolatedRoot(PathBuf);

impl IsolatedRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("vela_qa_r5_{label}_{}_{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");
        Self(root)
    }
}

impl Drop for IsolatedRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn qa_r5_playlists_stress_50_round_trip_and_empty_single_edge_cases() {
    let root = IsolatedRoot::new("playlists");
    let path = root.0.join("playlists.json");
    let mut store = PlaylistStore::default();
    let long_name = format!("Hình nền {}", "Z".repeat(120));
    for i in 0..55 {
        store.playlists.push(Playlist {
            id: format!("pl-{i}"),
            name: if i == 0 {
                long_name.clone()
            } else {
                "Trùng tên".to_string()
            },
            entry_ids: if i == 1 {
                vec![]
            } else if i == 2 {
                vec!["missing".to_string(); 5]
            } else {
                vec!["ok".to_string()]
            },
            interval: RotationInterval::Custom(0),
            shuffle: i % 2 == 0,
            schedules: vec![],
        });
    }
    store.save(&path).expect("save playlists");
    let reloaded = PlaylistStore::load(&path).expect("load playlists");
    assert_eq!(reloaded.playlists.len(), 55);
    assert_eq!(RotationInterval::Custom(0).as_minutes(), 1);
    assert_eq!(
        RotationInterval::Custom(u32::MAX).as_minutes(),
        MAX_ROTATION_MINUTES
    );

    // Empty / single / duplicate missing pools never panic or divide by zero.
    assert_eq!(next_index(0, 0, false, 0), None);
    assert_eq!(next_index(0, 99, true, 0), None);
    assert_eq!(next_index(1, 0, false, 0), Some(0));
    assert_eq!(next_index(1, 0, true, 42), Some(0));
    assert_eq!(next_index(5, 0, true, 0), Some(1));
    assert_eq!(
        resolve_active_wallpaper(&reloaded.playlists[1], 12 * 60, 0),
        None
    );
    assert_eq!(
        resolve_active_wallpaper(&reloaded.playlists[0], 12 * 60, 99),
        Some("ok")
    );
}

#[test]
fn qa_r5_schedule_overnight_boundary_minutes_and_equal_start_end() {
    let night = ScheduleRule {
        label: "Night".to_string(),
        start_minute: 22 * 60,
        end_minute: 6 * 60,
        entry_ids: vec!["n1".to_string()],
        days_of_week: Vec::new(),
    };
    assert!(!night.matches_minute(21 * 60 + 59));
    assert!(night.matches_minute(22 * 60));
    assert!(night.matches_minute(23 * 60 + 59));
    assert!(night.matches_minute(0));
    assert!(night.matches_minute(5 * 60 + 59));
    assert!(!night.matches_minute(6 * 60));

    // start == end currently matches all 24h.
    let all_day = ScheduleRule {
        label: "Equal".to_string(),
        start_minute: 8 * 60,
        end_minute: 8 * 60,
        entry_ids: vec!["e1".to_string()],
        days_of_week: Vec::new(),
    };
    assert!(all_day.matches_minute(0));
    assert!(all_day.matches_minute(8 * 60));
    assert!(all_day.matches_minute(23 * 60));

    // Empty schedule falls back to main playlist entries cleanly.
    let pl = Playlist {
        id: "p".to_string(),
        name: "P".to_string(),
        entry_ids: vec!["main".to_string()],
        interval: RotationInterval::Every1h,
        shuffle: false,
        schedules: vec![ScheduleRule {
            label: "Empty".to_string(),
            start_minute: 0,
            end_minute: 1439,
            entry_ids: vec![],
            days_of_week: Vec::new(),
        }],
    };
    assert_eq!(resolve_active_wallpaper(&pl, 10 * 60, 0), Some("main"));
}

#[test]
fn qa_r5_bug_032_schedule_silently_wraps_invalid_minutes_24_00_and_25_99() {
    let invalid = ScheduleRule {
        label: "Bad".to_string(),
        start_minute: 25 * 60 + 99,
        end_minute: 24 * 60,
        entry_ids: vec!["x".to_string()],
        days_of_week: Vec::new(),
    };
    // Silently wraps via `% 1440` into 02:39 -> 00:00 and matches 03:00!
    assert!(
        !invalid.matches_minute(3 * 60),
        "expected invalid schedule (25:99 -> 24:00) not to match 03:00 via silent % 1440 wrap"
    );
}

#[test]
fn qa_r5_bug_033_next_index_overflows_when_current_is_usize_max() {
    let out = next_index(3, usize::MAX, false, 0);
    assert!(out.is_some());
}
