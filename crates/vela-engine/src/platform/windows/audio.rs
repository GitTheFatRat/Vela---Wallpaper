//! Lightweight independent Media Foundation PCM reader + WASAPI render output.
//!
//! Runs on its own thread with a bounded buffer so audio decode never blocks or drops
//! D3D11/MF video frames. Skips PCM decode and WASAPI polling while muted, zero-volume,
//! paused, session-locked, or playing at `speed != 1.0`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

pub const OTHER_AUDIO_POLL_INTERVAL_MS: u64 = 750;
pub const OTHER_AUDIO_RELEASE_HOLD_MS: u64 = 1500;
pub const OTHER_AUDIO_PEAK_THRESHOLD: f32 = 0.01;
pub const MAX_PENDING_AUDIO_BYTES: usize = 262_144;
pub const MAX_WASAPI_OPEN_RETRIES: u32 = 5;

/// Clamps volume into `[0.0, 1.0]`, resetting `NaN`/`inf` to `0.0` and `-0.0` to `+0.0`.
pub fn sanitize_unit_volume(vol: f32) -> f32 {
    if !vol.is_finite() {
        return 0.0;
    }
    let out = vol.clamp(0.0, 1.0);
    if out == 0.0 {
        0.0
    } else {
        out
    }
}

/// Returns `true` only when `CoInitializeEx` succeeded (`S_OK`/`S_FALSE`), never on `RPC_E_CHANGED_MODE`.
pub fn should_uninit_com(hr_code: i32) -> bool {
    hr_code >= 0
}

/// Verifies negotiated Media Foundation audio format strictly matches 16-bit integer PCM.
pub fn is_supported_negotiated_pcm(
    is_pcm_subtype: bool,
    bits_per_sample: u32,
    channels: u16,
    sample_rate: u32,
) -> bool {
    is_pcm_subtype && bits_per_sample == 16 && is_valid_pcm_format(channels, sample_rate)
}

/// Hysteresis gate for other-app audio auto-mute: mutes immediately, waits `hold` before unmuting.
#[derive(Debug, Clone, Copy)]
pub struct OtherAudioHysteresis {
    active: bool,
    last_audible_at: Option<std::time::Instant>,
    hold: std::time::Duration,
}

impl OtherAudioHysteresis {
    pub fn new(hold: std::time::Duration) -> Self {
        Self {
            active: false,
            last_audible_at: None,
            hold,
        }
    }

    pub fn update(&mut self, detected: bool, now: std::time::Instant) -> bool {
        if detected {
            self.active = true;
            self.last_audible_at = Some(now);
            return true;
        }
        if self.active {
            let keep = self
                .last_audible_at
                .is_some_and(|t| now.saturating_duration_since(t) < self.hold);
            if !keep {
                self.active = false;
                self.last_audible_at = None;
            }
        }
        self.active
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.last_audible_at = None;
    }
}

/// Computes bounded byte count aligned to whole PCM frames so surround channels never drift.
pub fn aligned_pending_take_len(
    incoming_len: usize,
    pending_len: usize,
    max_bytes: usize,
    frame_bytes: usize,
) -> usize {
    let step = frame_bytes.max(2);
    let room = max_bytes.saturating_sub(pending_len);
    let raw = incoming_len.min(room);
    (raw / step) * step
}

/// Validates negotiated PCM channel count and sample rate to reject corrupt metadata.
pub fn is_valid_pcm_format(channels: u16, sample_rate: u32) -> bool {
    (1..=16).contains(&channels) && (8_000..=384_000).contains(&sample_rate)
}

/// Computes retry backoff after a transient WASAPI open failure (e.g. device unplug/switch).
pub fn decide_wasapi_open_retry(
    consecutive_failures: u32,
    max_retries: u32,
) -> Option<std::time::Duration> {
    if consecutive_failures >= max_retries {
        return None;
    }
    let ms = 400u64.saturating_mul(u64::from(consecutive_failures.saturating_add(1)));
    Some(std::time::Duration::from_millis(ms.min(2000)))
}

/// Clamps master and per-entry volume into `[0.0, 1.0]` (`NaN`/`inf` -> `0.0`).
pub fn effective_audio_gain(master_vol: f32, entry_vol: f32) -> f32 {
    sanitize_unit_volume(master_vol) * sanitize_unit_volume(entry_vol)
}

/// Returns `true` when speed differs from `1.00x`, auto-muting audio (no time-stretch in v1.1).
pub fn is_speed_muted(speed: f32) -> bool {
    !speed.is_finite() || (speed - 1.0).abs() > 0.01
}

