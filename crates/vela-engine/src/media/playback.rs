use std::time::Duration;

pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 2.0;
pub const MAX_UNIFORM_TEX_DIM: u32 = 16_384;

fn clean_f32(value: f32, lo: f32, hi: f32, default_val: f32) -> f32 {
    let out = if value.is_finite() {
        value.clamp(lo, hi)
    } else {
        default_val
    };
    if out == 0.0 {
        0.0
    } else {
        out
    }
}

fn clean_uv_transform(uv: [f32; 4]) -> [f32; 4] {
    let fallback = [1.0, 1.0, 0.0, 0.0];
    let mut out = fallback;
    for i in 0..4 {
        let v = uv[i];
        out[i] = if v.is_finite() {
            let c = v.clamp(-1024.0, 1024.0);
            if c == 0.0 {
                0.0
            } else {
                c
            }
        } else {
            fallback[i]
        };
    }
    out
}

#[allow(dead_code)]
pub const POST_PASS_SHADER_SOURCE: &str = include_str!("../renderer/post_pass.wgsl");

/// Clamps playback speed into `0.5x..=2.0x`; non-finite values reset to `1.0`.
pub fn clamp_speed(speed: f32) -> f32 {
    if !speed.is_finite() {
        return 1.0;
    }
    speed.clamp(MIN_SPEED, MAX_SPEED)
}

/// Computes effective video frame display interval scaled by playback speed (`0.5x..=2.0x`).
pub fn compute_video_frame_interval(fps: u32, speed: f32) -> Duration {
    let eff_fps = f64::from(fps.max(1)) * f64::from(clamp_speed(speed));
    Duration::from_secs_f64(1.0 / eff_fps.max(0.5))
}

/// Mirrors `post_pass.wgsl` sRGB color grading (brightness, contrast around 0.5 sRGB, saturation).
#[cfg_attr(not(test), allow(dead_code))]
pub fn apply_color_grade_srgb(srgb: [f32; 3], params: PostProcessParams) -> [f32; 3] {
    let p = params.normalized();
    let mut c = [
        (srgb[0] + p.brightness - 0.5) * p.contrast + 0.5,
        (srgb[1] + p.brightness - 0.5) * p.contrast + 0.5,
        (srgb[2] + p.brightness - 0.5) * p.contrast + 0.5,
    ];
    let luma = c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
    for ch in &mut c {
        let sat = luma + (*ch - luma) * p.saturation;
        *ch = (sat * (1.0 - p.dim)).clamp(0.0, 1.0);
    }
    c
}

/// Mirrors `post_pass.wgsl` 5-tap CAS formula for one channel (`c`, `n`, `s`, `e`, `w`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn apply_cas_channel(c: f32, n: f32, s_px: f32, e: f32, w: f32, strength: f32) -> f32 {
    let s = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if s <= 0.001 {
        return c;
    }
    let min_v = c.min(n.min(s_px).min(e.min(w)));
    let max_v = c.max(n.max(s_px).max(e.max(w)));
    let amp = (min_v.min(1.0 - max_v) / max_v.max(0.0001))
        .clamp(0.0, 1.0)
        .sqrt();
    let weight = -0.22 * s * amp;
    let sharp = (c + (n + s_px + e + w) * weight) / (1.0 + 4.0 * weight).max(0.0001);
    let margin = 0.06 * s;
    sharp.clamp((min_v - margin).max(0.0), (max_v + margin).min(1.0))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PostProcessParams {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub blur: f32,
    pub dim: f32,
    pub speed: f32,
    pub sharpness: f32,
}

impl Default for PostProcessParams {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            blur: 0.0,
            dim: 0.0,
            speed: 1.0,
            sharpness: 0.0,
        }
    }
}

impl PostProcessParams {
    pub fn normalized(mut self) -> Self {
        self.brightness = clean_f32(self.brightness, -0.5, 0.5, 0.0);
        self.contrast = clean_f32(self.contrast, 0.5, 1.5, 1.0);
        self.saturation = clean_f32(self.saturation, 0.0, 2.0, 1.0);
        self.blur = clean_f32(self.blur, 0.0, 1.0, 0.0);
        self.dim = clean_f32(self.dim, 0.0, 1.0, 0.0);
        self.speed = clamp_speed(self.speed);
        self.sharpness = clean_f32(self.sharpness, 0.0, 1.0, 0.0);
        self
    }

    /// Packs `PostUniforms` (`uv_a`, `uv_b`, `color_params`, `fx_params`, `sharpen_params`) into 80 LE bytes.
    pub fn to_uniform_bytes(self, uv_a: [f32; 4], uv_b: [f32; 4], crossfade: f32) -> [u8; 80] {
        self.to_uniform_bytes_full(uv_a, uv_b, crossfade, false, (1920, 1080))
    }

