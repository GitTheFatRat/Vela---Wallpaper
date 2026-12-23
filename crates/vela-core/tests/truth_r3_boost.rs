#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use vela_core::boost::{
    build_rife_plan_args, compute_boost_plan, BoostOutputResolution, TargetFpsMode,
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
fn truth_r3_boost_plan_emits_4k_warning_only_when_gpu_info_is_provided() {
    let hidden = compute_boost_plan(
        3840,
        2160,
        60,
        10,
        TargetFpsMode::Fps144,
        BoostOutputResolution::Source,
        (3840, 2160),
        true,
        "rife-v4.6",
        false,
        None,
    )
    .expect("plan");
    assert!(hidden.warnings.is_empty());

    let shown_igpu = compute_boost_plan(
        3840,
        2160,
        60,
        10,
        TargetFpsMode::Fps144,
        BoostOutputResolution::Source,
        (3840, 2160),
        true,
        "rife-v4.6",
        true,
        None,
    )
    .expect("plan");
    assert!(!shown_igpu.warnings.is_empty());

    let shown_vram = compute_boost_plan(
        3840,
        2160,
        60,
        10,
        TargetFpsMode::Fps144,
        BoostOutputResolution::Source,
        (3840, 2160),
        true,
        "rife-v4.6",
        false,
        Some(1500),
    )
    .expect("plan");
    assert!(!shown_vram.warnings.is_empty());
}

#[test]
fn truth_r3_ui_and_runner_hardcode_1080p_and_suppress_vram_warning() {
    let addons_ui = read_src("crates/vela-ui/src/pages/addons.rs");
    let state_raw = read_src("crates/vela-ui/src/state.rs");
    let state = state_raw.split("#[cfg(test)]").next().unwrap_or(&state_raw);
    let runner = read_src("crates/vela-ui/src/boost_runner.rs");

    let ui_hardcodes_1080p = addons_ui.contains("let display_dims = (1920u32, 1080u32);")
        || state.contains(" display_size: (1920, 1080),");
    let uses_detected = addons_ui.contains("state.detected_display_size")
        && addons_ui.contains("state.detected_is_igpu")
        && state.contains("display_size: self.detected_display_size")
        && runner.contains("req.is_igpu,")
        && runner.contains("req.vram_mb,");
    assert!(
        !ui_hardcodes_1080p && uses_detected,
        "TRUTH-006: Boost FPS must pass detected display dimensions and GPU/VRAM info"
    );
}

#[test]
fn truth_r3_boost_cache_max_mb_has_no_lru_cleanup_caller() {
    let runner = read_src("crates/vela-ui/src/boost_runner.rs");
    let state = read_src("crates/vela-ui/src/state.rs");
    assert!(
        runner.contains("cleanup_lru_cache(") && state.contains("max_cache_bytes:"),
        "TRUTH-007: boost_runner must call cleanup_lru_cache honoring storage.boost_cache_max_mb"
    );
}

#[test]
fn truth_r3_non_n_rife_fallback_mult4_halves_duration() {
    // 25fps -> 60fps on non-`-n` model (rife-v2.3): chains 2 passes of 2x (= 4x = 100 frames)
    // AND computes safe encode_fps from actual output frames so duration never halves.
    let plan = compute_boost_plan(
        320,
        180,
        25,
        1,
        TargetFpsMode::Custom(60),
        BoostOutputResolution::Source,
        (1920, 1080),
        false,
        "rife-v2.3",
        false,
        None,
    )
    .expect("plan");
    let args = build_rife_plan_args(
        Path::new("in"),
        Path::new("out"),
        Path::new("rife-v2.3"),
        &plan,
    );
    assert!(!args.iter().any(|a| a == "-n"));
    assert_eq!(plan.rife_passes, 2);
    assert_eq!(plan.rife_target_frames, 100);
    assert_eq!(plan.post_fps_filter, Some(60));
    // Even if a model unexpectedly emitted 30 frames for 0.6s, safe encode fps = 50 -> duration stays 0.6s!
    let safe_fps = vela_core::boost::compute_safe_encode_fps(30, 0.6, 100);
    assert_eq!(safe_fps, 50);
    let dur = 30.0 / f64::from(safe_fps);
    assert!((dur - 0.6).abs() < 1e-6);
}
