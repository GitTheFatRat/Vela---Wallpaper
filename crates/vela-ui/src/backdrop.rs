use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::UNIX_EPOCH;

use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use image::{imageops, ImageReader, Limits};
use vela_core::config::{
    UiAppearanceConfig, UiBackgroundMode, MAX_UI_BLUR_STRENGTH, MAX_UI_SCRIM_OPACITY,
    MIN_UI_SCRIM_OPACITY,
};
use vela_core::library::LibraryEntry;
use vela_core::package::PackageKind;

use crate::theme::{Palette, ThemeMode};

pub const BACKDROP_MAX_DIM: u32 = 640;
const MAX_BACKDROP_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BACKDROP_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const MAX_BACKDROP_DIMENSION: u32 = 16_384;
const DARK_SCRIM_RGB: (u8, u8, u8) = (12, 13, 16);
const LIGHT_SCRIM_RGB: (u8, u8, u8) = (246, 245, 241);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackdropKey {
    pub source_path: PathBuf,
    pub mtime_secs: u64,
    pub blur_strength: u8,
}

struct BackdropMessage {
    generation: u64,
    key: BackdropKey,
    image: Option<egui::ColorImage>,
}

#[derive(Default)]
pub struct BackdropState {
    texture: Option<(BackdropKey, egui::TextureHandle)>,
    active_key: Option<BackdropKey>,
    failed_key: Option<BackdropKey>,
    failed_source: Option<(PathBuf, u64)>,
    in_flight_key: Option<BackdropKey>,
    in_flight_cancel: Option<Arc<AtomicBool>>,
    rx: Option<Receiver<BackdropMessage>>,
    generation: u64,
}

impl BackdropState {
    pub fn texture(&self) -> Option<&egui::TextureHandle> {
        self.texture.as_ref().map(|(_, handle)| handle)
    }

    fn has_state(&self) -> bool {
        self.texture.is_some()
            || self.active_key.is_some()
            || self.failed_key.is_some()
            || self.failed_source.is_some()
            || self.in_flight_key.is_some()
            || self.in_flight_cancel.is_some()
            || self.rx.is_some()
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(cancel) = self.in_flight_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.texture = None;
        self.active_key = None;
        self.failed_key = None;
        self.failed_source = None;
        self.in_flight_key = None;
        self.rx = None;
    }

