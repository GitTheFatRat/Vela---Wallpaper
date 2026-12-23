use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::{AnimationDecoder, ImageFormat};
use vela_core::config::FitMode;

use crate::media::MediaError;

/// Lower bound for animated frame delay so malformed `delay=0` frames cannot spin at 100% CPU.
pub const MIN_FRAME_DELAY: Duration = Duration::from_millis(20);
pub const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub delay: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimatedImage {
    pub frames: Vec<ImageFrame>,
}

impl AnimatedImage {
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    pub fn delays(&self) -> Vec<Duration> {
        self.frames.iter().map(|f| f.delay).collect()
    }
}

fn clamp_frame_delay(raw: Duration) -> Duration {
    if raw.is_zero() {
        DEFAULT_FRAME_DELAY
    } else {
        raw.max(MIN_FRAME_DELAY)
    }
}

fn convert_animation_frames(frames: Vec<image::Frame>) -> Result<AnimatedImage, MediaError> {
    if frames.is_empty() {
        return Err(MediaError::EmptyImage);
    }

    let mut out = Vec::with_capacity(frames.len());
    for frame in frames {
        let (numer, denom) = frame.delay().numer_denom_ms();
        let delay_ms = if denom == 0 {
            0
        } else {
            u64::from(numer) / u64::from(denom)
        };
        let buf = frame.into_buffer();
        out.push(ImageFrame {
            width: buf.width(),
            height: buf.height(),
            rgba: buf.into_raw(),
            delay: clamp_frame_delay(Duration::from_millis(delay_ms)),
        });
    }

    Ok(AnimatedImage { frames: out })
}

fn decode_still_image(bytes: &[u8], format: ImageFormat) -> Result<AnimatedImage, MediaError> {
    let decoded = image::load_from_memory_with_format(bytes, format).map_err(|err| {
        MediaError::ImageDecode {
            reason: err.to_string(),
        }
    })?;
    let rgba = decoded.into_rgba8();
    Ok(AnimatedImage {
        frames: vec![ImageFrame {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
            delay: DEFAULT_FRAME_DELAY,
        }],
    })
}

/// Decodes PNG, JPEG, GIF (animated), or WebP (still/animated) from memory.
pub fn decode_image_bytes(
    bytes: &[u8],
    hint_ext: Option<&str>,
) -> Result<AnimatedImage, MediaError> {
    let format = hint_ext
        .and_then(ImageFormat::from_extension)
        .or_else(|| image::guess_format(bytes).ok())
        .ok_or_else(|| MediaError::ImageDecode {
            reason: "unrecognized image format".to_string(),
        })?;

    match format {
        ImageFormat::Gif => {
            let decoder =
                GifDecoder::new(Cursor::new(bytes)).map_err(|err| MediaError::ImageDecode {
                    reason: err.to_string(),
                })?;
            let frames =
                decoder
                    .into_frames()
                    .collect_frames()
                    .map_err(|err| MediaError::ImageDecode {
                        reason: err.to_string(),
                    })?;
            convert_animation_frames(frames)
        }
        ImageFormat::WebP => {
            let decoder =
                WebPDecoder::new(Cursor::new(bytes)).map_err(|err| MediaError::ImageDecode {
                    reason: err.to_string(),
                })?;
            if decoder.has_animation() {
                let frames = decoder.into_frames().collect_frames().map_err(|err| {
                    MediaError::ImageDecode {
                        reason: err.to_string(),
                    }
                })?;
                convert_animation_frames(frames)
            } else {
                decode_still_image(bytes, ImageFormat::WebP)
            }
        }
        ImageFormat::Png | ImageFormat::Jpeg => decode_still_image(bytes, format),
        other => Err(MediaError::ImageDecode {
            reason: format!("unsupported image format: {other:?}"),
        }),
    }
}

