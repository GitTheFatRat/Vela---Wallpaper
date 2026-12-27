use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::VelaError;
use crate::library::validate_media_file_header_for_ext;
use crate::package::PackageKind;

pub const MAX_UPSCALE_FRAMES: u64 = 3600;
pub const MAX_UPSCALE_DURATION_SECS: f64 = 120.0;
pub const HD_720P_BOX: (u32, u32) = (1280, 720);
pub const FHD_1080P_BOX: (u32, u32) = (1920, 1080);
pub const QHD_2K_BOX: (u32, u32) = (2560, 1440);
pub const UHD_4K_BOX: (u32, u32) = (3840, 2160);
pub const UPSCALE_TEMP_PREFIX: &str = "upscale_";
pub const SAME_RESOLUTION_TOLERANCE_PX: u32 = 2;

static UPSCALE_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpscaleTarget {
    #[default]
    Off,
    Hd720p,
    Fhd1080p,
    Qhd2K,
    Uhd4K,
}

impl UpscaleTarget {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::Hd720p,
        Self::Fhd1080p,
        Self::Qhd2K,
        Self::Uhd4K,
    ];

    pub fn max_box(self) -> Option<(u32, u32)> {
        match self {
            Self::Off => None,
            Self::Hd720p => Some(HD_720P_BOX),
            Self::Fhd1080p => Some(FHD_1080P_BOX),
            Self::Qhd2K => Some(QHD_2K_BOX),
            Self::Uhd4K => Some(UHD_4K_BOX),
        }
    }

    pub fn tag_label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Hd720p => "720p",
            Self::Fhd1080p => "1080p",
            Self::Qhd2K => "2K",
            Self::Uhd4K => "4K",
        }
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Off => "upscale.target_off",
            Self::Hd720p => "upscale.target_720p",
            Self::Fhd1080p => "upscale.target_1080p",
            Self::Qhd2K => "upscale.target_2k",
            Self::Uhd4K => "upscale.target_4k",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleDirection {
    Same,
    Upscale,
    Downscale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpscaleModel {
    #[default]
    Anime2D,
    Photo3D,
}

impl UpscaleModel {
    pub const ALL: [Self; 2] = [Self::Anime2D, Self::Photo3D];

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Anime2D => "upscale.model_anime",
            Self::Photo3D => "upscale.model_photo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpscaleDimensions {
    pub width: u32,
    pub height: u32,
    pub scale_factor: u32,
    pub direction: ScaleDirection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpscaleProbe {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration_secs: f64,
    pub estimated_frames: u64,
    pub has_audio: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpscaleProgress {
    Extracting,
    Upscaling { done_frames: u64, total_frames: u64 },
    Downscaling,
    Encoding,
    Completed(PathBuf),
}

/// Classifies whether resizing from `src` to fitted `dst` is `Same`, `Upscale`, or `Downscale`.
pub fn classify_scale_direction(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> ScaleDirection {
    if dst_w.abs_diff(src_w) <= SAME_RESOLUTION_TOLERANCE_PX
        && dst_h.abs_diff(src_h) <= SAME_RESOLUTION_TOLERANCE_PX
    {
        ScaleDirection::Same
    } else if dst_w > src_w || dst_h > src_h {
        ScaleDirection::Upscale
    } else {
        ScaleDirection::Downscale
    }
}

/// Fits `(src_w, src_h)` into `max_box` (swapped for portrait) while preserving aspect ratio and even dims.
pub fn fit_dimensions_in_box(
    src_w: u32,
    src_h: u32,
    max_box: (u32, u32),
) -> Result<(u32, u32), VelaError> {
    if src_w == 0 || src_h == 0 || src_w > 16384 || src_h > 16384 {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("invalid source video dimensions: {src_w}x{src_h}"),
        });
    }
    let (max_w, max_h) = max_box;
    let (box_w, box_h) = if src_h > src_w {
        (max_h, max_w)
    } else {
        (max_w, max_h)
    };
    let ratio = (box_w as f64 / src_w as f64).min(box_h as f64 / src_h as f64);
    let raw_w = (src_w as f64 * ratio).round().max(2.0) as u32;
    let raw_h = (src_h as f64 * ratio).round().max(2.0) as u32;
    let width = (raw_w.min(box_w) & !1).max(2);
    let height = (raw_h.min(box_h) & !1).max(2);
    Ok((width, height))
}

/// Plans target dimensions, scale direction, and minimal Real-ESRGAN factor (`2`/`3`/`4`) for `target`.
/// Returns `Ok(None)` when `target` is `UpscaleTarget::Off`.
pub fn plan_scale_dimensions(
    src_w: u32,
    src_h: u32,
    target: UpscaleTarget,
) -> Result<Option<UpscaleDimensions>, VelaError> {
    let Some(max_box) = target.max_box() else {
        return Ok(None);
    };
    let (width, height) = fit_dimensions_in_box(src_w, src_h, max_box)?;
    let direction = classify_scale_direction(src_w, src_h, width, height);
    let scale_factor = if direction == ScaleDirection::Upscale {
        let needed = (width as f64 / src_w as f64).max(height as f64 / src_h as f64);
        if needed <= 2.05 {
            2
        } else if needed <= 3.05 {
            3
        } else {
            4
        }
    } else {
        1
    };
    Ok(Some(UpscaleDimensions {
        width,
        height,
        scale_factor,
        direction,
    }))
}

/// Computes aspect-preserving, even output dimensions for any non-`Off` target tier.
pub fn compute_upscale_dimensions(
    src_w: u32,
    src_h: u32,
    target: UpscaleTarget,
) -> Result<UpscaleDimensions, VelaError> {
    plan_scale_dimensions(src_w, src_h, target)?.ok_or_else(|| VelaError::InvalidPackageManifest {
        reason: "no target resolution selected".to_string(),
    })
}

/// Clamps `-s` passed to `realesrgan-ncnn-vulkan` to a scale supported by `model_name`.
pub fn effective_realesrgan_scale(model_name: &str, requested: u32) -> u32 {
    let lower = model_name.to_ascii_lowercase();
    if lower.ends_with("-x2") {
        2
    } else if lower.ends_with("-x3") {
        3
    } else if lower.ends_with("-x4")
        || lower.starts_with("realesrgan-x4plus")
        || lower == "realesr-general-x4v3"
    {
        4
    } else {
        requested.clamp(2, 4)
    }
}

/// Picks the best available Real-ESRGAN model stem in `models/` for `style` and `scale`.
pub fn select_upscale_model(
    style: UpscaleModel,
    available_models: &[String],
    scale: u32,
) -> Result<String, VelaError> {
    let candidates: &[&str] = match (style, scale) {
        (UpscaleModel::Anime2D, 2) => &[
            "realesr-animevideov3-x2",
            "realesr-animevideov3",
            "realesr-animevideov3-x3",
            "realesrgan-x4plus-anime",
            "realesr-animevideov3-x4",
        ],
        (UpscaleModel::Anime2D, 3) => &[
            "realesr-animevideov3-x3",
            "realesr-animevideov3",
            "realesr-animevideov3-x4",
            "realesrgan-x4plus-anime",
            "realesr-animevideov3-x2",
        ],
        (UpscaleModel::Anime2D, _) => &[
            "realesr-animevideov3-x4",
            "realesr-animevideov3",
            "realesrgan-x4plus-anime",
            "realesr-animevideov3-x3",
            "realesr-animevideov3-x2",
        ],
        (UpscaleModel::Photo3D, _) => &["realesrgan-x4plus", "realesr-general-x4v3"],
    };
    for candidate in candidates {
        if let Some(found) = available_models
            .iter()
            .find(|m| m.eq_ignore_ascii_case(candidate))
        {
            return Ok(found.clone());
        }
    }
    Err(VelaError::InvalidPackageManifest {
        reason: format!(
            "no compatible Real-ESRGAN model found for {:?} (expected one of: {})",
            style,
            candidates.join(", ")
        ),
    })
}

fn parse_fps_f64(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = if let Some((num_s, den_s)) = trimmed.split_once('/') {
        let num = num_s.trim().parse::<f64>().ok()?;
        let den = den_s.trim().parse::<f64>().ok()?;
        if !den.is_finite() || den <= 0.0 {
            return None;
        }
        num / den
    } else {
        trimmed.parse::<f64>().ok()?
    };
    (val.is_finite() && val > 0.0 && val <= 480.0).then_some(val)
}

fn parse_positive_f64(val: Option<&serde_json::Value>) -> Option<f64> {
    let v = val?;
    let parsed = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
    (parsed.is_finite() && parsed > 0.0).then_some(parsed)
}

fn parse_positive_u64(val: Option<&serde_json::Value>) -> Option<u64> {
    let v = val?;
    let parsed = v
        .as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))?;
    (parsed > 0).then_some(parsed)
}