    /// Packs `PostUniforms` with `fx_params.w = 1.0` when binding NV12 `Y` + `UV` planes.
    pub fn to_uniform_bytes_with_mode(
        self,
        uv_a: [f32; 4],
        uv_b: [f32; 4],
        crossfade: f32,
        is_nv12: bool,
    ) -> [u8; 80] {
        self.to_uniform_bytes_full(uv_a, uv_b, crossfade, is_nv12, (1920, 1080))
    }

    /// Packs all 5 `vec4<f32>` uniform slots (80 bytes, 16-byte aligned) including CAS texel step.
    pub fn to_uniform_bytes_full(
        self,
        uv_a: [f32; 4],
        uv_b: [f32; 4],
        crossfade: f32,
        is_nv12: bool,
        tex_size: (u32, u32),
    ) -> [u8; 80] {
        self.to_uniform_bytes_with_yuv(uv_a, uv_b, crossfade, is_nv12, tex_size, false, false)
    }

    /// Packs `PostUniforms` including `yuv_bt601` (bit 0) and `yuv_full_range` (bit 1) in `sharpen_params.w`.
    #[allow(clippy::too_many_arguments)]
    pub fn to_uniform_bytes_with_yuv(
        self,
        uv_a: [f32; 4],
        uv_b: [f32; 4],
        crossfade: f32,
        is_nv12: bool,
        tex_size: (u32, u32),
        is_bt601: bool,
        full_range: bool,
    ) -> [u8; 80] {
        let p = self.normalized();
        let ua = clean_uv_transform(uv_a);
        let ub = clean_uv_transform(uv_b);
        let cf = clean_f32(crossfade, 0.0, 1.0, 0.0);
        let texel_w = 1.0 / (tex_size.0.clamp(1, MAX_UNIFORM_TEX_DIM) as f32);
        let texel_h = 1.0 / (tex_size.1.clamp(1, MAX_UNIFORM_TEX_DIM) as f32);
        let yuv_flags = (u32::from(is_bt601) | (u32::from(full_range) << 1)) as f32;
        let values: [f32; 20] = [
            ua[0],
            ua[1],
            ua[2],
            ua[3],
            ub[0],
            ub[1],
            ub[2],
            ub[3],
            p.brightness,
            p.contrast,
            p.saturation,
            p.dim,
            cf,
            p.blur,
            p.speed,
            if is_nv12 { 1.0 } else { 0.0 },
            p.sharpness,
            texel_w,
            texel_h,
            yuv_flags,
        ];

        let mut bytes = [0u8; 80];
        for (idx, value) in values.iter().enumerate() {
            let offset = idx * 4;
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackTick {
    pub position: Duration,
    pub looped: bool,
    pub crossfade_progress: f32,
}

/// Pure playback clock tracking loop position, clamped speed, and crossfade progress.
#[derive(Debug, Clone)]
pub struct PlaybackClock {
    position: Duration,
    media_duration: Duration,
    speed: f32,
    crossfade_elapsed: Duration,
    crossfade_duration: Duration,
}

impl PlaybackClock {
    pub fn new(media_duration: Duration, speed: f32, crossfade_duration: Duration) -> Self {
        Self {
            position: Duration::ZERO,
            media_duration,
            speed: clamp_speed(speed),
            crossfade_elapsed: crossfade_duration,
            crossfade_duration,
        }
    }

    pub fn set_speed(&mut self, speed: f32) {
        self.speed = clamp_speed(speed);
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    pub fn trigger_crossfade(&mut self, duration: Duration) {
        self.crossfade_duration = duration;
        self.crossfade_elapsed = Duration::ZERO;
    }

    pub fn crossfade_progress(&self) -> f32 {
        if self.crossfade_duration.is_zero() {
            return 1.0;
        }
        (self.crossfade_elapsed.as_secs_f32() / self.crossfade_duration.as_secs_f32())
            .clamp(0.0, 1.0)
    }

    pub fn advance(&mut self, wall_delta: Duration) -> PlaybackTick {
        let scaled_ns = ((wall_delta.as_nanos() as f64) * f64::from(self.speed)).max(0.0);
        let scaled = Duration::from_nanos(scaled_ns.min(u64::MAX as f64) as u64);

        let mut looped = false;
        if !self.media_duration.is_zero() {
            let total_ns = self.position.as_nanos() + scaled.as_nanos();
            let dur_ns = self.media_duration.as_nanos();
            if total_ns >= dur_ns {
                looped = true;
            }
            let wrapped = total_ns % dur_ns;
            self.position = Duration::from_nanos(wrapped.min(u64::MAX as u128) as u64);
        } else {
            self.position = self.position.saturating_add(scaled);
        }

        if self.crossfade_elapsed < self.crossfade_duration {
            self.crossfade_elapsed = self
                .crossfade_elapsed
                .saturating_add(wall_delta)
                .min(self.crossfade_duration);
        }

        PlaybackTick {
            position: self.position,
            looped,
            crossfade_progress: self.crossfade_progress(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_speed_and_handles_non_finite_values() {
        assert_eq!(clamp_speed(0.1), 0.5);
        assert_eq!(clamp_speed(1.25), 1.25);
        assert_eq!(clamp_speed(5.0), 2.0);
        assert_eq!(clamp_speed(f32::NAN), 1.0);
        assert_eq!(clamp_speed(f32::INFINITY), 1.0);
    }

    #[test]
    fn clock_advances_at_speed_loops_and_tracks_crossfade() {
        let mut clock =
            PlaybackClock::new(Duration::from_secs(10), 2.0, Duration::from_millis(400));
        clock.trigger_crossfade(Duration::from_millis(400));

        let t1 = clock.advance(Duration::from_millis(200));
        assert_eq!(t1.position, Duration::from_millis(400));
        assert!(!t1.looped);
        assert!((t1.crossfade_progress - 0.5).abs() < 1e-4);

        let t2 = clock.advance(Duration::from_millis(200));
        assert_eq!(t2.position, Duration::from_millis(800));
        assert!((t2.crossfade_progress - 1.0).abs() < 1e-4);

        clock.set_speed(0.5);
        let t3 = clock.advance(Duration::from_secs(20));
        assert!(t3.looped);
        assert_eq!(t3.position, Duration::from_millis(800));
    }

    #[test]
    fn uniform_bytes_pack_all_80_bytes_with_normalization() {
        let params = PostProcessParams {
            brightness: 2.0,
            contrast: 0.1,
            saturation: 1.5,
            blur: 0.4,
            dim: 0.2,
            speed: 3.0,
            sharpness: 1.8,
        };
        let bytes = params.to_uniform_bytes_full(
            [1.0, 1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0, 0.0],
            0.75,
            true,
            (1920, 1080),
        );
        assert_eq!(bytes.len() % 16, 0);
        let read = |i: usize| {
            let o = i * 4;
            f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };

        assert_eq!(read(8), 0.5); // brightness clamped
        assert_eq!(read(9), 0.5); // contrast clamped
        assert_eq!(read(10), 1.5); // saturation preserved
        assert_eq!(read(11), 0.2); // dim preserved
        assert_eq!(read(12), 0.75); // crossfade preserved
        assert_eq!(read(13), 0.4); // blur preserved
        assert_eq!(read(14), 2.0); // speed clamped
        assert_eq!(read(15), 1.0); // is_nv12 flag
        assert_eq!(read(16), 1.0); // sharpness clamped to 1.0
        assert!((read(17) - (1.0 / 1920.0)).abs() < 1e-6);
        assert!((read(18) - (1.0 / 1080.0)).abs() < 1e-6);
        assert_eq!(read(19), 0.0); // pad
    }

    #[test]
    fn speed_scales_video_frame_interval_and_shader_math_is_visible() {
        let normal = compute_video_frame_interval(25, 1.0);
        let fast = compute_video_frame_interval(25, 2.0);
        let slow = compute_video_frame_interval(25, 0.5);
        assert!((normal.as_secs_f64() - 0.04).abs() < 1e-5);
        assert!((fast.as_secs_f64() - 0.02).abs() < 1e-5);
        assert!((slow.as_secs_f64() - 0.08).abs() < 1e-5);

        let bright = apply_color_grade_srgb(
            [0.25, 0.25, 0.25],
            PostProcessParams {
                brightness: 0.5,
                ..Default::default()
            },
        );
        assert!((bright[0] - 0.75).abs() < 1e-4);

        let dark_c = apply_color_grade_srgb(
            [0.25, 0.25, 0.25],
            PostProcessParams {
                contrast: 1.5,
                ..Default::default()
            },
        );
        let light_c = apply_color_grade_srgb(
            [0.75, 0.75, 0.75],
            PostProcessParams {
                contrast: 1.5,
                ..Default::default()
            },
        );
        assert!((light_c[0] - dark_c[0]) > 0.70);

        let base_sat = apply_color_grade_srgb(
            [0.6, 0.4, 0.4],
            PostProcessParams {
                saturation: 1.0,
                ..Default::default()
            },
        );
        let high_sat = apply_color_grade_srgb(
            [0.6, 0.4, 0.4],
            PostProcessParams {
                saturation: 2.0,
                ..Default::default()
            },
        );
        assert!(high_sat[0] - high_sat[1] > base_sat[0] - base_sat[1] + 0.1);

        let unsharp = apply_cas_channel(0.40, 0.40, 0.40, 0.20, 0.20, 0.0);
        let sharp = apply_cas_channel(0.40, 0.40, 0.40, 0.20, 0.20, 1.0);
        assert_eq!(unsharp, 0.40);
        assert!(
            sharp > unsharp + 0.04,
            "expected clear local contrast boost, got {sharp}"
        );
    }
}
