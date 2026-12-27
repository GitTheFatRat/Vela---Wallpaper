use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, DynamicImage, Frame, Limits};
use vela_core::catalog::{
    download_catalog_preview_video_with_validator, preview_video_ext_from_url, CatalogItem,
    CatalogPaths, MAX_CATALOG_PREVIEW_VIDEO_BYTES,
};
use vela_core::error::VelaError;

pub const MAX_PREVIEW_WIDTH: u32 = 480;
pub const MAX_PREVIEW_FRAMES: usize = 90;
pub const MAX_PREVIEW_RAM_BYTES: usize = 48 * 1024 * 1024;
const MAX_STATIC_WEBP_DIMENSION: u32 = 4096;
const MAX_STATIC_WEBP_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
pub const MIN_FRAME_DELAY: Duration = Duration::from_millis(33);
pub const MAX_FRAME_DELAY: Duration = Duration::from_millis(500);
const POLL_REPAINT_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone)]
pub struct AnimatedPreviewFrame {
    pub image: egui::ColorImage,
    pub delay: Duration,
}

#[derive(Clone)]
pub struct DecodedAnimatedPreview {
    pub frames: Vec<AnimatedPreviewFrame>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub total_ram_bytes: usize,
}

impl DecodedAnimatedPreview {
    /// Advances `idx` when elapsed time meets or exceeds the active frame delay.
    pub fn advance_frame(
        &self,
        idx: usize,
        started_at: Instant,
        now: Instant,
    ) -> (usize, Duration) {
        if self.frames.is_empty() {
            return (0, MAX_FRAME_DELAY);
        }
        let cur = idx % self.frames.len();
        if self.frames.len() == 1 {
            return (0, MAX_FRAME_DELAY);
        }
        let cur_delay = self.frames[cur].delay;
        let elapsed = now.saturating_duration_since(started_at);
        if elapsed >= cur_delay {
            let next = (cur + 1) % self.frames.len();
            (next, self.frames[next].delay)
        } else {
            (cur, cur_delay.saturating_sub(elapsed))
        }
    }
}

pub fn clamp_frame_delay(raw: Duration) -> Duration {
    raw.clamp(MIN_FRAME_DELAY, MAX_FRAME_DELAY)
}

fn convert_frame_bounded(frame: Frame) -> AnimatedPreviewFrame {
    let raw_delay: Duration = frame.delay().into();
    let delay = clamp_frame_delay(raw_delay);
    let buf = frame.into_buffer();
    let rgba = if buf.width() > MAX_PREVIEW_WIDTH {
        DynamicImage::ImageRgba8(buf)
            .thumbnail(MAX_PREVIEW_WIDTH, MAX_PREVIEW_WIDTH)
            .into_rgba8()
    } else {
        buf
    };
    let size = [rgba.width() as usize, rgba.height() as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    AnimatedPreviewFrame { image, delay }
}

fn collect_bounded_frames(
    iter: impl Iterator<Item = Result<Frame, image::ImageError>>,
    cancel: &AtomicBool,
    max_frames: usize,
    max_ram_bytes: usize,
) -> Result<DecodedAnimatedPreview, String> {
    let mut frames = Vec::new();
    let mut total_ram_bytes = 0usize;
    for next in iter {
        if cancel.load(Ordering::Acquire) {
            return Err("preview decode cancelled".to_string());
        }
        if frames.len() >= max_frames {
            break;
        }
        let frame = next.map_err(|err| format!("animation frame decode failed: {err}"))?;
        let converted = convert_frame_bounded(frame);
        let frame_bytes = converted.image.pixels().len().saturating_mul(4);
        if !frames.is_empty() && total_ram_bytes.saturating_add(frame_bytes) > max_ram_bytes {
            break;
        }
        if frame_bytes > max_ram_bytes {
            return Err("animated preview single frame exceeds memory budget".to_string());
        }
        total_ram_bytes = total_ram_bytes.saturating_add(frame_bytes);
        frames.push(converted);
    }
    if frames.is_empty() {
        return Err("animated preview contained no decodable frames".to_string());
    }
    Ok(DecodedAnimatedPreview {
        frames,
        total_ram_bytes,
    })
}

fn is_webp_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP"
}

fn is_gif_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