/// Builds safe argv for probing video dimensions, FPS, duration, frame count, and audio.
pub fn build_upscale_probe_args(source: &Path) -> Vec<String> {
    vec![
        "-v".to_string(),
        "error".to_string(),
        "-print_format".to_string(),
        "json".to_string(),
        "-show_format".to_string(),
        "-show_streams".to_string(),
        source.to_string_lossy().into_owned(),
    ]
}

/// Parses `ffprobe` JSON output into an `UpscaleProbe`.
pub fn parse_upscale_probe_json(json_str: &str) -> Result<UpscaleProbe, VelaError> {
    let root: serde_json::Value =
        serde_json::from_str(json_str).map_err(|source| VelaError::IpcJson { source })?;
    let streams = root
        .get("streams")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "ffprobe JSON missing streams array".to_string(),
        })?;
    let video = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"))
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "source file contains no video stream".to_string(),
        })?;
    let has_audio = streams
        .iter()
        .any(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("audio"));
    let width = video
        .get("width")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    let height = video
        .get("height")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    let fps = video
        .get("r_frame_rate")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_fps_f64)
        .or_else(|| {
            video
                .get("avg_frame_rate")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_fps_f64)
        })
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "source video has invalid frame rate".to_string(),
        })?;
    let duration_secs = parse_positive_f64(video.get("duration"))
        .or_else(|| parse_positive_f64(root.get("format").and_then(|f| f.get("duration"))))
        .unwrap_or(0.0);
    let nb_frames = parse_positive_u64(video.get("nb_frames"));
    let estimated_frames =
        nb_frames.unwrap_or_else(|| (duration_secs * fps).ceil().max(0.0) as u64);
    let resolved_duration = if duration_secs > 0.0 {
        duration_secs
    } else {
        estimated_frames as f64 / fps
    };
    Ok(UpscaleProbe {
        width,
        height,
        fps,
        duration_secs: resolved_duration,
        estimated_frames,
        has_audio,
    })
}

