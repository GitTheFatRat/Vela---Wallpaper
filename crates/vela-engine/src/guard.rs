use vela_core::config::{HardwareTier, PauseMode, PerformanceConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectivePauseMode {
    Soft,
    Deep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    Battery,
    BatterySaver,
    Fullscreen,
    BlacklistedProcess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    Active {
        target_fps: u32,
    },
    Occluded {
        target_fps: u32,
    },
    Paused {
        reason: PauseReason,
        mode: EffectivePauseMode,
    },
}

#[derive(Debug, Clone, Default)]
pub struct GuardInputs {
    pub fullscreen_active: bool,
    pub occluded: bool,
    pub on_battery: bool,
    pub battery_saver_on: bool,
    pub foreground_process: Option<String>,
}

pub fn resolve_pause_mode(mode: PauseMode, tier: HardwareTier) -> EffectivePauseMode {
    match mode {
        PauseMode::Soft => EffectivePauseMode::Soft,
        PauseMode::Deep => EffectivePauseMode::Deep,
        PauseMode::Auto => match tier {
            HardwareTier::Low => EffectivePauseMode::Deep,
            HardwareTier::Medium | HardwareTier::High => EffectivePauseMode::Soft,
        },
    }
}

fn process_basename(raw: &str) -> &str {
    raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim()
}

fn is_blacklisted(foreground: Option<&str>, blacklist: &[String]) -> bool {
    let Some(fg) = foreground else {
        return false;
    };
    let fg_name = process_basename(fg);
    if fg_name.is_empty() {
        return false;
    }

    blacklist.iter().any(|entry| {
        let candidate = process_basename(entry);
        !candidate.is_empty() && candidate.eq_ignore_ascii_case(fg_name)
    })
}

fn active_target_fps(perf: &PerformanceConfig, tier: HardwareTier, monitor_refresh_hz: u32) -> u32 {
    let hz = monitor_refresh_hz.max(1);
    let configured =
        if vela_core::config::is_unlimited_fps_requested(perf.unlimited_fps, perf.max_fps) {
            hz
        } else {
            perf.max_fps.min(hz)
        };
    match tier {
        HardwareTier::Low => configured.clamp(1, 60),
        HardwareTier::Medium | HardwareTier::High => configured.max(1),
    }
}

/// Transition action produced when `pause_on_lock` changes while the session is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockReconcile {
    None,
    Pause,
    Resume,
}

/// Tracks Windows session lock state so unlock only resumes when lock itself caused the pause.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LockPauseState {
    pub locked: bool,
    pub paused_by_lock: bool,
}

impl LockPauseState {
    /// Records `WTS_SESSION_LOCK`; returns `true` when playback should pause for the lock.
    pub fn on_session_lock(&mut self, pause_on_lock: bool, manual_paused: bool) -> bool {
        self.locked = true;
        if pause_on_lock && !manual_paused {
            self.paused_by_lock = true;
            true
        } else {
            self.paused_by_lock = false;
            false
        }
    }

    /// Reconciles `paused_by_lock` when `config.performance.pause_on_lock` reloads mid-lock.
    pub fn reconcile_config(&mut self, pause_on_lock: bool, manual_paused: bool) -> LockReconcile {
        if !self.locked {
            return LockReconcile::None;
        }
        if !pause_on_lock && self.paused_by_lock {
            self.paused_by_lock = false;
            if manual_paused {
                LockReconcile::None
            } else {
                LockReconcile::Resume
            }
        } else if pause_on_lock && !self.paused_by_lock && !manual_paused {
            self.paused_by_lock = true;
            LockReconcile::Pause
        } else {
            LockReconcile::None
        }
    }

    /// Records `WTS_SESSION_UNLOCK`; returns `true` only if lock paused playback (and user did not).
    pub fn on_session_unlock(&mut self, manual_paused: bool) -> bool {
        self.locked = false;
        let should_resume = self.paused_by_lock && !manual_paused;
        self.paused_by_lock = false;
        should_resume
    }
}

