/// Abstracted desktop audio signals so auto-mute logic is testable without OS audio sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioSignals {
    pub fullscreen_active: bool,
    pub other_audio_active: bool,
}

/// Output boundary implemented lazily by a real audio backend or a no-op/mock backend.
pub trait AudioBackend {
    fn set_gain(&mut self, gain: f32);
    fn set_paused(&mut self, paused: bool);
}

#[derive(Debug, Default)]
pub struct NullAudioBackend {
    pub last_gain: f32,
    pub paused: bool,
}

impl AudioBackend for NullAudioBackend {
    fn set_gain(&mut self, gain: f32) {
        self.last_gain = gain;
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }
}

fn clamp_unit(value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let out = value.clamp(0.0, 1.0);
    if out == 0.0 {
        0.0
    } else {
        out
    }
}

#[derive(Debug, Clone)]
pub struct AudioController {
    master_volume: f32,
    wallpaper_volume: f32,
    manual_muted: bool,
    auto_mute_fullscreen: bool,
    auto_mute_other_audio: bool,
    last_applied_gain: Option<f32>,
}

impl Default for AudioController {
    fn default() -> Self {
        Self {
            master_volume: 0.5,
            wallpaper_volume: 1.0,
            manual_muted: false,
            auto_mute_fullscreen: true,
            auto_mute_other_audio: true,
            last_applied_gain: None,
        }
    }
}

impl AudioController {
    pub fn new(
        master_volume: f32,
        wallpaper_volume: f32,
        manual_muted: bool,
        auto_mute_fullscreen: bool,
        auto_mute_other_audio: bool,
    ) -> Self {
        Self {
            master_volume: clamp_unit(master_volume),
            wallpaper_volume: clamp_unit(wallpaper_volume),
            manual_muted,
            auto_mute_fullscreen,
            auto_mute_other_audio,
            last_applied_gain: None,
        }
    }

    pub fn set_master_volume(&mut self, value: f32) {
        self.master_volume = clamp_unit(value);
    }

    pub fn set_wallpaper_volume(&mut self, value: f32) {
        self.wallpaper_volume = clamp_unit(value);
    }

    pub fn toggle_mute(&mut self) -> bool {
        self.manual_muted = !self.manual_muted;
        self.manual_muted
    }

    pub fn is_auto_muted(&self, signals: AudioSignals) -> bool {
        (self.auto_mute_fullscreen && signals.fullscreen_active)
            || (self.auto_mute_other_audio && signals.other_audio_active)
    }

    pub fn effective_volume(&self, signals: AudioSignals) -> f32 {
        if self.manual_muted || self.is_auto_muted(signals) {
            return 0.0;
        }
        clamp_unit(self.master_volume * self.wallpaper_volume)
    }

    /// Updates the backend only when the effective gain changes, avoiding unnecessary device calls.
    pub fn sync_backend(&mut self, signals: AudioSignals, backend: &mut dyn AudioBackend) -> bool {
        let next = self.effective_volume(signals);
        let unchanged = self
            .last_applied_gain
            .is_some_and(|prev| (prev - next).abs() < 1e-4);
        if unchanged {
            return false;
        }
        backend.set_gain(next);
        self.last_applied_gain = Some(next);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SpyAudioBackend {
        gains: Vec<f32>,
        paused_calls: Vec<bool>,
    }

    impl SpyAudioBackend {
        fn new() -> Self {
            Self {
                gains: Vec::new(),
                paused_calls: Vec::new(),
            }
        }
    }

    impl AudioBackend for SpyAudioBackend {
        fn set_gain(&mut self, gain: f32) {
            self.gains.push(gain);
        }

        fn set_paused(&mut self, paused: bool) {
            self.paused_calls.push(paused);
        }
    }

    #[test]
    fn multiplies_and_clamps_master_and_wallpaper_volumes() {
        let mut ctrl = AudioController::new(0.8, 0.5, false, true, true);
        let quiet = AudioSignals::default();
        assert!((ctrl.effective_volume(quiet) - 0.4).abs() < 1e-5);

        ctrl.set_master_volume(2.5);
        ctrl.set_wallpaper_volume(0.6);
        assert!((ctrl.effective_volume(quiet) - 0.6).abs() < 1e-5);

        ctrl.set_wallpaper_volume(f32::NAN);
        assert_eq!(ctrl.effective_volume(quiet), 0.0);
    }

    #[test]
    fn applies_manual_and_auto_mute_rules() {
        let mut ctrl = AudioController::new(0.5, 1.0, false, true, true);
        assert!((ctrl.effective_volume(AudioSignals::default()) - 0.5).abs() < 1e-5);

        assert_eq!(
            ctrl.effective_volume(AudioSignals {
                fullscreen_active: true,
                other_audio_active: false,
            }),
            0.0
        );
        assert_eq!(
            ctrl.effective_volume(AudioSignals {
                fullscreen_active: false,
                other_audio_active: true,
            }),
            0.0
        );

        assert!(ctrl.toggle_mute());
        assert_eq!(ctrl.effective_volume(AudioSignals::default()), 0.0);
        assert!(!ctrl.toggle_mute());
        assert!((ctrl.effective_volume(AudioSignals::default()) - 0.5).abs() < 1e-5);

        let no_auto = AudioController::new(0.5, 0.8, false, false, false);
        assert!(
            (no_auto.effective_volume(AudioSignals {
                fullscreen_active: true,
                other_audio_active: true,
            }) - 0.4)
                .abs()
                < 1e-5
        );
    }

    #[test]
    fn sync_backend_only_pushes_when_gain_changes() {
        let mut ctrl = AudioController::new(0.5, 1.0, false, true, true);
        let mut spy = SpyAudioBackend::new();
        let signals = AudioSignals::default();

        assert!(ctrl.sync_backend(signals, &mut spy));
        assert!(!ctrl.sync_backend(signals, &mut spy));
        assert!(ctrl.sync_backend(
            AudioSignals {
                fullscreen_active: true,
                other_audio_active: false,
            },
            &mut spy
        ));
        assert_eq!(spy.gains, vec![0.5, 0.0]);
    }
}
