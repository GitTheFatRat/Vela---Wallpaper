#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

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
fn truth_r7_priority_and_guard_win32_apis_wired() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let sys_guard = read_src("crates/vela-engine/src/platform/windows/system_guard.rs");
    let power = read_src("crates/vela-engine/src/platform/windows/power.rs");
    let video = read_src("crates/vela-engine/src/media/video.rs");

    assert!(daemon.contains("set_below_normal_priority();"));
    assert!(video.contains("CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS"));
    assert!(sys_guard.contains("SHQueryUserNotificationState"));
    assert!(sys_guard.contains("GetForegroundWindow"));
    assert!(sys_guard.contains("QueryFullProcessImageNameW"));
    assert!(sys_guard.contains("IsZoomed"));
    assert!(power.contains("GetSystemPowerStatus"));
    assert!(daemon.contains("if self.safe_mode {"));
    println!("TR7_WIRED_OK: priority, SHQueryUserNotificationState, occlusion, power, safe_mode");
}

#[test]
fn truth_r7_adaptive_fps_occlusion_fps_dropped_and_60hz_hardcoded() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let workerw = read_src("crates/vela-engine/src/platform/windows/workerw.rs");
    let drops_target_fps = daemon.contains(
        "GuardDecision::Active { .. } | GuardDecision::Occluded { .. } => {\n                self.guard_paused = false;",
    );
    let hardcodes_60hz =
        daemon.contains("evaluate_guard(&inputs, &self.config.performance, tier, 60)");
    let reads_refresh =
        workerw.contains("EnumDisplaySettingsW") && daemon.contains("primary_monitor_refresh_hz()");
    let updates_tier = daemon.contains("initial_state.tier = detected_tier;");
    assert!(
        !drops_target_fps && !hardcodes_60hz && reads_refresh && updates_tier,
        "TRUTH-018: daemon must honor GuardDecision target_fps, real monitor Hz via EnumDisplaySettingsW, and detected HardwareTier"
    );
}

#[test]
fn truth_r7_session_lock_wts_and_tray_hotkeys_not_wired() {
    let tray = read_src("crates/vela-engine/src/platform/windows/tray.rs");
    let guard = read_src("crates/vela-engine/src/guard.rs");
    let settings = read_src("crates/vela-ui/src/pages/settings.rs");
    assert!(
        tray.contains("WTSRegisterSessionNotification")
            && tray.contains("WM_WTSSESSION_CHANGE")
            && tray.contains("WM_HOTKEY")
            && guard.contains("pub struct LockPauseState")
            && settings.contains("settings.hotkeys.title")
            && settings.contains("settings.performance.pause_on_lock"),
        "TRUTH-019: v1.1 must wire RegisterHotKey/WM_HOTKEY and WTS session lock pause"
    );
}

#[test]
fn truth_r7_crash_guard_renderer_downgrade_ignored_by_wgpu_init() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let post = read_src("crates/vela-engine/src/renderer/post_renderer.rs");
    let sets_ffmpeg =
        daemon.contains("config.performance.video_backend = VideoBackendMode::Ffmpeg;");
    let sets_override =
        daemon.contains("renderer_override") && daemon.contains("Some(\"dx12_warp\"");
    let wgpu_supports_gl_warp = post.contains("\"gl\"") && post.contains("\"dx12_warp\"");
    assert!(
        sets_ffmpeg && sets_override && wgpu_supports_gl_warp,
        "TRUTH-020: crash_guard renderer downgrades (gl/dx12_warp) must be honored by MediaGpuRenderer::init"
    );
}