/// Decodes an animated WebP or GIF preview into bounded RGBA frames and clamped delays.
pub fn decode_animated_preview_bytes(
    bytes: &[u8],
    ext_hint: &str,
    cancel: &AtomicBool,
) -> Result<DecodedAnimatedPreview, String> {
    if is_webp_bytes(bytes) || (!is_gif_bytes(bytes) && ext_hint.eq_ignore_ascii_case("webp")) {
        let dec = WebPDecoder::new(Cursor::new(bytes))
            .map_err(|err| format!("invalid animated webp: {err}"))?;
        if !dec.has_animation() {
            return decode_static_webp_bytes(bytes);
        }
        return collect_bounded_frames(
            dec.into_frames(),
            cancel,
            MAX_PREVIEW_FRAMES,
            MAX_PREVIEW_RAM_BYTES,
        );
    }
    if is_gif_bytes(bytes) || ext_hint.eq_ignore_ascii_case("gif") {
        let dec = GifDecoder::new(Cursor::new(bytes))
            .map_err(|err| format!("invalid animated gif: {err}"))?;
        return collect_bounded_frames(
            dec.into_frames(),
            cancel,
            MAX_PREVIEW_FRAMES,
            MAX_PREVIEW_RAM_BYTES,
        );
    }
    Err(format!("unsupported animated preview format '{ext_hint}'"))
}

fn decode_static_webp_bytes(bytes: &[u8]) -> Result<DecodedAnimatedPreview, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| format!("webp sniff failed: {err}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_STATIC_WEBP_DIMENSION);
    limits.max_image_height = Some(MAX_STATIC_WEBP_DIMENSION);
    limits.max_alloc = Some(MAX_STATIC_WEBP_ALLOC_BYTES);
    reader.limits(limits);
    let dyn_img = reader
        .decode()
        .map_err(|err| format!("webp decode failed: {err}"))?;
    let rgba = if dyn_img.width() > MAX_PREVIEW_WIDTH {
        dyn_img
            .thumbnail(MAX_PREVIEW_WIDTH, MAX_PREVIEW_WIDTH)
            .into_rgba8()
    } else {
        dyn_img.into_rgba8()
    };
    let size = [rgba.width() as usize, rgba.height() as usize];
    let total_ram_bytes = size[0].saturating_mul(size[1]).saturating_mul(4);
    if total_ram_bytes == 0 || total_ram_bytes > MAX_PREVIEW_RAM_BYTES {
        return Err("webp preview dimensions exceed memory budget".to_string());
    }
    let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Ok(DecodedAnimatedPreview {
        frames: vec![AnimatedPreviewFrame {
            image,
            delay: MAX_FRAME_DELAY,
        }],
        total_ram_bytes,
    })
}

/// Reads and decodes a cached animated WebP/GIF preview file within `MAX_CATALOG_PREVIEW_VIDEO_BYTES`.
pub fn decode_animated_preview_file(
    path: &Path,
    cancel: &AtomicBool,
) -> Result<DecodedAnimatedPreview, String> {
    let meta = fs::metadata(path).map_err(|err| format!("preview stat failed: {err}"))?;
    if meta.len() == 0 || meta.len() > MAX_CATALOG_PREVIEW_VIDEO_BYTES {
        return Err(format!("preview file size out of bounds: {}", meta.len()));
    }
    let bytes = fs::read(path).map_err(|err| format!("preview read failed: {err}"))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("webp");
    decode_animated_preview_bytes(&bytes, ext, cancel)
}

struct ActiveWorkerGuard(Arc<AtomicUsize>);

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Manages at most 1 active hover-to-play animated preview and 1 reusable `egui::TextureHandle`.
pub struct HoverPreviewState {
    active_id: Option<String>,
    hovered_this_frame: Option<String>,
    rx: Option<Receiver<(String, Result<DecodedAnimatedPreview, String>)>>,
    cancel: Option<Arc<AtomicBool>>,
    in_flight_count: Arc<AtomicUsize>,
    failed_ids: HashSet<String>,
    clip: Option<(String, DecodedAnimatedPreview)>,
    frame_idx: usize,
    frame_started_at: Instant,
    texture: Option<egui::TextureHandle>,
}

impl Default for HoverPreviewState {
    fn default() -> Self {
        Self {
            active_id: None,
            hovered_this_frame: None,
            rx: None,
            cancel: None,
            in_flight_count: Arc::new(AtomicUsize::new(0)),
            failed_ids: HashSet::new(),
            clip: None,
            frame_idx: 0,
            frame_started_at: Instant::now(),
            texture: None,
        }
    }
}

impl HoverPreviewState {
    pub fn begin_frame(&mut self) {
        self.hovered_this_frame = None;
    }

    pub fn mark_hovered(&mut self, item_id: &str) {
        self.hovered_this_frame = Some(item_id.to_string());
    }

    pub fn is_busy(&self) -> bool {
        self.in_flight_count.load(Ordering::Acquire) > 0
    }

    pub fn clear_failed(&mut self) {
        self.failed_ids.clear();
    }

    pub fn stop_and_clear(&mut self) {
        if let Some(ref cancel) = self.cancel {
            cancel.store(true, Ordering::Release);
        }
        self.active_id = None;
        self.hovered_this_frame = None;
        self.rx = None;
        self.cancel = None;
        self.clip = None;
        self.texture = None;
        self.frame_idx = 0;
    }