/// Evaluates whether base conditions (ignoring other-app audio meter) allow audio output.
#[allow(clippy::too_many_arguments)]
pub fn should_play_audio_base(
    muted: bool,
    master_vol: f32,
    entry_vol: f32,
    paused: bool,
    speed: f32,
    auto_mute_fullscreen: bool,
    fullscreen_active: bool,
) -> bool {
    if muted || paused || is_speed_muted(speed) {
        return false;
    }
    if auto_mute_fullscreen && fullscreen_active {
        return false;
    }
    effective_audio_gain(master_vol, entry_vol) > 0.0001
}

/// Evaluates whether another process's audio session should trigger auto-mute.
pub fn is_other_session_audible(session_pid: u32, own_pid: u32, peak: f32) -> bool {
    session_pid != 0
        && session_pid != own_pid
        && peak.is_finite()
        && peak > OTHER_AUDIO_PEAK_THRESHOLD
}

/// Scales little-endian signed 16-bit PCM samples in place by `gain` (`0.0..=1.0`).
pub fn apply_pcm16_gain(bytes: &mut [u8], gain: f32) {
    let g = sanitize_unit_volume(gain);
    let (chunks, _) = bytes.as_chunks_mut::<2>();
    for chunk in chunks {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f32;
        let scaled = (sample * g).round().clamp(-32768.0, 32767.0) as i16;
        let out = scaled.to_le_bytes();
        chunk[0] = out[0];
        chunk[1] = out[1];
    }
}

/// Shared lock-free control block updated by `daemon.rs` and read by the audio thread.
pub struct AudioSharedState {
    master_volume_bits: AtomicU32,
    entry_volume_bits: AtomicU32,
    speed_bits: AtomicU32,
    muted: AtomicBool,
    paused: AtomicBool,
    auto_mute_fullscreen: AtomicBool,
    fullscreen_active: AtomicBool,
    auto_mute_other_audio: AtomicBool,
}

impl AudioSharedState {
    pub fn new(master_vol: f32, entry_vol: f32, muted: bool) -> Self {
        Self {
            master_volume_bits: AtomicU32::new(sanitize_unit_volume(master_vol).to_bits()),
            entry_volume_bits: AtomicU32::new(sanitize_unit_volume(entry_vol).to_bits()),
            speed_bits: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(muted),
            paused: AtomicBool::new(false),
            auto_mute_fullscreen: AtomicBool::new(true),
            fullscreen_active: AtomicBool::new(false),
            auto_mute_other_audio: AtomicBool::new(true),
        }
    }

    pub fn set_master_volume(&self, vol: f32) {
        self.master_volume_bits
            .store(sanitize_unit_volume(vol).to_bits(), Ordering::Relaxed);
    }

    pub fn set_entry_volume(&self, vol: f32) {
        self.entry_volume_bits
            .store(sanitize_unit_volume(vol).to_bits(), Ordering::Relaxed);
    }