/// Validates source probe bounds so intermediate PNG extraction cannot exhaust disk space.
pub fn validate_upscale_probe(probe: &UpscaleProbe) -> Result<(), VelaError> {
    if probe.width == 0 || probe.height == 0 || !probe.fps.is_finite() || probe.fps <= 0.0 {
        return Err(VelaError::InvalidPackageManifest {
            reason: "source video metadata is incomplete or invalid".to_string(),
        });
    }
    if probe.estimated_frames == 0 {
        return Err(VelaError::InvalidPackageManifest {
            reason: "source video frame count could not be determined".to_string(),
        });
    }
    if probe.estimated_frames > MAX_UPSCALE_FRAMES {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "video has {} frames, exceeding safe upscale limit ({MAX_UPSCALE_FRAMES})",
                probe.estimated_frames
            ),
        });
    }
    if !probe.duration_secs.is_finite() || probe.duration_secs > MAX_UPSCALE_DURATION_SECS {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "video duration {:.1}s exceeds safe upscale limit ({MAX_UPSCALE_DURATION_SECS:.0}s)",
                probe.duration_secs
            ),
        });
    }
    Ok(())
}

/// Builds a non-colliding sibling output path such as `<stem> [2K].mp4` or `<stem> [4K] (2).mp4`.
pub fn build_unique_upscale_output_path(source: &Path, target: UpscaleTarget) -> PathBuf {
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "video".to_string());
    let tag = target.tag_label();
    let first = parent.join(format!("{stem} [{tag}].mp4"));
    if !first.exists() {
        return first;
    }
    for n in 2..=9999u32 {
        let candidate = parent.join(format!("{stem} [{tag}] ({n}).mp4"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem} [{tag}] ({}).mp4", std::process::id()))
}

/// Builds step 1 `ffmpeg.exe` argv to extract source video frames as PNG into `in_dir`.
pub fn build_upscale_extract_args(source: &Path, in_dir: &Path) -> Vec<String> {
    vec![
        "-nostdin".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-i".to_string(),
        source.to_string_lossy().into_owned(),
        "-vsync".to_string(),
        "0".to_string(),
        in_dir.join("frame_%08d.png").to_string_lossy().into_owned(),
    ]
}

/// Builds step 2 `realesrgan-ncnn-vulkan.exe` argv for batch PNG upscaling.
pub fn build_upscale_realesrgan_args(
    in_dir: &Path,
    out_dir: &Path,
    scale: u32,
    model: &str,
) -> Vec<String> {
    vec![
        "-i".to_string(),
        in_dir.to_string_lossy().into_owned(),
        "-o".to_string(),
        out_dir.to_string_lossy().into_owned(),
        "-s".to_string(),
        scale.to_string(),
        "-n".to_string(),
        model.to_string(),
        "-f".to_string(),
        "png".to_string(),
    ]
}

fn format_fps_arg(fps: f64) -> String {
    let raw = format!("{fps:.6}");
    raw.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Builds step 3 `ffmpeg.exe` argv to encode upscaled PNG frames into `<part_out>.mp4`.
pub fn build_upscale_encode_args(
    out_dir: &Path,
    source: &Path,
    fps: f64,
    dims: UpscaleDimensions,
    has_audio: bool,
    part_out: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-nostdin".to_string(),
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-framerate".to_string(),
        format_fps_arg(fps),
        "-i".to_string(),
        out_dir
            .join("frame_%08d.png")
            .to_string_lossy()
            .into_owned(),
    ];
    if has_audio {
        args.extend([
            "-i".to_string(),
            source.to_string_lossy().into_owned(),
            "-map".to_string(),
            "0:v:0".to_string(),
            "-map".to_string(),
            "1:a:0?".to_string(),
            "-c:a".to_string(),
            "aac".to_string(),
            "-b:a".to_string(),
            "192k".to_string(),
        ]);
    } else {
        args.push("-an".to_string());
    }
    args.extend([
        "-vf".to_string(),
        format!("scale={}:{}:flags=lanczos", dims.width, dims.height),
        "-c:v".to_string(),
        "libx264".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-crf".to_string(),
        "18".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        part_out.to_string_lossy().into_owned(),
    ]);
    args
}

/// Builds single-pass `ffmpeg.exe` argv for fast Lanczos downscaling without Real-ESRGAN.
pub fn build_downscale_ffmpeg_args(
    source: &Path,
    dims: UpscaleDimensions,
    has_audio: bool,
    part_out: &Path,
) -> Vec<String> {
    build_downscale_ffmpeg_args_with_options(source, dims, has_audio, None, false, part_out)
}

/// Builds single-pass `ffmpeg.exe` argv for Lanczos downscaling with optional progress and filter.
pub fn build_downscale_ffmpeg_args_with_options(
    source: &Path,
    dims: UpscaleDimensions,
    has_audio: bool,
    extra_filter: Option<&str>,
    emit_progress: bool,
    part_out: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-nostdin".to_string(),
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
    ];
    if emit_progress {
        args.extend(["-progress".to_string(), "pipe:1".to_string()]);
    }
    args.extend(["-i".to_string(), source.to_string_lossy().into_owned()]);
    if has_audio {
        args.extend([
            "-map".to_string(),
            "0:v:0".to_string(),
            "-map".to_string(),
            "0:a:0?".to_string(),
            "-c:a".to_string(),
            "aac".to_string(),
            "-b:a".to_string(),
            "192k".to_string(),
        ]);
    } else {
        args.push("-an".to_string());
    }
    let mut vf = format!("scale={}:{}:flags=lanczos", dims.width, dims.height);
    if let Some(extra) = extra_filter.filter(|s| !s.is_empty()) {
        vf.push(',');
        vf.push_str(extra);
    }
    args.extend([
        "-vf".to_string(),
        vf,
        "-c:v".to_string(),
        "libx264".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-crf".to_string(),
        "18".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        part_out.to_string_lossy().into_owned(),
    ]);
    args
}