    pub fn sync(
        &mut self,
        ctx: &egui::Context,
        ui_cfg: &UiAppearanceConfig,
        active_entry: Option<&LibraryEntry>,
    ) {
        if ui_cfg.background_mode == UiBackgroundMode::Solid || ui_cfg.reduce_transparency {
            if self.has_state() {
                self.clear();
            }
            return;
        }
        let Some(source_path) = resolve_backdrop_source(ui_cfg, active_entry) else {
            if self.has_state() {
                self.clear();
            }
            return;
        };
        let Some(mtime_secs) = valid_backdrop_mtime_secs(&source_path) else {
            if self.has_state() {
                self.clear();
            }
            return;
        };
        let blur_strength = ui_cfg.blur_strength.min(MAX_UI_BLUR_STRENGTH);
        let key = BackdropKey {
            source_path,
            mtime_secs,
            blur_strength,
        };
        if self.active_key.as_ref() == Some(&key) && self.texture.is_some() {
            return;
        }
        if self
            .failed_source
            .as_ref()
            .is_some_and(|(p, m)| p == &key.source_path && *m == key.mtime_secs)
        {
            return;
        }
        if self.failed_key.as_ref() == Some(&key) || self.in_flight_key.as_ref() == Some(&key) {
            return;
        }
        self.spawn_decode(ctx, key);
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let Some(rx) = self.rx.take() else {
            return false;
        };
        let mut updated = false;
        let mut disconnected = false;
        let mut latest_msg: Option<BackdropMessage> = None;
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    if msg.generation == self.generation {
                        latest_msg = Some(msg);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if let Some(msg) = latest_msg {
            self.in_flight_key = None;
            self.in_flight_cancel = None;
            if let Some(image) = msg.image {
                let handle =
                    ctx.load_texture("vela_ui_backdrop", image, egui::TextureOptions::LINEAR);
                self.active_key = Some(msg.key.clone());
                self.texture = Some((msg.key, handle));
                self.failed_key = None;
                self.failed_source = None;
            } else {
                // Release any stale backdrop so a broken selection never displays an older image.
                self.texture = None;
                self.active_key = None;
                self.failed_source = Some((msg.key.source_path.clone(), msg.key.mtime_secs));
                self.failed_key = Some(msg.key);
            }
            updated = true;
        } else if disconnected {
            self.in_flight_cancel = None;
            self.failed_key = self.in_flight_key.take();
        } else {
            self.rx = Some(rx);
        }
        updated
    }

    fn spawn_decode(&mut self, ctx: &egui::Context, key: BackdropKey) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        if let Some(prev_cancel) = self.in_flight_cancel.take() {
            prev_cancel.store(true, Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.in_flight_cancel = Some(Arc::clone(&cancel));
        self.in_flight_key = Some(key.clone());
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let repaint_ctx = ctx.clone();
        let spawned = thread::Builder::new()
            .name("vela-backdrop".to_string())
            .spawn(move || {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                let image = load_and_blur_backdrop_cancellable(
                    &key.source_path,
                    key.blur_strength,
                    &cancel,
                );
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                if tx
                    .send(BackdropMessage {
                        generation,
                        key,
                        image,
                    })
                    .is_ok()
                {
                    repaint_ctx.request_repaint();
                }
            });
        if spawned.is_err() {
            self.failed_key = self.in_flight_key.take();
            self.in_flight_cancel = None;
            self.rx = None;
        }
    }
}

/// Resolves the static image path for the UI backdrop without ever decoding video streams.
pub fn resolve_backdrop_source(
    ui_cfg: &UiAppearanceConfig,
    active_entry: Option<&LibraryEntry>,
) -> Option<PathBuf> {
    if ui_cfg.reduce_transparency {
        return None;
    }
    match ui_cfg.background_mode {
        UiBackgroundMode::Solid => None,
        UiBackgroundMode::SyncWallpaper => {
            let entry = active_entry?;
            entry
                .preview_path
                .as_ref()
                .filter(|p| p.is_file())
                .cloned()
                .or_else(|| {
                    (entry.kind == PackageKind::Image && entry.source_path.is_file())
                        .then(|| entry.source_path.clone())
                })
        }
        UiBackgroundMode::CustomImage => ui_cfg
            .custom_background_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_file()),
    }
}

fn valid_backdrop_mtime_secs(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BACKDROP_FILE_BYTES {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(mtime)
}

/// Decodes, downscales to `<= BACKDROP_MAX_DIM`, and applies Gaussian blur off the UI thread.
#[cfg(test)]
pub fn load_and_blur_backdrop(path: &Path, blur_strength: u8) -> Option<egui::ColorImage> {
    let never = AtomicBool::new(false);
    load_and_blur_backdrop_cancellable(path, blur_strength, &never)
}

pub fn load_and_blur_backdrop_cancellable(
    path: &Path,
    blur_strength: u8,
    cancel: &AtomicBool,
) -> Option<egui::ColorImage> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_BACKDROP_DIMENSION);
    limits.max_image_height = Some(MAX_BACKDROP_DIMENSION);
    limits.max_alloc = Some(MAX_BACKDROP_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let scaled = if decoded.width() > BACKDROP_MAX_DIM || decoded.height() > BACKDROP_MAX_DIM {
        decoded.thumbnail(BACKDROP_MAX_DIM, BACKDROP_MAX_DIM)
    } else {
        decoded
    };
    let rgba = scaled.into_rgba8();
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let sigma = f32::from(blur_strength.min(MAX_UI_BLUR_STRENGTH));
    let final_buf = if sigma > 0.0 {
        imageops::blur(&rgba, sigma)
    } else {
        rgba
    };
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let size = [final_buf.width() as usize, final_buf.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        final_buf.as_raw(),
    ))
}

