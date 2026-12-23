use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use vela_core::addons::{
    build_ffprobe_video_meta_args, build_thumbnail_ffmpeg_args, parse_ffmpeg_fps_line,
    parse_ffprobe_video_meta, parse_video_dimensions_from_stderr, resolve_ffmpeg_exe_for_mode,
    resolve_ffprobe_exe_for_mode,
};
use vela_core::library::LibraryEntry;
use vela_core::package::{validate_package_id, PackageKind};

pub const THUMB_MAX_WIDTH: u32 = 640;
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const THUMB_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CAPTURED_PIPE_BYTES: usize = 256 * 1024;
static THUMB_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ThumbnailResult {
    pub id: String,
    pub preview_path: Option<PathBuf>,
    pub source_path: PathBuf,
    pub fps: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub file_size_bytes: Option<u64>,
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

struct ActiveFlagGuard(Arc<AtomicBool>);

impl Drop for ActiveFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct CmdOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn temp_thumb_path(dest: &Path) -> PathBuf {
    let seq = THUMB_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("thumb");
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{stem}.{}.{seq}.tmp.jpg", std::process::id()))
}

fn is_valid_cached_thumb(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return false;
    }
    image::open(path).is_ok_and(|img| img.width() > 0 && img.height() > 0)
}

fn spawn_pipe_drainer<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = MAX_CAPTURED_PIPE_BYTES.saturating_sub(captured.len());
                    if room > 0 {
                        captured.extend_from_slice(&chunk[..n.min(room)]);
                    }
                }
            }
        }
        captured
    })
}

/// Drains a child pipe completely on a worker thread, retaining only the trailing `max_bytes`.
pub(crate) fn spawn_stderr_tail_drainer<R: Read + Send + 'static>(
    mut reader: R,
    max_bytes: usize,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut tail = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if max_bytes == 0 {
                        continue;
                    }
                    let slice = &chunk[..n];
                    if slice.len() >= max_bytes {
                        tail.clear();
                        tail.extend_from_slice(&slice[slice.len() - max_bytes..]);
                    } else {
                        let overflow = (tail.len() + slice.len()).saturating_sub(max_bytes);
                        if overflow > 0 {
                            tail.drain(..overflow);
                        }
                        tail.extend_from_slice(slice);
                    }
                }
            }
        }
        tail
    })
}

fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<CmdOutput> {
    configure_hidden_command(cmd);
    let mut child = cmd.spawn().ok()?;
    let stdout_h = child.stdout.take().map(spawn_pipe_drainer);
    let stderr_h = child.stderr.take().map(spawn_pipe_drainer);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stdout_h {
                let _ = h.join();
            }
            if let Some(h) = stderr_h {
                let _ = h.join();
            }
            return None;
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let stdout = stdout_h.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = stderr_h.and_then(|h| h.join().ok()).unwrap_or_default();
    Some(CmdOutput {
        status,
        stdout,
        stderr,
    })
}

/// Probes real video `(width, height, fps)` using `ffprobe` (or `ffmpeg -i` stderr fallback).
#[cfg(test)]
pub fn probe_video_meta(
    ffmpeg_path: &Path,
    ffprobe_path: Option<&Path>,
    source: &Path,
) -> (Option<u32>, Option<u32>, Option<u32>) {
    let cancel = AtomicBool::new(false);
    probe_video_meta_ex(ffmpeg_path, ffprobe_path, source, PROBE_TIMEOUT, &cancel)
}