/// Counts `.png` files currently present directly inside `dir`.
pub fn count_png_files(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry.path().is_file()
                && entry
                    .path()
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        })
        .count() as u64
}

/// Verifies a staged `.part.mp4` header and non-zero size, then atomically renames to `dest_path`.
/// Deletes `part_path` on any failure so corrupt output is never left behind or imported.
pub fn finalize_upscale_part(part_path: &Path, dest_path: &Path) -> Result<(), VelaError> {
    if let Err(err) = validate_media_file_header_for_ext(part_path, PackageKind::Video, "mp4") {
        let _ = fs::remove_file(part_path);
        return Err(err);
    }
    fs::rename(part_path, dest_path).map_err(|source| {
        let _ = fs::remove_file(part_path);
        VelaError::Io {
            path: dest_path.to_path_buf(),
            source,
        }
    })
}

/// Isolated temp directory `<base_dir>/temp/upscale_<pid>_<seq>/` cleaned automatically on Drop.
#[derive(Debug)]
pub struct UpscaleTempGuard {
    pub root_dir: PathBuf,
    pub in_dir: PathBuf,
    pub out_dir: PathBuf,
}

impl UpscaleTempGuard {
    pub fn create(base_dir: &Path) -> Result<Self, VelaError> {
        let seq = UPSCALE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root_dir = base_dir
            .join("temp")
            .join(format!("{UPSCALE_TEMP_PREFIX}{}_{seq}", std::process::id()));
        let in_dir = root_dir.join("in");
        let out_dir = root_dir.join("out");
        if let Err(source) = fs::create_dir_all(&in_dir).and_then(|()| fs::create_dir_all(&out_dir))
        {
            let _ = fs::remove_dir_all(&root_dir);
            return Err(VelaError::Io {
                path: root_dir,
                source,
            });
        }
        Ok(Self {
            root_dir,
            in_dir,
            out_dir,
        })
    }
}