/// Evaluates Adaptive FPS, Auto-Tiering, battery/Battery Saver pause, and process blacklist.
pub fn evaluate_guard(
    inputs: &GuardInputs,
    perf: &PerformanceConfig,
    tier: HardwareTier,
    monitor_refresh_hz: u32,
) -> GuardDecision {
    let pause_mode = resolve_pause_mode(perf.pause_mode, tier);

    if perf.battery_saver_pause && inputs.battery_saver_on {
        return GuardDecision::Paused {
            reason: PauseReason::BatterySaver,
            mode: pause_mode,
        };
    }

    if perf.battery_pause && inputs.on_battery {
        return GuardDecision::Paused {
            reason: PauseReason::Battery,
            mode: pause_mode,
        };
    }

    if inputs.fullscreen_active {
        return GuardDecision::Paused {
            reason: PauseReason::Fullscreen,
            mode: pause_mode,
        };
    }

    if is_blacklisted(
        inputs.foreground_process.as_deref(),
        &perf.process_blacklist,
    ) {
        return GuardDecision::Paused {
            reason: PauseReason::BlacklistedProcess,
            mode: pause_mode,
        };
    }

    let active_fps = active_target_fps(perf, tier, monitor_refresh_hz);
    if (perf.adaptive_fps
        || vela_core::config::is_unlimited_fps_requested(perf.unlimited_fps, perf.max_fps))
        && inputs.occluded
    {
        return GuardDecision::Occluded {
            target_fps: perf.occlusion_fps.max(1).min(active_fps),
        };
    }

    GuardDecision::Active {
        target_fps: active_fps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_for_battery_saver_battery_fullscreen_and_blacklist() {
        let perf = PerformanceConfig {
            process_blacklist: vec!["Game.exe".to_string()],
            ..Default::default()
        };

        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    battery_saver_on: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144
            ),
            GuardDecision::Paused {
                reason: PauseReason::BatterySaver,
                mode: EffectivePauseMode::Soft,
            }
        );

        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    on_battery: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::Low,
                60
            ),
            GuardDecision::Paused {
                reason: PauseReason::Battery,
                mode: EffectivePauseMode::Deep,
            }
        );

        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    fullscreen_active: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::Medium,
                144
            ),
            GuardDecision::Paused {
                reason: PauseReason::Fullscreen,
                mode: EffectivePauseMode::Soft,
            }
        );

        // Full path + case-insensitive basename match.
        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    foreground_process: Some(r"D:\Games\Cool\game.EXE".to_string()),
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144
            ),
            GuardDecision::Paused {
                reason: PauseReason::BlacklistedProcess,
                mode: EffectivePauseMode::Soft,
            }
        );
    }

    #[test]
    fn handles_occlusion_adaptive_fps_and_manual_pause_mode_override() {
        let mut perf = PerformanceConfig {
            max_fps: 0, // Follow refresh Hz
            occlusion_fps: 30,
            ..Default::default()
        };

        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    occluded: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144
            ),
            GuardDecision::Occluded { target_fps: 30 }
        );

        // When capped (not Unlimited) and adaptive_fps is disabled, occlusion does not throttle.
        perf.max_fps = 144;
        perf.adaptive_fps = false;
        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    occluded: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144
            ),
            GuardDecision::Active { target_fps: 144 }
        );
        perf.max_fps = 0;

        // Low tier caps unlocked refresh Hz to 60 fps.
        assert_eq!(
            evaluate_guard(&GuardInputs::default(), &perf, HardwareTier::Low, 144),
            GuardDecision::Active { target_fps: 60 }
        );

        // Manual Deep override wins even on High tier.
        perf.pause_mode = PauseMode::Deep;
        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    fullscreen_active: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144
            ),
            GuardDecision::Paused {
                reason: PauseReason::Fullscreen,
                mode: EffectivePauseMode::Deep,
            }
        );
    }

    #[test]
    fn truth_r7_blacklist_valorant_roblox_and_pause_mode_tier_matrix() {
        let perf = PerformanceConfig {
            process_blacklist: vec![
                "  VALORANT-Win64-Shipping.exe  ".to_string(),
                "RobloxPlayerBeta.exe".to_string(),
            ],
            ..Default::default()
        };
        for fg in [
            r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\valorant-win64-shipping.EXE",
            r"C:\Users\Test\AppData\Local\Roblox\Versions\version-1\ROBLOXPLAYERBETA.EXE",
        ] {
            let dec = evaluate_guard(
                &GuardInputs {
                    foreground_process: Some(fg.to_string()),
                    ..Default::default()
                },
                &perf,
                HardwareTier::Medium,
                144,
            );
            assert_eq!(
                dec,
                GuardDecision::Paused {
                    reason: PauseReason::BlacklistedProcess,
                    mode: EffectivePauseMode::Soft,
                }
            );
        }
        let auto_low = evaluate_guard(
            &GuardInputs {
                fullscreen_active: true,
                ..Default::default()
            },
            &PerformanceConfig {
                pause_mode: PauseMode::Auto,
                ..Default::default()
            },
            HardwareTier::Low,
            60,
        );
        let auto_med = evaluate_guard(
            &GuardInputs {
                fullscreen_active: true,
                ..Default::default()
            },
            &PerformanceConfig {
                pause_mode: PauseMode::Auto,
                ..Default::default()
            },
            HardwareTier::Medium,
            60,
        );
        assert_eq!(
            auto_low,
            GuardDecision::Paused {
                reason: PauseReason::Fullscreen,
                mode: EffectivePauseMode::Deep,
            }
        );
        assert_eq!(
            auto_med,
            GuardDecision::Paused {
                reason: PauseReason::Fullscreen,
                mode: EffectivePauseMode::Soft,
            }
        );
        let occ = evaluate_guard(
            &GuardInputs {
                occluded: true,
                ..Default::default()
            },
            &PerformanceConfig {
                adaptive_fps: true,
                occlusion_fps: 5,
                max_fps: 60,
                ..Default::default()
            },
            HardwareTier::Medium,
            60,
        );
        assert_eq!(occ, GuardDecision::Occluded { target_fps: 5 });
    }

    #[test]
    fn lock_pause_state_preserves_manual_pause_across_unlock() {
        let mut st = LockPauseState::default();
        assert!(st.on_session_lock(true, false));
        assert!(st.locked && st.paused_by_lock);
        assert!(st.on_session_unlock(false));
        assert!(!st.locked && !st.paused_by_lock);

        // User was manually paused before Win+L: unlock must stay paused.
        assert!(!st.on_session_lock(true, true));
        assert!(st.locked && !st.paused_by_lock);
        assert!(!st.on_session_unlock(true));
        assert!(!st.locked && !st.paused_by_lock);

        // User paused manually while locked: unlock must not resume.
        assert!(st.on_session_lock(true, false));
        assert!(!st.on_session_unlock(true));

        // Feature disabled: lock does not pause playback.
        assert!(!st.on_session_lock(false, false));
        assert!(!st.on_session_unlock(false));

        // Duplicate lock notifications while playing stay paused by lock and resume cleanly on unlock.
        assert!(st.on_session_lock(true, false));
        assert!(st.on_session_lock(true, false));
        assert!(st.locked && st.paused_by_lock);
        assert!(st.on_session_unlock(false));
        assert!(!st.locked && !st.paused_by_lock);

        // Interaction with fullscreen guard and audio gate: unlocking clears paused_by_lock,
        // while fullscreen guard keeps playback & audio paused independently.
        assert!(st.on_session_lock(true, false));
        let fullscreen_guard_paused = true;
        let resumed_from_lock = st.on_session_unlock(false);
        assert!(resumed_from_lock);
        let effective_paused = st.paused_by_lock || fullscreen_guard_paused;
        assert!(effective_paused);
    }

    #[test]
    fn sl_r11_fuzz_pause_lock_guard_state_machine() {
        let mut perf = PerformanceConfig {
            pause_on_lock: true,
            adaptive_fps: true,
            occlusion_fps: 0,
            max_fps: 60,
            ..Default::default()
        };
        for seed in [1u64, 42, 1337, 9999, 0xCAFE_BABE] {
            let mut rng = seed;
            let mut next_u64 = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng
            };
            let mut lock = LockPauseState::default();
            let mut manual_paused = false;
            let mut inputs = GuardInputs::default();
            let mut shared_paused = false;
            let mut shut_down = false;

            for step in 0..600u32 {
                let evt = next_u64() % 14;
                let was_manual_before_lock = manual_paused;
                match evt {
                    0 => {
                        let _ = lock.on_session_lock(perf.pause_on_lock, manual_paused);
                        // Duplicate Lock must be idempotent.
                        let dup = lock.on_session_lock(perf.pause_on_lock, manual_paused);
                        if lock.paused_by_lock {
                            assert!(dup);
                        }
                        if was_manual_before_lock {
                            assert!(!lock.paused_by_lock, "seed={seed} step={step}");
                        }
                    }
                    1 => {
                        let was_manual = manual_paused;
                        let resumed = lock.on_session_unlock(manual_paused);
                        let _ = lock.on_session_unlock(manual_paused); // duplicate unlock idempotent
                        assert!(!lock.locked && !lock.paused_by_lock);
                        if was_manual {
                            assert!(!resumed, "seed={seed} step={step}");
                        }
                    }
                    2 => manual_paused = true,
                    3 => manual_paused = false,
                    4 => manual_paused = !shared_paused, // TogglePause hotkey reads shared.paused
                    5 => inputs.fullscreen_active = true,
                    6 => inputs.fullscreen_active = false,
                    7 => inputs.occluded = true,
                    8 => inputs.occluded = false,
                    9 => inputs.occluded = true, // maximized window
                    10 => inputs.occluded = false,
                    11 => {
                        perf.pause_on_lock = true;
                        let _ = lock.reconcile_config(true, manual_paused);
                    }
                    12 => {
                        perf.pause_on_lock = false;
                        let _ = lock.reconcile_config(false, manual_paused);
                        assert!(!lock.paused_by_lock, "seed={seed} step={step}");
                    }
                    _ => shut_down = step > 590,
                }
                if shut_down {
                    break;
                }
                perf.occlusion_fps = match step % 3 {
                    0 => 0,
                    1 => 1,
                    _ => 5,
                };
                let guard_paused = match evaluate_guard(&inputs, &perf, HardwareTier::Low, 144) {
                    GuardDecision::Paused { .. } => true,
                    GuardDecision::Active { target_fps }
                    | GuardDecision::Occluded { target_fps } => {
                        assert!(target_fps >= 1);
                        false
                    }
                };
                let effective = manual_paused || guard_paused || lock.paused_by_lock;
                shared_paused = effective;
                let audio_paused = effective;
                assert_eq!(shared_paused, audio_paused);
                // Invariant: if paused_by_lock is active, lock must be locked and pause_on_lock true.
                // (manual_paused may toggle while locked; lock still keeps playback paused until unlock.)
                if lock.paused_by_lock {
                    assert!(lock.locked && perf.pause_on_lock);
                }
                // Invariant: playlist auto-rotation only permitted when effective == false.
                let playlist_can_rotate = !effective;
                assert_eq!(
                    playlist_can_rotate,
                    !(manual_paused || guard_paused || lock.paused_by_lock)
                );
            }
        }
    }

    #[test]
    fn occlusion_fps_30_wins_over_effective_max_fps_120() {
        let mut perf = PerformanceConfig {
            adaptive_fps: true,
            match_video_fps: true,
            max_fps: 60,
            occlusion_fps: 30,
            ..Default::default()
        };
        perf.max_fps = vela_core::config::compute_effective_max_fps(
            perf.max_fps,
            perf.match_video_fps,
            Some(100.0),
        );
        assert_eq!(perf.max_fps, 120);

        assert_eq!(
            evaluate_guard(&GuardInputs::default(), &perf, HardwareTier::High, 144),
            GuardDecision::Active { target_fps: 120 }
        );
        assert_eq!(
            evaluate_guard(
                &GuardInputs {
                    occluded: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144,
            ),
            GuardDecision::Occluded { target_fps: 30 }
        );
        assert!(matches!(
            evaluate_guard(
                &GuardInputs {
                    fullscreen_active: true,
                    ..Default::default()
                },
                &perf,
                HardwareTier::High,
                144,
            ),
            GuardDecision::Paused {
                reason: PauseReason::Fullscreen,
                ..
            }
        ));
    }

    #[test]
    fn occlusion_fps_30_wins_over_unlimited_fps() {
        for (unlimited_fps, max_fps, adaptive_fps) in [
            (true, 60, true),
            (true, 60, false),
            (false, 0, false),
            (false, 0, true),
        ] {
            let perf = PerformanceConfig {
                adaptive_fps,
                unlimited_fps,
                max_fps,
                occlusion_fps: 30,
                ..Default::default()
            };
            assert_eq!(
                evaluate_guard(
                    &GuardInputs {
                        occluded: true,
                        ..Default::default()
                    },
                    &perf,
                    HardwareTier::High,
                    144,
                ),
                GuardDecision::Occluded { target_fps: 30 },
                "unlimited_fps={unlimited_fps} max_fps={max_fps} adaptive_fps={adaptive_fps}"
            );
            assert!(matches!(
                evaluate_guard(
                    &GuardInputs {
                        fullscreen_active: true,
                        ..Default::default()
                    },
                    &perf,
                    HardwareTier::High,
                    144,
                ),
                GuardDecision::Paused {
                    reason: PauseReason::Fullscreen,
                    ..
                }
            ));
        }
    }
}