/// Computes centered aspect-fill (cover) UV coordinates without stretching the backdrop image.
pub fn cover_uv_rect(tex_size: Vec2, target_size: Vec2) -> Rect {
    let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    if !tex_size.x.is_finite()
        || !tex_size.y.is_finite()
        || !target_size.x.is_finite()
        || !target_size.y.is_finite()
        || tex_size.x <= 0.0
        || tex_size.y <= 0.0
        || target_size.x <= 0.0
        || target_size.y <= 0.0
    {
        return full;
    }
    let tex_aspect = tex_size.x / tex_size.y;
    let target_aspect = target_size.x / target_size.y;
    if tex_aspect > target_aspect {
        let span = (target_aspect / tex_aspect).clamp(0.0, 1.0);
        let pad = (1.0 - span) * 0.5;
        Rect::from_min_max(Pos2::new(pad, 0.0), Pos2::new(1.0 - pad, 1.0))
    } else {
        let span = (tex_aspect / target_aspect).clamp(0.0, 1.0);
        let pad = (1.0 - span) * 0.5;
        Rect::from_min_max(Pos2::new(0.0, pad), Pos2::new(1.0, 1.0 - pad))
    }
}

pub fn scrim_color(mode: ThemeMode, scrim_opacity: u8) -> Color32 {
    let clamped = scrim_opacity.clamp(MIN_UI_SCRIM_OPACITY, MAX_UI_SCRIM_OPACITY);
    let alpha = ((f32::from(clamped) / 100.0) * 255.0).round() as u8;
    let (r, g, b) = match mode {
        ThemeMode::Dark => DARK_SCRIM_RGB,
        ThemeMode::Light => LIGHT_SCRIM_RGB,
    };
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

/// Paints the full-bleed backdrop image and adaptive scrim directly onto the caller's root painter
/// (guaranteed on `LayerId::background()` strictly beneath all panels on every frame).
///
/// In `Solid` mode, when `reduce_transparency` is set, or when no texture is ready yet, nothing
/// extra is drawn so the panels render cleanly without a redundant full-viewport cover rectangle.
pub fn paint_backdrop(
    painter: &egui::Painter,
    rect: Rect,
    mode: ThemeMode,
    ui_cfg: &UiAppearanceConfig,
    texture: Option<&egui::TextureHandle>,
) {
    if ui_cfg.background_mode == UiBackgroundMode::Solid || ui_cfg.reduce_transparency {
        return;
    }
    let Some(tex) = texture else {
        return;
    };
    let p = painter.with_clip_rect(rect);
    let palette = Palette::for_mode(mode);
    p.rect_filled(rect, 0.0, palette.window_bg);
    let uv = cover_uv_rect(tex.resolution_vec2(), rect.size());
    p.image(tex.id(), rect, uv, Color32::WHITE);
    p.rect_filled(rect, 0.0, scrim_color(mode, ui_cfg.scrim_opacity));
}

#[cfg(test)]
mod tests {
    use super::*;

    impl BackdropState {
        pub(crate) fn set_test_texture(
            &mut self,
            source_path: PathBuf,
            blur_strength: u8,
            handle: egui::TextureHandle,
        ) {
            let key = BackdropKey {
                source_path,
                mtime_secs: 0,
                blur_strength,
            };
            self.active_key = Some(key.clone());
            self.texture = Some((key, handle));
        }
    }

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn cover_uv_rect_center_crops_wider_and_taller_images() {
        // 16:9 texture inside a 1:1 viewport crops horizontally to center 9/16.
        let wide_uv = cover_uv_rect(Vec2::new(1600.0, 900.0), Vec2::new(500.0, 500.0));
        assert!(approx_eq(wide_uv.min.y, 0.0));
        assert!(approx_eq(wide_uv.max.y, 1.0));
        assert!(approx_eq(wide_uv.width(), 9.0 / 16.0));
        assert!(approx_eq(wide_uv.center().x, 0.5));

        // 9:16 texture inside a 16:9 viewport crops vertically around center.
        let tall_uv = cover_uv_rect(Vec2::new(900.0, 1600.0), Vec2::new(1600.0, 900.0));
        assert!(approx_eq(tall_uv.min.x, 0.0));
        assert!(approx_eq(tall_uv.max.x, 1.0));
        assert!(approx_eq(tall_uv.height(), (9.0 / 16.0) / (16.0 / 9.0)));
        assert!(approx_eq(tall_uv.center().y, 0.5));

        // Same aspect ratio yields full UV.
        let same_uv = cover_uv_rect(Vec2::new(640.0, 360.0), Vec2::new(1280.0, 720.0));
        assert!(approx_eq(same_uv.min.x, 0.0));
        assert!(approx_eq(same_uv.max.x, 1.0));
        assert!(approx_eq(same_uv.min.y, 0.0));
        assert!(approx_eq(same_uv.max.y, 1.0));

        // Degenerate or non-finite inputs safely fall back to full UV.
        for bad in [
            (Vec2::ZERO, Vec2::new(100.0, 100.0)),
            (Vec2::new(100.0, 100.0), Vec2::new(0.0, 50.0)),
            (Vec2::new(f32::NAN, 100.0), Vec2::new(100.0, 100.0)),
        ] {
            assert_eq!(
                cover_uv_rect(bad.0, bad.1),
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
            );
        }
    }

    #[test]
    fn scrim_color_uses_adaptive_rgb_and_clamps_opacity() {
        let dark_low = scrim_color(ThemeMode::Dark, 0);
        assert_eq!(
            dark_low,
            Color32::from_rgba_unmultiplied(
                DARK_SCRIM_RGB.0,
                DARK_SCRIM_RGB.1,
                DARK_SCRIM_RGB.2,
                51
            )
        );
        assert_eq!(dark_low.a(), 51); // 20%

        let light_high = scrim_color(ThemeMode::Light, 200);
        assert_eq!(
            light_high,
            Color32::from_rgba_unmultiplied(
                LIGHT_SCRIM_RGB.0,
                LIGHT_SCRIM_RGB.1,
                LIGHT_SCRIM_RGB.2,
                242
            )
        );
        assert_eq!(light_high.a(), 242); // 95%
    }

    #[test]
    fn resolve_backdrop_source_respects_mode_and_reduce_transparency() {
        let tmp =
            std::env::temp_dir().join(format!("vela_backdrop_test_{}_{}", std::process::id(), 0));
        let _ = fs::create_dir_all(&tmp);
        let img = tmp.join("bg.png");
        fs::write(&img, b"fake").ok();

        let mut cfg = UiAppearanceConfig::default();
        assert_eq!(resolve_backdrop_source(&cfg, None), None);

        cfg.background_mode = UiBackgroundMode::CustomImage;
        cfg.custom_background_path = Some(img.to_string_lossy().into_owned());
        assert_eq!(resolve_backdrop_source(&cfg, None), Some(img.clone()));

        cfg.reduce_transparency = true;
        assert_eq!(resolve_backdrop_source(&cfg, None), None);

        // Deleted/non-existent custom image must resolve to None cleanly without retrying.
        cfg.reduce_transparency = false;
        let _ = fs::remove_file(&img);
        assert_eq!(resolve_backdrop_source(&cfg, None), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn load_and_blur_backdrop_downscales_preserving_aspect() {
        let tmp =
            std::env::temp_dir().join(format!("vela_backdrop_blur_{}_{}", std::process::id(), 0));
        let _ = fs::create_dir_all(&tmp);
        let img_path = tmp.join("wide.png");
        let src = image::RgbaImage::from_pixel(1280, 720, image::Rgba([60, 120, 200, 255]));
        if src.save(&img_path).is_ok() {
            let sharp = load_and_blur_backdrop(&img_path, 0);
            assert!(sharp.is_some());
            if let Some(ci) = sharp {
                assert!(ci.resolution()[0] <= BACKDROP_MAX_DIM as usize);
                assert!(ci.resolution()[1] <= BACKDROP_MAX_DIM as usize);
                assert_eq!(ci.resolution()[0], 640);
                assert_eq!(ci.resolution()[1], 360);
            }
            let blurred = load_and_blur_backdrop(&img_path, 8);
            assert!(blurred.is_some());
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn clear_cancels_in_flight_worker_and_releases_texture() {
        let ctx = egui::Context::default();
        let img = egui::ColorImage::from_rgba_unmultiplied([8, 8], &[120u8; 8 * 8 * 4]);
        let tex = ctx.load_texture("cancel_test", img, egui::TextureOptions::LINEAR);
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx, rx) = mpsc::channel();

        let mut state = BackdropState::default();
        state.set_test_texture(PathBuf::from("a.png"), 4, tex);
        state.in_flight_cancel = Some(Arc::clone(&cancel));
        state.in_flight_key = Some(BackdropKey {
            source_path: PathBuf::from("a.png"),
            mtime_secs: 1,
            blur_strength: 8,
        });
        state.rx = Some(rx);

        state.clear();
        assert!(cancel.load(Ordering::Acquire));
        assert!(state.texture().is_none());
        assert!(!state.has_state());
    }

    #[test]
    fn poll_disconnected_channel_records_failed_key_and_prevents_respawn() {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel::<BackdropMessage>();
        drop(tx);

        let key = BackdropKey {
            source_path: PathBuf::from("panic.png"),
            mtime_secs: 7,
            blur_strength: 4,
        };
        let mut state = BackdropState {
            in_flight_key: Some(key.clone()),
            rx: Some(rx),
            generation: 1,
            ..Default::default()
        };

        assert!(!state.poll(&ctx));
        assert_eq!(state.failed_key.as_ref(), Some(&key));
        assert!(state.in_flight_key.is_none());
        assert!(state.rx.is_none());
    }

    #[test]
    fn corrupt_image_records_failed_source_and_skips_retry_across_blur_changes() {
        let tmp =
            std::env::temp_dir().join(format!("vela_backdrop_corrupt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let bad_img = tmp.join("bad.png");
        fs::write(&bad_img, b"not a valid image").unwrap();

        let ctx = egui::Context::default();
        let cfg_b0 = UiAppearanceConfig {
            background_mode: UiBackgroundMode::CustomImage,
            custom_background_path: Some(bad_img.to_string_lossy().into_owned()),
            blur_strength: 0,
            ..Default::default()
        };
        let mtime = valid_backdrop_mtime_secs(&bad_img).unwrap();
        let mut state = BackdropState::default();
        let stale_tex = ctx.load_texture(
            "stale",
            egui::ColorImage::from_rgba_unmultiplied([4, 4], &[200u8; 4 * 4 * 4]),
            egui::TextureOptions::LINEAR,
        );
        state.set_test_texture(PathBuf::from("old.png"), 0, stale_tex);

        let key0 = BackdropKey {
            source_path: bad_img.clone(),
            mtime_secs: mtime,
            blur_strength: 0,
        };
        let (tx, rx) = mpsc::channel();
        tx.send(BackdropMessage {
            generation: 1,
            key: key0,
            image: None,
        })
        .unwrap();
        state.generation = 1;
        state.rx = Some(rx);
        assert!(state.poll(&ctx));
        assert!(state.texture().is_none());
        assert_eq!(
            state.failed_source.as_ref(),
            Some(&(bad_img.clone(), mtime))
        );

        let gen_after_fail = state.generation;
        for blur in [0u8, 6, 12, 24] {
            let mut cfg = cfg_b0.clone();
            cfg.blur_strength = blur;
            state.sync(&ctx, &cfg, None);
            assert_eq!(state.generation, gen_after_fail);
            assert!(state.rx.is_none());
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn load_and_blur_respects_cancel_flag_and_rejects_corrupt_file() {
        let tmp = std::env::temp_dir().join(format!("vela_backdrop_cancel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let img = tmp.join("ok.png");
        image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 80, 140, 255]))
            .save(&img)
            .unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(load_and_blur_backdrop_cancellable(&img, 4, &cancelled).is_none());

        let bad = tmp.join("corrupt.png");
        fs::write(&bad, b"garbage").unwrap();
        assert!(load_and_blur_backdrop(&bad, 0).is_none());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sync_does_not_churn_generation_when_empty_or_invalid() {
        let tmp = std::env::temp_dir().join(format!("vela_backdrop_empty_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let empty = tmp.join("empty.png");
        fs::write(&empty, b"").unwrap();

        let ctx = egui::Context::default();
        let cfg = UiAppearanceConfig {
            background_mode: UiBackgroundMode::CustomImage,
            custom_background_path: Some(empty.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let mut state = BackdropState::default();
        for _ in 0..5 {
            state.sync(&ctx, &cfg, None);
        }
        assert_eq!(state.generation, 0);
        let _ = fs::remove_dir_all(&tmp);
    }
}
