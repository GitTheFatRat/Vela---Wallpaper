use std::time::Instant;

pub const ETA_EMA_ALPHA: f64 = 0.25;
pub const ETA_MIN_SAMPLE_SECS: f64 = 0.25;
pub const ETA_WARMUP_SECS: f64 = 1.5;
pub const ETA_MIN_DONE_FOR_RATE: u64 = 2;
const MAX_DISPLAY_SECS: u64 = 99 * 3600 + 59 * 60 + 59;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EtaStatus {
    /// Total frame count is known, but warmup has not produced a stable rate yet.
    Estimating { elapsed_secs: u64 },
    /// Total frame count and smoothed EMA rate are available.
    Estimated {
        elapsed_secs: u64,
        rate_fps: f64,
        eta_secs: u64,
    },
    /// Total work units are unknown (`None` or `0`), so only elapsed time is shown.
    Indeterminate { elapsed_secs: u64 },
}

fn safe_secs_u64(raw: f64) -> u64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0;
    }
    raw.min(MAX_DISPLAY_SECS as f64) as u64
}

/// Formats seconds compactly (`45s`, `2m 15s`, `1h 05m`).
pub fn format_duration_compact(secs: u64) -> String {
    let clamped = secs.min(MAX_DISPLAY_SECS);
    if clamped < 60 {
        format!("{clamped}s")
    } else if clamped < 3600 {
        format!("{}m {:02}s", clamped / 60, clamped % 60)
    } else {
        format!("{}h {:02}m", clamped / 3600, (clamped % 3600) / 60)
    }
}

/// Formats a smoothed frame rate cleanly without producing `NaN` or `inf`.
pub fn format_rate_fps(rate_fps: f64) -> String {
    if !rate_fps.is_finite() || rate_fps <= 0.0 {
        "~0.0 fps".to_string()
    } else {
        format!("~{rate_fps:.1} fps")
    }
}

/// Extracts a leading `done/total` frame ratio from progress strings such as
/// `"4230/7328 (rife-v4.6 1/1)"` or `"120/300 frames"`.
pub fn parse_done_total_prefix(detail: &str) -> Option<(u64, u64)> {
    let first = detail.split_whitespace().next()?;
    let (done_s, total_s) = first.split_once('/')?;
    let done = done_s.parse::<u64>().ok()?;
    let total = total_s.parse::<u64>().ok()?;
    (total > 0).then_some((done, total))
}

/// Pure, I/O-free per-phase progress tracker using EMA rate smoothing for real-time ETA display.
#[derive(Debug, Clone, Default)]
pub struct ProgressEtaTracker {
    phase_key: Option<String>,
    phase_started_at: Option<Instant>,
    last_sample_at: Option<Instant>,
    last_done: u64,
    total: Option<u64>,
    ema_rate: Option<f64>,
}

