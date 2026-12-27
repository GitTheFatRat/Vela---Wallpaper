#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use vela_core::config::{
    build_taskbar_accent_policy, load_config, resolve_monitor_taskbar_style, Config, TaskbarConfig,
    TaskbarStyle,
};
use vela_core::error::VelaError;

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
fn truth_r5_taskbar_config_compat_clamp_invalid_tint_and_abgr_packing() {
    let dir = std::env::temp_dir().join(format!("vela_tr5_cfg_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    // 1. Old config without [taskbar] loads cleanly with default Off (no QA-BUG-022 lock).
    let old = dir.join("old.toml");
    fs::write(&old, "[display]\nfit_mode = \"fit\"\n").expect("write old");
    let loaded = load_config(&old).expect("old config must parse");
    assert_eq!(loaded.taskbar, TaskbarConfig::default());

    // 2. Invalid tint_color returns ConfigParse cleanly (no panic).
    let bad_tint = dir.join("bad_tint.toml");
    fs::write(&bad_tint, "[taskbar]\ntint_color = \"#FF2040\"\n").expect("write bad");
    assert!(matches!(
        load_config(&bad_tint),
        Err(VelaError::ConfigParse { .. })
    ));

    let bad_range = dir.join("bad_range.toml");
    fs::write(&bad_range, "[taskbar]\ntint_color = [300, 0, 0]\n").expect("write bad_range");
    assert!(matches!(
        load_config(&bad_range),
        Err(VelaError::ConfigParse { .. })
    ));
    let _ = fs::remove_dir_all(&dir);

    // 3. Opacity clamping.
    let mut cfg = Config::default();
    cfg.taskbar.style = TaskbarStyle::Acrylic;
    cfg.taskbar.opacity = 255;
    cfg.normalize();
    assert_eq!(cfg.taskbar.opacity, 100);

    // 4. ABGR packing on asymmetric RGB #FF2040 (R=0xFF, G=0x20, B=0x40).
    let tint = [0xFF, 0x20, 0x40];
    assert_eq!(
        build_taskbar_accent_policy(TaskbarStyle::Off, tint, 50),
        (0, 0)
    );
    assert_eq!(
        build_taskbar_accent_policy(TaskbarStyle::Clear, tint, 0),
        (2, 0x0040_20FF)
    );
    assert_eq!(
        build_taskbar_accent_policy(TaskbarStyle::Blur, tint, 50),
        (3, 0x8040_20FF)
    );
    assert_eq!(
        build_taskbar_accent_policy(TaskbarStyle::Acrylic, tint, 0),
        (4, 0x0140_20FF)
    );
    assert_ne!(
        build_taskbar_accent_policy(TaskbarStyle::Blur, tint, 50).1,
        0x80FF_2040,
        "must pack ABGR, not ARGB"
    );

    // 5. Maximized resolution helper.
    let tb = TaskbarConfig {
        style: TaskbarStyle::Blur,
        tint_color: tint,
        opacity: 50,
        opaque_when_maximized: true,
        ..TaskbarConfig::default()
    };
    assert_eq!(resolve_monitor_taskbar_style(&tb, true), TaskbarStyle::Off);
    assert_eq!(
        resolve_monitor_taskbar_style(&tb, false),
        TaskbarStyle::Blur
    );
    println!("TR5_PACKING_OK: #FF2040@50% => ABGR 0x804020FF (not ARGB 0x80FF2040)");
}

#[test]
fn truth_r5_maximized_check_misses_dwm_cloaked_uwp_windows() {
    let src = read_src("crates/vela-engine/src/platform/windows/taskbar_accent.rs");
    let checks_cloaked = src.contains("DWMWA_CLOAKED") && src.contains("DwmGetWindowAttribute");
    let checks_popup = src.contains("is_fullscreen_popup_covering_monitor");
    assert!(
        checks_cloaked && checks_popup,
        "TRUTH-013: enum_maximized_monitors_proc must check DWMWA_CLOAKED and fullscreen WS_POPUP"
    );
}

#[test]
fn truth_r5_accent_flags_uses_border_bits_instead_of_draw_color() {
    let src = read_src("crates/vela-engine/src/platform/windows/taskbar_accent.rs");
    let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
    let uses_border_bits =
        prod.contains("const ACCENT_FLAG_DRAW_BACKGROUND: u32 = 0x20 | 0x40 | 0x80 | 0x100;");
    let clears_flag_on_zero_alpha = prod.contains("2 if (abgr >> 24) == 0 => 0");
    let normalizes_all_zero_clear =
        prod.contains("pub fn normalize_accent_gradient_color(") && prod.contains("0x00FF_FFFF");
    assert!(
        !uses_border_bits
            && !clears_flag_on_zero_alpha
            && prod.contains("pub fn accent_flags_for_policy(")
            && normalizes_all_zero_clear,
        "TRUTH-014: taskbar_accent must use 0x02 for Clear at all opacities (no 0x1E0) and map Clear 0x00000000 to 0x00FFFFFF"
    );
}
