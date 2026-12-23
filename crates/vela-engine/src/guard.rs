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
    let configured = if perf.max_fps == 0 {
        hz
    } else {
        perf.max_fps.min(hz)
    };
    match tier {
        HardwareTier::Low => configured.clamp(1, 60),
        HardwareTier::Medium | HardwareTier::High => configured.max(1),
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
    if perf.adaptive_fps && inputs.occluded {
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
}