    pub fn set_speed(&self, speed: f32) {
        let clamped = if speed.is_finite() {
            speed.clamp(0.5, 2.0)
        } else {
            1.0
        };
        self.speed_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn set_auto_mute_flags(&self, fullscreen_mute: bool, other_audio_mute: bool) {
        self.auto_mute_fullscreen
            .store(fullscreen_mute, Ordering::Relaxed);
        self.auto_mute_other_audio
            .store(other_audio_mute, Ordering::Relaxed);
    }

    pub fn set_fullscreen_active(&self, active: bool) {
        self.fullscreen_active.store(active, Ordering::Relaxed);
    }

    pub fn master_volume(&self) -> f32 {
        f32::from_bits(self.master_volume_bits.load(Ordering::Relaxed))
    }

    pub fn entry_volume(&self) -> f32 {
        f32::from_bits(self.entry_volume_bits.load(Ordering::Relaxed))
    }

    pub fn speed(&self) -> f32 {
        f32::from_bits(self.speed_bits.load(Ordering::Relaxed))
    }

    pub fn base_should_play(&self) -> bool {
        should_play_audio_base(
            self.muted.load(Ordering::Relaxed),
            self.master_volume(),
            self.entry_volume(),
            self.paused.load(Ordering::Relaxed),
            self.speed(),
            self.auto_mute_fullscreen.load(Ordering::Relaxed),
            self.fullscreen_active.load(Ordering::Relaxed),
        )
    }

    pub fn auto_mute_other_enabled(&self) -> bool {
        self.auto_mute_other_audio.load(Ordering::Relaxed)
    }
}

/// Owns the optional background audio worker thread and stops it cleanly on drop.
///
/// Uses a dedicated per-worker `stop` flag so reusing `Arc<AudioSharedState>` across
/// wallpaper switches never leaves future workers permanently stopped.
pub struct AudioPlaybackGuard {
    worker_stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AudioPlaybackGuard {
    pub fn spawn(source: PathBuf, shared: Arc<AudioSharedState>) -> Self {
        let worker_stop = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        let handle = {
            let stop_flag = Arc::clone(&worker_stop);
            Some(thread::spawn(move || {
                imp::run_audio_loop(&source, &shared, &stop_flag);
            }))
        };
        #[cfg(not(windows))]
        let handle = {
            let _ = (source, shared);
            None
        };
        Self {
            worker_stop,
            handle,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn stop(&mut self) {
        self.worker_stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioPlaybackGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use windows::core::{Interface, GUID, PCWSTR};
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IAudioRenderClient, IAudioSessionControl2,
        IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
        WAVE_FORMAT_PCM,
    };
    use windows::Win32::Media::MediaFoundation::{
        IMFMediaType, IMFSourceReader, MFAudioFormat_PCM, MFCreateMediaType,
        MFCreateSourceReaderFromURL, MFMediaType_Audio, MFShutdown, MFStartup, MFSTARTUP_LITE,
        MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READERF_ENDOFSTREAM,
        MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_VERSION,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Variant::VT_I8;

    use super::*;

    const FIRST_AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

    struct ComMfGuard {
        com_ok: bool,
        mf_ok: bool,
    }

    impl ComMfGuard {
        fn init() -> Option<Self> {
            // SAFETY: Initializes COM on this dedicated audio worker thread.
            #[allow(unsafe_code)]
            let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_ok = should_uninit_com(com_hr.0);
            // SAFETY: Starts Media Foundation after COM initialization.
            #[allow(unsafe_code)]
            let mf_ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.is_ok();
            if !mf_ok {
                if com_ok {
                    // SAFETY: Matches successful `CoInitializeEx` on this thread.
                    #[allow(unsafe_code)]
                    unsafe {
                        CoUninitialize();
                    }
                }
                return None;
            }
            Some(Self { com_ok, mf_ok })
        }
    }

    impl Drop for ComMfGuard {
        fn drop(&mut self) {
            if self.mf_ok {
                // SAFETY: Matches successful `MFStartup` on this thread.
                #[allow(unsafe_code)]
                let _ = unsafe { MFShutdown() };
            }
            if self.com_ok {
                // SAFETY: Matches successful `CoInitializeEx` on this thread.
                #[allow(unsafe_code)]
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn utf16_null(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn open_audio_reader(source: &Path) -> Option<(IMFSourceReader, WAVEFORMATEX)> {
        let wide = utf16_null(source);
        // SAFETY: `wide` is null-terminated UTF-16 valid for the call duration.
        #[allow(unsafe_code)]
        let reader: IMFSourceReader =
            unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None) }.ok()?;
        // SAFETY: Isolates audio stream so no video frames are decoded here.
        #[allow(unsafe_code)]
        unsafe {
            reader.SetStreamSelection(ALL_STREAMS, false).ok()?;
            reader.SetStreamSelection(FIRST_AUDIO, true).ok()?;
        }
        // SAFETY: Requests 16-bit PCM output from the source reader.
        #[allow(unsafe_code)]
        let desired: IMFMediaType = unsafe { MFCreateMediaType() }.ok()?;
        // SAFETY: Configures standard PCM media type attributes.
        #[allow(unsafe_code)]
        unsafe {
            desired
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .ok()?;
            desired.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).ok()?;
            desired.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok()?;
            reader
                .SetCurrentMediaType(FIRST_AUDIO, None, &desired)
                .ok()?;
        }
        // SAFETY: Reads back negotiated PCM channels and sample rate.
        #[allow(unsafe_code)]
        let actual = unsafe { reader.GetCurrentMediaType(FIRST_AUDIO) }.ok()?;
        // SAFETY: Reads scalar audio metadata fields from live `IMFMediaType`.
        #[allow(unsafe_code)]
        let (subtype, bits, channels, sample_rate) = unsafe {
            (
                actual.GetGUID(&MF_MT_SUBTYPE).ok()?,
                actual.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).ok()?,
                actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok()? as u16,
                actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok()?,
            )
        };
        if !is_supported_negotiated_pcm(subtype == MFAudioFormat_PCM, bits, channels, sample_rate) {
            return None;
        }
        let block_align = channels.saturating_mul(2);
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate.saturating_mul(u32::from(block_align)),
            nBlockAlign: block_align,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        Some((reader, wfx))
    }

    fn open_wasapi(
        enumerator: &IMMDeviceEnumerator,
        wfx: &WAVEFORMATEX,
    ) -> Option<(IAudioClient, IAudioRenderClient, u32)> {
        // SAFETY: Activates default render endpoint in shared mode with PCM autoconvert.
        #[allow(unsafe_code)]
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
        // SAFETY: Activates `IAudioClient` COM interface on the default endpoint.
        #[allow(unsafe_code)]
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: Initializes shared-mode 200ms render buffer with valid `WAVEFORMATEX`.
        #[allow(unsafe_code)]
        unsafe {
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, wfx, None)
                .ok()?;
        }
        // SAFETY: Queries buffer frame capacity and render client service.
        #[allow(unsafe_code)]
        let buffer_frames = unsafe { client.GetBufferSize() }.ok()?;
        // SAFETY: Obtains `IAudioRenderClient` matching initialized `IAudioClient`.
        #[allow(unsafe_code)]
        let render: IAudioRenderClient = unsafe { client.GetService() }.ok()?;
        Some((client, render, buffer_frames))
    }

    fn detect_other_audio_playing(enumerator: &IMMDeviceEnumerator, own_pid: u32) -> bool {
        // SAFETY: Queries active render sessions on the default endpoint read-only.
        #[allow(unsafe_code)]
        let Ok(device) = (unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }) else {
            return false;
        };
        // SAFETY: Activates `IAudioSessionManager2` to enumerate active audio sessions.
        #[allow(unsafe_code)]
        let Ok(mgr) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else {
            return false;
        };
        // SAFETY: Enumerates current endpoint sessions.
        #[allow(unsafe_code)]
        let Ok(list) = (unsafe { mgr.GetSessionEnumerator() }) else {
            return false;
        };
        // SAFETY: Reads session count from valid enumerator.
        #[allow(unsafe_code)]
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        for i in 0..count {
            // SAFETY: `i` is bounded by `0..count`.
            #[allow(unsafe_code)]
            let Ok(ctrl) = (unsafe { list.GetSession(i) }) else {
                continue;
            };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            // SAFETY: Queries owning PID for this audio session.
            #[allow(unsafe_code)]
            let pid = unsafe { ctrl2.GetProcessId() }.unwrap_or(0);
            if pid == 0 || pid == own_pid {
                continue;
            }
            let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() else {
                continue;
            };
            // SAFETY: Reads instantaneous peak meter value `[0.0, 1.0]`.
            #[allow(unsafe_code)]
            let peak = unsafe { meter.GetPeakValue() }.unwrap_or(0.0);
            if is_other_session_audible(pid, own_pid, peak) {
                return true;
            }
        }
        false
    }

    fn read_next_pcm_chunk(
        reader: &IMFSourceReader,
        frame_bytes: usize,
        pending: &mut Vec<u8>,
    ) -> bool {
        let mut flags = 0u32;
        let mut sample = None;
        // SAFETY: Reads next audio sample from the isolated audio-only source reader.
        #[allow(unsafe_code)]
        let hr = unsafe {
            reader.ReadSample(
                FIRST_AUDIO,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample),
            )
        };
        if hr.is_err() {
            return false;
        }
        if (flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32)) != 0 {
            let mut zero = PROPVARIANT::default();
            // SAFETY: Media Foundation requires VT_I8 = 0 for GUID_NULL timeline seeks.
            #[allow(unsafe_code)]
            let seek_res = unsafe {
                (*zero.Anonymous.Anonymous).vt = VT_I8;
                (*zero.Anonymous.Anonymous).Anonymous.hVal = 0;
                reader.SetCurrentPosition(&GUID::zeroed(), &zero)
            };
            if let Err(err) = seek_res {
                tracing::warn!(error = %err, "audio EOF seek failed; stopping audio worker");
                return false;
            }
            return true;
        }
        let Some(smp) = sample else {
            return true;
        };
        // SAFETY: Flattens sample into a contiguous memory buffer and copies PCM bytes.
        #[allow(unsafe_code)]
        let Ok(buf) = (unsafe { smp.ConvertToContiguousBuffer() }) else {
            return true;
        };
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: Locks buffer for reading, copies into bounded `pending`, then unlocks.
        #[allow(unsafe_code)]
        if unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.is_ok() {
            if !ptr.is_null() && len > 0 {
                // SAFETY: `ptr` is valid for `len` bytes until `Unlock`.
                let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
                let take = aligned_pending_take_len(
                    slice.len(),
                    pending.len(),
                    MAX_PENDING_AUDIO_BYTES,
                    frame_bytes,
                );
                if take > 0 {
                    pending.extend_from_slice(&slice[..take]);
                }
            }
            // SAFETY: Matches successful `Lock`.
            unsafe {
                let _ = buf.Unlock();
            }
        }
        true
    }