fn probe_video_meta_ex(
    ffmpeg_path: &Path,
    ffprobe_path: Option<&Path>,
    source: &Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> (Option<u32>, Option<u32>, Option<u32>) {
    if let Some(ffprobe) = ffprobe_path {
        let mut cmd = Command::new(ffprobe);
        cmd.args(build_ffprobe_video_meta_args(source));
        if let Some(output) = run_command_with_timeout(&mut cmd, timeout, cancel) {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let meta = parse_ffprobe_video_meta(&stdout);
            if meta.0.is_some() || meta.2.is_some() {
                return meta;
            }
        }
    }
    if cancel.load(Ordering::Acquire) {
        return (None, None, None);
    }

    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(["-nostdin", "-hide_banner", "-i"]).arg(source);
    let Some(output) = run_command_with_timeout(&mut cmd, timeout, cancel) else {
        return (None, None, None);
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let dims = parse_video_dimensions_from_stderr(&stderr);
    let fps = parse_ffmpeg_fps_line(&stderr);
    (dims.map(|d| d.0), dims.map(|d| d.1), fps)
}

/// Probes real video FPS using `ffprobe` (or `ffmpeg -i` stderr fallback).
#[allow(dead_code)]
#[cfg(test)]
pub fn probe_video_fps(
    ffmpeg_path: &Path,
    ffprobe_path: Option<&Path>,
    source: &Path,
) -> Option<u32> {
    probe_video_meta(ffmpeg_path, ffprobe_path, source).2
}

fn run_ffmpeg_thumb(
    ffmpeg_path: &Path,
    source: &Path,
    dest: &Path,
    seek_secs: u32,
    timeout: Duration,
    cancel: &AtomicBool,
) -> bool {
    let tmp = temp_thumb_path(dest);
    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(build_thumbnail_ffmpeg_args(
        source,
        &tmp,
        seek_secs,
        THUMB_MAX_WIDTH,
    ));
    let Some(output) = run_command_with_timeout(&mut cmd, timeout, cancel) else {
        let _ = std::fs::remove_file(&tmp);
        return false;
    };
    if !output.status.success() || !is_valid_cached_thumb(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, dest).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn extract_video_thumbnail_ex(
    ffmpeg_path: &Path,
    source: &Path,
    dest: &Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<PathBuf> {
    if let Some(parent) = dest.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return None;
        }
    }
    if run_ffmpeg_thumb(ffmpeg_path, source, dest, 1, timeout, cancel)
        || (!cancel.load(Ordering::Acquire)
            && run_ffmpeg_thumb(ffmpeg_path, source, dest, 0, timeout, cancel))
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
        std::fs::create_dir_all(parent).ok()?;
    }
    let tmp = temp_thumb_path(dest);
    let save_res = resized
        .to_rgb8()
        .save_with_format(&tmp, image::ImageFormat::Jpeg);
    if save_res.is_err() || !is_valid_cached_thumb(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    if std::fs::rename(&tmp, dest).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(dest.to_path_buf())
}

fn process_image_thumb(entry: LibraryEntry, previews_dir: &Path) -> Option<ThumbnailResult> {
    let safe_id = safe_preview_stem(&entry.id);
    let dest = previews_dir.join(format!("{safe_id}.jpg"));
    if dest.parent() != Some(previews_dir) {
        return None;
    }
    let preview_path = if is_valid_cached_thumb(&dest) {
        Some(dest)
    } else {
        generate_image_thumbnail(&entry.source_path, &dest)
    };
    let file_size_bytes = std::fs::metadata(&entry.source_path)
        .ok()
        .map(|m| m.len())
        .filter(|&n| n > 0);
    let dims = image::image_dimensions(&entry.source_path)
        .ok()
        .filter(|&(w, h)| w > 0 && h > 0);
    let failed = preview_path.is_none();
    let error = failed.then(|| "failed to decode image preview".to_string());
    Some(ThumbnailResult {
        id: entry.id,
        preview_path,
        source_path: entry.source_path,
        fps: None,
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
        file_size_bytes,
        ffmpeg_missing: false,
        failed,
        error,
    })
}

fn process_video_thumb(
    entry: LibraryEntry,
    previews_dir: &Path,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    cancel: &AtomicBool,
) -> Option<ThumbnailResult> {
    let file_size_bytes = std::fs::metadata(&entry.source_path)
        .ok()
        .map(|m| m.len())
        .filter(|&n| n > 0);
    let Some(ffmpeg_path) = ffmpeg else {
        return Some(ThumbnailResult {
            id: entry.id,
            preview_path: None,
            source_path: entry.source_path,
            fps: None,
            width: None,
            height: None,
            file_size_bytes,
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
    let preview_path = if is_valid_cached_thumb(&dest) {
        Some(dest)
    } else {
        extract_video_thumbnail_ex(
            ffmpeg_path,
            &entry.source_path,
            &dest,
            THUMB_TIMEOUT,
            cancel,
        )
    };
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let (width, height, fps) = probe_video_meta_ex(
        ffmpeg_path,
        ffprobe,
        &entry.source_path,
        PROBE_TIMEOUT,
        cancel,
    );
    let failed = preview_path.is_none();
    let error = failed.then(|| "ffmpeg failed to extract preview frame".to_string());
    Some(ThumbnailResult {
        id: entry.id,
        preview_path,
        source_path: entry.source_path,
        fps,
        width,
        height,
        file_size_bytes,
        ffmpeg_missing: false,
        failed,
        error,
    })
}

fn process_thumbnail_entry(
    entry: LibraryEntry,
    previews_dir: &Path,
    ffmpeg: Option<&Path>,
    ffprobe: Option<&Path>,
    cancel: &AtomicBool,
) -> Option<ThumbnailResult> {
    if entry.missing || !entry.source_path.is_file() || cancel.load(Ordering::Acquire) {
        return None;
    }
    match entry.kind {
        PackageKind::Image => process_image_thumb(entry, previews_dir),
        PackageKind::Video => process_video_thumb(entry, previews_dir, ffmpeg, ffprobe, cancel),
        PackageKind::Shader => None,
    }
}

/// Spawns a cancellable background worker to generate thumbnails and probe video metadata.
pub fn spawn_thumbnail_worker(
    entries: Vec<LibraryEntry>,
    addons_dir: PathBuf,
    previews_dir: PathBuf,
    portable: bool,
    tx: Sender<ThumbnailResult>,
    cancel: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let _active_guard = ActiveFlagGuard(active);
        let ffmpeg = resolve_ffmpeg_exe_for_mode(&addons_dir, portable);
        let ffprobe = resolve_ffprobe_exe_for_mode(&addons_dir, portable);

        for entry in entries {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            if let Some(res) = process_thumbnail_entry(
                entry,
                &previews_dir,
                ffmpeg.as_deref(),
                ffprobe.as_deref(),
                &cancel,
            ) {
                if tx.send(res).is_err() {
                    break;
                }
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

    #[cfg(windows)]
    #[test]
    fn sl_r07_subprocess_timeout_cancel_and_dual_pipe_flood() {
        // 1. Timeout kills hung subprocess quickly without blocking forever.
        let mut slow = Command::new("powershell");
        slow.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 5"]);
        let t0 = Instant::now();
        let cancel = AtomicBool::new(false);
        assert!(run_command_with_timeout(&mut slow, Duration::from_millis(120), &cancel).is_none());
        assert!(t0.elapsed() < Duration::from_secs(2));

        // 2. Cancel flag kills subprocess quickly.
        let cancel_bg = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&cancel_bg);
        let t1 = Instant::now();
        let th = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            trigger.store(true, Ordering::Release);
        });
        let mut slow2 = Command::new("powershell");
        slow2.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 5"]);
        assert!(run_command_with_timeout(&mut slow2, Duration::from_secs(5), &cancel_bg).is_none());
        th.join().unwrap();
        assert!(t1.elapsed() < Duration::from_secs(2));

        // 3. Dual >100 KiB stdout + stderr flood never deadlocks and caps captured bytes.
        let mut noisy = Command::new("powershell");
        noisy.args([
            "-NoProfile",
            "-Command",
            "$b = 'x' * 110000; [Console]::Out.Write($b); [Console]::Error.Write($b)",
        ]);
        let out =
            run_command_with_timeout(&mut noisy, Duration::from_secs(5), &AtomicBool::new(false))
                .expect("dual flood should complete");
        assert!(out.status.success());
        assert!(out.stdout.len() <= MAX_CAPTURED_PIPE_BYTES);
        assert!(out.stderr.len() <= MAX_CAPTURED_PIPE_BYTES);
        assert!(out.stdout.len() >= 100_000);
        assert!(out.stderr.len() >= 100_000);
    }

    #[test]
    fn sl_r07_corrupt_cached_thumb_regenerated_and_long_id_stems_distinct() {
        let dir = std::env::temp_dir().join(format!(
            "vela_sl_r07_thumb_{}_[2026] & Thử'",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src = dir.join("ok.png");
        let img = image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 180, 90, 255]));
        img.save(&src).unwrap();

        // 0-byte and corrupt cached thumbnails must be rejected and overwritten cleanly.
        let dest = dir.join("cached.jpg");
        std::fs::write(&dest, b"").unwrap();
        assert!(!is_valid_cached_thumb(&dest));
        std::fs::write(&dest, b"not-a-valid-jpeg").unwrap();
        assert!(!is_valid_cached_thumb(&dest));
        assert!(generate_image_thumbnail(&src, &dest).is_some());
        assert!(is_valid_cached_thumb(&dest));

        // Distinct long IDs sharing same 48-char prefix must produce distinct safe stems.
        let prefix = "long-vietnamese-wallpaper-title-prefix-1234567890-abcdef";
        let s1 = safe_preview_stem(&format!("{prefix}-ảnh-1-[2026]&100%"));
        let s2 = safe_preview_stem(&format!("{prefix}-ảnh-2-[2026]&100%"));
        assert_ne!(s1, s2);
        assert!(validate_package_id(&s1).is_ok());
        assert!(validate_package_id(&s2).is_ok());

        // Read-only destination must fail cleanly without leaving temp files.
        let ro_dest = dir.join("ro.jpg");
        std::fs::write(&ro_dest, b"keep").unwrap();
        let mut perm = std::fs::metadata(&ro_dest).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&ro_dest, perm).unwrap();
        assert!(generate_image_thumbnail(&src, &ro_dest).is_none());
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut rw = std::fs::metadata(&ro_dest).unwrap().permissions();
            rw.set_readonly(false);
            let _ = std::fs::set_permissions(&ro_dest, rw);
        }
        let leftover_tmp = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!leftover_tmp);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
