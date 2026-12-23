#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use vela_core::playlist::{
    next_index, resolve_active_wallpaper, Playlist, RotationInterval, ScheduleRule,
};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn read_src(rel: &str) -> String {
    let path = workspace_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()))
}

#[test]
fn truth_r6_schedule_overnight_overlap_and_next_index_cycles() {
    let pl = Playlist {
        id: "p1".to_string(),
        name: "Test".to_string(),
        entry_ids: vec!["a".to_string(), "b".to_string(), "c".to_string()],
        interval: RotationInterval::Every15m,
        shuffle: false,
        schedules: vec![
            ScheduleRule {
                label: "Night".to_string(),
                start_minute: 22 * 60,
                end_minute: 6 * 60,
                entry_ids: vec!["night-1".to_string()],
                days_of_week: Vec::new(),
            },
            ScheduleRule {
                label: "OverlapLate".to_string(),
                start_minute: 23 * 60,
                end_minute: 2 * 60,
                entry_ids: vec!["late-1".to_string()],
                days_of_week: Vec::new(),
            },
        ],
    };

    // Overnight rule matches 22:30 and 05:59, not 06:00 or 21:59.
    assert_eq!(
        resolve_active_wallpaper(&pl, 22 * 60 + 30, 0),
        Some("night-1")
    );
    assert_eq!(
        resolve_active_wallpaper(&pl, 5 * 60 + 59, 0),
        Some("night-1")
    );
    assert_eq!(resolve_active_wallpaper(&pl, 6 * 60, 0), Some("a"));
    // Overlap at 23:30: first matching rule wins deterministically ("night-1").
    assert_eq!(
        resolve_active_wallpaper(&pl, 23 * 60 + 30, 0),
        Some("night-1")
    );

    // Sequential 3-item cycle: 0 -> 1 -> 2 -> 0.
    let mut seq = 0usize;
    let mut seq_hist = Vec::new();
    for _ in 0..4 {
        seq = next_index(3, seq, false, 0x5645_4C41).expect("next");
        seq_hist.push(seq);
    }
    assert_eq!(seq_hist, vec![1, 2, 0, 1]);

    // Hardcoded shuffle seed 0x5645_4C41 repeats identically across runs!
    let mut sh_a = 0usize;
    let mut sh_hist_a = Vec::new();
    let mut sh_b = 0usize;
    let mut sh_hist_b = Vec::new();
    for _ in 0..6 {
        sh_a = next_index(3, sh_a, true, 0x5645_4C41).expect("sh_a");
        sh_b = next_index(3, sh_b, true, 0x5645_4C41).expect("sh_b");
        sh_hist_a.push(sh_a);
        sh_hist_b.push(sh_b);
    }
    assert_eq!(sh_hist_a, sh_hist_b);
    println!("TR6_SEQ={seq_hist:?} TR6_SHUFFLE_HARDCODED_SEED={sh_hist_a:?}");

    // Demonstrate UTC+7 shift for a 22:00-06:00 VN schedule evaluated in UTC:
    // At 22:00 VN (15:00 UTC) -> rule DOES NOT MATCH!
    // At 07:00 VN (00:00 UTC) -> rule STILL MATCHES!
    let vn_22_in_utc = 15 * 60;
    let vn_07_in_utc = 0;
    println!(
        "TR6_UTC_SHIFT: VN 22:00 (UTC 15:00) => {:?} | VN 07:00 (UTC 00:00) => {:?}",
        resolve_active_wallpaper(&pl, vn_22_in_utc, 0),
        resolve_active_wallpaper(&pl, vn_07_in_utc, 0)
    );
}

#[test]
fn truth_r6_daemon_has_no_rotation_or_schedule_timer_and_hardcodes_seed_and_utc() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let workerw = read_src("crates/vela-engine/src/platform/windows/workerw.rs");
    let has_rotation_timer = daemon.contains("tick_playlists(") && daemon.contains("as_minutes()");
    let uses_local_time =
        workerw.contains("GetLocalTime") && daemon.contains("local_clock_minute_and_weekday()");
    let hardcodes_seed = daemon.contains("0x5645_4C41");
    assert!(
        has_rotation_timer && uses_local_time && !hardcodes_seed,
        "TRUTH-015: daemon must rotate playlists on timer, use local time, and use dynamic shuffle seed"
    );
}

#[test]
fn truth_r6_playlists_ui_lacks_schedule_and_assignment_editors() {
    let playlists_ui = read_src("crates/vela-ui/src/pages/playlists.rs");
    let playlist_core = read_src("crates/vela-core/src/playlist.rs");
    assert!(
        playlist_core.contains("pub fn add_schedule_rule(")
            && playlist_core.contains("pub fn add_monitor_assignment(")
            && playlists_ui.contains("playlists.schedule_add")
            && playlists_ui.contains("playlists.assign_add"),
        "TRUTH-016: v1.1 playlists UI must expose schedule and monitor assignment editors"
    );
}

#[test]
fn truth_r6_clone_span_assignments_and_displaychange_not_implemented() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let tray = read_src("crates/vela-engine/src/platform/windows/tray.rs");
    let settings = read_src("crates/vela-ui/src/pages/settings.rs");
    let has_display_change =
        tray.contains("WM_DISPLAYCHANGE") && daemon.contains("take_display_changed()");
    let scopes_clone_span_and_crossfade = settings.contains("settings.display.clone_span_v1_note")
        && settings.contains("settings.display.crossfade_v1_note");
    assert!(
        has_display_change && scopes_clone_span_and_crossfade,
        "TRUTH-017: WM_DISPLAYCHANGE must be wired and Clone/Span + crossfade_ms honestly disabled in v1.0"
    );
}