    fn write_wasapi_frames(
        client: &IAudioClient,
        render: &IAudioRenderClient,
        buffer_frames: u32,
        frame_bytes: usize,
        pending: &mut Vec<u8>,
        gain: f32,
    ) -> bool {
        // SAFETY: Queries frames currently queued in WASAPI shared buffer.
        #[allow(unsafe_code)]
        let Ok(padding) = (unsafe { client.GetCurrentPadding() }) else {
            return false;
        };
        let avail_frames = buffer_frames.saturating_sub(padding) as usize;
        let ready_frames = pending.len() / frame_bytes;
        let to_write = avail_frames.min(ready_frames);
        if to_write == 0 {
            return true;
        }
        let Some(byte_count) = to_write.checked_mul(frame_bytes) else {
            return false;
        };
        // SAFETY: Requests `to_write` writable audio frames from WASAPI buffer.
        #[allow(unsafe_code)]
        let Ok(dst) = (unsafe { render.GetBuffer(to_write as u32) }) else {
            return false;
        };
        // SAFETY: `dst` is valid for `byte_count` bytes until `ReleaseBuffer`.
        #[allow(unsafe_code)]
        unsafe {
            let out_slice = std::slice::from_raw_parts_mut(dst, byte_count);
            out_slice.copy_from_slice(&pending[..byte_count]);
            apply_pcm16_gain(out_slice, gain);
        }
        pending.drain(..byte_count);
        // SAFETY: Matches successful `GetBuffer(to_write)`.
        #[allow(unsafe_code)]
        unsafe { render.ReleaseBuffer(to_write as u32, 0) }.is_ok()
    }