impl Drop for UpscaleTempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root_dir);
    }
}

/// Removes stale `upscale_*` directories inside `<base_dir>/temp/`.
pub fn cleanup_stale_upscale_temp_dirs(base_dir: &Path) {
    let temp_root = base_dir.join("temp");
    let Ok(entries) = fs::read_dir(&temp_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() && name.starts_with(UPSCALE_TEMP_PREFIX) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        let seq = UPSCALE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vela_upscale_core_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn upscale_dimensions_cover_1080p_portrait_ultrawide_and_4k_cap() {
        let d_2k = compute_upscale_dimensions(1920, 1080, UpscaleTarget::Qhd2K).unwrap();
        assert_eq!(d_2k.width, 2560);
        assert_eq!(d_2k.height, 1440);
        assert_eq!(d_2k.scale_factor, 2);
        assert_eq!(d_2k.direction, ScaleDirection::Upscale);

        let d_4k = compute_upscale_dimensions(1920, 1080, UpscaleTarget::Uhd4K).unwrap();
        assert_eq!(d_4k.width, 3840);
        assert_eq!(d_4k.height, 2160);
        assert_eq!(d_4k.scale_factor, 2);
        assert_eq!(d_4k.direction, ScaleDirection::Upscale);

        let d_720_1080 = compute_upscale_dimensions(1280, 720, UpscaleTarget::Fhd1080p).unwrap();
        assert_eq!((d_720_1080.width, d_720_1080.height), (1920, 1080));
        assert_eq!(d_720_1080.scale_factor, 2);
        assert_eq!(d_720_1080.direction, ScaleDirection::Upscale);

        let d_720 = compute_upscale_dimensions(1280, 720, UpscaleTarget::Uhd4K).unwrap();
        assert_eq!(d_720.width, 3840);
        assert_eq!(d_720.height, 2160);
        assert_eq!(d_720.scale_factor, 3);
        assert_eq!(d_720.direction, ScaleDirection::Upscale);

        let d_down_4k_1080 =
            compute_upscale_dimensions(3840, 2160, UpscaleTarget::Fhd1080p).unwrap();
        assert_eq!((d_down_4k_1080.width, d_down_4k_1080.height), (1920, 1080));
        assert_eq!(d_down_4k_1080.direction, ScaleDirection::Downscale);
        assert_eq!(d_down_4k_1080.scale_factor, 1);

        let d_down_2k_1080 =
            compute_upscale_dimensions(2560, 1440, UpscaleTarget::Fhd1080p).unwrap();
        assert_eq!((d_down_2k_1080.width, d_down_2k_1080.height), (1920, 1080));
        assert_eq!(d_down_2k_1080.direction, ScaleDirection::Downscale);

        let d_down_1080_720 =
            compute_upscale_dimensions(1920, 1080, UpscaleTarget::Hd720p).unwrap();
        assert_eq!((d_down_1080_720.width, d_down_1080_720.height), (1280, 720));
        assert_eq!(d_down_1080_720.direction, ScaleDirection::Downscale);

        let d_same_1080 = compute_upscale_dimensions(1920, 1080, UpscaleTarget::Fhd1080p).unwrap();
        assert_eq!(d_same_1080.direction, ScaleDirection::Same);

        let d_same_720 = compute_upscale_dimensions(1280, 720, UpscaleTarget::Hd720p).unwrap();
        assert_eq!(d_same_720.direction, ScaleDirection::Same);

        assert!(plan_scale_dimensions(1920, 1080, UpscaleTarget::Off)
            .unwrap()
            .is_none());

        let d_port_2k = compute_upscale_dimensions(1080, 1920, UpscaleTarget::Qhd2K).unwrap();
        assert_eq!((d_port_2k.width, d_port_2k.height), (1440, 2560));

        let d_port_720 = compute_upscale_dimensions(1080, 1920, UpscaleTarget::Hd720p).unwrap();
        assert_eq!((d_port_720.width, d_port_720.height), (720, 1280));
        assert_eq!(d_port_720.direction, ScaleDirection::Downscale);

        let d_port_4k = compute_upscale_dimensions(1080, 1920, UpscaleTarget::Uhd4K).unwrap();
        assert_eq!((d_port_4k.width, d_port_4k.height), (2160, 3840));

        let d_uw_2k = compute_upscale_dimensions(2560, 1080, UpscaleTarget::Qhd2K).unwrap();
        assert_eq!((d_uw_2k.width, d_uw_2k.height), (2560, 1080));
        assert_eq!(d_uw_2k.direction, ScaleDirection::Same);

        let d_uw_720 = compute_upscale_dimensions(2560, 1080, UpscaleTarget::Hd720p).unwrap();
        assert_eq!((d_uw_720.width, d_uw_720.height), (1280, 540));
        assert_eq!(d_uw_720.direction, ScaleDirection::Downscale);

        let d_uw_4k = compute_upscale_dimensions(2560, 1080, UpscaleTarget::Uhd4K).unwrap();
        assert_eq!((d_uw_4k.width, d_uw_4k.height), (3840, 1620));

        // Odd input and 8K input are always even and never exceed 4K.
        let d_odd = compute_upscale_dimensions(1921, 1081, UpscaleTarget::Qhd2K).unwrap();
        assert_eq!(d_odd.width % 2, 0);
        assert_eq!(d_odd.height % 2, 0);
        assert!(d_odd.width <= 2560 && d_odd.height <= 1440);

        let d_8k = compute_upscale_dimensions(7680, 4320, UpscaleTarget::Uhd4K).unwrap();
        assert_eq!((d_8k.width, d_8k.height), (3840, 2160));
        assert_eq!(d_8k.direction, ScaleDirection::Downscale);
    }

    #[test]
    fn upscale_probe_enforces_frame_and_duration_limits() {
        let ok_json = r#"{
            "streams": [
                {"codec_type": "video", "width": 1920, "height": 1080, "r_frame_rate": "60/1", "nb_frames": "3600", "duration": "60.0"},
                {"codec_type": "audio"}
            ]
        }"#;
        let ok_probe = parse_upscale_probe_json(ok_json).unwrap();
        assert!(ok_probe.has_audio);
        assert!(validate_upscale_probe(&ok_probe).is_ok());

        let too_many = UpscaleProbe {
            estimated_frames: MAX_UPSCALE_FRAMES + 1,
            ..ok_probe.clone()
        };
        assert!(validate_upscale_probe(&too_many).is_err());

        let too_long = UpscaleProbe {
            estimated_frames: 1000,
            duration_secs: MAX_UPSCALE_DURATION_SECS + 1.0,
            ..ok_probe
        };
        assert!(validate_upscale_probe(&too_long).is_err());
    }

    #[test]
    fn upscale_model_selection_prefers_matching_style_and_scale() {
        let models = vec![
            "realesr-animevideov3-x2".to_string(),
            "realesr-animevideov3-x4".to_string(),
            "realesrgan-x4plus".to_string(),
        ];
        assert_eq!(
            select_upscale_model(UpscaleModel::Anime2D, &models, 2).unwrap(),
            "realesr-animevideov3-x2"
        );
        assert_eq!(
            select_upscale_model(UpscaleModel::Anime2D, &models, 3).unwrap(),
            "realesr-animevideov3-x4"
        );
        assert_eq!(
            select_upscale_model(UpscaleModel::Anime2D, &models, 4).unwrap(),
            "realesr-animevideov3-x4"
        );
        assert_eq!(effective_realesrgan_scale("realesr-animevideov3-x4", 3), 4);
        assert_eq!(effective_realesrgan_scale("realesr-animevideov3", 3), 3);
        assert_eq!(effective_realesrgan_scale("realesrgan-x4plus", 2), 4);
        assert_eq!(
            select_upscale_model(UpscaleModel::Photo3D, &models, 4).unwrap(),
            "realesrgan-x4plus"
        );
        assert!(select_upscale_model(UpscaleModel::Photo3D, &["unknown".to_string()], 4).is_err());
    }

    #[test]
    fn upscale_output_path_and_corrupt_part_and_temp_guard() {
        let root = temp_root("guard");
        let src = root.join("clip.mp4");
        fs::write(&src, b"dummy").unwrap();
        let p1 = build_unique_upscale_output_path(&src, UpscaleTarget::Qhd2K);
        assert_eq!(p1.file_name().unwrap(), "clip [2K].mp4");
        fs::write(&p1, b"exists").unwrap();
        let p2 = build_unique_upscale_output_path(&src, UpscaleTarget::Qhd2K);
        assert_eq!(p2.file_name().unwrap(), "clip [2K] (2).mp4");

        // Corrupt `.part.mp4` is rejected and deleted.
        let bad_part = root.join("bad.part.mp4");
        let dest = root.join("dest.mp4");
        fs::write(&bad_part, b"not an mp4").unwrap();
        assert!(finalize_upscale_part(&bad_part, &dest).is_err());
        assert!(!bad_part.exists());
        assert!(!dest.exists());

        // Valid MP4 header commits atomically.
        let good_part = root.join("good.part.mp4");
        let mut mp4 = vec![0u8; 32];
        mp4[4..8].copy_from_slice(b"ftyp");
        fs::write(&good_part, mp4).unwrap();
        finalize_upscale_part(&good_part, &dest).unwrap();
        assert!(!good_part.exists());
        assert!(dest.is_file());

        // RAII guard deletes temp dir on drop.
        let guard_path = {
            let guard = UpscaleTempGuard::create(&root).unwrap();
            assert!(guard.in_dir.is_dir() && guard.out_dir.is_dir());
            guard.root_dir.clone()
        };
        assert!(!guard_path.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn upscale_arg_builders_match_expected_flags() {
        let extract = build_upscale_extract_args(Path::new("a.mp4"), Path::new("tmp/in"));
        assert!(extract.contains(&"-nostdin".to_string()));
        assert!(extract.contains(&"-vsync".to_string()));
        assert!(extract.iter().any(|s| s.ends_with("frame_%08d.png")));

        let esr = build_upscale_realesrgan_args(
            Path::new("tmp/in"),
            Path::new("tmp/out"),
            2,
            "realesr-animevideov3-x2",
        );
        assert!(esr.windows(2).any(|w| w == ["-s", "2"]));
        assert!(esr
            .windows(2)
            .any(|w| w == ["-n", "realesr-animevideov3-x2"]));
        assert!(esr.windows(2).any(|w| w == ["-f", "png"]));

        let dims = UpscaleDimensions {
            width: 2560,
            height: 1440,
            scale_factor: 2,
            direction: ScaleDirection::Upscale,
        };
        let down = build_downscale_ffmpeg_args(
            Path::new("4k.mp4"),
            UpscaleDimensions {
                width: 1920,
                height: 1080,
                scale_factor: 1,
                direction: ScaleDirection::Downscale,
            },
            true,
            Path::new("out.part.mp4"),
        );
        assert!(down.contains(&"scale=1920:1080:flags=lanczos".to_string()));
        assert!(down.windows(2).any(|w| w == ["-map", "0:a:0?"]));
        assert!(down.contains(&"+faststart".to_string()));
        let tags: Vec<_> = UpscaleTarget::ALL
            .iter()
            .filter(|t| **t != UpscaleTarget::Off)
            .map(|t| build_unique_upscale_output_path(Path::new("clip.mp4"), *t))
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            tags,
            vec![
                "clip [720p].mp4",
                "clip [1080p].mp4",
                "clip [2K].mp4",
                "clip [4K].mp4"
            ]
        );
        let with_audio = build_upscale_encode_args(
            Path::new("tmp/out"),
            Path::new("a.mp4"),
            60.0,
            dims,
            true,
            Path::new("out.part.mp4"),
        );
        assert!(with_audio.windows(2).any(|w| w == ["-map", "1:a:0?"]));
        assert!(with_audio.contains(&"scale=2560:1440:flags=lanczos".to_string()));
        assert!(with_audio.contains(&"+faststart".to_string()));

        let no_audio = build_upscale_encode_args(
            Path::new("tmp/out"),
            Path::new("a.mp4"),
            29.97,
            dims,
            false,
            Path::new("out.part.mp4"),
        );
        assert!(no_audio.contains(&"-an".to_string()));
        assert!(!no_audio.contains(&"-map".to_string()));
    }
}
