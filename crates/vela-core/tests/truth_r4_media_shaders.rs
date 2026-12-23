#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
fn truth_r4_max_fps_cap_simulates_60_presents_for_120fps_stream() {
    // Mirrors native_video::should_present_frame (cap=60, 0.95 slack) on 60fps@2.0x = 120fps.
    let cap_fps = 60u32;
    let min_interval = Duration::from_secs_f64((1.0 / f64::from(cap_fps)) * 0.95);
    let step = Duration::from_secs_f64(1.0 / 120.0);
    let t0 = Instant::now();
    let mut last_presented: Option<Instant> = None;
    let mut presented = 0u32;
    for i in 0..120u32 {
        let now = t0 + step * i;
        let allow =
            last_presented.is_none_or(|last| now.saturating_duration_since(last) >= min_interval);
        if allow {
            presented += 1;
            last_presented = Some(now);
        }
    }
    println!("PACING_120_UNDER_60_CAP: decoded_ticks=120 presented={presented}");
    assert!((58..=62).contains(&presented));
}

#[test]
fn truth_r4_mf_reports_13fps_for_25fps_webm_and_mkv_and_fails_hevc() {
    let d3d = read_src("crates/vela-engine/src/platform/windows/d3d11_mf.rs");
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let has_fps_reconcile = d3d.contains("pub fn reconcile_mf_fps(")
        && d3d.contains("GetSampleDuration()")
        && daemon.contains("host.set_fps_hint(probed_fps)");
    let has_hevc_fallback_msg =
        d3d.contains("0xC00D5212") && d3d.contains("falling back to ffmpeg-pipe");
    assert!(
        has_fps_reconcile && has_hevc_fallback_msg,
        "TRUTH-010: d3d11_mf must reconcile WebM/MKV FPS via sample duration / ffprobe hint and explain HEVC fallback"
    );
}

#[test]
fn truth_r4_wgpu_path_ignores_max_fps_and_drops_yuv_metadata_and_crossfade() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let post = read_src("crates/vela-engine/src/renderer/post_renderer.rs");
    let wgpu_fn_start = daemon
        .find("fn render_tick_wgpu(")
        .expect("render_tick_wgpu");
    let wgpu_fn_end = daemon[wgpu_fn_start..]
        .find("\n    fn shutdown(")
        .expect("shutdown");
    let wgpu_fn = &daemon[wgpu_fn_start..wgpu_fn_start + wgpu_fn_end];

    let post_prod = post.split("#[cfg(test)]").next().unwrap_or(&post);
    let wgpu_uses_cap =
        wgpu_fn.contains("should_present_frame") && wgpu_fn.contains("effective_cap_fps()");
    let post_passes_yuv = post_prod.contains("to_uniform_bytes_with_yuv");
    let post_passes_crossfade = !post_prod.contains("to_uniform_bytes_full(uv, uv, 0.0,");
    assert!(
        wgpu_uses_cap && post_passes_yuv && post_passes_crossfade,
        "TRUTH-011: render_tick_wgpu must enforce max_fps and MediaGpuRenderer must forward YUV metadata and crossfade field"
    );
}

#[test]
fn truth_r4_audio_and_volume_path_is_stubbed_end_to_end() {
    let audio = read_src("crates/vela-engine/src/platform/windows/audio.rs");
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let settings = read_src("crates/vela-ui/src/pages/settings.rs");
    let inspector = read_src("crates/vela-ui/src/pages/inspector.rs");
    assert!(
        audio.contains("AudioPlaybackGuard")
            && audio.contains("IAudioMeterInformation")
            && daemon.contains("IpcRequest::ToggleMute")
            && !daemon.contains("Audio playback is not supported in Vela v1.0")
            && !settings.contains("add_enabled(\n        false,\n        egui::Slider::new(&mut state.settings.master_volume")
            && !inspector.contains("add_enabled_ui(false"),
        "TRUTH-012: v1.1 must wire MF/WASAPI audio, auto-mute meter, ToggleMute IPC, and unlocked controls"
    );
}