    fn stop_client(
        wasapi_pair: &Option<(IAudioClient, IAudioRenderClient, u32)>,
        playing: &mut bool,
    ) {
        if *playing {
            if let Some((ref client, _, _)) = wasapi_pair {
                // SAFETY: Stops active shared-mode render stream cleanly.
                #[allow(unsafe_code)]
                let _ = unsafe { client.Stop() };
            }
            *playing = false;
        }
    }

    fn sleep_interruptible(stop_flag: &AtomicBool, total: Duration) {
        let mut remaining = total;
        while !remaining.is_zero() && !stop_flag.load(Ordering::Acquire) {
            let slice = remaining.min(Duration::from_millis(20));
            thread::sleep(slice);
            remaining = remaining.saturating_sub(slice);
        }
    }

    struct AudioPump {
        source: PathBuf,
        enumerator: IMMDeviceEnumerator,
        own_pid: u32,
        reader_pair: Option<(IMFSourceReader, WAVEFORMATEX)>,
        wasapi_pair: Option<(IAudioClient, IAudioRenderClient, u32)>,
        wasapi_open_failures: u32,
        playing: bool,
        pending: Vec<u8>,
        other_audio: OtherAudioHysteresis,
        last_other_poll: Instant,
    }

    impl AudioPump {
        fn new(source: &Path, enumerator: IMMDeviceEnumerator) -> Self {
            Self {
                source: source.to_path_buf(),
                enumerator,
                own_pid: std::process::id(),
                reader_pair: None,
                wasapi_pair: None,
                wasapi_open_failures: 0,
                playing: false,
                pending: Vec::new(),
                other_audio: OtherAudioHysteresis::new(Duration::from_millis(
                    OTHER_AUDIO_RELEASE_HOLD_MS,
                )),
                last_other_poll: Instant::now() - Duration::from_secs(2),
            }
        }

        fn ensure_wasapi(&mut self, stop_flag: &AtomicBool, wfx: &WAVEFORMATEX) -> Option<bool> {
            if self.wasapi_pair.is_some() {
                return Some(true);
            }
            if let Some(opened) = open_wasapi(&self.enumerator, wfx) {
                self.wasapi_open_failures = 0;
                self.wasapi_pair = Some(opened);
                return Some(true);
            }
            let wait =
                decide_wasapi_open_retry(self.wasapi_open_failures, MAX_WASAPI_OPEN_RETRIES)?;
            self.wasapi_open_failures = self.wasapi_open_failures.saturating_add(1);
            sleep_interruptible(stop_flag, wait);
            Some(false)
        }