impl ProgressEtaTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn update_at(&mut self, phase_key: &str, done: u64, total: Option<u64>, now: Instant) {
        let normalized_total = total.filter(|&t| t > 0);
        if self.phase_key.as_deref() != Some(phase_key) {
            self.phase_key = Some(phase_key.to_string());
            self.phase_started_at = Some(now);
            self.last_sample_at = Some(now);
            self.last_done = done;
            self.total = normalized_total;
            self.ema_rate = None;
            return;
        }
        self.total = normalized_total;
        if done < self.last_done {
            self.last_done = done;
            self.last_sample_at = Some(now);
            self.ema_rate = None;
            return;
        }
        if done == self.last_done {
            return;
        }
        let dt = self.last_sample_at.map_or(0.0, |prev| {
            now.saturating_duration_since(prev).as_secs_f64()
        });
        if !dt.is_finite() || dt < ETA_MIN_SAMPLE_SECS {
            return;
        }
        let delta = (done - self.last_done) as f64;
        let inst_rate = delta / dt;
        if inst_rate.is_finite() && inst_rate > 0.0 {
            self.ema_rate = Some(match self.ema_rate {
                Some(prev) => ETA_EMA_ALPHA * inst_rate + (1.0 - ETA_EMA_ALPHA) * prev,
                None => inst_rate,
            });
        }
        self.last_done = done;
        self.last_sample_at = Some(now);
    }

    pub fn snapshot_at(&self, now: Instant) -> Option<EtaStatus> {
        let started = self.phase_started_at?;
        let elapsed = now.saturating_duration_since(started).as_secs_f64();
        let elapsed_secs = safe_secs_u64(elapsed);
        let Some(total) = self.total.filter(|&t| t > 0) else {
            return Some(EtaStatus::Indeterminate { elapsed_secs });
        };
        let Some(rate) = self.ema_rate.filter(|r| r.is_finite() && *r > 0.0) else {
            return Some(EtaStatus::Estimating { elapsed_secs });
        };
        if !elapsed.is_finite()
            || elapsed < ETA_WARMUP_SECS
            || self.last_done < ETA_MIN_DONE_FOR_RATE
        {
            return Some(EtaStatus::Estimating { elapsed_secs });
        }
        let remaining = total.saturating_sub(self.last_done) as f64;
        let eta_secs = if remaining <= 0.0 {
            0
        } else {
            safe_secs_u64((remaining / rate).ceil())
        };
        Some(EtaStatus::Estimated {
            elapsed_secs,
            rate_fps: rate,
            eta_secs,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn format_duration_compact_covers_seconds_minutes_and_hours() {
        assert_eq!(format_duration_compact(0), "0s");
        assert_eq!(format_duration_compact(45), "45s");
        assert_eq!(format_duration_compact(135), "2m 15s");
        assert_eq!(format_duration_compact(3900), "1h 05m");
        assert_eq!(format_rate_fps(6.24), "~6.2 fps");
        assert_eq!(format_rate_fps(f64::NAN), "~0.0 fps");
        assert_eq!(format_rate_fps(0.0), "~0.0 fps");
    }

    #[test]
    fn parse_done_total_prefix_handles_boost_detail_and_invalid_inputs() {
        assert_eq!(
            parse_done_total_prefix("4230/7328 (rife-v4.6 1/1)"),
            Some((4230, 7328))
        );
        assert_eq!(parse_done_total_prefix("0/1832 frames"), Some((0, 1832)));
        assert_eq!(parse_done_total_prefix("5/0 frames"), None);
        assert_eq!(parse_done_total_prefix("extracting"), None);
    }

    #[test]
    fn tracker_warmup_steady_eta_ema_smoothing_and_phase_reset() {
        let t0 = Instant::now();
        let mut tracker = ProgressEtaTracker::new();
        tracker.update_at("interpolate", 0, Some(100), t0);
        assert!(matches!(
            tracker.snapshot_at(t0 + Duration::from_secs(1)),
            Some(EtaStatus::Estimating { elapsed_secs: 1 })
        ));

        // Sample too soon (< 0.25s) is ignored until interval >= 0.25s.
        tracker.update_at("interpolate", 1, Some(100), t0 + Duration::from_millis(100));
        assert!(matches!(
            tracker.snapshot_at(t0 + Duration::from_secs(2)),
            Some(EtaStatus::Estimating { elapsed_secs: 2 })
        ));

        // Steady 10 fps: 20 frames in 2s -> remaining 80 -> ETA 8s.
        tracker.update_at("interpolate", 20, Some(100), t0 + Duration::from_secs(2));
        match tracker.snapshot_at(t0 + Duration::from_secs(2)) {
            Some(EtaStatus::Estimated {
                elapsed_secs,
                rate_fps,
                eta_secs,
            }) => {
                assert_eq!(elapsed_secs, 2);
                assert!((rate_fps - 10.0).abs() < 0.01);
                assert_eq!(eta_secs, 8);
            }
            other => panic!("expected Estimated, got {other:?}"),
        }

        // Speed jumps to 20 fps for 1s (40 total); EMA blends 0.25*20 + 0.75*10 = 12.5 fps.
        tracker.update_at("interpolate", 40, Some(100), t0 + Duration::from_secs(3));
        match tracker.snapshot_at(t0 + Duration::from_secs(3)) {
            Some(EtaStatus::Estimated {
                rate_fps, eta_secs, ..
            }) => {
                assert!((rate_fps - 12.5).abs() < 0.01);
                assert_eq!(eta_secs, 5); // ceil(60 / 12.5) = 5
            }
            other => panic!("expected EMA Estimated, got {other:?}"),
        }

        // Switching phase resets baseline, elapsed, and EMA.
        let t4 = t0 + Duration::from_secs(4);
        tracker.update_at("encode", 0, Some(100), t4);
        assert!(matches!(
            tracker.snapshot_at(t4),
            Some(EtaStatus::Estimating { elapsed_secs: 0 })
        ));
    }

    #[test]
    fn tracker_handles_stall_zero_total_and_done_equal_last_done_safely() {
        let t0 = Instant::now();
        let mut tracker = ProgressEtaTracker::new();
        tracker.update_at("extract", 0, None, t0);
        assert_eq!(
            tracker.snapshot_at(t0 + Duration::from_secs(12)),
            Some(EtaStatus::Indeterminate { elapsed_secs: 12 })
        );

        tracker.update_at("upscale", 0, Some(0), t0);
        assert_eq!(
            tracker.snapshot_at(t0 + Duration::from_secs(5)),
            Some(EtaStatus::Indeterminate { elapsed_secs: 5 })
        );

        tracker.update_at("upscale", 0, Some(50), t0);
        tracker.update_at("upscale", 10, Some(50), t0 + Duration::from_secs(2));
        // Stall with done == last_done for 10s must remain safe and non-negative.
        tracker.update_at("upscale", 10, Some(50), t0 + Duration::from_secs(12));
        match tracker.snapshot_at(t0 + Duration::from_secs(12)) {
            Some(EtaStatus::Estimated {
                elapsed_secs,
                rate_fps,
                eta_secs,
            }) => {
                assert_eq!(elapsed_secs, 12);
                assert!(rate_fps.is_finite() && rate_fps > 0.0);
                assert_eq!(eta_secs, 8);
            }
            other => panic!("expected safe Estimated during stall, got {other:?}"),
        }

        // done > total clamps remaining to 0 without underflow.
        tracker.update_at("upscale", 60, Some(50), t0 + Duration::from_secs(14));
        assert!(matches!(
            tracker.snapshot_at(t0 + Duration::from_secs(14)),
            Some(EtaStatus::Estimated { eta_secs: 0, .. })
        ));
    }
}
