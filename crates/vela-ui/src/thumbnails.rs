use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;

use eframe::egui;
use vela_core::addons::{
    build_ffprobe_fps_args, build_thumbnail_ffmpeg_args, parse_ffmpeg_fps_line, parse_fps_rational,
    resolve_ffmpeg_exe_for_mode, resolve_ffprobe_exe_for_mode,
};
use vela_core::library::LibraryEntry;
use vela_core::package::{validate_package_id, PackageKind};

pub const THUMB_MAX_WIDTH: u32 = 640;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ThumbnailResult {
    pub id: String,
    pub preview_path: Option<PathBuf>,
    pub source_path: PathBuf,
    pub fps: Option<u32>,
    pub ffmpeg_missing: bool,
    pub failed: bool,
    pub error: Option<String>,
}

/// Returns a filesystem-safe preview filename stem (`<= 64` ASCII chars) for any entry ID.
///
/// Valid IDs are kept verbatim for cache compatibility; legacy IDs longer than 64 characters
/// are shortened with a deterministic FNV-1a hex suffix instead of failing silently.
pub fn safe_preview_stem(id: &str) -> String {
    if let Ok(valid) = validate_package_id(id) {
        return valid;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in id.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let mut prefix = String::new();
    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() {
            prefix.push(ch.to_ascii_lowercase());
        } else if !prefix.ends_with('-') && !prefix.is_empty() {
            prefix.push('-');
        }
        if prefix.len() >= 48 {
            break;
        }
    }
    let prefix = prefix.trim_matches('-');
    let prefix = if prefix.is_empty() { "thumb" } else { prefix };
    let short_hash = hash & 0xFFFF_FFFF_FFFF;
    format!("{prefix}-{short_hash:012x}")
}

fn configure_hidden_command(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Probes real video FPS using `ffprobe` (or `ffmpeg -i` stderr fallback).
pub fn probe_video_fps(
    ffmpeg_path: &Path,
    ffprobe_path: Option<&Path>,
    source: &Path,
) -> Option<u32> {
    if let Some(ffprobe) = ffprobe_path {
        let mut cmd = Command::new(ffprobe);
        cmd.args(build_ffprobe_fps_args(source));
        configure_hidden_command(&mut cmd);
        if let Ok(output) = cmd.output() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                if let Some(fps) = parse_fps_rational(line) {
                    return Some(fps);
                }
            }
        }
    }

    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(["-hide_banner", "-i"]).arg(source);
    configure_hidden_command(&mut cmd);
    let output = cmd.output().ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_ffmpeg_fps_line(&stderr)
}

fn run_ffmpeg_thumb(ffmpeg_path: &Path, source: &Path, dest: &Path, seek_secs: u32) -> bool {
    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(build_thumbnail_ffmpeg_args(
        source,
        dest,
        seek_secs,
        THUMB_MAX_WIDTH,
    ));
    configure_hidden_command(&mut cmd);
    let Ok(output) = cmd.output() else {
        return false;
    };
    output.status.success() && dest.is_file() && std::fs::metadata(dest).is_ok_and(|m| m.len() > 0)
}

/// Extracts a 640px-wide JPEG thumbnail (seeking 1s, falling back to 0s for short clips).
pub fn extract_video_thumbnail(ffmpeg_path: &Path, source: &Path, dest: &Path) -> Option<PathBuf> {
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if run_ffmpeg_thumb(ffmpeg_path, source, dest, 1)
        || run_ffmpeg_thumb(ffmpeg_path, source, dest, 0)
    {
        return Some(dest.to_path_buf());
    }
    None
}

/// Generates a cached `<= 640px` JPEG thumbnail for a static/animated image on a background thread.
pub fn generate_image_thumbnail(source: &Path, dest: &Path) -> Option<PathBuf> {
    let decoded = image::open(source).ok()?;
    let resized = if decoded.width() > THUMB_MAX_WIDTH || decoded.height() > THUMB_MAX_WIDTH {
        decoded.thumbnail(THUMB_MAX_WIDTH, THUMB_MAX_WIDTH)
    } else {
        decoded
    };
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = dest.with_extension("jpg.tmp");
    let save_res = resized
        .to_rgb8()
        .save_with_format(&tmp, image::ImageFormat::Jpeg);
    if save_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    if std::fs::rename(&tmp, dest).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(dest.to_path_buf())
}