        fn step(&mut self, shared: &AudioSharedState, stop_flag: &AtomicBool) -> bool {
            if !shared.base_should_play() {
                stop_client(&self.wasapi_pair, &mut self.playing);
                self.pending.clear();
                self.other_audio.reset();
                sleep_interruptible(stop_flag, Duration::from_millis(100));
                return true;
            }
            if shared.auto_mute_other_enabled() {
                if self.last_other_poll.elapsed()
                    >= Duration::from_millis(OTHER_AUDIO_POLL_INTERVAL_MS)
                {
                    let now = Instant::now();
                    self.last_other_poll = now;
                    let detected = detect_other_audio_playing(&self.enumerator, self.own_pid);
                    if self.other_audio.update(detected, now) {
                        stop_client(&self.wasapi_pair, &mut self.playing);
                        self.pending.clear();
                        sleep_interruptible(stop_flag, Duration::from_millis(120));
                        return true;
                    }
                } else if self.other_audio.active {
                    stop_client(&self.wasapi_pair, &mut self.playing);
                    self.pending.clear();
                    sleep_interruptible(stop_flag, Duration::from_millis(120));
                    return true;
                }
            } else {
                self.other_audio.reset();
            }
            if self.reader_pair.is_none() {
                let Some(opened) = open_audio_reader(&self.source) else {
                    tracing::debug!(path = %self.source.display(), "no playable MF audio stream; audio worker exiting");
                    return false;
                };
                self.reader_pair = Some(opened);
            }
            let Some((_, wfx_copy)) = self.reader_pair.as_ref().map(|(r, w)| (r, *w)) else {
                return false;
            };
            match self.ensure_wasapi(stop_flag, &wfx_copy) {
                None => return false,
                Some(false) => return true,
                Some(true) => {}
            }
            self.pump_pcm_frame(shared, stop_flag)
        }

        fn pump_pcm_frame(&mut self, shared: &AudioSharedState, stop_flag: &AtomicBool) -> bool {
            let (Some((ref reader, ref wfx)), Some((ref client, ref render, buffer_frames))) =
                (&self.reader_pair, &self.wasapi_pair)
            else {
                return false;
            };
            if !self.playing {
                // SAFETY: Starts shared-mode render stream.
                #[allow(unsafe_code)]
                if unsafe { client.Start() }.is_err() {
                    self.wasapi_pair = None;
                    self.pending.clear();
                    sleep_interruptible(stop_flag, Duration::from_millis(150));
                    return true;
                }
                self.playing = true;
            }
            let frame_bytes = (wfx.nBlockAlign as usize).max(2);
            if self.pending.len() < frame_bytes * 1024
                && !read_next_pcm_chunk(reader, frame_bytes, &mut self.pending)
            {
                self.pending.clear();
                return false;
            }
            let gain = effective_audio_gain(shared.master_volume(), shared.entry_volume());
            if !write_wasapi_frames(
                client,
                render,
                *buffer_frames,
                frame_bytes,
                &mut self.pending,
                gain,
            ) {
                stop_client(&self.wasapi_pair, &mut self.playing);
                self.wasapi_pair = None;
                self.pending.clear();
            }
            sleep_interruptible(stop_flag, Duration::from_millis(15));
            true
        }
    }

