use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::VelaError;
use crate::upscale::{
    classify_scale_direction, plan_scale_dimensions, ScaleDirection, UpscaleTarget,
};

pub const VIDEO_ENCODER_FALLBACK_CHAIN: [&str; 4] =
    ["hevc_nvenc", "hevc_amf", "hevc_qsv", "libx264"];
pub const MIN_4K_240_VRAM_MB: u64 = 2048;
pub const MAX_CUSTOM_TARGET_FPS: u32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostFactor {
    X2,
    X4,
}

impl BoostFactor {
    pub fn multiplier(self) -> u32 {
        match self {
            Self::X2 => 2,
            Self::X4 => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetFpsMode {
    Off,
    X2,
    X4,
    Fps60,
    Fps120,
    Fps144,
    Custom(u32),
}

impl TargetFpsMode {
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn resolve_target_fps(self, source_fps: u32) -> Result<u32, String> {
        let src = source_fps.max(1);
        let target = match self {
            Self::Off => return Ok(src),
            Self::X2 => src.saturating_mul(2),
            Self::X4 => src.saturating_mul(4),
            Self::Fps60 => 60,
            Self::Fps120 => 120,
            Self::Fps144 => 144,
            Self::Custom(v) => v,
        };
        if target <= src {
            return Err(format!(
                "Target FPS ({target}) must be higher than source FPS ({src})"
            ));
        }
        if target > MAX_CUSTOM_TARGET_FPS {
            return Err(format!(
                "Target FPS ({target}) exceeds maximum supported ({MAX_CUSTOM_TARGET_FPS})"
            ));
        }
        Ok(target)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoostOutputResolution {
    #[default]
    MatchDisplay,
    Source,
    Hd720p,
    Fhd1080p,
    Qhd2K,
    Uhd4K,
}

impl BoostOutputResolution {
    /// Ordered user-facing presets for bidirectional Boost scaling (`Off -> 720p -> 1080p -> 2K -> 4K`).
    pub const ALL_TIERS: [Self; 5] = [
        Self::Source,
        Self::Hd720p,
        Self::Fhd1080p,
        Self::Qhd2K,
        Self::Uhd4K,
    ];

    pub fn as_upscale_target(self) -> Option<UpscaleTarget> {
        match self {
            Self::Hd720p => Some(UpscaleTarget::Hd720p),
            Self::Fhd1080p => Some(UpscaleTarget::Fhd1080p),
            Self::Qhd2K => Some(UpscaleTarget::Qhd2K),
            Self::Uhd4K => Some(UpscaleTarget::Uhd4K),
            Self::Source | Self::MatchDisplay => None,
        }
    }

    pub fn cache_tag(self) -> Option<&'static str> {
        self.as_upscale_target().map(UpscaleTarget::tag_label)
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Source => "upscale.target_off",
            Self::Hd720p => "upscale.target_720p",
            Self::Fhd1080p => "upscale.target_1080p",
            Self::Qhd2K => "upscale.target_2k",
            Self::Uhd4K => "upscale.target_4k",
            Self::MatchDisplay => "addons.res_match_display",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoostAddonRequirements {
    pub needs_ffmpeg: bool,
    pub needs_rife: bool,
    pub needs_realesrgan: bool,
}

/// Computes which external tools are required for a Boost job (`Downscale`-only requires only `ffmpeg`).
pub fn compute_boost_addon_requirements(
    fps_enabled: bool,
    scale_direction: Option<ScaleDirection>,
) -> BoostAddonRequirements {
    let needs_realesrgan = matches!(scale_direction, Some(ScaleDirection::Upscale));
    let needs_rife = fps_enabled;
    let needs_ffmpeg = needs_rife
        || matches!(
            scale_direction,
            Some(ScaleDirection::Upscale | ScaleDirection::Downscale)
        );
    BoostAddonRequirements {
        needs_ffmpeg,
        needs_rife,
        needs_realesrgan,
    }
}

/// Builds a collision-free output path inside `cache\boost\` with `[720p]`/`[1080p]`/`[2K]`/`[4K]` tags.
pub fn build_boost_cache_output_path(
    boost_root: &Path,
    source: &Path,
    output_res: BoostOutputResolution,
    scale_direction: ScaleDirection,
    target_fps: Option<u32>,
) -> PathBuf {
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "boosted".to_string());
    let tag = if scale_direction != ScaleDirection::Same {
        output_res.cache_tag()
    } else {
        None
    };
    let name = match (tag, target_fps) {
        (Some(t), Some(fps)) => format!("{stem} [{t}]_{fps}fps.mp4"),
        (Some(t), None) => format!("{stem} [{t}].mp4"),
        (None, Some(fps)) => format!("{stem}_{fps}fps.mp4"),
        (None, None) => format!("{stem}.mp4"),
    };
    boost_root.join(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoostSharpen {
    #[default]
    Off,
    Light,
    Medium,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoostPlan {
    pub source_fps: u32,
    pub target_fps: u32,
    pub ratio: f32,
    pub output_size: (u32, u32),
    pub scale_direction: ScaleDirection,
    pub esrgan_scale_factor: u32,
    pub rife_target_frames: u64,
    pub rife_supports_arbitrary_n: bool,
    pub rife_passes: u32,
    pub post_fps_filter: Option<u32>,
    pub model_name: String,
    pub use_uhd_flag: bool,
    pub warnings: Vec<String>,
}

/// Computes `(multiplier, rife_passes)` for non-`-n` models that execute one `2x` pass per call.
pub fn compute_rife_passes(rife_supports_n: bool, src_fps: u32, target_fps: u32) -> (u32, u32) {
    if rife_supports_n {
        return (1, 1);
    }
    let src = src_fps.max(1);
    let mut mult = 2u32;
    let mut passes = 1u32;
    while src.saturating_mul(mult) < target_fps && mult < 16 {
        mult *= 2;
        passes += 1;
    }
    (mult, passes)
}

/// Computes safe ffmpeg `-framerate` matching actual output frame count so duration never drifts.
pub fn compute_safe_encode_fps(
    actual_out_frames: u64,
    duration_secs: f64,
    fallback_fps: u32,
) -> u32 {
    if actual_out_frames > 0 && duration_secs.is_finite() && duration_secs > 0.0 {
        return ((actual_out_frames as f64) / duration_secs)
            .round()
            .clamp(1.0, 480.0) as u32;
    }
    fallback_fps.max(1)
}

/// Picks the best bundled RIFE model and reports whether it supports arbitrary `-n` timestamps.
pub fn select_best_rife_model(available_models: &[String]) -> (String, bool) {
    let v4_prefs = ["rife-v4.6", "rife-v4"];
    for wanted in v4_prefs {
        if let Some(found) = available_models
            .iter()
            .find(|m| m.eq_ignore_ascii_case(wanted))
        {
            return (found.clone(), true);
        }
    }
    if let Some(any_v4) = available_models
        .iter()
        .find(|m| m.to_ascii_lowercase().starts_with("rife-v4"))
    {
        return (any_v4.clone(), true);
    }
    let fallback_prefs = ["rife-v3.1", "rife-v3.0", "rife-v2.4", "rife-v2.3"];
    for wanted in fallback_prefs {
        if let Some(found) = available_models
            .iter()
            .find(|m| m.eq_ignore_ascii_case(wanted))
        {
            return (found.clone(), false);
        }
    }
    ("rife-v2.3".to_string(), false)
}

fn clamp_even_fit(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let sw = src_w.max(2) as f64;
    let sh = src_h.max(2) as f64;
    let mw = max_w.max(2) as f64;
    let mh = max_h.max(2) as f64;
    let scale = (mw / sw).min(mh / sh).min(1.0);
    let w = ((sw * scale).round() as u32).max(2) & !1;
    let h = ((sh * scale).round() as u32).max(2) & !1;
    (w.max(2), h.max(2))
}

fn resolve_boost_output_size(
    src_w: u32,
    src_h: u32,
    output_res: BoostOutputResolution,
    display_size: (u32, u32),
) -> Result<((u32, u32), ScaleDirection, u32), String> {
    if let Some(target) = output_res.as_upscale_target() {
        let dims = plan_scale_dimensions(src_w, src_h, target)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no target resolution selected".to_string())?;
        return Ok(((dims.width, dims.height), dims.direction, dims.scale_factor));
    }
    match output_res {
        BoostOutputResolution::MatchDisplay => {
            let size = clamp_even_fit(src_w, src_h, display_size.0, display_size.1);
            let dir = classify_scale_direction(src_w, src_h, size.0, size.1);
            Ok((size, dir, 1))
        }
        _ => Ok((
            (src_w.max(2) & !1, src_h.max(2) & !1),
            ScaleDirection::Same,
            1,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
/// Computes a safe Boost FPS + bidirectional resolution plan (`Same` / `Upscale` / `Downscale`).
pub fn compute_boost_plan(
    src_w: u32,
    src_h: u32,
    src_fps: u32,
    duration_secs: u64,
    target_mode: TargetFpsMode,
    output_res: BoostOutputResolution,
    display_size: (u32, u32),
    rife_supports_n: bool,
    model_name: &str,
    is_igpu: bool,
    vram_mb: Option<u64>,
) -> Result<BoostPlan, String> {
    let src = src_fps.max(1);
    let fps_enabled = target_mode.is_enabled();
    let target_fps = target_mode.resolve_target_fps(src)?;
    let ratio = target_fps as f32 / src as f32;
    let (output_size, scale_direction, esrgan_scale_factor) =
        resolve_boost_output_size(src_w, src_h, output_res, display_size)?;
    if !fps_enabled && scale_direction == ScaleDirection::Same {
        return Err("Select a target FPS or a different resolution.".to_string());
    }

    let src_frames = duration_secs.max(1).saturating_mul(u64::from(src));
    let (rife_target_frames, rife_passes, post_fps_filter) = if !fps_enabled {
        let frames = if scale_direction == ScaleDirection::Upscale {
            src_frames
        } else {
            0
        };
        (frames, 0, None)
    } else if rife_supports_n {
        let frames = ((src_frames as f64) * (f64::from(target_fps) / f64::from(src)))
            .round()
            .max(1.0) as u64;
        (frames, 1, None)
    } else {
        let (mult, passes) = compute_rife_passes(false, src, target_fps);
        let interp_fps = src.saturating_mul(mult);
        let frames = src_frames.saturating_mul(u64::from(mult));
        let filter = (interp_fps != target_fps).then_some(target_fps);
        (frames, passes, filter)
    };

    let mut warnings = Vec::new();
    if fps_enabled && ratio > 4.0 {
        warnings.push(format!(
            "Ratio {ratio:.1}x exceeds 4x and may cause motion artifacts."
        ));
    }
    let is_4k = output_size.0 >= 3840 && output_size.1 >= 2160;
    if fps_enabled
        && is_4k
        && target_fps > 120
        && (is_igpu || vram_mb.is_some_and(|mb| mb < MIN_4K_240_VRAM_MB))
    {
        warnings.push("4K >120fps requires a discrete GPU with at least 2 GB VRAM.".to_string());
    }

    Ok(BoostPlan {
        source_fps: src,
        target_fps,
        ratio,
        output_size,
        scale_direction,
        esrgan_scale_factor,
        rife_target_frames,
        rife_supports_arbitrary_n: rife_supports_n,
        rife_passes,
        post_fps_filter,
        model_name: model_name.to_string(),
        use_uhd_flag: output_size.0 >= 3840 || output_size.1 >= 2160,
        warnings,
    })
}

/// Estimates temporary disk space required for a computed `BoostPlan`.
pub fn estimate_boost_plan_disk_bytes(plan: &BoostPlan) -> u64 {
    if plan.rife_passes == 0 && plan.scale_direction == ScaleDirection::Downscale {
        return 32 * 1024 * 1024;
    }
    let approx_frame_bytes = (u64::from(plan.output_size.0) * u64::from(plan.output_size.1)) / 4;
    plan.rife_target_frames
        .saturating_mul(approx_frame_bytes.max(16 * 1024))
        .saturating_add(64 * 1024 * 1024)
}

/// Returns the safe FFmpeg sharpen filter string (`cas` preferred, `unsharp` fallback).
pub fn build_sharpen_filter(sharpen: BoostSharpen, has_cas: bool) -> Option<&'static str> {
    match sharpen {
        BoostSharpen::Off => None,
        BoostSharpen::Light => Some(if has_cas {
            "cas=strength=0.3"
        } else {
            "unsharp=5:5:0.45:5:5:0.0"
        }),
        BoostSharpen::Medium => Some(if has_cas {
            "cas=strength=0.55"
        } else {
            "unsharp=5:5:0.8:5:5:0.0"
        }),
    }
}

/// Builds safe argv for `rife-ncnn-vulkan` from a `BoostPlan` (uses `-n` and `-u` for 4K).
pub fn build_rife_plan_args(
    input_dir: &Path,
    output_dir: &Path,
    model_dir: &Path,
    plan: &BoostPlan,
) -> Vec<String> {
    let mut args = vec![
        "-i".to_string(),
        input_dir.to_string_lossy().into_owned(),
        "-o".to_string(),
        output_dir.to_string_lossy().into_owned(),
        "-m".to_string(),
        model_dir.to_string_lossy().into_owned(),
    ];
    if plan.rife_supports_arbitrary_n {
        args.push("-n".to_string());
        args.push(plan.rife_target_frames.to_string());
    }
    if plan.use_uhd_flag {
        args.push("-u".to_string());
    }
    args
}

/// Builds safe argv for extracting video frames as PNG with configurable scale filter (`lanczos` for downscale).
pub fn build_ffmpeg_extract_args_with_filter(
    source: &Path,
    output_pattern: &Path,
    output_size: (u32, u32),
    scale_flags: &str,
) -> Vec<String> {
    let w = output_size.0.max(2) & !1;
    let h = output_size.1.max(2) & !1;
    vec![
        "-nostdin".to_string(),
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-i".to_string(),
        source.to_string_lossy().into_owned(),
        "-vf".to_string(),
        format!("scale={w}:{h}:flags={scale_flags}"),
        "-an".to_string(),
        "-sn".to_string(),
        "-dn".to_string(),
        "-compression_level".to_string(),
        "1".to_string(),
        output_pattern.to_string_lossy().into_owned(),
    ]
}

/// Builds safe argv for extracting video frames as PNG with `-nostdin -y` and `-progress pipe:1`.
pub fn build_ffmpeg_extract_args(
    source: &Path,
    output_pattern: &Path,
    output_size: (u32, u32),
) -> Vec<String> {
    build_ffmpeg_extract_args_with_filter(source, output_pattern, output_size, "fast_bilinear")
}

/// Manual non-destructive H.264 optimization presets (avoids HEVC on Win10 without extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptimizePreset {
    MatchDisplay30,
    #[default]
    MatchDisplay60,
    Uhd4k30,
}

impl OptimizePreset {
    pub const ALL: [Self; 3] = [Self::MatchDisplay30, Self::MatchDisplay60, Self::Uhd4k30];

    pub fn tag(self) -> &'static str {
        match self {
            Self::MatchDisplay30 => "opt_display30",
            Self::MatchDisplay60 => "opt_display60",
            Self::Uhd4k30 => "opt_4k30",
        }
    }

    pub fn target_fps(self) -> u32 {
        match self {
            Self::MatchDisplay30 | Self::Uhd4k30 => 30,
            Self::MatchDisplay60 => 60,
        }
    }

    pub fn max_bounds(self, display_size: (u32, u32)) -> (u32, u32) {
        let dw = display_size.0.max(2) & !1;
        let dh = display_size.1.max(2) & !1;
        match self {
            Self::MatchDisplay30 | Self::MatchDisplay60 => (dw, dh),
            Self::Uhd4k30 => (3840, 2160),
        }
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::MatchDisplay30 => "library.optimize_preset_display_30",
            Self::MatchDisplay60 => "library.optimize_preset_display_60",
            Self::Uhd4k30 => "library.optimize_preset_4k_30",
        }
    }
}

/// Builds a non-destructive output `.mp4` path inside `output_dir`, never matching `source`.
pub fn build_optimize_output_path(
    source: &Path,
    output_dir: &Path,
    preset: OptimizePreset,
) -> PathBuf {
    let raw_stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let stem: String = raw_stem
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .map(|c| if c == '%' { '_' } else { c })
        .take(100)
        .collect();
    let clean = if stem.trim().is_empty() {
        "wallpaper"
    } else {
        stem.trim()
    };
    let candidate = output_dir.join(format!("{clean}_{}.mp4", preset.tag()));
    if candidate
        .to_string_lossy()
        .eq_ignore_ascii_case(&source.to_string_lossy())
    {
        output_dir.join(format!("{clean}_{}_copy.mp4", preset.tag()))
    } else {
        candidate
    }
}

/// Builds safe argv for transcoding a non-destructive H.264 `yuv420p` copy via `Command::args`.
///
/// Refuses to overwrite `source` and never emits HEVC (Windows 10 lacks default HEVC decoder).
pub fn build_optimize_video_args(
    source: &Path,
    output: &Path,
    preset: OptimizePreset,
    display_size: (u32, u32),
) -> Result<Vec<String>, String> {
    if source.as_os_str().is_empty() || output.as_os_str().is_empty() {
        return Err("source and output paths must not be empty".to_string());
    }
    let src_norm = source.to_string_lossy().to_ascii_lowercase();
    let out_norm = output.to_string_lossy().to_ascii_lowercase();
    if src_norm == out_norm {
        return Err("refusing to overwrite source video file".to_string());
    }
    let (max_w, max_h) = preset.max_bounds(display_size);
    let vf = format!(
        "scale=w=min(iw\\,{max_w}):h=min(ih\\,{max_h}):force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos"
    );
    Ok(vec![
        "-nostdin".to_string(),
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-i".to_string(),
        source.to_string_lossy().into_owned(),
        "-vf".to_string(),
        vf,
        "-r".to_string(),
        preset.target_fps().to_string(),
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "medium".to_string(),
        "-crf".to_string(),
        "22".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-an".to_string(),
        "-sn".to_string(),
        "-dn".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        output.to_string_lossy().into_owned(),
    ])
}

/// Pipeline stages of an offline Boost FPS / bidirectional scale pre-render job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostStage {
    Extract,
    Upscale,
    Downscale,
    Interpolate,
    Encode,
}

impl BoostStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extract => "extract",
            Self::Upscale => "upscale",
            Self::Downscale => "downscale",
            Self::Interpolate => "interpolate",
            Self::Encode => "encode",
        }
    }
}

/// Maps a stage-local fraction (`0.0..=1.0`) onto the combined job progress (`0.0..=1.0`).
///
/// Weights reflect wall-clock cost: extract 20%, RIFE interpolate 60%, encode 20%.
pub fn boost_overall_progress(stage: BoostStage, stage_fraction: f32) -> f32 {
    let f = if stage_fraction.is_finite() {
        stage_fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    match stage {
        BoostStage::Extract => f * 0.20,
        BoostStage::Upscale => 0.20 + f * 0.30,
        BoostStage::Downscale => f,
        BoostStage::Interpolate => 0.20 + f * 0.60,
        BoostStage::Encode => 0.80 + f * 0.20,
    }
}

/// Computes stage fraction (`0.0..=1.0`) from completed item count vs expected total.
pub fn stage_fraction_by_count(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done as f32 / total as f32).clamp(0.0, 1.0)
}

/// Parsed snapshot from `ffmpeg -progress pipe:1` key-value lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FfmpegProgressState {
    pub frame: Option<u64>,
    pub out_time_us: Option<u64>,
    pub finished: bool,
}

impl FfmpegProgressState {
    /// Updates state from one line emitted by `ffmpeg -progress pipe:1`.
    pub fn apply_line(&mut self, line: &str) {
        let Some((key, value)) = line.trim().split_once('=') else {
            return;
        };
        let v = value.trim();
        match key.trim() {
            "frame" => {
                if let Ok(n) = v.parse::<u64>() {
                    self.frame = Some(n);
                }
            }
            "out_time_us" | "out_time_ms" => {
                if let Ok(us) = v.parse::<u64>() {
                    self.out_time_us = Some(us);
                }
            }
            "progress" if v == "end" => {
                self.finished = true;
            }
            _ => {}
        }
    }

    /// Computes normalized stage progress (`0.0..=1.0`) from frame or timestamp ratio.
    pub fn fraction(self, expected_frames: u64, expected_duration_secs: f64) -> f32 {
        if self.finished {
            return 1.0;
        }
        if expected_frames > 0 {
            if let Some(frame) = self.frame {
                return stage_fraction_by_count(frame, expected_frames);
            }
        }
        if expected_duration_secs.is_finite() && expected_duration_secs > 0.0 {
            if let Some(us) = self.out_time_us {
                let total_us = expected_duration_secs * 1_000_000.0;
                return (us as f64 / total_us).clamp(0.0, 1.0) as f32;
            }
        }
        0.0
    }
}

/// Parses `Duration: HH:MM:SS.xx` from `ffmpeg -i` stderr into seconds.
pub fn parse_ffmpeg_duration_secs(stderr: &str) -> Option<f64> {
    for line in stderr.lines() {
        let Some(pos) = line.find("Duration:") else {
            continue;
        };
        let rest = line[pos + "Duration:".len()..].trim();
        let token = rest.split(',').next()?.trim();
        let mut parts = token.split(':');
        let hours: f64 = parts.next()?.parse().ok()?;
        let mins: f64 = parts.next()?.parse().ok()?;
        let secs: f64 = parts.next()?.parse().ok()?;
        let total = hours * 3600.0 + mins * 60.0 + secs;
        if total.is_finite() && total > 0.0 {
            return Some(total);
        }
    }
    None
}

/// Builds safe argv for final FFmpeg encoding with optional `fps` resampling and sharpen filter.
pub fn build_ffmpeg_encode_args_with_filters(
    frames_pattern: &Path,
    output_file: &Path,
    fps: u32,
    encoder: &str,
    sharpen: BoostSharpen,
    has_cas: bool,
    target_fps_filter: Option<u32>,
) -> Vec<String> {
    let mut args = vec![
        "-nostdin".to_string(),
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-framerate".to_string(),
        fps.max(1).to_string(),
        "-start_number".to_string(),
        "1".to_string(),
        "-i".to_string(),
        frames_pattern.to_string_lossy().into_owned(),
    ];
    let mut filters = Vec::new();
    if let Some(target_fps) = target_fps_filter {
        filters.push(format!("fps={}", target_fps.max(1)));
    }
    if let Some(sharpen_expr) = build_sharpen_filter(sharpen, has_cas) {
        filters.push(sharpen_expr.to_string());
    }
    if !filters.is_empty() {
        args.push("-vf".to_string());
        args.push(filters.join(","));
    }
    args.push("-c:v".to_string());
    args.push(encoder.to_string());
    match encoder {
        "hevc_nvenc" => {
            args.extend([
                "-preset".to_string(),
                "p4".to_string(),
                "-g".to_string(),
                fps.max(1).to_string(),
            ]);
        }
        "libx264" => {
            args.extend([
                "-preset".to_string(),
                "fast".to_string(),
                "-crf".to_string(),
                "20".to_string(),
                "-g".to_string(),
                fps.max(1).to_string(),
            ]);
        }
        _ => {}
    }
    args.push("-pix_fmt".to_string());
    args.push("yuv420p".to_string());
    args.push("-movflags".to_string());
    args.push("+faststart".to_string());
    args.push(output_file.to_string_lossy().into_owned());
    args
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoostGuardStatus {
    Allowed,
    Blocked { reason: String },
}

/// Blocks `4K 240fps` pre-rendering on iGPUs or adapters with under 2 GiB VRAM.
pub fn check_boost_hardware_guard(
    width: u32,
    height: u32,
    source_fps: u32,
    factor: BoostFactor,
    is_igpu: bool,
    vram_mb: Option<u64>,
) -> BoostGuardStatus {
    let target_fps = source_fps.saturating_mul(factor.multiplier());
    let is_4k_or_higher = width >= 3840 && height >= 2160;
    if is_4k_or_higher && target_fps >= 240 {
        if is_igpu {
            return BoostGuardStatus::Blocked {
                reason: "4K 240fps boost is blocked on integrated GPUs".to_string(),
            };
        }
        if vram_mb.is_some_and(|mb| mb < MIN_4K_240_VRAM_MB) {
            return BoostGuardStatus::Blocked {
                reason: "4K 240fps boost requires at least 2048 MB VRAM".to_string(),
            };
        }
    }
    BoostGuardStatus::Allowed
}

/// Estimates temporary disk space required for intermediate frames and output video.
pub fn estimate_boost_disk_bytes(
    width: u32,
    height: u32,
    duration_secs: u64,
    source_fps: u32,
    factor: BoostFactor,
) -> u64 {
    let total_frames = duration_secs
        .saturating_mul(u64::from(source_fps.max(1)))
        .saturating_mul(u64::from(factor.multiplier()));
    // Conservative compressed frame estimate (~1 byte per 4 pixels) plus safety headroom.
    let approx_frame_bytes = (u64::from(width.max(1)) * u64::from(height.max(1))) / 4;
    total_frames
        .saturating_mul(approx_frame_bytes.max(16 * 1024))
        .saturating_add(64 * 1024 * 1024)
}

pub fn check_free_disk_space(available_bytes: u64, required_bytes: u64) -> Result<(), u64> {
    if available_bytes >= required_bytes {
        Ok(())
    } else {
        Err(required_bytes.saturating_sub(available_bytes))
    }
}

/// Builds safe argv list for `rife-ncnn-vulkan` with scene detection enabled (no shell string).
pub fn build_rife_args(
    input_dir: &Path,
    output_dir: &Path,
    model_dir: &Path,
    frame_count: u64,
    factor: BoostFactor,
) -> Vec<String> {
    let target_frames = frame_count.saturating_mul(u64::from(factor.multiplier()));
    vec![
        "-i".to_string(),
        input_dir.to_string_lossy().into_owned(),
        "-o".to_string(),
        output_dir.to_string_lossy().into_owned(),
        "-m".to_string(),
        model_dir.to_string_lossy().into_owned(),
        "-n".to_string(),
        target_frames.to_string(),
        "-x".to_string(), // Scene-change protection / TTA-compatible flag placeholder
    ]
}

/// Builds safe argv list for FFmpeg encoding using a codec from `VIDEO_ENCODER_FALLBACK_CHAIN`.
pub fn build_ffmpeg_encode_args(
    frames_pattern: &Path,
    output_file: &Path,
    fps: u32,
    encoder: &str,
) -> Vec<String> {
    vec![
        "-y".to_string(),
        "-framerate".to_string(),
        fps.max(1).to_string(),
        "-i".to_string(),
        frames_pattern.to_string_lossy().into_owned(),
        "-c:v".to_string(),
        encoder.to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        output_file.to_string_lossy().into_owned(),
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoostJobState {
    Idle,
    Running { progress: f32, stage: String },
    Cancelled,
    Completed { output_path: PathBuf },
    Failed { reason: String },
}

#[derive(Debug, Clone)]
pub struct BoostJob {
    pub state: BoostJobState,
    cancelled: bool,
}

impl Default for BoostJob {
    fn default() -> Self {
        Self {
            state: BoostJobState::Idle,
            cancelled: false,
        }
    }
}

impl BoostJob {
    pub fn start(&mut self, stage: &str) {
        self.cancelled = false;
        self.state = BoostJobState::Running {
            progress: 0.0,
            stage: stage.to_string(),
        };
    }

    pub fn update_progress(&mut self, progress: f32, stage: &str) {
        if self.cancelled {
            return;
        }
        let clamped = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.state = BoostJobState::Running {
            progress: clamped,
            stage: stage.to_string(),
        };
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.state = BoostJobState::Cancelled;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn complete(&mut self, output_path: PathBuf) {
        if !self.cancelled {
            self.state = BoostJobState::Completed { output_path };
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LruCleanupReport {
    pub deleted_files: usize,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
}

/// Removes oldest unprotected files inside `cache_dir` until total size is `<= max_bytes`.
pub fn cleanup_lru_cache(
    cache_dir: &Path,
    max_bytes: u64,
    protected_files: &[PathBuf],
) -> Result<LruCleanupReport, VelaError> {
    if !cache_dir.exists() {
        return Ok(LruCleanupReport {
            deleted_files: 0,
            freed_bytes: 0,
            remaining_bytes: 0,
        });
    }

    let root = fs::canonicalize(cache_dir).map_err(|source| VelaError::Io {
        path: cache_dir.to_path_buf(),
        source,
    })?;
    let protected: HashSet<PathBuf> = protected_files
        .iter()
        .filter_map(|p| fs::canonicalize(p).ok())
        .collect();

    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    for dir_entry in fs::read_dir(&root).map_err(|source| VelaError::Io {
        path: root.clone(),
        source,
    })? {
        let dir_entry = dir_entry.map_err(|source| VelaError::Io {
            path: root.clone(),
            source,
        })?;
        let raw_path = dir_entry.path();
        let Ok(canonical) = fs::canonicalize(&raw_path) else {
            continue;
        };
        if !canonical.starts_with(&root) || !canonical.is_file() {
            continue;
        }
        let Ok(meta) = fs::metadata(&canonical) else {
            continue;
        };
        let size = meta.len();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        let is_protected = protected.contains(&canonical);
        entries.push((canonical, size, modified, is_protected));
    }

    entries.sort_by_key(|(_, _, modified, _)| *modified);

    let mut deleted_files = 0usize;
    let mut freed_bytes = 0u64;
    let mut remaining_bytes = total_bytes;

    for (path, size, _, is_protected) in entries {
        if remaining_bytes <= max_bytes {
            break;
        }
        if is_protected {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            deleted_files += 1;
            freed_bytes = freed_bytes.saturating_add(size);
            remaining_bytes = remaining_bytes.saturating_sub(size);
        }
    }

    Ok(LruCleanupReport {
        deleted_files,
        freed_bytes,
        remaining_bytes,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn enforces_4k_240_guard_and_disk_check() {
        assert!(matches!(
            check_boost_hardware_guard(3840, 2160, 60, BoostFactor::X4, true, Some(8192)),
            BoostGuardStatus::Blocked { .. }
        ));
        assert!(matches!(
            check_boost_hardware_guard(3840, 2160, 60, BoostFactor::X4, false, Some(1024)),
            BoostGuardStatus::Blocked { .. }
        ));
        assert_eq!(
            check_boost_hardware_guard(3840, 2160, 60, BoostFactor::X4, false, Some(8192)),
            BoostGuardStatus::Allowed
        );

        let needed = estimate_boost_disk_bytes(1920, 1080, 10, 60, BoostFactor::X2);
        assert!(check_free_disk_space(needed, needed).is_ok());
        assert_eq!(check_free_disk_space(needed - 10, needed), Err(10));
    }

    #[test]
    fn builds_safe_args_and_handles_job_cancel() {
        let rife_args = build_rife_args(
            Path::new("in dir"),
            Path::new("out dir"),
            Path::new("models/rife"),
            100,
            BoostFactor::X2,
        );
        assert!(rife_args.contains(&"200".to_string()));
        assert!(rife_args.contains(&"-x".to_string()));
        assert_eq!(VIDEO_ENCODER_FALLBACK_CHAIN[0], "hevc_nvenc");
        assert_eq!(VIDEO_ENCODER_FALLBACK_CHAIN[3], "libx264");

        let ff_args = build_ffmpeg_encode_args(
            Path::new("out/%08d.png"),
            Path::new("clip.mp4"),
            120,
            "hevc_nvenc",
        );
        assert!(ff_args.contains(&"hevc_nvenc".to_string()));

        let mut job = BoostJob::default();
        job.start("extract");
        job.update_progress(0.4, "rife");
        job.cancel();
        assert!(job.is_cancelled());
        assert_eq!(job.state, BoostJobState::Cancelled);
        job.complete(PathBuf::from("clip.mp4"));
        assert_eq!(job.state, BoostJobState::Cancelled);
    }

    #[test]
    fn lru_cleanup_deletes_oldest_and_keeps_protected_files() {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("vela_lru_test_{}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let p_old = dir.join("old.bin");
        let p_mid = dir.join("mid.bin");
        let p_new = dir.join("new.bin");

        fs::write(&p_old, vec![1u8; 100]).unwrap();
        thread::sleep(Duration::from_millis(25));
        fs::write(&p_mid, vec![2u8; 100]).unwrap();
        thread::sleep(Duration::from_millis(25));
        fs::write(&p_new, vec![3u8; 100]).unwrap();

        // Protect the oldest file; cleanup must delete `mid.bin` instead to hit <= 200 bytes.
        let report = cleanup_lru_cache(&dir, 200, std::slice::from_ref(&p_old)).unwrap();
        assert_eq!(report.deleted_files, 1);
        assert_eq!(report.remaining_bytes, 200);
        assert!(p_old.exists());
        assert!(!p_mid.exists());
        assert!(p_new.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn computes_custom_boost_plans_and_rejects_invalid_targets() {
        // 25 -> 50 (2x) with arbitrary -n (RIFE v4.6)
        let p50 = compute_boost_plan(
            1920,
            1080,
            25,
            10,
            TargetFpsMode::X2,
            BoostOutputResolution::MatchDisplay,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .unwrap();
        assert_eq!(p50.target_fps, 50);
        assert_eq!(p50.rife_target_frames, 500);
        assert_eq!(p50.post_fps_filter, None);

        // 25 -> 60 (2.4x) with -n
        let p60_n = compute_boost_plan(
            3840,
            2160,
            25,
            10,
            TargetFpsMode::Custom(60),
            BoostOutputResolution::MatchDisplay,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .unwrap();
        assert_eq!(p60_n.output_size, (1920, 1080));
        assert_eq!(p60_n.rife_target_frames, 600);
        assert!(!p60_n.use_uhd_flag);
        assert_eq!(p60_n.post_fps_filter, None);

        // 25 -> 60 fallback on model without -n -> x4 (100fps) then fps=60
        let p60_fb = compute_boost_plan(
            3840,
            2160,
            25,
            10,
            TargetFpsMode::Fps60,
            BoostOutputResolution::Source,
            (1920, 1080),
            false,
            "rife-v2.3",
            true,
            Some(1024),
        )
        .unwrap();
        assert_eq!(p60_fb.output_size, (3840, 2160));
        assert_eq!(p60_fb.rife_target_frames, 1000);
        assert_eq!(p60_fb.post_fps_filter, Some(60));
        assert!(p60_fb.use_uhd_flag);

        // Match display 1080p estimate is far smaller than Source 4K estimate.
        assert!(estimate_boost_plan_disk_bytes(&p60_n) < estimate_boost_plan_disk_bytes(&p60_fb));

        // 25 -> 120 emits >4x artifact warning.
        let p120 = compute_boost_plan(
            1920,
            1080,
            25,
            10,
            TargetFpsMode::Fps120,
            BoostOutputResolution::MatchDisplay,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .unwrap();
        assert_eq!(p120.target_fps, 120);
        assert!(!p120.warnings.is_empty());

        // Reject target <= source or > 240.
        assert!(TargetFpsMode::Custom(25).resolve_target_fps(25).is_err());
        assert!(TargetFpsMode::Custom(15).resolve_target_fps(25).is_err());
        assert!(TargetFpsMode::Custom(300).resolve_target_fps(25).is_err());

        // Model picker prefers rife-v4.6 (arbitrary -n).
        let (model, supports_n) =
            select_best_rife_model(&["rife-v2.3".to_string(), "rife-v4.6".to_string()]);
        assert_eq!(model, "rife-v4.6");
        assert!(supports_n);
    }

    #[test]
    fn bidirectional_boost_scale_plans_tags_and_addon_requirements() {
        // Upscale only: 1280x720 -> 1080p requires ffmpeg + realesrgan, not RIFE.
        let up = compute_boost_plan(
            1280,
            720,
            30,
            10,
            TargetFpsMode::Off,
            BoostOutputResolution::Fhd1080p,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .unwrap();
        assert_eq!(up.output_size, (1920, 1080));
        assert_eq!(up.scale_direction, ScaleDirection::Upscale);
        assert_eq!(up.esrgan_scale_factor, 2);
        assert_eq!(up.rife_passes, 0);
        assert_eq!(
            compute_boost_addon_requirements(up.rife_passes > 0, Some(up.scale_direction)),
            BoostAddonRequirements {
                needs_ffmpeg: true,
                needs_rife: false,
                needs_realesrgan: true,
            }
        );

        // Downscale only: 3840x2160 -> 1080p requires ONLY ffmpeg.
        let down = compute_boost_plan(
            3840,
            2160,
            60,
            10,
            TargetFpsMode::Off,
            BoostOutputResolution::Fhd1080p,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .unwrap();
        assert_eq!(down.output_size, (1920, 1080));
        assert_eq!(down.scale_direction, ScaleDirection::Downscale);
        assert_eq!(down.esrgan_scale_factor, 1);
        assert_eq!(down.rife_passes, 0);
        assert_eq!(
            compute_boost_addon_requirements(down.rife_passes > 0, Some(down.scale_direction)),
            BoostAddonRequirements {
                needs_ffmpeg: true,
                needs_rife: false,
                needs_realesrgan: false,
            }
        );

        // Downscale + RIFE: requires ffmpeg + RIFE, NEVER realesrgan.
        let down_fps = compute_boost_plan(
            3840,
            2160,
            30,
            10,
            TargetFpsMode::Fps60,
            BoostOutputResolution::Hd720p,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .unwrap();
        assert_eq!(down_fps.output_size, (1280, 720));
        assert_eq!(down_fps.scale_direction, ScaleDirection::Downscale);
        assert_eq!(
            compute_boost_addon_requirements(
                down_fps.rife_passes > 0,
                Some(down_fps.scale_direction)
            ),
            BoostAddonRequirements {
                needs_ffmpeg: true,
                needs_rife: true,
                needs_realesrgan: false,
            }
        );

        // Same + FPS Off is rejected as no-op.
        assert!(compute_boost_plan(
            1920,
            1080,
            60,
            10,
            TargetFpsMode::Off,
            BoostOutputResolution::Fhd1080p,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            Some(8192),
        )
        .is_err());

        // Distinct cache tags inside cache\boost\.
        let root = Path::new("cache/boost");
        let src = Path::new("clip.mp4");
        let names: Vec<_> = [
            BoostOutputResolution::Hd720p,
            BoostOutputResolution::Fhd1080p,
            BoostOutputResolution::Qhd2K,
            BoostOutputResolution::Uhd4K,
        ]
        .iter()
        .map(|res| {
            build_boost_cache_output_path(root, src, *res, ScaleDirection::Downscale, None)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
        assert_eq!(
            names,
            vec![
                "clip [720p].mp4",
                "clip [1080p].mp4",
                "clip [2K].mp4",
                "clip [4K].mp4",
            ]
        );
        assert_eq!(
            build_boost_cache_output_path(
                root,
                src,
                BoostOutputResolution::Fhd1080p,
                ScaleDirection::Downscale,
                Some(60),
            )
            .file_name()
            .unwrap(),
            "clip [1080p]_60fps.mp4"
        );
        assert_eq!(
            build_boost_cache_output_path(
                root,
                src,
                BoostOutputResolution::Source,
                ScaleDirection::Same,
                Some(60),
            )
            .file_name()
            .unwrap(),
            "clip_60fps.mp4"
        );

        // Serde compatibility check.
        let parsed: BoostOutputResolution = serde_json::from_str("\"hd720p\"").unwrap();
        assert_eq!(parsed, BoostOutputResolution::Hd720p);
        let parsed_legacy: BoostOutputResolution =
            serde_json::from_str("\"match_display\"").unwrap();
        assert_eq!(parsed_legacy, BoostOutputResolution::MatchDisplay);
        assert_eq!(
            BoostOutputResolution::default(),
            BoostOutputResolution::MatchDisplay
        );
    }

    #[test]
    fn builds_safe_sharpen_and_fps_filter_encode_args() {
        assert_eq!(build_sharpen_filter(BoostSharpen::Off, true), None);
        assert_eq!(
            build_sharpen_filter(BoostSharpen::Light, true),
            Some("cas=strength=0.3")
        );
        assert_eq!(
            build_sharpen_filter(BoostSharpen::Medium, false),
            Some("unsharp=5:5:0.8:5:5:0.0")
        );

        let args = build_ffmpeg_encode_args_with_filters(
            Path::new("out/%08d.png"),
            Path::new("boosted.mp4"),
            100,
            "hevc_nvenc",
            BoostSharpen::Light,
            true,
            Some(60),
        );
        let vf_idx = args.iter().position(|a| a == "-vf").unwrap();
        assert_eq!(args[vf_idx + 1], "fps=60,cas=strength=0.3");
        assert!(args.contains(&"-nostdin".to_string()));
        assert!(args.contains(&"-y".to_string()));
        assert!(args.contains(&"-progress".to_string()));
    }

    #[test]
    fn builds_extract_args_and_tracks_ffmpeg_progress_and_stage_weights() {
        let extract = build_ffmpeg_extract_args(
            Path::new("C:/v/input.mp4"),
            Path::new("C:/c/frames/%08d.png"),
            (1921, 1081),
        );
        assert_eq!(extract[0], "-nostdin");
        assert_eq!(extract[1], "-y");
        assert!(extract.contains(&"-progress".to_string()));
        assert!(extract.contains(&"pipe:1".to_string()));
        assert!(extract.contains(&"scale=1920:1080:flags=fast_bilinear".to_string()));

        let mut p = FfmpegProgressState::default();
        p.apply_line("frame=150");
        p.apply_line("out_time_us=6000000");
        p.apply_line("progress=continue");
        assert!((p.fraction(300, 12.0) - 0.5).abs() < 1e-4);
        assert!((p.fraction(0, 12.0) - 0.5).abs() < 1e-4);
        p.apply_line("progress=end");
        assert_eq!(p.fraction(300, 12.0), 1.0);

        assert!((boost_overall_progress(BoostStage::Extract, 0.5) - 0.10).abs() < 1e-4);
        assert!((boost_overall_progress(BoostStage::Interpolate, 0.5) - 0.50).abs() < 1e-4);
        assert!((boost_overall_progress(BoostStage::Encode, 0.5) - 0.90).abs() < 1e-4);
        assert!((stage_fraction_by_count(30, 120) - 0.25).abs() < 1e-4);
        assert_eq!(stage_fraction_by_count(10, 0), 0.0);

        let stderr = "  Duration: 00:01:12.50, start: 0.000000, bitrate: 12000 kb/s";
        assert!((parse_ffmpeg_duration_secs(stderr).unwrap() - 72.5).abs() < 1e-4);
    }

    #[test]
    fn builds_optimize_video_args_safely_and_blocks_overwrite() {
        let vn_src = Path::new(r"C:\Users\Test\Hình nền [2026] & 100%\mùa thu 4K 'clip'.mp4");
        let out_dir = Path::new(r"C:\Users\Test\cache\optimized");
        for (preset, expected_fps, expected_bounds) in [
            (OptimizePreset::MatchDisplay30, "30", "1920"),
            (OptimizePreset::MatchDisplay60, "60", "1920"),
            (OptimizePreset::Uhd4k30, "30", "3840"),
        ] {
            let out_path = build_optimize_output_path(vn_src, out_dir, preset);
            assert_ne!(out_path, vn_src);
            let args = build_optimize_video_args(vn_src, &out_path, preset, (1920, 1080)).unwrap();
            assert_eq!(args[0], "-nostdin");
            assert_eq!(args[1], "-y");
            assert!(args.contains(&"libx264".to_string()));
            assert!(args.contains(&"yuv420p".to_string()));
            assert!(args.contains(&expected_fps.to_string()));
            assert!(args.iter().any(|a| a.contains(expected_bounds)));
            assert!(args.contains(&vn_src.to_string_lossy().into_owned()));
            assert!(args.contains(&"+faststart".to_string()));
            assert!(!args
                .iter()
                .any(|a| a.contains("hevc") || a.contains("x265")));
        }
        assert!(build_optimize_video_args(
            vn_src,
            vn_src,
            OptimizePreset::MatchDisplay30,
            (1920, 1080)
        )
        .is_err());
    }

    #[test]
    fn optimize_output_path_sanitizes_percent_and_caps_long_names() {
        let out_dir = Path::new(r"C:\Users\Test\cache\optimized");
        let pct_src = Path::new(r"C:\Users\Test\clip 100%_%04d & test.mp4");
        let pct_out = build_optimize_output_path(pct_src, out_dir, OptimizePreset::MatchDisplay30);
        let pct_name = pct_out.file_name().unwrap().to_string_lossy();
        assert!(!pct_name.contains('%'), "unexpected % in {pct_name}");
        assert!(pct_name.ends_with(&format!("_{}.mp4", OptimizePreset::MatchDisplay30.tag())));

        let long_stem = "a".repeat(160);
        let long_src = PathBuf::from(format!(r"C:\Users\Test\{long_stem}.mp4"));
        let long_out =
            build_optimize_output_path(&long_src, out_dir, OptimizePreset::MatchDisplay60);
        let long_name = long_out.file_name().unwrap().to_string_lossy();
        let expected_suffix = format!("_{}.mp4", OptimizePreset::MatchDisplay60.tag());
        assert_eq!(long_name.chars().count(), 100 + expected_suffix.len());
    }
}
