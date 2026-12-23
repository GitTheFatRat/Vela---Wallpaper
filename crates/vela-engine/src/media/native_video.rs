use std::path::Path;
use std::time::{Duration, Instant};

use vela_core::config::VideoBackendMode;

use crate::media::playback::{clamp_speed, PostProcessParams};

pub const BACKEND_MF_ZEROCOPY: &str = "mf-d3d11-zerocopy";
pub const BACKEND_D3D11_IMAGE: &str = "d3d11-image";
pub const BACKEND_FFMPEG_PIPE: &str = "ffmpeg-pipe";
pub const BACKEND_WGPU_SHADER: &str = "wgpu-shader";

pub const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005u32 as i32;
pub const DXGI_ERROR_DEVICE_HUNG: i32 = 0x887A_0006u32 as i32;
pub const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007u32 as i32;
pub const DXGI_ERROR_DRIVER_INTERNAL_ERROR: i32 = 0x887A_0020u32 as i32;

#[allow(dead_code)]
pub const POST_PASS_HLSL_SOURCE: &str = include_str!("../renderer/post_pass.hlsl");

/// Color-space metadata extracted from Media Foundation `IMFMediaType`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct YuvMetadata {
    pub is_bt601: bool,
    pub full_range: bool,
}

/// 16-byte aligned 80-byte constant buffer matching `cbuffer PostConstants` in `post_pass.hlsl`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlslPostConstants {
    pub uv_a: [f32; 4],
    pub color_params: [f32; 4],
    pub yuv_params: [f32; 4],
    pub sharpen_params: [f32; 4],
    pub reserved: [f32; 4],
}

impl HlslPostConstants {
    pub fn build(
        uv_a: [f32; 4],
        params: PostProcessParams,
        is_nv12: bool,
        yuv: YuvMetadata,
        tex_size: (u32, u32),
    ) -> Self {
        let p = params.normalized();
        let texel_w = 1.0 / (tex_size.0.max(1) as f32);
        let texel_h = 1.0 / (tex_size.1.max(1) as f32);
        Self {
            uv_a,
            color_params: [p.brightness, p.contrast, p.saturation, p.dim],
            yuv_params: [
                if is_nv12 { 1.0 } else { 0.0 },
                if yuv.is_bt601 { 1.0 } else { 0.0 },
                if yuv.full_range { 1.0 } else { 0.0 },
                0.0,
            ],
            sharpen_params: [p.sharpness, texel_w, texel_h, 0.0],
            reserved: [0.0; 4],
        }
    }

    pub fn to_le_bytes(self) -> [u8; 80] {
        let slots = [
            self.uv_a,
            self.color_params,
            self.yuv_params,
            self.sharpen_params,
            self.reserved,
        ];
        let mut out = [0u8; 80];
        let mut offset = 0usize;
        for vec4 in slots {
            for value in vec4 {
                out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                offset += 4;
            }
        }
        out
    }
}

/// Chooses ordered video backends (`native-mf` first when eligible, lazy `ffmpeg` fallback).
pub fn select_video_backend_order(mode: VideoBackendMode, source_path: &Path) -> Vec<&'static str> {
    if mode == VideoBackendMode::Ffmpeg {
        return vec![BACKEND_FFMPEG_PIPE];
    }
    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    // Windows 10 inbox Media Foundation handles MP4/M4V/MOV/WMV/AVI reliably; WebM falls back.
    if mode == VideoBackendMode::Auto && ext == "webm" {
        return vec![BACKEND_FFMPEG_PIPE];
    }
    vec![BACKEND_MF_ZEROCOPY, BACKEND_FFMPEG_PIPE]
}

/// Computes presentation delay from Media Foundation `HNS` (100ns) timestamps scaled by `speed`.
pub fn compute_hns_frame_delay(
    prev_hns: Option<i64>,
    curr_hns: i64,
    speed: f32,
    fallback_fps: u32,
) -> Duration {
    const MIN_FRAME_SECS: f64 = 0.002;
    const MAX_FRAME_SECS: f64 = 2.0;
    let eff_speed = f64::from(clamp_speed(speed));
    let fallback_secs = 1.0 / (f64::from(fallback_fps.max(1)) * eff_speed);
    let Some(prev) = prev_hns else {
        return Duration::from_secs_f64(fallback_secs.clamp(MIN_FRAME_SECS, MAX_FRAME_SECS));
    };
    let delta_hns = curr_hns.saturating_sub(prev);
    if delta_hns <= 0 || delta_hns > 50_000_000 {
        // Loop rewind or invalid timestamp jump -> fall back to nominal frame interval.
        return Duration::from_secs_f64(fallback_secs.clamp(MIN_FRAME_SECS, MAX_FRAME_SECS));
    }
    let secs = (delta_hns as f64 * 1e-7) / eff_speed;
    Duration::from_secs_f64(secs.clamp(MIN_FRAME_SECS, MAX_FRAME_SECS))
}