    pub fn texture_for(&self, item_id: &str) -> Option<egui::TextureId> {
        if self.active_id.as_deref() != Some(item_id) {
            return None;
        }
        let (clip_id, _) = self.clip.as_ref()?;
        if clip_id != item_id {
            return None;
        }
        self.texture.as_ref().map(egui::TextureHandle::id)
    }

    fn poll_worker(&mut self, ctx: &egui::Context) {
        let Some(ref rx) = self.rx else {
            return;
        };
        match rx.try_recv() {
            Ok((id, Ok(decoded))) => {
                self.rx = None;
                self.cancel = None;
                if self.active_id.as_deref() == Some(id.as_str()) {
                    if let Some(first) = decoded.frames.first() {
                        match self.texture {
                            Some(ref mut handle) => {
                                handle.set(first.image.clone(), egui::TextureOptions::LINEAR);
                            }
                            None => {
                                self.texture = Some(ctx.load_texture(
                                    "catalog_hover_preview",
                                    first.image.clone(),
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                        }
                    }
                    self.frame_idx = 0;
                    self.frame_started_at = Instant::now();
                    self.clip = Some((id, decoded));
                }
            }
            Ok((id, Err(err))) => {
                tracing::warn!(catalog_id = %id, error = %err, "catalog hover preview failed");
                if self.active_id.as_deref() == Some(id.as_str()) {
                    self.failed_ids.insert(id);
                }
                self.rx = None;
                self.cancel = None;
            }
            Err(TryRecvError::Disconnected) => {
                if let Some(id) = self.active_id.clone() {
                    self.failed_ids.insert(id);
                }
                self.rx = None;
                self.cancel = None;
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn spawn_load(&mut self, item: CatalogItem, paths: CatalogPaths) {
        let Some(ref url) = item.preview_video_url else {
            return;
        };
        let ext = preview_video_ext_from_url(url);
        if !matches!(ext, "webp" | "gif") {
            return;
        }
        let item_id = item.id.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let counter = Arc::clone(&self.in_flight_count);
        counter.fetch_add(1, Ordering::AcqRel);
        let (tx, rx) = mpsc::channel();
        self.active_id = Some(item_id.clone());
        self.rx = Some(rx);
        self.cancel = Some(Arc::clone(&cancel));

        let worker_id = item_id.clone();
        let worker_counter = Arc::clone(&counter);
        let spawned = thread::Builder::new()
            .name("vela-hover-preview".to_string())
            .spawn(move || {
                let _guard = ActiveWorkerGuard(worker_counter);
                let dest = paths.preview_video_path_for(&item);
                let res = if dest.is_file() {
                    decode_animated_preview_file(&dest, &cancel)
                } else {
                    let mut decoded_once = None;
                    let dl = download_catalog_preview_video_with_validator(
                        &item,
                        &paths,
                        &cancel,
                        |part| {
                            let decoded = decode_animated_preview_file(part, &cancel)
                                .map_err(|reason| VelaError::InvalidPackageManifest { reason })?;
                            decoded_once = Some(decoded);
                            Ok(())
                        },
                    );
                    match dl {
                        Ok(saved) => match decoded_once {
                            Some(decoded) => Ok(decoded),
                            None => decode_animated_preview_file(&saved, &cancel),
                        },
                        Err(err) => Err(err.to_string()),
                    }
                };
                if !cancel.load(Ordering::Acquire) {
                    let _ = tx.send((worker_id, res));
                }
            });
        if spawned.is_err() {
            counter.fetch_sub(1, Ordering::Release);
            self.failed_ids.insert(item_id);
            self.rx = None;
            self.cancel = None;
        }
    }

    /// Synchronizes hover target, advances the single active animated clip, and returns
    /// the next repaint delay (`None` when idle or not hovering an animated card).
    pub fn sync_and_advance(
        &mut self,
        ctx: &egui::Context,
        paths: &CatalogPaths,
        items: &[CatalogItem],
    ) -> Option<Duration> {
        self.poll_worker(ctx);
        let hovered = self.hovered_this_frame.clone();
        if hovered != self.active_id {
            self.stop_and_clear();
            if let Some(id) = hovered {
                if !self.failed_ids.contains(&id) {
                    if let Some(item) = items.iter().find(|i| i.id == id).cloned() {
                        if item.preview_video_url.is_some() {
                            self.spawn_load(item, paths.clone());
                        }
                    }
                }
            }
        }
        if self.rx.is_some() {
            return Some(POLL_REPAINT_DELAY);
        }
        let (Some(ref active_id), Some((ref clip_id, ref decoded))) = (&self.active_id, &self.clip)
        else {
            return None;
        };
        if active_id != clip_id || decoded.frames.len() <= 1 {
            return None;
        }
        let now = Instant::now();
        let (next_idx, wait) = decoded.advance_frame(self.frame_idx, self.frame_started_at, now);
        if next_idx != self.frame_idx {
            self.frame_idx = next_idx;
            self.frame_started_at = now;
            if let (Some(ref mut handle), Some(frame)) =
                (&mut self.texture, decoded.frames.get(next_idx))
            {
                handle.set(frame.image.clone(), egui::TextureOptions::LINEAR);
            }
        }
        Some(wait)
    }
}

#[cfg(test)]
mod tests {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Rgba, RgbaImage};

    use super::*;

    fn build_two_frame_gif(w: u32, h: u32, delay_ms: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut buf);
            let f1 = Frame::from_parts(
                RgbaImage::from_pixel(w, h, Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(delay_ms, 1),
            );
            let f2 = Frame::from_parts(
                RgbaImage::from_pixel(w, h, Rgba([0, 255, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(delay_ms, 1),
            );
            enc.encode_frames([f1, f2]).unwrap();
        }
        buf
    }

    #[test]
    fn decodes_two_frame_gif_clamps_delay_and_loops() {
        let gif = build_two_frame_gif(16, 16, 10);
        let cancel = AtomicBool::new(false);
        let decoded = decode_animated_preview_bytes(&gif, "gif", &cancel).unwrap();
        assert_eq!(decoded.frames.len(), 2);
        assert_eq!(decoded.frames[0].delay, MIN_FRAME_DELAY);
        assert_eq!(decoded.frames[1].delay, MIN_FRAME_DELAY);
        assert_eq!(clamp_frame_delay(Duration::from_secs(5)), MAX_FRAME_DELAY);

        let t0 = Instant::now();
        assert_eq!(
            decoded
                .advance_frame(0, t0, t0 + Duration::from_millis(10))
                .0,
            0
        );
        assert_eq!(
            decoded
                .advance_frame(0, t0, t0 + Duration::from_millis(40))
                .0,
            1
        );
        assert_eq!(
            decoded
                .advance_frame(1, t0, t0 + Duration::from_millis(40))
                .0,
            0
        );
    }

    #[test]
    fn enforces_frame_and_ram_caps_and_downscales_wide_frames() {
        let cancel = AtomicBool::new(false);
        let make_frame = |color: [u8; 4]| {
            Ok(Frame::from_parts(
                RgbaImage::from_pixel(640, 360, Rgba(color)),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            ))
        };
        let frames_iter = (0..120u8).map(|i| make_frame([i, 10, 20, 255]));
        let bounded =
            collect_bounded_frames(frames_iter, &cancel, 5, MAX_PREVIEW_RAM_BYTES).unwrap();
        assert_eq!(bounded.frames.len(), 5);
        assert!(bounded.frames[0].image.width() <= MAX_PREVIEW_WIDTH as usize);

        let one_frame_bytes = bounded.frames[0].image.pixels().len() * 4;
        let ram_iter = (0..10u8).map(|i| make_frame([i, 0, 0, 255]));
        let ram_capped =
            collect_bounded_frames(ram_iter, &cancel, 90, one_frame_bytes * 2).unwrap();
        assert_eq!(ram_capped.frames.len(), 2);
        assert!(ram_capped.total_ram_bytes <= one_frame_bytes * 2);
    }

    #[test]
    fn round2_hover_preview_blacklists_disconnect_and_tracks_all_workers() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel::<(String, Result<DecodedAnimatedPreview, String>)>();
        drop(tx);
        let mut state = HoverPreviewState {
            active_id: Some("crash-item".to_string()),
            rx: Some(rx),
            ..Default::default()
        };
        state.poll_worker(&ctx);
        assert!(state.failed_ids.contains("crash-item"));
        assert!(state.rx.is_none());

        // Overlapping workers keep is_busy() true until every guard drops.
        let c1 = Arc::clone(&state.in_flight_count);
        let c2 = Arc::clone(&state.in_flight_count);
        c1.fetch_add(1, Ordering::AcqRel);
        let g1 = ActiveWorkerGuard(c1);
        c2.fetch_add(1, Ordering::AcqRel);
        let g2 = ActiveWorkerGuard(c2);
        assert!(state.is_busy());
        drop(g1);
        assert!(state.is_busy());
        drop(g2);
        assert!(!state.is_busy());

        // Cancelled error for a superseded item must never blacklist it.
        let (tx2, rx2) = mpsc::channel();
        tx2.send((
            "item-a".to_string(),
            Err("preview decode cancelled".to_string()),
        ))
        .unwrap();
        state.active_id = Some("item-b".to_string());
        state.rx = Some(rx2);
        state.poll_worker(&ctx);
        assert!(!state.failed_ids.contains("item-a"));
    }
}