    pub fn run_audio_loop(source: &Path, shared: &AudioSharedState, stop_flag: &AtomicBool) {
        let Some(_guard) = ComMfGuard::init() else {
            return;
        };
        // SAFETY: Creates `MMDeviceEnumerator` COM singleton on this thread.
        #[allow(unsafe_code)]
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            (unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) })
        else {
            return;
        };
        let mut pump = AudioPump::new(source, enumerator);
        while !stop_flag.load(Ordering::Acquire) && pump.step(shared, stop_flag) {}
        stop_client(&pump.wasapi_pair, &mut pump.playing);
        pump.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_gating_gain_pcm16_and_other_session_rules() {
        assert_eq!(effective_audio_gain(0.5, 0.5), 0.25);
        assert_eq!(effective_audio_gain(f32::NAN, 1.0), 0.0);
        assert_eq!(effective_audio_gain(2.0, -1.0), 0.0);
        assert!(!is_speed_muted(1.0));
        assert!(is_speed_muted(1.5));
        assert!(is_speed_muted(0.5));

        assert!(should_play_audio_base(
            false, 0.5, 1.0, false, 1.0, true, false
        ));
        assert!(!should_play_audio_base(
            true, 0.5, 1.0, false, 1.0, true, false
        ));
        assert!(!should_play_audio_base(
            false, 0.0, 1.0, false, 1.0, true, false
        ));
        assert!(!should_play_audio_base(
            false, 0.5, 1.0, true, 1.0, true, false
        ));
        assert!(!should_play_audio_base(
            false, 0.5, 1.0, false, 1.25, true, false
        ));
        assert!(!should_play_audio_base(
            false, 0.5, 1.0, false, 1.0, true, true
        ));

        assert!(!is_other_session_audible(1234, 1234, 0.9));
        assert!(!is_other_session_audible(0, 1234, 0.9));
        assert!(!is_other_session_audible(5678, 1234, 0.005));
        assert!(is_other_session_audible(5678, 1234, 0.25));

        let mut buf = [0x00, 0x40, 0x00, 0xC0]; // +16384, -16384
        apply_pcm16_gain(&mut buf, 0.5);
        assert_eq!(i16::from_le_bytes([buf[0], buf[1]]), 8192);
        assert_eq!(i16::from_le_bytes([buf[2], buf[3]]), -8192);
    }

    #[test]
    fn v11_r4_audio_wasapi_retry_backoff_and_format_guards() {
        assert!(is_valid_pcm_format(2, 48_000));
        assert!(is_valid_pcm_format(6, 44_100));
        assert!(!is_valid_pcm_format(0, 48_000));
        assert!(!is_valid_pcm_format(32, 48_000));
        assert!(!is_valid_pcm_format(2, 100));
        assert!(!is_valid_pcm_format(2, 1_000_000));

        assert_eq!(
            decide_wasapi_open_retry(0, MAX_WASAPI_OPEN_RETRIES),
            Some(std::time::Duration::from_millis(400))
        );
        assert_eq!(
            decide_wasapi_open_retry(4, MAX_WASAPI_OPEN_RETRIES),
            Some(std::time::Duration::from_millis(2000))
        );
        assert_eq!(decide_wasapi_open_retry(5, MAX_WASAPI_OPEN_RETRIES), None);
    }

    #[test]
    fn v11_r4_audio_pending_buffer_aligns_surround_pcm_frames() {
        // 5.1 surround 16-bit PCM = 6 * 2 = 12 bytes/frame; 262_144 % 12 = 4.
        let take = aligned_pending_take_len(4096, 262_144 - 16, MAX_PENDING_AUDIO_BYTES, 12);
        assert_eq!(take, 12);
        assert_eq!(take % 12, 0);
        // Zero room yields zero bytes cleanly.
        assert_eq!(
            aligned_pending_take_len(4096, MAX_PENDING_AUDIO_BYTES, MAX_PENDING_AUDIO_BYTES, 12),
            0
        );
        // Stereo 16-bit PCM = 4 bytes/frame.
        assert_eq!(aligned_pending_take_len(10, 0, 100, 4), 8);
    }

    #[test]
    fn v11_r4_audio_speed_resume_and_muted_guard_join_fast() {
        let shared = Arc::new(AudioSharedState::new(0.8, 0.5, false));
        shared.set_speed(1.5);
        assert!(!shared.base_should_play());
        shared.set_speed(1.0);
        assert!(shared.base_should_play());
        shared.set_muted(true);
        assert!(!shared.base_should_play());
        shared.set_muted(false);
        shared.set_fullscreen_active(true);
        assert!(!shared.base_should_play());
        shared.set_auto_mute_flags(false, true);
        assert!(shared.base_should_play());

        // Muted worker exits promptly on stop without outputting any audio.
        let start = std::time::Instant::now();
        shared.set_muted(true);
        let mut guard = AudioPlaybackGuard::spawn(PathBuf::from("nonexistent.mp4"), shared);
        std::thread::sleep(std::time::Duration::from_millis(30));
        guard.stop();
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
    }

    #[test]
    fn sl_r12_guard_respawn_reusing_shared_stays_alive_until_stopped() {
        // Reproduces SL-BUG-057 with muted = true (zero speaker audio).
        let shared = Arc::new(AudioSharedState::new(0.0, 0.0, true));
        for _ in 0..4 {
            let mut guard =
                AudioPlaybackGuard::spawn(PathBuf::from("nonexistent.mp4"), Arc::clone(&shared));
            std::thread::sleep(std::time::Duration::from_millis(40));
            assert!(
                !guard.is_finished(),
                "new audio worker must stay alive even after previous guard stopped"
            );
            let t0 = std::time::Instant::now();
            guard.stop();
            assert!(t0.elapsed() < std::time::Duration::from_millis(500));
            assert!(guard.is_finished());
        }
    }