/// Returns `true` when rendering/presenting a decoded frame is allowed under `cap_fps`.
///
/// When `source_fps * speed` exceeds `cap_fps` (e.g. `60fps @ 2.0x = 120fps` on a `60Hz` cap),
/// callers still advance Media Foundation timestamps at full speed while skipping redundant
/// GPU copies, draws, and `Present()` calls.
pub fn should_present_frame(
    last_presented_at: Option<Instant>,
    now: Instant,
    cap_fps: u32,
    force_redraw: bool,
) -> bool {
    if force_redraw || cap_fps == 0 {
        return true;
    }
    let Some(last) = last_presented_at else {
        return true;
    };
    let min_interval = Duration::from_secs_f64((1.0 / f64::from(cap_fps)) * 0.95);
    now.saturating_duration_since(last) >= min_interval
}

/// Returns true when a Direct3D/DXGI `HRESULT` indicates device removal, reset, hang, or driver loss.
pub fn is_device_removed_hr(hr: i32) -> bool {
    matches!(
        hr,
        DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_HUNG
            | DXGI_ERROR_DEVICE_RESET
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlsl_constant_buffer_is_80_bytes_and_16_byte_aligned() {
        let params = PostProcessParams {
            brightness: 0.5,
            contrast: 1.5,
            saturation: 2.0,
            sharpness: 1.0,
            speed: 2.0,
            blur: 0.0,
            dim: 0.1,
        };
        let cb = HlslPostConstants::build(
            [1.0, 0.5, 0.0, 0.25],
            params,
            true,
            YuvMetadata {
                is_bt601: true,
                full_range: true,
            },
            (1920, 1080),
        );
        let bytes = cb.to_le_bytes();
        assert_eq!(bytes.len(), 80);
        assert_eq!(bytes.len() % 16, 0);
        let read = |idx: usize| {
            let o = idx * 4;
            f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };
        assert_eq!(read(0), 1.0);
        assert_eq!(read(3), 0.25);
        assert_eq!(read(4), 0.5);
        assert_eq!(read(5), 1.5);
        assert_eq!(read(6), 2.0);
        assert_eq!(read(7), 0.1);
        assert_eq!(read(8), 1.0); // is_nv12
        assert_eq!(read(9), 1.0); // is_bt601
        assert_eq!(read(10), 1.0); // full_range
        assert_eq!(read(12), 1.0); // sharpness
        assert!((read(13) - (1.0 / 1920.0)).abs() < 1e-6);
        assert!((read(14) - (1.0 / 1080.0)).abs() < 1e-6);
    }

    #[test]
    fn selects_backend_order_with_lazy_ffmpeg_fallback() {
        assert_eq!(
            select_video_backend_order(VideoBackendMode::Auto, Path::new("bg.mp4")),
            vec![BACKEND_MF_ZEROCOPY, BACKEND_FFMPEG_PIPE]
        );
        assert_eq!(
            select_video_backend_order(VideoBackendMode::Auto, Path::new("clip.webm")),
            vec![BACKEND_FFMPEG_PIPE]
        );
        assert_eq!(
            select_video_backend_order(VideoBackendMode::Ffmpeg, Path::new("bg.mp4")),
            vec![BACKEND_FFMPEG_PIPE]
        );
        assert_eq!(
            select_video_backend_order(VideoBackendMode::NativeMf, Path::new("clip.mkv")),
            vec![BACKEND_MF_ZEROCOPY, BACKEND_FFMPEG_PIPE]
        );
    }

    #[test]
    fn computes_hns_pacing_scaled_by_speed_and_handles_loop_rewind() {
        // 60fps = ~166,667 HNS (16.67ms). At 2.0x speed -> ~8.33ms.
        let normal = compute_hns_frame_delay(Some(0), 166_667, 1.0, 60);
        let fast = compute_hns_frame_delay(Some(0), 166_667, 2.0, 60);
        let slow = compute_hns_frame_delay(Some(0), 166_667, 0.5, 60);
        assert!((normal.as_secs_f64() - 0.016_667).abs() < 1e-4);
        assert!((fast.as_secs_f64() - 0.008_333).abs() < 1e-4);
        assert!((slow.as_secs_f64() - 0.033_333).abs() < 1e-4);

        // Negative delta (EOF rewind) falls back to nominal interval cleanly.
        let rewound = compute_hns_frame_delay(Some(5_000_000), 0, 1.0, 25);
        assert!((rewound.as_secs_f64() - 0.04).abs() < 1e-4);
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_REMOVED));
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_RESET));
        assert!(!is_device_removed_hr(0));
    }

    #[test]
    fn sl_r13_device_loss_codes_and_extreme_vfr_pacing() {
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_REMOVED));
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_HUNG));
        assert!(is_device_removed_hr(DXGI_ERROR_DEVICE_RESET));
        assert!(is_device_removed_hr(DXGI_ERROR_DRIVER_INTERNAL_ERROR));
        assert!(!is_device_removed_hr(0x087A_0001u32 as i32)); // DXGI_STATUS_OCCLUDED
        assert!(!is_device_removed_hr(0x887A_000Au32 as i32)); // DXGI_ERROR_WAS_STILL_DRAWING

        // Extreme VFR, overflow/underflow HNS timestamps, and bad speeds never panic or spin.
        for speed in [0.0, 0.5, 1.0, 2.0, f32::NAN, f32::INFINITY, -3.0] {
            for (prev, curr, fps) in [
                (None, 0i64, 0u32),
                (Some(i64::MAX), i64::MIN, 60),
                (Some(i64::MIN), i64::MAX, 240),
                (Some(100), 100, 30),
                (Some(0), 1, 240),
                (Some(500_000), 200_000, 60),
            ] {
                let d = compute_hns_frame_delay(prev, curr, speed, fps);
                assert!(d >= Duration::from_millis(2) && d <= Duration::from_secs(2));
            }
        }
    }

    #[test]
    fn qa_r4_hlsl_and_wgsl_uniform_buffers_align_and_sanitize_extremes() {
        let extreme = PostProcessParams {
            brightness: f32::NAN,
            contrast: f32::INFINITY,
            saturation: f32::NEG_INFINITY,
            sharpness: 999.0,
            speed: -2.0,
            blur: -5.0,
            dim: 5.0,
        };
        let hlsl_bytes = HlslPostConstants::build(
            [1.0, 1.0, 0.0, 0.0],
            extreme,
            true,
            YuvMetadata::default(),
            (0, 0),
        )
        .to_le_bytes();
        let wgsl_bytes = extreme.to_uniform_bytes_full(
            [1.0, 1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0, 0.0],
            f32::NAN,
            true,
            (0, 0),
        );
        assert_eq!(hlsl_bytes.len(), 80);
        assert_eq!(wgsl_bytes.len(), 80);
        assert_eq!(hlsl_bytes.len() % 16, 0);
        assert_eq!(wgsl_bytes.len() % 16, 0);
        for chunk in hlsl_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .chain(wgsl_bytes.as_chunks::<4>().0.iter())
        {
            let v = f32::from_le_bytes(*chunk);
            assert!(
                v.is_finite(),
                "non-finite float found in uniform buffer: {v}"
            );
        }
        // Duplicate/zero HNS delta falls back to nominal frame delay without zero-sleep spin.
        let dup = compute_hns_frame_delay(Some(100_000), 100_000, 1.0, 60);
        assert!(dup >= Duration::from_millis(10));
        let zero = compute_hns_frame_delay(Some(0), 0, 2.0, 60);
        assert!(zero >= Duration::from_millis(5));
        let huge_jump = compute_hns_frame_delay(Some(0), 999_000_000, 1.0, 30);
        assert!((huge_jump.as_secs_f64() - (1.0 / 30.0)).abs() < 1e-4);
    }

    #[test]
    fn qa_r4_bug_024_wgsl_lacks_bt601_and_full_range_nv12_metadata() {
        let wgsl = crate::media::playback::POST_PASS_SHADER_SOURCE;
        assert!(
            wgsl.contains("bt601") || wgsl.contains("full_range"),
            "expected post_pass.wgsl to handle BT.601 and full-range NV12 like post_pass.hlsl"
        );
    }

    #[test]
    fn qa_r4_bug_027_hns_pacing_clamps_slow_timelapse_at_250ms() {
        // 2 fps video at 0.5x speed should take 1.0s per frame, not 0.25s (4x too fast).
        let delay = compute_hns_frame_delay(Some(0), 5_000_000, 0.5, 2);
        assert!(
            delay >= Duration::from_millis(900),
            "expected ~1000ms delay for 2fps@0.5x, got {delay:?}"
        );
    }

    #[test]
    fn should_present_frame_caps_120fps_stream_to_60fps_without_slowing_timestamps() {
        let t0 = Instant::now();
        assert!(should_present_frame(None, t0, 60, false));
        // 8.33ms later (next 120fps frame @ 60fps * 2.0x) is skipped under 60fps cap.
        assert!(!should_present_frame(
            Some(t0),
            t0 + Duration::from_millis(8),
            60,
            false
        ));
        // 16.67ms later passes the cap cleanly.
        assert!(should_present_frame(
            Some(t0),
            t0 + Duration::from_millis(17),
            60,
            false
        ));
        // force_redraw and cap_fps == 0 always present.
        assert!(should_present_frame(
            Some(t0),
            t0 + Duration::from_millis(1),
            60,
            true
        ));
        assert!(should_present_frame(
            Some(t0),
            t0 + Duration::from_millis(1),
            0,
            false
        ));
    }
}