/// Reads and decodes an image file from disk.
pub fn decode_image_file(path: &Path) -> Result<AnimatedImage, MediaError> {
    let bytes = fs::read(path).map_err(|source| MediaError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let ext = path.extension().and_then(|e| e.to_str());
    decode_image_bytes(&bytes, ext)
}

/// Loops through animated image frame indices while enforcing `MIN_FRAME_DELAY`.
#[derive(Debug, Clone)]
pub struct FrameScheduler {
    delays: Vec<Duration>,
    index: usize,
    elapsed_in_frame: Duration,
}

impl FrameScheduler {
    pub fn new(raw_delays: Vec<Duration>) -> Self {
        let delays = if raw_delays.is_empty() {
            vec![DEFAULT_FRAME_DELAY]
        } else {
            raw_delays.into_iter().map(clamp_frame_delay).collect()
        };
        Self {
            delays,
            index: 0,
            elapsed_in_frame: Duration::ZERO,
        }
    }

    pub fn current_index(&self) -> usize {
        self.index
    }

    pub fn time_until_next(&self) -> Duration {
        let target = self.delays[self.index];
        target.saturating_sub(self.elapsed_in_frame)
    }

    /// Advances playback by `delta`, wrapping cleanly across multiple frames or loops.
    pub fn advance(&mut self, delta: Duration) -> usize {
        if self.delays.len() <= 1 || delta.is_zero() {
            return self.index;
        }

        let cycle: Duration = self.delays.iter().copied().sum();
        let cycle_ns = cycle.as_nanos();
        let mut remaining_ns = self.elapsed_in_frame.as_nanos() + delta.as_nanos();
        if cycle_ns > 0 {
            remaining_ns %= cycle_ns;
        }

        let mut remaining = Duration::from_nanos(remaining_ns.min(u64::MAX as u128) as u64);
        while remaining >= self.delays[self.index] {
            remaining -= self.delays[self.index];
            self.index = (self.index + 1) % self.delays.len();
        }
        self.elapsed_in_frame = remaining;
        self.index
    }
}

/// Computes `[scale_x, scale_y, offset_x, offset_y]` for fragment UV sampling `uv * scale + offset`.
///
/// For `Fit` and `Center`, out-of-range UVs outside `[0.0, 1.0]` represent letterbox/margin area.
pub fn compute_fit_uv_transform(
    media_w: u32,
    media_h: u32,
    surface_w: u32,
    surface_h: u32,
    fit_mode: FitMode,
) -> [f32; 4] {
    let mw = media_w.clamp(1, 16_384) as f32;
    let mh = media_h.clamp(1, 16_384) as f32;
    let sw = surface_w.clamp(1, 16_384) as f32;
    let sh = surface_h.clamp(1, 16_384) as f32;

    let (scale_x, scale_y) = match fit_mode {
        FitMode::Stretch => (1.0, 1.0),
        FitMode::Fill => {
            let media_aspect = mw / mh;
            let surface_aspect = sw / sh;
            if surface_aspect > media_aspect {
                (1.0, media_aspect / surface_aspect)
            } else {
                (surface_aspect / media_aspect, 1.0)
            }
        }
        FitMode::Fit => {
            let media_aspect = mw / mh;
            let surface_aspect = sw / sh;
            if surface_aspect > media_aspect {
                (surface_aspect / media_aspect, 1.0)
            } else {
                (1.0, media_aspect / surface_aspect)
            }
        }
        FitMode::Center => (sw / mw, sh / mh),
    };

    let clean = |v: f32| {
        if !v.is_finite() || v == 0.0 {
            0.0
        } else {
            v
        }
    };
    let offset_x = clean((1.0 - scale_x) * 0.5);
    let offset_y = clean((1.0 - scale_y) * 0.5);
    [clean(scale_x), clean(scale_y), offset_x, offset_y]
}

/// Uploads an RGBA `ImageFrame` into a `wgpu::Texture` and returns `(texture, view)`.
pub fn upload_frame_to_wgpu(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    frame: &ImageFrame,
) -> (wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width: frame.width.max(1),
        height: frame.height.max(1),
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });

    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &frame.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * size.width),
            rows_per_image: Some(size.height),
        },
        size,
    );

    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[cfg(test)]