fn process_thumbnail_entry(
    entry: LibraryEntry,
    addons_dir: &Path,
    previews_dir: &Path,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
) -> Option<ThumbnailResult> {
    if entry.missing || !entry.source_path.is_file() {
        return None;
    }
    let _ = addons_dir;
    match entry.kind {
        PackageKind::Image => {
            let safe_id = safe_preview_stem(&entry.id);
            let dest = previews_dir.join(format!("{safe_id}.jpg"));
            if dest.parent() != Some(previews_dir) {
                return None;
            }
            let preview_path = if dest.is_file() {
                Some(dest)
            } else {
                generate_image_thumbnail(&entry.source_path, &dest)
            };
            let failed = preview_path.is_none();
            let error = failed.then(|| "failed to decode image preview".to_string());
            Some(ThumbnailResult {
                id: entry.id,
                preview_path,
                source_path: entry.source_path,
                fps: None,
                ffmpeg_missing: false,
                failed,
                error,
            })
        }
        PackageKind::Video => {
            let Some(ffmpeg_path) = ffmpeg else {
                return Some(ThumbnailResult {
                    id: entry.id,
                    preview_path: None,
                    source_path: entry.source_path,
                    fps: None,
                    ffmpeg_missing: true,
                    failed: false,
                    error: Some("ffmpeg not found in tools/ or PATH".to_string()),
                });
            };
            let safe_id = safe_preview_stem(&entry.id);
            let dest = previews_dir.join(format!("{safe_id}.jpg"));
            if dest.parent() != Some(previews_dir) {
                return None;
            }
            let preview_path = if dest.is_file() {
                Some(dest)
            } else {
                extract_video_thumbnail(ffmpeg_path, &entry.source_path, &dest)
            };
            let fps = probe_video_fps(ffmpeg_path, ffprobe, &entry.source_path);
            let failed = preview_path.is_none();
            let error = failed.then(|| "ffmpeg failed to extract preview frame".to_string());
            Some(ThumbnailResult {
                id: entry.id,
                preview_path,
                source_path: entry.source_path,
                fps,
                ffmpeg_missing: false,
                failed,
                error,
            })
        }
        PackageKind::Shader => None,
    }
}

/// Spawns a background worker to generate thumbnails and probe real FPS for library entries.
pub fn spawn_thumbnail_worker(
    entries: Vec<LibraryEntry>,
    addons_dir: PathBuf,
    previews_dir: PathBuf,
    portable: bool,
    tx: Sender<ThumbnailResult>,
) {
    thread::spawn(move || {
        let ffmpeg = resolve_ffmpeg_exe_for_mode(&addons_dir, portable);
        let ffprobe = resolve_ffprobe_exe_for_mode(&addons_dir, portable);

        for entry in entries {
            if let Some(res) = process_thumbnail_entry(
                entry,
                &addons_dir,
                &previews_dir,
                ffmpeg.as_deref(),
                ffprobe.as_deref(),
            ) {
                let _ = tx.send(res);
            }
        }
    });
}

/// Decodes an image preview from disk into an `egui::ColorImage`.
pub fn load_preview_color_image(path: &Path) -> Option<egui::ColorImage> {
    let decoded = image::open(path).ok()?;
    let rgba = decoded.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa_w3_bug_018_image_thumbnail_downscales_and_rejects_corrupt() {
        let dir = std::env::temp_dir().join(format!("vela_thumb_w3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let big_png = dir.join("big.png");
        let img = image::RgbaImage::from_pixel(1200, 600, image::Rgba([40, 120, 200, 255]));
        img.save(&big_png).unwrap();

        let dest = dir.join("big.jpg");
        let out = generate_image_thumbnail(&big_png, &dest).expect("downscale thumbnail");
        let decoded = image::open(&out).unwrap();
        assert!(decoded.width() <= THUMB_MAX_WIDTH);
        assert!(decoded.height() <= THUMB_MAX_WIDTH);

        let corrupt = dir.join("corrupt.png");
        std::fs::write(&corrupt, b"not a valid png").unwrap();
        assert!(generate_image_thumbnail(&corrupt, &dir.join("bad.jpg")).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_preview_stem_preserves_valid_and_hashes_legacy_long_ids() {
        assert_eq!(
            safe_preview_stem("14756772-3840-2160-25fps"),
            "14756772-3840-2160-25fps"
        );
        let legacy = "ytsave-to-youtube-media-im6rushotny-minecraft-autumn-mountains-cozy-4k-live-wallpaper-001-2160p";
        let stem = safe_preview_stem(legacy);
        assert!(stem.len() <= 64, "stem={stem}");
        assert!(validate_package_id(&stem).is_ok());
        assert_eq!(stem, safe_preview_stem(legacy));
    }
}