    #[test]
    fn sl_r12_sanitize_nan_neg_zero_com_hr_and_pcm_negotiation() {
        let s = AudioSharedState::new(f32::NAN, -0.0, true);
        assert_eq!(s.master_volume(), 0.0);
        assert!(!s.master_volume().is_sign_negative());
        assert_eq!(s.entry_volume(), 0.0);
        assert!(!s.entry_volume().is_sign_negative());

        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, -0.0] {
            s.set_master_volume(bad);
            assert_eq!(s.master_volume(), 0.0);
            assert!(!s.master_volume().is_sign_negative());
        }
        s.set_master_volume(2.0);
        assert_eq!(s.master_volume(), 1.0);
        s.set_master_volume(0.001);
        assert_eq!(s.master_volume(), 0.001);

        // Odd-length PCM slice must never panic.
        let mut odd = [0x00, 0x40, 0x7F];
        apply_pcm16_gain(&mut odd, f32::NAN);
        assert_eq!(&odd[..2], &[0, 0]);
        let mut empty: [u8; 0] = [];
        apply_pcm16_gain(&mut empty, 0.5);

        // Negotiated PCM format matrix (channels 1..=16, rate 8k..=384k, subtype PCM16 only).
        assert!(is_supported_negotiated_pcm(true, 16, 1, 8_000));
        assert!(is_supported_negotiated_pcm(true, 16, 2, 44_100));
        assert!(is_supported_negotiated_pcm(true, 16, 6, 48_000));
        assert!(is_supported_negotiated_pcm(true, 16, 8, 192_000));
        assert!(is_supported_negotiated_pcm(true, 16, 16, 384_000));
        assert!(!is_supported_negotiated_pcm(false, 16, 2, 48_000));
        assert!(!is_supported_negotiated_pcm(true, 32, 2, 48_000));
        assert!(!is_supported_negotiated_pcm(true, 24, 2, 48_000));
        assert!(!is_supported_negotiated_pcm(true, 16, 0, 48_000));
        assert!(!is_supported_negotiated_pcm(true, 16, 17, 48_000));
        assert!(!is_supported_negotiated_pcm(true, 16, 2, 7_999));
        assert!(!is_supported_negotiated_pcm(true, 16, 2, 384_001));

        // COM CoInitializeEx pairing: S_OK (0) and S_FALSE (1) require CoUninitialize; RPC_E_CHANGED_MODE does not.
        assert!(should_uninit_com(0));
        assert!(should_uninit_com(1));
        assert!(!should_uninit_com(0x8001_0106u32 as i32));

        // Other-session peak rejects NaN, negative, own PID, PID 0, and <= threshold.
        assert!(!is_other_session_audible(999, 123, f32::NAN));
        assert!(!is_other_session_audible(999, 123, -0.5));
        assert!(!is_other_session_audible(
            999,
            123,
            OTHER_AUDIO_PEAK_THRESHOLD
        ));
        assert!(is_other_session_audible(999, 123, 0.02));
    }

    #[test]
    fn sl_r12_other_audio_hysteresis_and_speed_mute_edges() {
        let now = std::time::Instant::now();
        let mut h = OtherAudioHysteresis::new(std::time::Duration::from_millis(1500));
        assert!(!h.update(false, now));
        assert!(h.update(true, now));
        assert!(h.update(false, now + std::time::Duration::from_millis(800)));
        assert!(!h.update(false, now + std::time::Duration::from_millis(1600)));

        // Reset drops hold immediately when auto-mute disabled or paused.
        assert!(h.update(true, now));
        h.reset();
        assert!(!h.update(false, now));

        // Rapid speed toggles mute at != 1.0 and recover at 1.0 if user did not mute.
        // (`set_speed(NaN)` normalizes to 1.0x, so playback stays enabled when not user-muted.)
        let shared = AudioSharedState::new(0.5, 1.0, false);
        for sp in [1.5, 0.5, f32::NAN, 1.0] {
            shared.set_speed(sp);
            let expect_play = !sp.is_finite() || (sp - 1.0).abs() <= 0.01;
            assert_eq!(shared.base_should_play(), expect_play);
        }
        shared.set_muted(true);
        shared.set_fullscreen_active(true);
        shared.set_fullscreen_active(false);
        assert!(
            !shared.base_should_play(),
            "user mute must stay muted after fullscreen ends"
        );
    }
}