mod tests {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Rgba, RgbaImage};

    use super::*;

    #[test]
    fn decodes_synthetic_png_from_memory() {
        let mut img = RgbaImage::new(2, 2);
        img.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();

        let decoded = decode_image_bytes(&bytes, Some("png")).unwrap();
        assert!(!decoded.is_animated());
        assert_eq!(decoded.frames[0].width, 2);
        assert_eq!(decoded.frames[0].height, 2);
        assert_eq!(&decoded.frames[0].rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn decodes_synthetic_gif_and_clamps_zero_delay() {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let f1 = image::Frame::from_parts(
                RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(0, 1),
            );
            let f2 = image::Frame::from_parts(
                RgbaImage::from_pixel(2, 2, Rgba([40, 50, 60, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(5, 1),
            );
            encoder.encode_frame(f1).unwrap();
            encoder.encode_frame(f2).unwrap();
        }

        let decoded = decode_image_bytes(&bytes, Some("gif")).unwrap();
        assert!(decoded.is_animated());
        assert_eq!(decoded.frames.len(), 2);
        assert_eq!(decoded.frames[0].delay, DEFAULT_FRAME_DELAY);
        assert!(decoded.frames[1].delay >= MIN_FRAME_DELAY);
    }

    #[test]
    fn frame_scheduler_loops_and_clamps_zero_delays() {
        let mut scheduler = FrameScheduler::new(vec![
            Duration::ZERO,
            Duration::from_millis(50),
            Duration::from_millis(50),
        ]);
        assert_eq!(scheduler.current_index(), 0);
        // Frame 0 clamped to 100ms.
        assert_eq!(scheduler.advance(Duration::from_millis(90)), 0);
        assert_eq!(scheduler.advance(Duration::from_millis(20)), 1);
        assert_eq!(scheduler.advance(Duration::from_millis(50)), 2);
        // Wraps around full 200ms cycle.
        assert_eq!(scheduler.advance(Duration::from_millis(450)), 0);
    }

    #[test]
    fn computes_fit_uv_transform_for_all_modes() {
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-4;

        // Stretch always uses full UV space.
        assert_eq!(
            compute_fit_uv_transform(1920, 1080, 2560, 1080, FitMode::Stretch),
            [1.0, 1.0, 0.0, 0.0]
        );

        // Fill 16:9 media on wider 21:9 (2520x1080): crops top/bottom.
        let fill = compute_fit_uv_transform(1920, 1080, 2520, 1080, FitMode::Fill);
        assert!(approx(fill[0], 1.0));
        assert!(fill[1] < 1.0);
        assert!(approx(fill[2], 0.0));
        assert!(approx(fill[3], (1.0 - fill[1]) * 0.5));

        // Fit 16:9 media on wider 21:9: pillarboxes left/right (scale_x > 1.0).
        let fit = compute_fit_uv_transform(1920, 1080, 2520, 1080, FitMode::Fit);
        assert!(fit[0] > 1.0);
        assert!(approx(fit[1], 1.0));
        assert!(fit[2] < 0.0);

        // Center 960x540 media inside 1920x1080: exact 2x UV range centered.
        let center = compute_fit_uv_transform(960, 540, 1920, 1080, FitMode::Center);
        assert!(approx(center[0], 2.0));
        assert!(approx(center[1], 2.0));
        assert!(approx(center[2], -0.5));
        assert!(approx(center[3], -0.5));
    }

    #[test]
    fn qa_r2_junk_empty_truncated_and_huge_header_images_do_not_panic() {
        // Text renamed to .png/.gif/.webp and 0-byte payloads must fail cleanly.
        for ext in ["png", "gif", "webp", "jpg"] {
            assert!(decode_image_bytes(b"hello world text", Some(ext)).is_err());
            assert!(decode_image_bytes(b"", Some(ext)).is_err());
        }
        // Valid PNG signature + truncated IHDR.
        let trunc_png = [
            137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        assert!(decode_image_bytes(&trunc_png, Some("png")).is_err());
        // Corrupt GIF header.
        assert!(decode_image_bytes(b"GIF89a\xff\xff\xff\xff\xff", Some("gif")).is_err());
        // Crafted PNG claiming 65535x65535 dimensions (must reject via limits, not OOM/panic).
        let mut huge_png = vec![137u8, 80, 78, 71, 13, 10, 26, 10];
        huge_png.extend_from_slice(&13u32.to_be_bytes());
        huge_png.extend_from_slice(b"IHDR");
        huge_png.extend_from_slice(&65535u32.to_be_bytes());
        huge_png.extend_from_slice(&65535u32.to_be_bytes());
        huge_png.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        huge_png.extend_from_slice(&[0, 0, 0, 0]); // dummy CRC
        assert!(decode_image_bytes(&huge_png, Some("png")).is_err());
    }

    #[test]
    fn qa_r2_1x1_png_and_edge_aspect_fit_transforms() {
        let mut png_1x1 = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut Cursor::new(&mut png_1x1), ImageFormat::Png)
            .expect("encode 1x1 png");
        let img = decode_image_bytes(&png_1x1, Some("png")).expect("decode 1x1 png");
        assert_eq!(img.frames[0].width, 1);
        assert_eq!(img.frames[0].height, 1);

        // Odd, portrait, and ultrawide transforms must stay finite for every FitMode.
        for (mw, mh) in [(639, 359), (1921, 1081), (1080, 1920), (3440, 1440), (1, 1)] {
            for mode in [
                FitMode::Fill,
                FitMode::Fit,
                FitMode::Stretch,
                FitMode::Center,
            ] {
                let uv = compute_fit_uv_transform(mw, mh, 1920, 1080, mode);
                assert!(uv
                    .iter()
                    .all(|v| v.is_finite() && *v != 0.0 || uv[2] == 0.0 || uv[3] == 0.0));
                assert!(uv[0] > 0.0 && uv[1] > 0.0);
            }
        }
    }

    #[test]
    fn truth_r4_decodes_jpg_static_webp_and_animated_webp_frames() {
        // Synthetic JPG
        let mut jpg = Vec::new();
        image::RgbImage::from_pixel(8, 8, image::Rgb([30, 140, 220]))
            .write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
            .expect("encode jpg");
        let dec_jpg = decode_image_bytes(&jpg, Some("jpg")).expect("decode jpg");
        assert_eq!(dec_jpg.frames.len(), 1);
        assert_eq!(dec_jpg.frames[0].width, 8);

        // Synthetic static WebP
        let mut webp = Vec::new();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 80, 40, 255]))
            .write_to(&mut Cursor::new(&mut webp), ImageFormat::WebP)
            .expect("encode webp");
        let dec_webp = decode_image_bytes(&webp, Some("webp")).expect("decode webp");
        assert_eq!(dec_webp.frames.len(), 1);
        assert!(!dec_webp.is_animated());

        // Real animated WebP generated in %TEMP% via read-only ffmpeg if present.
        let ffmpeg = Path::new(r"C:\Users\gitth\Desktop\vela-portable\tools\ffmpeg\bin\ffmpeg.exe");
        if !ffmpeg.is_file() {
            println!("SKIP_ANIM_WEBP: ffmpeg not present");
            return;
        }
        let dir = std::env::temp_dir().join(format!("vela_tr4_webp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let out = dir.join("anim.webp");
        let status = std::process::Command::new(ffmpeg)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=32x32:r=10:d=0.4",
                "-loop",
                "0",
            ])
            .arg(&out)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "ffmpeg anim webp encode failed");
        let anim = decode_image_file(&out).expect("decode anim webp");
        let _ = fs::remove_dir_all(&dir);
        println!(
            "ANIM_WEBP: frames={} animated={} delays={:?}",
            anim.frames.len(),
            anim.is_animated(),
            anim.delays()
        );
        assert!(anim.is_animated() && anim.frames.len() >= 3);
        let mut sched = FrameScheduler::new(anim.delays());
        let i0 = sched.current_index();
        let i1 = sched.advance(anim.delays()[0]);
        assert_ne!(i0, i1, "animated WebP scheduler must advance past frame 0");
    }

    #[test]
    fn sl_r17_fit_mode_extreme_aspects_and_zero_max_bounds() {
        let dims = [
            (1000, 10, 10, 1000),
            (10, 1000, 1000, 10),
            (1, 1, 3440, 1440),
            (0, 0, 0, 0),
            (u32::MAX, u32::MAX, 1, u32::MAX),
            (1920, 1080, 1080, 1920),
        ];
        for (mw, mh, sw, sh) in dims {
            for mode in [
                FitMode::Fill,
                FitMode::Fit,
                FitMode::Stretch,
                FitMode::Center,
            ] {
                let uv = compute_fit_uv_transform(mw, mh, sw, sh, mode);
                for (idx, v) in uv.iter().enumerate() {
                    assert!(
                        v.is_finite(),
                        "non-finite UV[{idx}] for ({mw}x{mh}->{sw}x{sh},{mode:?}): {uv:?}"
                    );
                    if *v == 0.0 {
                        assert_eq!(
                            v.to_bits(),
                            0,
                            "negative zero UV[{idx}] for ({mw}x{mh}->{sw}x{sh},{mode:?})"
                        );
                    }
                }
            }
        }
        // Changing target resolution recomputes UV accurately (landscape -> portrait -> ultrawide).
        let uv_land = compute_fit_uv_transform(1920, 1080, 1920, 1080, FitMode::Fill);
        let uv_port = compute_fit_uv_transform(1920, 1080, 1080, 1920, FitMode::Fill);
        let uv_uw = compute_fit_uv_transform(1920, 1080, 3440, 1440, FitMode::Fill);
        assert_eq!(uv_land, [1.0, 1.0, 0.0, 0.0]);
        assert!(uv_port[0] < 0.4 && uv_port[1] == 1.0);
        assert!(uv_uw[0] == 1.0 && uv_uw[1] < 0.8);
    }
}
