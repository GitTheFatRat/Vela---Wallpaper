use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vela_core::addons::{resolve_ffmpeg_exe_for_mode, resolve_ffprobe_exe_for_mode};
use vela_core::config::{
    load_config, resolve_configured_fps_cap, Config, DisplayMode, HwAccelMode, RendererBackend,
    VideoBackendMode,
};
use vela_core::ipc::{
    write_frame, EngineState, IpcRequest, IpcResponse, PlaybackParams, DEFAULT_PIPE_NAME,
};
use vela_core::library::{detect_package_kind, LibraryIndex};
use vela_core::package::{read_and_validate_wgsl_file, PackageKind};
use vela_core::paths::resolve_app_paths_with_config;
use vela_core::playlist::{active_valid_pool_with_schedule, next_index, PlaylistStore};
use vela_core::session::{
    clear_last_wallpaper, last_wallpaper_path, load_last_wallpaper, save_last_wallpaper_atomic,
    LastWallpaperState, LAST_WALLPAPER_SCHEMA_VERSION,
};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use crate::crash_guard::{
    load_crash_state, record_crash, save_crash_state, CrashGuardState, CrashOutcome,
};
use crate::guard::{
    evaluate_guard, resolve_pause_mode, EffectivePauseMode, GuardDecision, GuardInputs,
    LockPauseState, LockReconcile,
};
use crate::media::image::{decode_image_file, AnimatedImage, FrameScheduler};
use crate::media::native_video::{
    compute_hns_frame_delay, select_video_backend_order, should_present_frame, YuvMetadata,
    BACKEND_D3D11_IMAGE, BACKEND_MF_ZEROCOPY, BACKEND_WGPU_SHADER,
};
use crate::media::playback::{clamp_speed, compute_video_frame_interval, PostProcessParams};
use crate::media::video::{
    clamp_video_dimensions, compute_video_retry_backoff, format_ffmpeg_backend_label,
    probe_video_info_ex, DecodeWorker, FfmpegPipeDecoder, VideoPixelFormat,
    DEFAULT_RING_BUFFER_CAPACITY,
};
use crate::platform::desktop::{
    plan_monitor_sync, replace_guards, should_reattach, AttachedWindowGuard, DesktopBackend,
    DesktopTarget, ReattachTrigger,
};
use crate::platform::windows::audio::{AudioPlaybackGuard, AudioSharedState};
use crate::platform::windows::d3d11_mf::{query_adapter_vram_mb, D3d11WallpaperHost, MfError};
use crate::platform::windows::desktop_drawer::{
    destroy_desktop_drawer, sync_desktop_drawer_config,
};
use crate::platform::windows::pipe::{NamedPipeHandle, SingleInstanceGuard};
use crate::platform::windows::power::query_power_status;
use crate::platform::windows::priority::set_below_normal_priority;
use crate::platform::windows::shell_win32::Win32StartupManager;
use crate::platform::windows::system_guard::{
    get_foreground_process_name, is_desktop_occluded, is_fullscreen_active, query_system_memory_mb,
};
use crate::platform::windows::taskbar::TaskbarCreatedWatcher;
use crate::platform::windows::taskbar_accent::{
    reapply_taskbar_accent, restore_all_taskbars, sync_taskbar_config, TaskbarGuard,
};
use crate::platform::windows::tray::{
    set_tray_language, take_display_changed, update_drawer_hotkey, update_tray_hotkeys,
    SystemTrayGuard,
};
use crate::platform::windows::wallpaper::{
    backup_original_wallpaper_once, restore_original_wallpaper, Win32WallpaperBackend,
};
use crate::platform::windows::workerw::{
    local_clock_minute_and_weekday, primary_monitor_refresh_hz, Win32DesktopBackend,
};
use crate::renderer::post_renderer::MediaGpuRenderer;
use crate::shell::StartupManager;

const GUARD_POLL_INTERVAL: Duration = Duration::from_secs(1);
const IDLE_WAIT: Duration = Duration::from_millis(100);
const PARK_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepMediaKind {
    None,
    StaticImage,
    AnimatedImage,
    Video,
    Shader,
}

/// Exponential backoff for Explorer-restart / missing-`WorkerW` reattach retries (`500ms..=5s`).
pub fn compute_reattach_backoff(consecutive_failures: u32) -> Duration {
    let exp = consecutive_failures.min(4);
    let ms = (500u64).saturating_mul(1u64 << exp).min(5_000);
    Duration::from_millis(ms)
}

/// Resolves persisted wallpaper for cold daemon boot; skips in safe mode or missing/unsupported files.
pub fn resolve_boot_wallpaper(base_dir: &Path, safe_mode: bool) -> Option<LastWallpaperState> {
    if safe_mode {
        return None;
    }
    let state = load_last_wallpaper(&last_wallpaper_path(base_dir))?;
    if !state.source_path.is_file() {
        tracing::warn!(
            path = %state.source_path.display(),
            "persisted wallpaper file missing on startup; skipping boot restore"
        );
        return None;
    }
    if detect_package_kind(&state.source_path).is_none() {
        tracing::warn!(
            path = %state.source_path.display(),
            "persisted wallpaper format unsupported on startup; skipping boot restore"
        );
        return None;
    }
    Some(LastWallpaperState {
        schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
        entry_id: state.entry_id,
        source_path: state.source_path,
        params: state.params.sanitized(),
    })
}

/// Computes `ControlFlow::WaitUntil` duration while `gpu.is_none()`, preventing infinite sleep
/// whenever a boot/Explorer reattach is pending.
pub fn compute_idle_reattach_wait(
    has_pending: bool,
    retry_after: Option<Instant>,
    now: Instant,
) -> Option<Duration> {
    if let Some(target) = retry_after {
        return Some(
            target
                .saturating_duration_since(now)
                .clamp(Duration::from_millis(50), PARK_WAIT),
        );
    }
    has_pending.then_some(Duration::from_millis(50))
}

/// Returns true only when video playback should draw a new frame or apply dirty params.
pub fn should_render_video_tick(
    is_paused: bool,
    elapsed: Duration,
    frame_interval: Duration,
    force_redraw: bool,
) -> (bool, bool) {
    let try_pop = !is_paused && elapsed >= frame_interval;
    (try_pop, force_redraw)
}

/// Computes next event-loop wake delay from exact frame deadline (`IDLE_WAIT` when paused).
pub fn compute_video_poll_wait(
    is_paused: bool,
    elapsed: Duration,
    frame_interval: Duration,
) -> Duration {
    if is_paused {
        return IDLE_WAIT;
    }
    let remaining = frame_interval.saturating_sub(elapsed);
    remaining.clamp(Duration::from_millis(1), Duration::from_millis(50))
}

/// Advances a video frame deadline without accumulating timer-overshoot drift.
///
/// Resets relative to `now` when playback lags behind by more than 2 frame intervals
/// (e.g. pause/stall/resume) to prevent burst catch-up.
pub fn advance_frame_deadline(prev_deadline: Instant, now: Instant, delay: Duration) -> Instant {
    let target = prev_deadline + delay;
    if now.saturating_duration_since(target) > delay.saturating_mul(2) {
        now + delay
    } else {
        target
    }
}

/// Advances the last popped FFmpeg frame timestamp without accumulating overshoot drift.
pub fn advance_last_frame_at(prev_at: Instant, now: Instant, interval: Duration) -> Instant {
    let target = prev_at + interval;
    if now.saturating_duration_since(target) > interval.saturating_mul(2) {
        now
    } else {
        target
    }
}

/// Computes daemon sleep mode; `None` means `ControlFlow::Wait` (pure park until IPC/tray wake).
pub fn compute_daemon_poll_wait(
    kind: SleepMediaKind,
    is_paused: bool,
    elapsed: Duration,
    next_interval: Duration,
) -> Option<Duration> {
    if matches!(kind, SleepMediaKind::None) {
        return None;
    }
    if is_paused || matches!(kind, SleepMediaKind::StaticImage) {
        return Some(PARK_WAIT);
    }
    match kind {
        SleepMediaKind::Video => Some(compute_video_poll_wait(false, elapsed, next_interval)),
        SleepMediaKind::AnimatedImage => {
            Some(next_interval.clamp(Duration::from_millis(16), PARK_WAIT))
        }
        SleepMediaKind::Shader => Some(next_interval.clamp(Duration::from_millis(1), PARK_WAIT)),
        SleepMediaKind::None | SleepMediaKind::StaticImage => None,
    }
}

#[derive(Debug, Clone)]
pub enum DaemonCmd {
    SetActiveWallpaper {
        entry_id: String,
        source_path: PathBuf,
        params: Option<PlaybackParams>,
    },
    SetPaused(bool),
    SetMuted(bool),
    SetMasterVolume(f32),
    SessionLocked(bool),
    SetSharpness(f32),
    UpdatePlaybackParams(PlaybackParams),
    NextWallpaper,
    ReloadConfig,
    RestoreDefaultWallpaper,
    Shutdown,
}

static SHUFFLE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_shuffle_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let seq = SHUFFLE_SEQ.fetch_add(1, Ordering::Relaxed);
    nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[cfg(test)]
pub fn minute_of_day_from_utc_secs(utc_secs: u64, offset_minutes: i32) -> u16 {
    let utc_min = ((utc_secs / 60) % 1440) as i32;
    (utc_min + offset_minutes).rem_euclid(1440) as u16
}

#[cfg(test)]
fn resolve_next_playlist_wallpaper(
    store: &PlaylistStore,
    library: &LibraryIndex,
    now_minutes: u16,
    current_index: &mut usize,
) -> Option<(String, PathBuf)> {
    let (_, weekday) = local_clock_minute_and_weekday();
    resolve_next_playlist_wallpaper_at(
        store,
        library,
        now_minutes,
        weekday,
        current_index,
        next_shuffle_seed(),
    )
}

fn resolve_next_playlist_wallpaper_at(
    store: &PlaylistStore,
    library: &LibraryIndex,
    now_minutes: u16,
    weekday_sun0: u8,
    current_index: &mut usize,
    shuffle_seed: u64,
) -> Option<(String, PathBuf)> {
    for playlist in &store.playlists {
        let (_, valid) =
            active_valid_pool_with_schedule(playlist, now_minutes, weekday_sun0, library);
        let Some(next_idx) =
            next_index(valid.len(), *current_index, playlist.shuffle, shuffle_seed)
        else {
            continue;
        };
        if let Some(entry_id) = valid.get(next_idx).copied() {
            if let Some(entry) = library.get(entry_id) {
                *current_index = next_idx;
                return Some((entry.id.clone(), entry.source_path.clone()));
            }
        }
    }
    None
}

fn select_active_playlist_and_schedule<'a>(
    store: &'a PlaylistStore,
    library: &LibraryIndex,
    now_minutes: u16,
    weekday_sun0: u8,
) -> Option<(&'a vela_core::playlist::Playlist, Option<String>)> {
    for pl in &store.playlists {
        let (label, valid) =
            active_valid_pool_with_schedule(pl, now_minutes, weekday_sun0, library);
        if !valid.is_empty() {
            let key = label.map(|lbl| format!("{}::{lbl}", pl.id));
            return Some((pl, key));
        }
    }
    None
}

fn sync_startup_on_boot(
    manager: &mut dyn StartupManager,
    enabled: bool,
    exe_path: &Path,
    portable_mode: bool,
) -> Result<bool, String> {
    apply_autostart_if_changed(manager, !enabled, enabled, exe_path, portable_mode)
}

fn apply_autostart_if_changed(
    manager: &mut dyn StartupManager,
    prev_enabled: bool,
    next_enabled: bool,
    exe_path: &Path,
    portable_mode: bool,
) -> Result<bool, String> {
    if prev_enabled == next_enabled {
        return Ok(false);
    }
    manager.set_enabled(exe_path, portable_mode, next_enabled)?;
    Ok(true)
}

/// Pure IPC request dispatcher updating shared `EngineState` and queuing daemon commands.
#[cfg(test)]
pub fn handle_ipc_request(
    req: IpcRequest,
    shared: &Mutex<EngineState>,
    cmd_tx: &Sender<DaemonCmd>,
    shutdown_flag: &AtomicBool,
) -> (IpcResponse, bool) {
    handle_ipc_request_at(req, shared, cmd_tx, shutdown_flag, None)
}

fn normalize_unit_f32(value: f32, default_val: f32) -> f32 {
    let v = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        default_val
    };
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

fn ipc_err(code: &str, message: impl Into<String>) -> (IpcResponse, bool) {
    (
        IpcResponse::Error {
            code: code.to_string(),
            message: message.into(),
        },
        false,
    )
}

fn handle_set_active_wallpaper(
    entry_id: String,
    source_path: String,
    params: Option<PlaybackParams>,
    shared: &Mutex<EngineState>,
    cmd_tx: &Sender<DaemonCmd>,
) -> (IpcResponse, bool) {
    let trimmed = source_path.trim();
    let path = PathBuf::from(trimmed);
    if trimmed.is_empty() || !path.is_file() {
        return ipc_err(
            "invalid_source",
            format!("wallpaper source missing or empty: '{trimmed}'"),
        );
    }
    let Some(kind) = detect_package_kind(&path) else {
        return ipc_err(
            "unsupported_format",
            format!("unsupported wallpaper extension: '{trimmed}'"),
        );
    };
    if kind == PackageKind::Shader {
        if let Err(err) = read_and_validate_wgsl_file(&path) {
            return ipc_err("invalid_shader", err.to_string());
        }
    }
    let Ok(mut s) = shared.lock() else {
        return ipc_err("internal_error", "engine state lock unavailable");
    };
    if s.safe_mode {
        return ipc_err(
            "safe_mode",
            "safe mode active; wallpaper activation blocked",
        );
    }
    if cmd_tx
        .send(DaemonCmd::SetActiveWallpaper {
            entry_id: entry_id.clone(),
            source_path: path,
            params: params.map(PlaybackParams::sanitized),
        })
        .is_err()
    {
        return ipc_err("shutting_down", "engine daemon is shutting down");
    }
    s.active_wallpapers = vec![entry_id];
    s.paused = false;
    (IpcResponse::Ack, false)
}

fn handle_restore_default_wallpaper(
    shared: &Mutex<EngineState>,
    cmd_tx: &Sender<DaemonCmd>,
    base_dir: Option<&Path>,
) -> (IpcResponse, bool) {
    if let Some(dir) = base_dir {
        let backup = dir.join("original_wallpaper.txt");
        if !backup.is_file() {
            return ipc_err("no_backup", "original wallpaper backup file not found");
        }
    }
    let Ok(mut s) = shared.lock() else {
        return ipc_err("internal_error", "engine state lock unavailable");
    };
    if cmd_tx.send(DaemonCmd::RestoreDefaultWallpaper).is_err() {
        return ipc_err("shutting_down", "engine daemon is shutting down");
    }
    s.active_wallpapers.clear();
    (IpcResponse::Ack, false)
}

fn send_cmd_locked<F>(
    shared: &Mutex<EngineState>,
    cmd_tx: &Sender<DaemonCmd>,
    update_fn: F,
) -> (IpcResponse, bool)
where
    F: FnOnce(&mut EngineState) -> DaemonCmd,
{
    let Ok(mut s) = shared.lock() else {
        return ipc_err("internal_error", "engine state lock unavailable");
    };
    let mut next_state = s.clone();
    let cmd = update_fn(&mut next_state);
    if cmd_tx.send(cmd).is_err() {
        return ipc_err("shutting_down", "engine daemon is shutting down");
    }
    *s = next_state;
    (IpcResponse::Ack, false)
}

fn handle_next_wallpaper(
    cmd_tx: &Sender<DaemonCmd>,
    base_dir: Option<&Path>,
) -> (IpcResponse, bool) {
    if let Some(dir) = base_dir {
        let store = PlaylistStore::load(&dir.join("playlists.json")).unwrap_or_default();
        let lib = LibraryIndex::load(&dir.join("library").join("library.json")).unwrap_or_default();
        let (now_min, weekday) = local_clock_minute_and_weekday();
        let mut idx = 0usize;
        if resolve_next_playlist_wallpaper_at(
            &store,
            &lib,
            now_min,
            weekday,
            &mut idx,
            next_shuffle_seed(),
        )
        .is_none()
        {
            return ipc_err(
                "no_playlist",
                "no playlist with available wallpapers configured",
            );
        }
    }
    if cmd_tx.send(DaemonCmd::NextWallpaper).is_err() {
        return ipc_err("shutting_down", "engine daemon is shutting down");
    }
    (IpcResponse::Ack, false)
}

/// IPC request dispatcher with optional app `base_dir` validation for restore/playlist commands.
pub fn handle_ipc_request_at(
    req: IpcRequest,
    shared: &Mutex<EngineState>,
    cmd_tx: &Sender<DaemonCmd>,
    shutdown_flag: &AtomicBool,
    base_dir: Option<&Path>,
) -> (IpcResponse, bool) {
    match req {
        IpcRequest::Ping => (IpcResponse::Pong, false),
        IpcRequest::GetState => {
            let state = shared.lock().map(|s| s.clone()).unwrap_or_default();
            (IpcResponse::State(state), false)
        }
        IpcRequest::SetActiveWallpaper {
            entry_id,
            source_path,
            params,
        } => handle_set_active_wallpaper(entry_id, source_path, params, shared, cmd_tx),
        IpcRequest::SetPaused(paused) => send_cmd_locked(shared, cmd_tx, |s| {
            s.paused = paused;
            DaemonCmd::SetPaused(paused)
        }),
        IpcRequest::NextWallpaper => handle_next_wallpaper(cmd_tx, base_dir),
        IpcRequest::SetMuted(muted) => send_cmd_locked(shared, cmd_tx, |s| {
            s.muted = muted;
            DaemonCmd::SetMuted(muted)
        }),
        IpcRequest::ToggleMute => send_cmd_locked(shared, cmd_tx, |s| {
            s.muted = !s.muted;
            DaemonCmd::SetMuted(s.muted)
        }),
        IpcRequest::SetMasterVolume(volume) => {
            let clamped = normalize_unit_f32(volume, 0.5);
            send_cmd_locked(shared, cmd_tx, |s| {
                s.master_volume = clamped;
                DaemonCmd::SetMasterVolume(clamped)
            })
        }
        IpcRequest::SetSharpness(value) => {
            let clamped = normalize_unit_f32(value, 0.0);
            if cmd_tx.send(DaemonCmd::SetSharpness(clamped)).is_err() {
                return ipc_err("shutting_down", "engine daemon is shutting down");
            }
            (IpcResponse::Ack, false)
        }
        IpcRequest::UpdatePlaybackParams(params) => {
            if cmd_tx
                .send(DaemonCmd::UpdatePlaybackParams(params.sanitized()))
                .is_err()
            {
                return ipc_err("shutting_down", "engine daemon is shutting down");
            }
            (IpcResponse::Ack, false)
        }
        IpcRequest::ApplyConfig => {
            if cmd_tx.send(DaemonCmd::ReloadConfig).is_err() {
                return ipc_err("shutting_down", "engine daemon is shutting down");
            }
            (IpcResponse::Ack, false)
        }
        IpcRequest::RestoreDefaultWallpaper => {
            handle_restore_default_wallpaper(shared, cmd_tx, base_dir)
        }
        IpcRequest::Shutdown => {
            shutdown_flag.store(true, Ordering::Relaxed);
            let _ = cmd_tx.send(DaemonCmd::Shutdown);
            (IpcResponse::Ack, true)
        }
    }
}

/// Returns true if an existing `vela-engine` instance answers `Ping` on `pipe_name`.
pub fn ping_existing_daemon(pipe_name: &str) -> bool {
    let mut client = None;
    for attempt in 0..6 {
        match NamedPipeHandle::connect_client(pipe_name) {
            Ok(c) => {
                client = Some(c);
                break;
            }
            Err(crate::platform::windows::pipe::PipeError::Win32 { code: 231, .. }) => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(crate::platform::windows::pipe::PipeError::Win32 { code: 2, .. })
                if attempt < 2 =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return false,
        }
    }
    let Some(mut client) = client else {
        return false;
    };
    if write_frame(&mut client, &IpcRequest::Ping).is_err() {
        return false;
    }
    matches!(
        client.read_frame_timeout::<IpcResponse>(Duration::from_millis(500)),
        Ok(IpcResponse::Pong)
    )
}

#[cfg(all(test, windows))]
pub fn spawn_ipc_server(
    pipe_name: String,
    shared: Arc<Mutex<EngineState>>,
    cmd_tx: Sender<DaemonCmd>,
    shutdown_flag: Arc<AtomicBool>,
) -> JoinHandle<()> {
    spawn_ipc_server_with_wake(pipe_name, shared, cmd_tx, shutdown_flag, None, None)
}

#[cfg(windows)]
struct IpcServerContext {
    pipe_name: String,
    shared: Arc<Mutex<EngineState>>,
    cmd_tx: Sender<DaemonCmd>,
    shutdown_flag: Arc<AtomicBool>,
    wake_fn: Option<Arc<dyn Fn() + Send + Sync>>,
    base_dir: Option<PathBuf>,
}

#[cfg(windows)]
fn serve_ipc_client(mut server: NamedPipeHandle, ctx: &IpcServerContext, read_timeout: Duration) {
    match server.read_frame_timeout::<IpcRequest>(read_timeout) {
        Ok(req) => {
            let (resp, stop) = handle_ipc_request_at(
                req,
                &ctx.shared,
                &ctx.cmd_tx,
                &ctx.shutdown_flag,
                ctx.base_dir.as_deref(),
            );
            let _ = write_frame(&mut server, &resp);
            if let Some(ref wake) = ctx.wake_fn {
                wake();
            }
            if stop {
                ctx.shutdown_flag.store(true, Ordering::Relaxed);
                // Unblock any pending `ConnectNamedPipe` in the listener loop.
                let _ = NamedPipeHandle::connect_client(&ctx.pipe_name);
            }
            server.wait_peer_close(Duration::from_millis(150));
        }
        Err(
            err @ (vela_core::error::VelaError::IpcJson { .. }
            | vela_core::error::VelaError::IpcFrameTooLarge { .. }),
        ) => {
            let _ = write_frame(
                &mut server,
                &IpcResponse::Error {
                    code: "bad_frame".to_string(),
                    message: err.to_string(),
                },
            );
            server.wait_peer_close(Duration::from_millis(50));
        }
        Err(_) => {}
    }
}

#[cfg(windows)]
struct ActiveClientGuard(Arc<std::sync::atomic::AtomicUsize>);

#[cfg(windows)]
impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(windows)]
pub fn spawn_ipc_server_with_wake(
    pipe_name: String,
    shared: Arc<Mutex<EngineState>>,
    cmd_tx: Sender<DaemonCmd>,
    shutdown_flag: Arc<AtomicBool>,
    wake_fn: Option<Arc<dyn Fn() + Send + Sync>>,
    base_dir: Option<PathBuf>,
) -> JoinHandle<()> {
    spawn_ipc_server_with_timeout(
        pipe_name,
        shared,
        cmd_tx,
        shutdown_flag,
        wake_fn,
        base_dir,
        Duration::from_secs(2),
    )
}

#[cfg(windows)]
fn spawn_ipc_server_with_timeout(
    pipe_name: String,
    shared: Arc<Mutex<EngineState>>,
    cmd_tx: Sender<DaemonCmd>,
    shutdown_flag: Arc<AtomicBool>,
    wake_fn: Option<Arc<dyn Fn() + Send + Sync>>,
    base_dir: Option<PathBuf>,
    read_timeout: Duration,
) -> JoinHandle<()> {
    use std::sync::atomic::AtomicUsize;
    const MAX_CONCURRENT_CLIENTS: usize = 8;

    let ctx = Arc::new(IpcServerContext {
        pipe_name,
        shared,
        cmd_tx,
        shutdown_flag,
        wake_fn,
        base_dir,
    });
    let active_clients = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        while !ctx.shutdown_flag.load(Ordering::Relaxed) {
            let mut server = match NamedPipeHandle::create_server(&ctx.pipe_name) {
                Ok(pipe) => pipe,
                Err(err) => {
                    tracing::warn!(error = %err, "CreateNamedPipeW failed; retrying");
                    thread::sleep(Duration::from_millis(250));
                    continue;
                }
            };
            if let Err(err) = server.accept() {
                tracing::debug!(error = %err, "ConnectNamedPipe ended with error");
                continue;
            }
            if ctx.shutdown_flag.load(Ordering::Relaxed) {
                break;
            }
            if active_clients.load(Ordering::Acquire) >= MAX_CONCURRENT_CLIENTS {
                let _ = write_frame(
                    &mut server,
                    &IpcResponse::Error {
                        code: "server_busy".to_string(),
                        message: "too many concurrent IPC clients".to_string(),
                    },
                );
                server.wait_peer_close(Duration::from_millis(50));
                continue;
            }
            let ctx_c = Arc::clone(&ctx);
            active_clients.fetch_add(1, Ordering::AcqRel);
            let guard = ActiveClientGuard(Arc::clone(&active_clients));
            thread::spawn(move || {
                let _guard = guard;
                serve_ipc_client(server, &ctx_c, read_timeout);
            });
        }
    })
}

type WindowAttachSpec = (String, Arc<Window>, u32, u32);

enum ActiveGpuBackend {
    None,
    NativeD3d11(D3d11WallpaperHost),
    WgpuFallback(MediaGpuRenderer),
}

impl ActiveGpuBackend {
    fn is_some(&self) -> bool {
        !matches!(self, Self::None)
    }

    fn is_native(&self) -> bool {
        matches!(self, Self::NativeD3d11(_))
    }

    fn is_wgpu(&self) -> bool {
        matches!(self, Self::WgpuFallback(_))
    }
}

enum ActiveMedia {
    None,
    VideoMf {
        source: PathBuf,
        fps: u32,
        next_frame_at: Instant,
        last_presented_at: Option<Instant>,
        paused_released: bool,
    },
    Video {
        source: PathBuf,
        fps: u32,
        hw_mode: HwAccelMode,
        yuv: YuvMetadata,
        last_reported_backend: &'static str,
        worker: Option<DecodeWorker>,
        last_frame_at: Instant,
        last_presented_at: Option<Instant>,
    },
    Image {
        image: AnimatedImage,
        scheduler: FrameScheduler,
        last_tick: Instant,
        uploaded_once: bool,
    },
    Shader {
        last_presented_at: Option<Instant>,
    },
}

fn default_app_paths(force_portable: bool) -> vela_core::paths::AppPaths {
    let exe_dir = std::env::current_exe()
        .ok()
        .map(|p| vela_core::paths::exe_parent_dir(&p))
        .unwrap_or_else(|| PathBuf::from("."));
    let app_data = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Vela"))
        .unwrap_or_else(|| exe_dir.clone());
    resolve_app_paths_with_config(&exe_dir, &app_data, force_portable)
}

fn extract_hwnd(window: &Window) -> Result<usize, String> {
    let handle = window
        .window_handle()
        .map_err(|err| format!("failed to get window handle: {err}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Ok(win32.hwnd.get() as usize),
        _ => Err("expected Win32 window handle".to_string()),
    }
}

const MF_MAX_CONSECUTIVE_ERRORS: u32 = 3;
const MF_ERROR_BACKOFF_STEP_MS: u64 = 250;
const CRASH_STATE_FILE_NAME: &str = "crash_state.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MfRecoveryAction {
    RetryAfter(Duration),
    FallbackFfmpeg,
    Detach,
}

fn decide_mf_error_action(
    is_device_removed: bool,
    consecutive_errors: u32,
    has_video_source: bool,
) -> MfRecoveryAction {
    if !has_video_source {
        return MfRecoveryAction::Detach;
    }
    if is_device_removed || consecutive_errors >= MF_MAX_CONSECUTIVE_ERRORS {
        return MfRecoveryAction::FallbackFfmpeg;
    }
    let mult = u64::from(consecutive_errors.max(1));
    MfRecoveryAction::RetryAfter(Duration::from_millis(MF_ERROR_BACKOFF_STEP_MS * mult))
}

fn crash_state_path(paths: &vela_core::paths::AppPaths) -> PathBuf {
    paths.base_dir.join(CRASH_STATE_FILE_NAME)
}

fn evaluate_startup_crash_guard(
    path: &Path,
    default_backend: &str,
    now_secs: u64,
) -> (CrashGuardState, CrashOutcome) {
    let mut state = match load_crash_state(path, default_backend) {
        Ok(st) => st,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "corrupt crash state; resetting");
            CrashGuardState::new(default_backend)
        }
    };
    let outcome = record_crash(&mut state, now_secs);
    if let Err(err) = save_crash_state(path, &state) {
        tracing::warn!(path = %path.display(), error = %err, "failed persisting crash state");
    }
    (state, outcome)
}

fn renderer_backend_key(renderer: RendererBackend) -> &'static str {
    match renderer {
        RendererBackend::Vulkan => "vulkan",
        RendererBackend::Gl => "gl",
        RendererBackend::Auto | RendererBackend::Dx12 => "dx12",
    }
}

fn apply_crash_outcome_to_config(
    config: &mut Config,
    initial_backend: &str,
    outcome: &CrashOutcome,
) -> Option<String> {
    let target = match outcome {
        CrashOutcome::DowngradeBackend { to, .. } => to.as_str(),
        CrashOutcome::StayOnCurrent { backend } => backend.as_str(),
        CrashOutcome::EnterSafeMode { .. } => return None,
    };
    if target == initial_backend {
        return None;
    }
    config.performance.video_backend = VideoBackendMode::Ffmpeg;
    config.graphics.renderer = match target {
        "vulkan" => RendererBackend::Vulkan,
        "gl" => RendererBackend::Gl,
        "dx12" | "dx12_warp" => RendererBackend::Dx12,
        _ => config.graphics.renderer,
    };
    (target == "dx12_warp").then(|| "dx12_warp".to_string())
}

fn prefers_wgpu_renderer(renderer: RendererBackend, renderer_override: Option<&str>) -> bool {
    matches!(renderer, RendererBackend::Vulkan | RendererBackend::Gl) || renderer_override.is_some()
}

struct DaemonApp {
    paths: vela_core::paths::AppPaths,
    config: Config,
    shared: Arc<Mutex<EngineState>>,
    cmd_rx: Receiver<DaemonCmd>,
    shutdown_flag: Arc<AtomicBool>,
    backend: Win32DesktopBackend,
    taskbar_watcher: Option<TaskbarCreatedWatcher>,
    target: Option<DesktopTarget>,
    gpu: ActiveGpuBackend,
    guards: Vec<AttachedWindowGuard>,
    windows: Vec<Arc<Window>>,
    monitor_dims: Vec<(String, u32, u32)>,
    media: ActiveMedia,
    audio_shared: Arc<AudioSharedState>,
    audio_guard: Option<AudioPlaybackGuard>,
    active_entry_id: Option<String>,
    last_source: Option<PathBuf>,
    playback_params: PlaybackParams,
    force_redraw: bool,
    manual_paused: bool,
    guard_paused: bool,
    lock_state: LockPauseState,
    guard_target_fps: Option<u32>,
    guard_occluded_fps: Option<u32>,
    source_video_fps: Option<f64>,
    last_guard_poll: Instant,
    last_liveness_check: Instant,
    mf_consecutive_errors: u32,
    video_retry_failures: u32,
    video_retry_after: Option<Instant>,
    pending_reattach_source: Option<PathBuf>,
    reattach_failures: u32,
    reattach_retry_after: Option<Instant>,
    crash_state: CrashGuardState,
    initial_backend: String,
    pipe_name: String,
    renderer_override: Option<String>,
    pending_reactivate_source: Option<PathBuf>,
    pending_renderer_reset: bool,
    safe_mode: bool,
    playlists: PlaylistStore,
    playlist_index: usize,
    last_rotation_at: Instant,
    last_schedule_check: Instant,
    last_schedule_label: Option<String>,
    shutting_down: bool,
}

impl DaemonApp {
    fn new(
        paths: vela_core::paths::AppPaths,
        config: Config,
        shared: Arc<Mutex<EngineState>>,
        cmd_rx: Receiver<DaemonCmd>,
        shutdown_flag: Arc<AtomicBool>,
        crash_state: CrashGuardState,
        safe_mode: bool,
    ) -> Self {
        let boot_wp = resolve_boot_wallpaper(&paths.base_dir, safe_mode);
        let (initial_entry_id, playback_params, initial_pending_source) = match boot_wp {
            Some(wp) => (wp.entry_id, wp.params.sanitized(), Some(wp.source_path)),
            None => (
                None,
                PlaybackParams {
                    fit_mode: config.display.fit_mode,
                    ..Default::default()
                },
                None,
            ),
        };
        let playlists =
            PlaylistStore::load(&paths.base_dir.join("playlists.json")).unwrap_or_default();
        let audio_shared = Arc::new(AudioSharedState::new(
            config.audio.master_volume,
            0.0,
            config.audio.muted,
        ));
        audio_shared.set_auto_mute_flags(
            config.audio.auto_mute_fullscreen,
            config.audio.auto_mute_other_audio,
        );
        let initial_backend = renderer_backend_key(config.graphics.renderer).to_string();
        Self {
            paths,
            config,
            shared,
            cmd_rx,
            shutdown_flag,
            backend: Win32DesktopBackend::new(),
            taskbar_watcher: None,
            target: None,
            gpu: ActiveGpuBackend::None,
            guards: Vec::new(),
            windows: Vec::new(),
            monitor_dims: Vec::new(),
            media: ActiveMedia::None,
            audio_shared,
            audio_guard: None,
            active_entry_id: initial_entry_id,
            last_source: None,
            playback_params,
            force_redraw: false,
            manual_paused: false,
            guard_paused: false,
            lock_state: LockPauseState::default(),
            guard_target_fps: None,
            guard_occluded_fps: None,
            source_video_fps: None,
            last_guard_poll: Instant::now(),
            last_liveness_check: Instant::now(),
            mf_consecutive_errors: 0,
            video_retry_failures: 0,
            video_retry_after: None,
            pending_reattach_source: initial_pending_source,
            reattach_failures: 0,
            reattach_retry_after: None,
            crash_state,
            initial_backend,
            pipe_name: DEFAULT_PIPE_NAME.to_string(),
            renderer_override: None,
            pending_reactivate_source: None,
            pending_renderer_reset: false,
            safe_mode,
            playlists,
            playlist_index: 0,
            last_rotation_at: Instant::now(),
            last_schedule_check: Instant::now(),
            last_schedule_label: None,
            shutting_down: false,
        }
    }

    fn reload_playlists_and_audio(&mut self, cfg: &Config) {
        match PlaylistStore::load(&self.paths.base_dir.join("playlists.json")) {
            Ok(store) => self.playlists = store,
            Err(err) => {
                tracing::warn!(error = %err, "failed reloading playlists.json; keeping previous playlists");
            }
        }
        self.audio_shared.set_master_volume(cfg.audio.master_volume);
        self.audio_shared.set_muted(cfg.audio.muted);
        self.audio_shared.set_auto_mute_flags(
            cfg.audio.auto_mute_fullscreen,
            cfg.audio.auto_mute_other_audio,
        );
        if let Ok(mut st) = self.shared.lock() {
            st.master_volume = cfg.audio.master_volume;
            st.muted = cfg.audio.muted;
        }
        self.refresh_active_entry_volume();
        if !self.safe_mode
            && self.pending_reactivate_source.is_none()
            && matches!(self.media, ActiveMedia::VideoMf { .. })
            && self
                .audio_guard
                .as_ref()
                .is_some_and(AudioPlaybackGuard::is_finished)
        {
            if let Some(src) = self.last_source.clone() {
                self.audio_guard = Some(AudioPlaybackGuard::spawn(
                    src,
                    Arc::clone(&self.audio_shared),
                ));
            }
        }
    }

    fn apply_reloaded_config(&mut self, cfg: Config, startup: &mut dyn StartupManager) {
        let prev_autostart = self.config.general.start_with_windows;
        let next_autostart = cfg.general.start_with_windows;
        let backend_changed = self.config.performance.video_backend
            != cfg.performance.video_backend
            || self.config.performance.hwaccel_mode != cfg.performance.hwaccel_mode;
        let renderer_changed = self.config.graphics.renderer != cfg.graphics.renderer;
        if self.last_source.is_none() {
            self.playback_params.fit_mode = cfg.display.fit_mode;
        }
        if renderer_changed {
            self.renderer_override = None;
        }
        if (backend_changed || renderer_changed) && self.last_source.is_some() {
            self.pending_reactivate_source = self.last_source.clone();
            self.pending_renderer_reset = renderer_changed;
        }
        #[cfg(windows)]
        set_tray_language(cfg.general.language);
        #[cfg(windows)]
        update_tray_hotkeys(&cfg.general.tray_hotkeys);
        #[cfg(windows)]
        update_drawer_hotkey(
            cfg.desktop_drawer
                .enabled
                .then(|| cfg.desktop_drawer.hotkey.clone())
                .flatten(),
        );
        #[cfg(windows)]
        sync_desktop_drawer_config(&cfg.desktop_drawer, cfg.general.theme, cfg.general.language);
        #[cfg(windows)]
        sync_taskbar_config(&cfg.taskbar);
        if cfg.display.mode != DisplayMode::PerMonitor && self.monitor_dims.len() > 1 {
            tracing::warn!(
                mode = ?cfg.display.mode,
                "multi-monitor Clone/Span layout is not implemented yet; using independent PerMonitor surfaces"
            );
        }
        if let Ok(exe_path) = std::env::current_exe() {
            if let Err(err) = apply_autostart_if_changed(
                startup,
                prev_autostart,
                next_autostart,
                &exe_path,
                self.paths.portable,
            ) {
                tracing::warn!(error = %err, "failed updating Start with Windows registry entry");
            }
        }
        self.reload_playlists_and_audio(&cfg);
        self.config = cfg;
        self.initial_backend = renderer_backend_key(self.config.graphics.renderer).to_string();
        self.video_retry_failures = 0;
        self.video_retry_after = None;
        self.sync_effective_max_fps_state();
        self.last_guard_poll = Instant::now()
            .checked_sub(GUARD_POLL_INTERVAL)
            .unwrap_or_else(Instant::now);
        match self
            .lock_state
            .reconcile_config(self.config.performance.pause_on_lock, self.manual_paused)
        {
            LockReconcile::Pause => {
                self.stop_video_worker();
                self.release_mf_pause_sample();
            }
            LockReconcile::Resume => self.force_redraw = true,
            LockReconcile::None => {}
        }
        self.sync_audio_paused_state();
        self.force_redraw = true;
    }

    fn stop_audio_guard(&mut self) {
        if let Some(mut guard) = self.audio_guard.take() {
            guard.stop();
        }
    }

    fn refresh_active_entry_volume(&self) {
        let lib_path = self.paths.library_dir.join("library.json");
        let Ok(lib) = LibraryIndex::load(&lib_path) else {
            return;
        };
        let entry_vol = self
            .active_entry_id
            .as_deref()
            .and_then(|id| lib.get(id))
            .or_else(|| {
                self.last_source
                    .as_deref()
                    .and_then(|src| lib.entries.iter().find(|e| e.source_path == src))
            })
            .map(|e| e.volume)
            .unwrap_or(0.0);
        self.audio_shared.set_entry_volume(entry_vol);
    }

    fn sync_audio_paused_state(&self) {
        let effective = self.manual_paused || self.guard_paused || self.lock_state.paused_by_lock;
        self.audio_shared.set_paused(effective);
        if let Ok(mut st) = self.shared.lock() {
            st.paused = effective;
        }
    }

    fn set_active_backend_label(&self, label: &str) {
        if let Ok(mut st) = self.shared.lock() {
            st.active_backend = label.to_string();
        }
    }

    fn set_active_renderer_info(&self, renderer_backend: &str, adapter_name: &str) {
        if let Ok(mut st) = self.shared.lock() {
            st.renderer_backend = renderer_backend.to_string();
            st.adapter_name = adapter_name.to_string();
        }
    }

    fn resolve_effective_max_fps(&self) -> Option<u32> {
        resolve_configured_fps_cap(
            self.config.performance.unlimited_fps,
            self.config.performance.max_fps,
            self.config.performance.match_video_fps,
            self.source_video_fps,
        )
    }

    fn is_unlimited_active(&self) -> bool {
        self.resolve_effective_max_fps().is_none() && self.guard_occluded_fps.is_none()
    }

    fn sync_effective_max_fps_state(&self) {
        let unlimited = self.is_unlimited_active();
        let effective = self
            .guard_occluded_fps
            .map(|v| v.max(1))
            .or_else(|| self.resolve_effective_max_fps());
        if let Ok(mut st) = self.shared.lock() {
            st.source_video_fps = self.source_video_fps;
            st.unlimited_fps = unlimited;
            st.effective_max_fps = effective;
        }
    }

    fn set_source_video_fps(&mut self, fps: Option<f64>) {
        self.source_video_fps = fps.filter(|v| v.is_finite() && (1.0..=240.0).contains(v));
        self.sync_effective_max_fps_state();
        self.last_guard_poll = Instant::now()
            .checked_sub(GUARD_POLL_INTERVAL)
            .unwrap_or_else(Instant::now);
    }

    fn ensure_windows_attached(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Result<Vec<WindowAttachSpec>, String> {
        let _ = self
            .backend
            .enable_dpi_awareness()
            .map_err(|err| err.to_string())?;
        if self.taskbar_watcher.is_none() {
            self.taskbar_watcher = TaskbarCreatedWatcher::new().ok();
        }
        let target = self
            .backend
            .resolve_target()
            .map_err(|err| err.to_string())?;
        let monitors = self
            .backend
            .enumerate_monitors()
            .map_err(|err| err.to_string())?;
        let workerw_origin = self
            .backend
            .client_origin_screen(target.workerw)
            .map_err(|err| err.to_string())?;
        let plans = plan_monitor_sync(&monitors, workerw_origin, &[]);
        if plans.is_empty() {
            return Err("no active monitors available for wallpaper attachment".to_string());
        }

        let mut specs = Vec::with_capacity(plans.len());
        let mut guards = Vec::with_capacity(plans.len());
        let mut windows = Vec::with_capacity(plans.len());
        let mut dims = Vec::with_capacity(plans.len());
        for plan in plans {
            let rect = plan.client_rect;
            let (w, h) = (rect.width.max(1) as u32, rect.height.max(1) as u32);
            let attrs = Window::default_attributes()
                .with_title("Vela Wallpaper")
                .with_decorations(false)
                .with_resizable(false)
                .with_active(false)
                .with_visible(false)
                .with_position(PhysicalPosition::new(rect.x, rect.y))
                .with_inner_size(PhysicalSize::new(w, h));
            let win = Arc::new(
                event_loop
                    .create_window(attrs)
                    .map_err(|err| err.to_string())?,
            );
            let hwnd = extract_hwnd(&win)?;
            self.backend
                .prepare_child_window(hwnd)
                .map_err(|err| err.to_string())?;
            let guard = self
                .backend
                .attach_window(hwnd, &target)
                .map_err(|err| err.to_string())?;
            self.backend
                .position_child_window(hwnd, rect)
                .map_err(|err| err.to_string())?;
            guards.push(guard);
            windows.push(Arc::clone(&win));
            dims.push((plan.monitor_name.clone(), w, h));
            specs.push((plan.monitor_name, win, w, h));
        }
        self.guards = guards;
        self.windows = windows;
        self.monitor_dims = dims;
        self.target = Some(target);
        Ok(specs)
    }

    fn ensure_native_host(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        if self.gpu.is_native() {
            return Ok(());
        }
        self.detach_desktop();
        let specs = self.ensure_windows_attached(event_loop)?;
        let mut targets = Vec::with_capacity(specs.len());
        for (name, win, w, h) in &specs {
            targets.push((name.clone(), extract_hwnd(win)?, *w, *h));
        }
        let host = D3d11WallpaperHost::init_with_preference(
            &targets,
            &self.config.graphics.gpu_preference,
        )
        .map_err(|err| err.to_string())?;
        let adapter_name = {
            let cands = crate::platform::windows::d3d11_mf::enumerate_dxgi_adapters();
            vela_core::probe::select_adapter(&cands, &self.config.graphics, false, None, None)
                .map(|sel| sel.candidate.name)
                .or_else(|| {
                    self.config
                        .graphics
                        .cached_probe
                        .as_ref()
                        .map(|c| c.adapter_name.clone())
                })
                .unwrap_or_default()
        };
        tracing::info!(
            swapchains = targets.len(),
            adapter = %adapter_name,
            "native D3D11 + Media Foundation host initialized (wgpu/ffmpeg skipped)"
        );
        self.set_active_renderer_info("d3d11", &adapter_name);
        self.gpu = ActiveGpuBackend::NativeD3d11(host);
        Ok(())
    }

    fn ensure_wgpu_host(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        if self.gpu.is_wgpu() {
            return Ok(());
        }
        self.detach_desktop();
        let specs = self.ensure_windows_attached(event_loop)?;
        let is_laptop = query_power_status()
            .and_then(|s| s.is_laptop)
            .unwrap_or(false);
        let renderer = MediaGpuRenderer::init(
            event_loop.owned_display_handle(),
            &specs,
            &self.config.graphics,
            self.renderer_override.as_deref(),
            is_laptop,
        )
        .map_err(|err| err.to_string())?;
        tracing::info!(
            adapter = %renderer.adapter_name,
            backend = %renderer.resolved_backend,
            surfaces = renderer.surfaces.len(),
            "lazy wgpu fallback renderer initialized"
        );
        self.set_active_renderer_info(&renderer.resolved_backend, &renderer.adapter_name);
        self.gpu = ActiveGpuBackend::WgpuFallback(renderer);
        Ok(())
    }

    fn detach_desktop(&mut self) {
        self.stop_audio_guard();
        self.stop_video_worker();
        self.media = ActiveMedia::None;
        // Drop GPU backend (and MF SourceReader/DXGI swapchains) before detaching child HWNDs.
        self.gpu = ActiveGpuBackend::None;
        replace_guards(&mut self.guards, Vec::new());
        self.windows.clear();
        self.monitor_dims.clear();
        self.target = None;
        self.set_active_backend_label("");
        self.set_active_renderer_info("", "");
        self.set_source_video_fps(None);
    }

    fn stop_video_worker(&mut self) {
        if let ActiveMedia::Video { ref mut worker, .. } = self.media {
            if let Some(mut w) = worker.take() {
                w.stop();
            }
        }
    }

    fn max_surface_dimensions(&self) -> (u32, u32) {
        self.monitor_dims
            .iter()
            .map(|(_, w, h)| ((*w).max(2), (*h).max(2)))
            .max_by_key(|(w, h)| (*w as u64) * (*h as u64))
            .unwrap_or((1920, 1080))
    }

    fn current_post_params(&self) -> (PostProcessParams, vela_core::config::FitMode, f32) {
        let p = self.playback_params.sanitized();
        let post = PostProcessParams {
            brightness: p.brightness,
            contrast: p.contrast,
            saturation: p.saturation,
            sharpness: p.sharpness,
            speed: p.speed,
            ..Default::default()
        };
        (post, p.fit_mode, p.speed)
    }

    fn try_activate_video_mf(
        &mut self,
        event_loop: &ActiveEventLoop,
        source: &Path,
    ) -> Result<(), String> {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let probed_fps = if matches!(ext.as_str(), "mkv" | "webm") {
            let ffmpeg = resolve_ffmpeg_exe_for_mode(&self.paths.addons_dir, self.paths.portable);
            let ffprobe = resolve_ffprobe_exe_for_mode(&self.paths.addons_dir, self.paths.portable);
            ffmpeg.and_then(|ff| {
                probe_video_info_ex(&ff, ffprobe.as_deref(), source).map(|(_, _, fps, _)| fps)
            })
        } else {
            None
        };
        self.ensure_native_host(event_loop)?;
        let (post, fit, speed) = self.current_post_params();
        let ActiveGpuBackend::NativeD3d11(ref mut host) = self.gpu else {
            return Err("native D3D11 host unavailable".into());
        };
        let (w, h, raw_fps, yuv) = host.open_video(source).map_err(|err| err.to_string())?;
        let fps = if probed_fps.is_some() {
            host.set_fps_hint(probed_fps)
        } else {
            raw_fps
        };
        // Decode & render first frame immediately so unsupported/software-only MF falls back fast.
        let frame = host.step_video_frame().map_err(|err| err.to_string())?;
        let fps = host.video_fps().unwrap_or(fps);
        host.set_video_last_pts(frame.pts_hns);
        host.render_all(post, fit).map_err(|err| err.to_string())?;
        tracing::info!(
            mode = frame.mode,
            size = %format!("{w}x{h}"),
            coded = %format!("{}x{}", frame.coded_width, frame.coded_height),
            array_size = frame.array_size,
            fps,
            bt601 = yuv.is_bt601,
            full_range = yuv.full_range,
            "activated native MF+D3D11 zero-copy video"
        );
        self.set_active_backend_label(BACKEND_MF_ZEROCOPY);
        self.set_source_video_fps((fps > 0).then_some(f64::from(fps)));
        let delay = compute_hns_frame_delay(None, frame.pts_hns, speed, fps);
        self.media = ActiveMedia::VideoMf {
            source: source.to_path_buf(),
            fps,
            next_frame_at: Instant::now() + delay,
            last_presented_at: Some(Instant::now()),
            paused_released: false,
        };
        Ok(())
    }

    fn activate_video_ffmpeg(&mut self, event_loop: &ActiveEventLoop, source: PathBuf) {
        if let Err(err) = self.ensure_wgpu_host(event_loop) {
            tracing::error!(error = %err, "failed initializing lazy wgpu fallback");
            return;
        }
        match self.start_video_decoder(&source) {
            Ok((worker, fps, yuv)) => {
                let hw_mode = self.config.performance.hwaccel_mode;
                let label = format_ffmpeg_backend_label(hw_mode, worker.active_backend());
                if let ActiveGpuBackend::WgpuFallback(ref mut r) = self.gpu {
                    r.restore_default_shader();
                    r.set_yuv_metadata(yuv);
                }
                self.set_active_backend_label(label);
                self.set_source_video_fps((fps > 0).then_some(f64::from(fps)));
                self.media = ActiveMedia::Video {
                    source,
                    fps,
                    hw_mode,
                    yuv,
                    last_reported_backend: label,
                    worker: Some(worker),
                    last_frame_at: Instant::now(),
                    last_presented_at: None,
                };
            }
            Err(err) => {
                tracing::error!(error = %err, "failed opening ffmpeg fallback decoder");
                self.media = ActiveMedia::None;
                self.set_active_backend_label("");
                self.set_source_video_fps(None);
                let delay = compute_video_retry_backoff(self.video_retry_failures);
                self.video_retry_failures = self.video_retry_failures.saturating_add(1);
                self.video_retry_after = Some(Instant::now() + delay);
            }
        }
    }

    fn start_video_decoder(
        &self,
        source: &Path,
    ) -> Result<(DecodeWorker, u32, YuvMetadata), String> {
        let ffmpeg = resolve_ffmpeg_exe_for_mode(&self.paths.addons_dir, self.paths.portable)
            .ok_or_else(|| "ffmpeg not found in addons_dir or PATH".to_string())?;
        let ffprobe = resolve_ffprobe_exe_for_mode(&self.paths.addons_dir, self.paths.portable);
        let (max_w, max_h) = self.max_surface_dimensions();
        let (src_w, src_h, fps, yuv) = probe_video_info_ex(&ffmpeg, ffprobe.as_deref(), source)
            .unwrap_or((max_w, max_h, 30, YuvMetadata::default()));
        let (w, h) = clamp_video_dimensions(src_w, src_h, max_w, max_h);
        let skip_scale = src_w == w && src_h == h;
        let hw_mode = self.config.performance.hwaccel_mode;
        let prefer_hw = match hw_mode {
            HwAccelMode::Sw => false,
            HwAccelMode::D3d11va | HwAccelMode::Auto => true,
        };
        tracing::info!(
            source_size = %format!("{src_w}x{src_h}"),
            target_size = %format!("{w}x{h}"),
            skip_scale,
            hwaccel = ?hw_mode,
            prefer_hw,
            fps,
            bt601 = yuv.is_bt601,
            full_range = yuv.full_range,
            ring_capacity = DEFAULT_RING_BUFFER_CAPACITY,
            "starting video decode worker (nv12)"
        );
        let decoder = FfmpegPipeDecoder::open_ex(
            ffmpeg,
            source.to_path_buf(),
            w,
            h,
            fps,
            prefer_hw,
            skip_scale,
        )
        .map_err(|err| err.to_string())?;
        Ok((
            DecodeWorker::spawn(Box::new(decoder), DEFAULT_RING_BUFFER_CAPACITY),
            fps,
            yuv,
        ))
    }

    fn sync_active_wallpaper_id(&mut self, entry_id: Option<String>) {
        self.active_entry_id = entry_id.clone();
        if let Ok(mut st) = self.shared.lock() {
            st.active_wallpapers = entry_id.into_iter().collect();
        }
    }

    fn activate_shader_wallpaper(
        &mut self,
        event_loop: &ActiveEventLoop,
        source: PathBuf,
        prev_entry_id: Option<String>,
        prev_source: Option<PathBuf>,
    ) {
        if self.safe_mode {
            tracing::warn!("safe mode active; ignoring wallpaper activation");
            self.sync_active_wallpaper_id(prev_entry_id);
            return;
        }
        if !source.is_file() {
            tracing::warn!(path = %source.display(), "wallpaper source missing");
            self.sync_active_wallpaper_id(prev_entry_id);
            return;
        }
        let wgsl = match read_and_validate_wgsl_file(&source) {
            Ok(text) => text,
            Err(err) => {
                tracing::error!(path = %source.display(), error = %err, "rejected invalid WGSL shader");
                self.sync_active_wallpaper_id(prev_entry_id);
                self.last_source = prev_source;
                return;
            }
        };
        let backup = self.paths.base_dir.join("original_wallpaper.txt");
        if !backup.exists() {
            let wp = Win32WallpaperBackend;
            if let Err(err) = backup_original_wallpaper_once(&wp, &backup) {
                tracing::warn!(error = %err, "failed backing up original Windows wallpaper");
            }
        }
        if let ActiveGpuBackend::WgpuFallback(ref mut r) = self.gpu {
            if let Err(err) = r.try_replace_shader(&wgsl) {
                tracing::error!(error = %err, "rejected invalid WGSL shader");
                self.sync_active_wallpaper_id(prev_entry_id);
                self.last_source = prev_source;
                return;
            }
            let label = format!("{} ({})", BACKEND_WGPU_SHADER, r.resolved_backend);
            self.finish_shader_activation(source, &label);
            return;
        }
        self.stop_audio_guard();
        self.stop_video_worker();
        if let Err(err) = self.ensure_wgpu_host(event_loop) {
            tracing::error!(error = %err, "failed initializing wgpu shader host");
            self.sync_active_wallpaper_id(None);
            self.last_source = None;
            self.set_active_backend_label("");
            return;
        }
        let label = if let ActiveGpuBackend::WgpuFallback(ref mut r) = self.gpu {
            if let Err(err) = r.try_replace_shader(&wgsl) {
                tracing::error!(error = %err, "rejected invalid WGSL shader");
                self.media = ActiveMedia::None;
                self.sync_active_wallpaper_id(None);
                self.last_source = None;
                self.set_active_backend_label("");
                return;
            }
            format!("{} ({})", BACKEND_WGPU_SHADER, r.resolved_backend)
        } else {
            BACKEND_WGPU_SHADER.to_string()
        };
        self.finish_shader_activation(source, &label);
    }

    fn finish_shader_activation(&mut self, source: PathBuf, label: &str) {
        self.stop_audio_guard();
        self.stop_video_worker();
        self.video_retry_failures = 0;
        self.video_retry_after = None;
        self.last_source = Some(source);
        self.set_active_backend_label(label);
        self.set_source_video_fps(None);
        self.sync_audio_paused_state();
        self.media = ActiveMedia::Shader {
            last_presented_at: None,
        };
    }

    fn activate_image_wallpaper(
        &mut self,
        event_loop: &ActiveEventLoop,
        source: &Path,
        use_wgpu_renderer: bool,
    ) {
        let image = match decode_image_file(source) {
            Ok(img) => img,
            Err(err) => {
                tracing::error!(error = %err, "failed decoding image wallpaper");
                return;
            }
        };
        let (post, fit, _) = self.current_post_params();
        self.set_source_video_fps(None);
        if use_wgpu_renderer {
            if let Err(err) = self.ensure_wgpu_host(event_loop) {
                tracing::error!(error = %err, "failed initializing wgpu image host");
                return;
            }
            let label = if let ActiveGpuBackend::WgpuFallback(ref mut r) = self.gpu {
                r.restore_default_shader();
                if let Some(frame) = image.frames.first() {
                    r.upload_rgba(frame.width, frame.height, &frame.rgba);
                    r.render_all(post, fit);
                }
                format!("wgpu-image ({})", r.resolved_backend)
            } else {
                "wgpu-image".to_string()
            };
            let scheduler = FrameScheduler::new(image.delays());
            self.set_active_backend_label(&label);
            self.media = ActiveMedia::Image {
                image,
                scheduler,
                last_tick: Instant::now(),
                uploaded_once: true,
            };
            return;
        }
        if let Err(err) = self.ensure_native_host(event_loop) {
            tracing::error!(error = %err, "failed initializing D3D11 image host");
            return;
        }
        let uploaded = if let ActiveGpuBackend::NativeD3d11(ref mut host) = self.gpu {
            if let Some(frame) = image.frames.first() {
                host.upload_image(frame.width, frame.height, &frame.rgba)
                    .and_then(|()| host.render_all(post, fit))
                    .map_err(|err| err.to_string())
            } else {
                Ok(())
            }
        } else {
            Err("native D3D11 host unavailable".into())
        };
        if let Err(err) = uploaded {
            tracing::error!(error = %err, "failed uploading image to D3D11 host");
            return;
        }
        let scheduler = FrameScheduler::new(image.delays());
        self.set_active_backend_label(BACKEND_D3D11_IMAGE);
        self.media = ActiveMedia::Image {
            image,
            scheduler,
            last_tick: Instant::now(),
            uploaded_once: true,
        };
    }

    fn activate_wallpaper(&mut self, event_loop: &ActiveEventLoop, source: PathBuf) {
        if self.safe_mode {
            tracing::warn!("safe mode active; ignoring wallpaper activation");
            return;
        }
        if !source.is_file() {
            tracing::warn!(path = %source.display(), "wallpaper source missing");
            return;
        }
        let Some(kind) = detect_package_kind(&source) else {
            tracing::warn!(path = %source.display(), "unsupported wallpaper extension");
            return;
        };
        let backup = self.paths.base_dir.join("original_wallpaper.txt");
        if !backup.exists() {
            let wp = Win32WallpaperBackend;
            if let Err(err) = backup_original_wallpaper_once(&wp, &backup) {
                tracing::warn!(error = %err, "failed backing up original Windows wallpaper");
            }
        }
        if kind == PackageKind::Shader {
            let prev_entry = self.active_entry_id.clone();
            let prev_src = self.last_source.clone();
            self.activate_shader_wallpaper(event_loop, source, prev_entry, prev_src);
            return;
        }
        self.stop_audio_guard();
        self.stop_video_worker();
        self.video_retry_failures = 0;
        self.video_retry_after = None;
        self.last_source = Some(source.clone());
        self.refresh_active_entry_volume();
        self.audio_shared.set_speed(self.playback_params.speed);
        self.sync_audio_paused_state();
        let use_wgpu_renderer = prefers_wgpu_renderer(
            self.config.graphics.renderer,
            self.renderer_override.as_deref(),
        );
        match kind {
            PackageKind::Video => {
                let order =
                    select_video_backend_order(self.config.performance.video_backend, &source);
                if !use_wgpu_renderer && order.first() == Some(&BACKEND_MF_ZEROCOPY) {
                    match self.try_activate_video_mf(event_loop, &source) {
                        Ok(()) => {
                            self.audio_guard = Some(AudioPlaybackGuard::spawn(
                                source,
                                Arc::clone(&self.audio_shared),
                            ));
                            return;
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "native MF+D3D11 unavailable; falling back to ffmpeg-pipe"
                            );
                        }
                    }
                } else if use_wgpu_renderer {
                    tracing::info!(
                        renderer = ?self.config.graphics.renderer,
                        override_backend = ?self.renderer_override,
                        "routing video through wgpu renderer to honor graphics.renderer"
                    );
                }
                self.activate_video_ffmpeg(event_loop, source);
            }
            PackageKind::Image => {
                self.activate_image_wallpaper(event_loop, &source, use_wgpu_renderer)
            }
            PackageKind::Shader => {}
        }
    }

    fn process_commands(&mut self, event_loop: &ActiveEventLoop) {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                DaemonCmd::SetActiveWallpaper {
                    entry_id,
                    source_path,
                    params,
                } => {
                    tracing::info!(entry_id = %entry_id, path = %source_path.display(), "activating wallpaper");
                    if let Some(p) = params {
                        self.playback_params = p.sanitized();
                    }
                    self.manual_paused = false;
                    self.clear_reattach_state();
                    let prev_entry = self.active_entry_id.clone();
                    let prev_source = self.last_source.clone();
                    self.active_entry_id = Some(entry_id);
                    if detect_package_kind(&source_path) == Some(PackageKind::Shader) {
                        self.activate_shader_wallpaper(
                            event_loop,
                            source_path,
                            prev_entry,
                            prev_source,
                        );
                    } else {
                        self.activate_wallpaper(event_loop, source_path);
                    }
                    self.persist_active_wallpaper();
                }
                DaemonCmd::SetPaused(p) => {
                    self.manual_paused = p;
                    self.sync_audio_paused_state();
                    if p {
                        let tier = self.shared.lock().map(|s| s.tier).unwrap_or_default();
                        if resolve_pause_mode(self.config.performance.pause_mode, tier)
                            == EffectivePauseMode::Deep
                        {
                            self.stop_video_worker();
                            self.release_mf_pause_sample();
                        }
                    }
                }
                DaemonCmd::SetMuted(muted) => {
                    self.config.audio.muted = muted;
                    self.audio_shared.set_muted(muted);
                }
                DaemonCmd::SetMasterVolume(vol) => {
                    self.config.audio.master_volume = vol;
                    self.audio_shared.set_master_volume(vol);
                }
                DaemonCmd::SessionLocked(locked) => {
                    if locked {
                        if self.lock_state.on_session_lock(
                            self.config.performance.pause_on_lock,
                            self.manual_paused,
                        ) {
                            tracing::info!("session locked; pausing wallpaper");
                            self.sync_audio_paused_state();
                            self.stop_video_worker();
                            self.release_mf_pause_sample();
                        }
                    } else if self.lock_state.on_session_unlock(self.manual_paused) {
                        tracing::info!("session unlocked; resuming wallpaper");
                        self.sync_audio_paused_state();
                        self.force_redraw = true;
                    }
                }
                DaemonCmd::SetSharpness(value) => {
                    self.playback_params.sharpness = if value.is_finite() {
                        value.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.force_redraw = true;
                    self.persist_active_wallpaper();
                }
                DaemonCmd::UpdatePlaybackParams(params) => {
                    self.playback_params = params.sanitized();
                    self.audio_shared.set_speed(self.playback_params.speed);
                    self.force_redraw = true;
                    self.persist_active_wallpaper();
                }
                DaemonCmd::NextWallpaper => {
                    let lib_path = self.paths.library_dir.join("library.json");
                    let library = LibraryIndex::load(&lib_path).unwrap_or_default();
                    let (now_min, weekday) = local_clock_minute_and_weekday();
                    if let Some((entry_id, path)) = resolve_next_playlist_wallpaper_at(
                        &self.playlists,
                        &library,
                        now_min,
                        weekday,
                        &mut self.playlist_index,
                        next_shuffle_seed(),
                    ) {
                        self.last_rotation_at = Instant::now();
                        self.active_entry_id = Some(entry_id.clone());
                        if let Ok(mut s) = self.shared.lock() {
                            s.active_wallpapers = vec![entry_id];
                            s.paused = false;
                        }
                        self.manual_paused = false;
                        self.clear_reattach_state();
                        self.sync_audio_paused_state();
                        self.activate_wallpaper(event_loop, path);
                        self.persist_active_wallpaper();
                    } else {
                        tracing::warn!("NextWallpaper skipped: no playlist with valid entries");
                    }
                }
                DaemonCmd::ReloadConfig => match load_config(&self.paths.config_file) {
                    Ok(cfg) => {
                        let mut startup = Win32StartupManager;
                        self.apply_reloaded_config(cfg, &mut startup);
                        if let Some(src) = self.pending_reactivate_source.take() {
                            if std::mem::take(&mut self.pending_renderer_reset) {
                                self.detach_desktop();
                            }
                            self.activate_wallpaper(event_loop, src);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            path = %self.paths.config_file.display(),
                            error = %err,
                            "failed reloading config.toml; keeping previous config"
                        );
                    }
                },
                DaemonCmd::RestoreDefaultWallpaper => {
                    self.active_entry_id = None;
                    self.last_source = None;
                    self.clear_reattach_state();
                    self.detach_desktop();
                    if let Err(err) =
                        clear_last_wallpaper(&last_wallpaper_path(&self.paths.base_dir))
                    {
                        tracing::warn!(error = %err, "failed clearing last_wallpaper.json");
                    }
                    let backup = self.paths.base_dir.join("original_wallpaper.txt");
                    if backup.is_file() {
                        let mut wp = Win32WallpaperBackend;
                        let _ = restore_original_wallpaper(&mut wp, &backup);
                    }
                }
                DaemonCmd::Shutdown => {
                    self.shutdown(event_loop);
                    return;
                }
            }
        }
    }

    fn effective_cap_fps(&self) -> u32 {
        if let Some(occ) = self.guard_occluded_fps {
            return occ.max(1);
        }
        match (self.resolve_effective_max_fps(), self.guard_target_fps) {
            (None, _) => 0,
            (Some(cap), Some(guard_fps)) => cap.min(guard_fps.max(1)),
            (Some(cap), None) => cap,
        }
    }

    fn update_guard(&mut self) {
        if self.last_guard_poll.elapsed() < GUARD_POLL_INTERVAL {
            return;
        }
        self.last_guard_poll = Instant::now();
        let power = query_power_status();
        let fullscreen_active = is_fullscreen_active();
        self.audio_shared.set_fullscreen_active(fullscreen_active);
        let inputs = GuardInputs {
            fullscreen_active,
            occluded: is_desktop_occluded(),
            on_battery: power.and_then(|p| p.ac_line_online) == Some(false),
            battery_saver_on: power.and_then(|p| p.battery_saver_on) == Some(true),
            foreground_process: get_foreground_process_name(),
        };
        let tier = self.shared.lock().map(|s| s.tier).unwrap_or_default();
        let refresh_hz = primary_monitor_refresh_hz();
        let mut effective_perf = self.config.performance.clone();
        let configured_cap = self.resolve_effective_max_fps();
        effective_perf.max_fps = configured_cap.unwrap_or(0);
        match evaluate_guard(&inputs, &effective_perf, tier, refresh_hz) {
            GuardDecision::Paused { mode, .. } => {
                self.guard_paused = true;
                self.guard_occluded_fps = None;
                self.sync_audio_paused_state();
                if mode == EffectivePauseMode::Deep {
                    self.stop_video_worker();
                    self.release_mf_pause_sample();
                }
            }
            GuardDecision::Occluded { target_fps } => {
                self.guard_paused = false;
                self.guard_occluded_fps = Some(target_fps);
                self.guard_target_fps = Some(target_fps);
                self.sync_audio_paused_state();
            }
            GuardDecision::Active { target_fps } => {
                self.guard_paused = false;
                self.guard_occluded_fps = None;
                self.guard_target_fps = configured_cap.map(|_| target_fps);
                self.sync_audio_paused_state();
            }
        }
        self.sync_effective_max_fps_state();
    }

    fn release_mf_pause_sample(&mut self) {
        if let ActiveMedia::VideoMf {
            ref mut paused_released,
            ..
        } = self.media
        {
            if !*paused_released {
                if let ActiveGpuBackend::NativeD3d11(ref mut host) = self.gpu {
                    host.release_video_sample_for_pause();
                }
                *paused_released = true;
            }
        }
    }

    fn handle_mf_error(&mut self, event_loop: &ActiveEventLoop, err: MfError) {
        tracing::error!(error = %err, "native MF+D3D11 error");
        let is_lost = matches!(err, MfError::DeviceRemoved { .. });
        self.mf_consecutive_errors = self.mf_consecutive_errors.saturating_add(1);
        let fallback_src = match &self.media {
            ActiveMedia::VideoMf { source, .. } => Some(source.clone()),
            _ => None,
        };
        match decide_mf_error_action(is_lost, self.mf_consecutive_errors, fallback_src.is_some()) {
            MfRecoveryAction::RetryAfter(backoff) => {
                if let ActiveMedia::VideoMf { next_frame_at, .. } = &mut self.media {
                    *next_frame_at = Instant::now() + backoff;
                }
                tracing::warn!(
                    consecutive_errors = self.mf_consecutive_errors,
                    backoff_ms = backoff.as_millis() as u64,
                    "backing off native MF+D3D11 retry"
                );
            }
            MfRecoveryAction::FallbackFfmpeg => {
                self.mf_consecutive_errors = 0;
                if let Some(src) = fallback_src {
                    tracing::warn!(
                        is_lost,
                        "switching native MF+D3D11 video to ffmpeg-pipe fallback"
                    );
                    self.activate_video_ffmpeg(event_loop, src);
                }
            }
            MfRecoveryAction::Detach => {
                self.mf_consecutive_errors = 0;
                self.detach_desktop();
            }
        }
    }

    fn render_tick(&mut self, event_loop: &ActiveEventLoop) {
        let is_paused = self.manual_paused || self.guard_paused || self.lock_state.paused_by_lock;
        if is_paused && !self.force_redraw {
            return;
        }
        let force_redraw = std::mem::take(&mut self.force_redraw);
        let (params, fit, speed) = self.current_post_params();
        match self.gpu {
            ActiveGpuBackend::None => {}
            ActiveGpuBackend::NativeD3d11(_) => {
                self.render_tick_native(event_loop, is_paused, force_redraw, params, fit, speed);
            }
            ActiveGpuBackend::WgpuFallback(_) => {
                self.render_tick_wgpu(is_paused, force_redraw, params, fit, speed);
            }
        }
    }

    fn render_tick_native(
        &mut self,
        event_loop: &ActiveEventLoop,
        is_paused: bool,
        force_redraw: bool,
        params: PostProcessParams,
        fit: vela_core::config::FitMode,
        speed: f32,
    ) {
        let mut mf_err: Option<MfError> = None;
        let mut mf_ok = false;
        let cap_fps = self.effective_cap_fps();
        let ActiveGpuBackend::NativeD3d11(ref mut host) = self.gpu else {
            return;
        };
        match &mut self.media {
            ActiveMedia::VideoMf {
                fps,
                next_frame_at,
                last_presented_at,
                paused_released,
                ..
            } => {
                let now = Instant::now();
                if !is_paused && now >= *next_frame_at {
                    *paused_released = false;
                    let prev_pts = host.video_last_pts();
                    let do_present =
                        should_present_frame(*last_presented_at, now, cap_fps, force_redraw);
                    match host.step_video_frame_ex(do_present) {
                        Ok(frame) => {
                            host.set_video_last_pts(frame.pts_hns);
                            let delay =
                                compute_hns_frame_delay(prev_pts, frame.pts_hns, speed, *fps);
                            *next_frame_at = advance_frame_deadline(*next_frame_at, now, delay);
                            if do_present {
                                if let Err(err) = host.render_all(params, fit) {
                                    mf_err = Some(err);
                                } else {
                                    *last_presented_at = Some(now);
                                    mf_ok = true;
                                }
                            } else {
                                mf_ok = true;
                            }
                        }
                        Err(err) => mf_err = Some(err),
                    }
                } else if force_redraw && host.has_renderable_media() {
                    if let Err(err) = host.render_all(params, fit) {
                        mf_err = Some(err);
                    } else {
                        *last_presented_at = Some(now);
                        mf_ok = true;
                    }
                }
            }
            ActiveMedia::Image {
                image,
                scheduler,
                last_tick,
                uploaded_once,
            } => {
                let prev = scheduler.current_index();
                let next = if is_paused {
                    prev
                } else {
                    scheduler.advance(last_tick.elapsed().mul_f32(clamp_speed(speed)))
                };
                *last_tick = Instant::now();
                if !*uploaded_once || next != prev {
                    if let Some(frame) = image.frames.get(next) {
                        if let Err(err) = host
                            .upload_image(frame.width, frame.height, &frame.rgba)
                            .and_then(|()| host.render_all(params, fit))
                        {
                            mf_err = Some(err);
                        } else {
                            *uploaded_once = true;
                        }
                    }
                } else if force_redraw && *uploaded_once {
                    if let Err(err) = host.render_all(params, fit) {
                        mf_err = Some(err);
                    }
                }
            }
            ActiveMedia::None | ActiveMedia::Video { .. } | ActiveMedia::Shader { .. } => {}
        }
        if mf_ok {
            self.mf_consecutive_errors = 0;
        }
        if let Some(err) = mf_err {
            self.handle_mf_error(event_loop, err);
        }
    }

    fn try_resume_wgpu_video(&mut self) {
        if self.video_retry_after.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let source = match &self.media {
            ActiveMedia::Video {
                source,
                worker: None,
                ..
            } => source.clone(),
            _ => return,
        };
        match self.start_video_decoder(&source) {
            Ok((w, detected_fps, detected_yuv)) => {
                self.video_retry_failures = 0;
                self.video_retry_after = None;
                if let ActiveMedia::Video {
                    ref mut worker,
                    ref mut fps,
                    ref mut yuv,
                    hw_mode,
                    ref mut last_reported_backend,
                    ..
                } = self.media
                {
                    let label = format_ffmpeg_backend_label(hw_mode, w.active_backend());
                    *last_reported_backend = label;
                    *worker = Some(w);
                    *fps = detected_fps;
                    *yuv = detected_yuv;
                    if let Ok(mut st) = self.shared.lock() {
                        st.active_backend = label.to_string();
                    }
                }
            }
            Err(err) => {
                let delay = compute_video_retry_backoff(self.video_retry_failures);
                self.video_retry_failures = self.video_retry_failures.saturating_add(1);
                self.video_retry_after = Some(Instant::now() + delay);
                tracing::warn!(
                    error = %err,
                    backoff_ms = delay.as_millis() as u64,
                    failures = self.video_retry_failures,
                    "wgpu video decoder restart failed; backing off"
                );
            }
        }
    }

    fn render_tick_wgpu(
        &mut self,
        is_paused: bool,
        force_redraw: bool,
        params: PostProcessParams,
        fit: vela_core::config::FitMode,
        speed: f32,
    ) {
        if !is_paused {
            self.try_resume_wgpu_video();
        }
        let cap_fps = self.effective_cap_fps();
        let mut backend_label_update: Option<&'static str> = None;
        let ActiveGpuBackend::WgpuFallback(ref mut renderer) = self.gpu else {
            return;
        };
        match &mut self.media {
            ActiveMedia::None | ActiveMedia::VideoMf { .. } => {}
            ActiveMedia::Shader { last_presented_at } => {
                let now = Instant::now();
                if should_present_frame(*last_presented_at, now, cap_fps, force_redraw) {
                    renderer.render_all(params, fit);
                    *last_presented_at = Some(now);
                }
            }
            ActiveMedia::Video {
                worker: Some(ref w),
                hw_mode,
                yuv,
                last_reported_backend,
                last_frame_at,
                last_presented_at,
                fps,
                ..
            } => {
                let cur_label = format_ffmpeg_backend_label(*hw_mode, w.active_backend());
                if cur_label != *last_reported_backend {
                    *last_reported_backend = cur_label;
                    backend_label_update = Some(cur_label);
                }
                renderer.set_yuv_metadata(*yuv);
                let frame_interval = compute_video_frame_interval(*fps, speed);
                let (try_pop, dirty_redraw) = should_render_video_tick(
                    is_paused,
                    last_frame_at.elapsed(),
                    frame_interval,
                    force_redraw,
                );
                let now = Instant::now();
                if try_pop {
                    if let Some(frame) = w.pop_frame() {
                        let do_present =
                            should_present_frame(*last_presented_at, now, cap_fps, dirty_redraw);
                        if do_present {
                            match frame.format {
                                VideoPixelFormat::Nv12 => {
                                    if let Some((y, uv)) = frame.nv12_planes() {
                                        renderer.upload_nv12(frame.width, frame.height, y, uv);
                                    }
                                }
                                VideoPixelFormat::Rgba => {
                                    renderer.upload_rgba(frame.width, frame.height, &frame.data);
                                }
                            }
                            renderer.render_all(params, fit);
                            *last_presented_at = Some(now);
                        }
                        w.recycle_frame(frame);
                        *last_frame_at = advance_last_frame_at(*last_frame_at, now, frame_interval);
                    } else if dirty_redraw {
                        renderer.render_all(params, fit);
                        *last_presented_at = Some(now);
                    }
                } else if dirty_redraw {
                    renderer.render_all(params, fit);
                    *last_presented_at = Some(now);
                }
            }
            ActiveMedia::Video { worker: None, .. } => {
                if force_redraw {
                    renderer.render_all(params, fit);
                }
            }
            ActiveMedia::Image {
                image,
                scheduler,
                last_tick,
                uploaded_once,
            } => {
                let prev = scheduler.current_index();
                let next = if is_paused {
                    prev
                } else {
                    scheduler.advance(last_tick.elapsed().mul_f32(clamp_speed(speed)))
                };
                *last_tick = Instant::now();
                if !*uploaded_once || next != prev {
                    if let Some(frame) = image.frames.get(next) {
                        renderer.upload_rgba(frame.width, frame.height, &frame.rgba);
                        *uploaded_once = true;
                        renderer.render_all(params, fit);
                    }
                } else if force_redraw && *uploaded_once {
                    renderer.render_all(params, fit);
                }
            }
        }
        if let Some(label) = backend_label_update {
            tracing::warn!(active_backend = label, "ffmpeg decoder backend changed");
            self.set_active_backend_label(label);
        }
    }

    fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        self.shutdown_flag.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        {
            // Unblock `ConnectNamedPipe` on this daemon's pipe when shutdown originates from tray or close.
            let _ = NamedPipeHandle::connect_client(&self.pipe_name);
        }
        self.crash_state.reset(&self.initial_backend);
        let crash_path = crash_state_path(&self.paths);
        if let Err(err) = save_crash_state(&crash_path, &self.crash_state) {
            tracing::warn!(path = %crash_path.display(), error = %err, "failed clearing crash timestamps on clean exit");
        }
        self.clear_reattach_state();
        self.detach_desktop();
        #[cfg(windows)]
        restore_all_taskbars();
        #[cfg(windows)]
        destroy_desktop_drawer();
        self.taskbar_watcher = None;
        // winit 0.30.13 calls `wait_for_messages_impl` right after `about_to_wait` without
        // checking `exit_code()`; switching to `Poll` prevents blocking forever in `Wait`.
        event_loop.set_control_flow(ControlFlow::Poll);
        event_loop.exit();
    }

    fn tick_playlists(&mut self, event_loop: &ActiveEventLoop) {
        if self.manual_paused
            || self.guard_paused
            || self.lock_state.paused_by_lock
            || self.playlists.playlists.is_empty()
            || self.last_schedule_check.elapsed() < Duration::from_secs(5)
        {
            return;
        }
        self.last_schedule_check = Instant::now();
        let (now_min, weekday) = local_clock_minute_and_weekday();
        let lib_path = self.paths.library_dir.join("library.json");
        let library = LibraryIndex::load(&lib_path).unwrap_or_default();
        let Some((pl, active_schedule)) =
            select_active_playlist_and_schedule(&self.playlists, &library, now_min, weekday)
        else {
            return;
        };
        let schedule_changed = active_schedule != self.last_schedule_label;
        let interval_secs = u64::from(pl.interval.as_minutes().max(1)).saturating_mul(60);
        let interval_due = self.last_rotation_at.elapsed() >= Duration::from_secs(interval_secs);
        if !schedule_changed && !interval_due {
            return;
        }
        self.last_schedule_label = active_schedule;
        if !interval_due && self.last_source.is_none() {
            return;
        }
        if let Some((entry_id, path)) = resolve_next_playlist_wallpaper_at(
            &self.playlists,
            &library,
            now_min,
            weekday,
            &mut self.playlist_index,
            next_shuffle_seed(),
        ) {
            self.last_rotation_at = Instant::now();
            // Avoid re-initializing decoder/swapchain when auto-rotation lands on the same file.
            if self.last_source.as_deref() == Some(path.as_path()) {
                return;
            }
            self.active_entry_id = Some(entry_id.clone());
            if let Ok(mut s) = self.shared.lock() {
                s.active_wallpapers = vec![entry_id];
            }
            self.activate_wallpaper(event_loop, path);
            self.persist_active_wallpaper();
        }
    }

    fn persist_active_wallpaper(&self) {
        if !self.gpu.is_some() {
            return;
        }
        let Some(ref source_path) = self.last_source else {
            return;
        };
        let state = LastWallpaperState {
            schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
            entry_id: self.active_entry_id.clone(),
            source_path: source_path.clone(),
            params: self.playback_params.sanitized(),
        };
        let path = last_wallpaper_path(&self.paths.base_dir);
        if let Err(err) = save_last_wallpaper_atomic(&path, &state) {
            tracing::warn!(path = %path.display(), error = %err, "failed persisting last_wallpaper.json");
        }
    }

    fn ensure_taskbar_watcher(&mut self) {
        if self.taskbar_watcher.is_none() {
            self.taskbar_watcher = TaskbarCreatedWatcher::new().ok();
        }
    }

    fn clear_reattach_state(&mut self) {
        self.pending_reattach_source = None;
        self.reattach_failures = 0;
        self.reattach_retry_after = None;
    }

    fn try_reattach_pending(&mut self, event_loop: &ActiveEventLoop) {
        let Some(src) = self.pending_reattach_source.clone() else {
            return;
        };
        if self.safe_mode || !src.is_file() {
            self.clear_reattach_state();
            return;
        }
        let prev_entry = self.active_entry_id.clone();
        self.activate_wallpaper(event_loop, src.clone());
        if self.gpu.is_some() {
            let active_id = self.active_entry_id.clone();
            if let Ok(mut st) = self.shared.lock() {
                st.active_wallpapers = active_id.into_iter().collect();
                st.paused = self.manual_paused;
            }
            self.clear_reattach_state();
            return;
        }
        let delay = compute_reattach_backoff(self.reattach_failures);
        self.reattach_failures = self.reattach_failures.saturating_add(1);
        self.reattach_retry_after = Some(Instant::now() + delay);
        self.pending_reattach_source = Some(src.clone());
        self.last_source = Some(src);
        self.active_entry_id = prev_entry;
        tracing::warn!(
            failures = self.reattach_failures,
            backoff_ms = delay.as_millis() as u64,
            "WorkerW unavailable during Explorer restart; scheduling reattach retry"
        );
    }

    fn handle_reattach_if_needed(&mut self, event_loop: &ActiveEventLoop, display_changed: bool) {
        let taskbar_created = self
            .taskbar_watcher
            .as_ref()
            .is_some_and(TaskbarCreatedWatcher::take_taskbar_created);
        if taskbar_created {
            #[cfg(windows)]
            {
                crate::platform::windows::taskbar_layout::on_taskbar_created();
                reapply_taskbar_accent();
            }
        }
        if self.gpu.is_some() {
            let need_reattach = taskbar_created
                || display_changed
                || (self.last_liveness_check.elapsed() >= Duration::from_millis(500) && {
                    self.last_liveness_check = Instant::now();
                    let valid = self
                        .target
                        .is_some_and(|t| self.backend.is_window_valid(t.workerw));
                    should_reattach(ReattachTrigger {
                        taskbar_created_event: false,
                        workerw_valid: valid,
                    })
                });
            if need_reattach {
                let prev_source = self.last_source.clone();
                self.detach_desktop();
                self.pending_reattach_source = prev_source;
                self.reattach_failures = 0;
                self.reattach_retry_after = None;
                self.try_reattach_pending(event_loop);
            }
        } else if self.pending_reattach_source.is_some() {
            let due = taskbar_created
                || display_changed
                || self
                    .reattach_retry_after
                    .is_none_or(|t| Instant::now() >= t);
            if due {
                self.try_reattach_pending(event_loop);
            }
        }
    }

    fn refresh_monitors_if_display_changed(&mut self) -> bool {
        let display_changed = take_display_changed();
        if display_changed {
            if let Ok(list) = self.backend.enumerate_monitors() {
                let names: Vec<String> = list.into_iter().map(|m| m.device_name).collect();
                if let Ok(mut st) = self.shared.lock() {
                    st.monitors = names;
                }
            }
        }
        display_changed
    }

    fn next_poll_wait(&self) -> Option<Duration> {
        let is_paused = self.manual_paused || self.guard_paused || self.lock_state.paused_by_lock;
        match &self.media {
            ActiveMedia::None => compute_daemon_poll_wait(
                SleepMediaKind::None,
                is_paused,
                Duration::ZERO,
                Duration::ZERO,
            ),
            ActiveMedia::VideoMf { next_frame_at, .. } => compute_daemon_poll_wait(
                SleepMediaKind::Video,
                is_paused,
                Duration::ZERO,
                next_frame_at.saturating_duration_since(Instant::now()),
            ),
            ActiveMedia::Video {
                last_frame_at, fps, ..
            } => compute_daemon_poll_wait(
                SleepMediaKind::Video,
                is_paused,
                last_frame_at.elapsed(),
                compute_video_frame_interval(*fps, self.playback_params.speed),
            ),
            ActiveMedia::Image {
                image,
                scheduler,
                uploaded_once,
                ..
            } if !image.is_animated() && *uploaded_once => compute_daemon_poll_wait(
                SleepMediaKind::StaticImage,
                is_paused,
                Duration::ZERO,
                scheduler.time_until_next(),
            ),
            ActiveMedia::Image { scheduler, .. } => compute_daemon_poll_wait(
                SleepMediaKind::AnimatedImage,
                is_paused,
                Duration::ZERO,
                scheduler.time_until_next(),
            ),
            ActiveMedia::Shader { .. } => {
                let shader_wait = if self.is_unlimited_active() {
                    Duration::from_millis(1)
                } else {
                    match self.effective_cap_fps() {
                        0 => Duration::from_millis(1),
                        cap => Duration::from_secs_f64(1.0 / f64::from(cap.max(1)))
                            .clamp(Duration::from_millis(1), PARK_WAIT),
                    }
                };
                compute_daemon_poll_wait(
                    SleepMediaKind::Shader,
                    is_paused,
                    Duration::ZERO,
                    shader_wait,
                )
            }
        }
    }
}

impl Drop for DaemonApp {
    fn drop(&mut self) {
        self.detach_desktop();
    }
}

impl ApplicationHandler for DaemonApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.ensure_taskbar_watcher();
        if self.pending_reattach_source.is_some() && !self.gpu.is_some() {
            self.handle_reattach_if_needed(event_loop, false);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.shutdown(event_loop);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutting_down {
            return;
        }
        self.process_commands(event_loop);
        if self.shutting_down {
            return;
        }
        let display_changed = self.refresh_monitors_if_display_changed();
        self.handle_reattach_if_needed(event_loop, display_changed);
        if self.gpu.is_some() {
            self.update_guard();
            self.tick_playlists(event_loop);
            self.render_tick(event_loop);
            match self.next_poll_wait() {
                Some(wait) => {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + wait));
                }
                None => event_loop.set_control_flow(ControlFlow::Wait),
            }
        } else if let Some(wait) = compute_idle_reattach_wait(
            self.pending_reattach_source.is_some(),
            self.reattach_retry_after,
            Instant::now(),
        ) {
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + wait));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

/// Resolves single-instance mutex conflict honestly: exit `Ok(())` only if live pipe responds.
fn decide_mutex_conflict_result(pipe_alive: bool) -> Result<(), String> {
    if pipe_alive {
        Ok(())
    } else {
        Err(
            "single-instance mutex is held by an unresponsive Vela process; close existing Vela processes and retry"
                .to_string(),
        )
    }
}

/// Returns `true` when daemon boot should persist DXGI-light `cached_probe` metadata.
fn should_persist_dxgi_boot_probe(renderer: RendererBackend) -> bool {
    matches!(renderer, RendererBackend::Auto | RendererBackend::Dx12)
}

/// Polls for an existing daemon pipe when the single-instance mutex is already held (covers boot race).
fn wait_for_booting_pipe(
    max_attempts: usize,
    step: Duration,
    mut ping_fn: impl FnMut() -> bool,
) -> bool {
    for attempt in 0..max_attempts {
        if ping_fn() {
            return true;
        }
        if attempt + 1 < max_attempts && !step.is_zero() {
            thread::sleep(step);
        }
    }
    false
}

/// Runs the background `vela-engine` daemon with Named Pipe IPC server and WorkerW attachment.
pub fn run_daemon(force_portable: bool) -> Result<(), String> {
    #[cfg(windows)]
    let _single_instance = match SingleInstanceGuard::acquire(r"Local\VelaEngineSingleInstance") {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            let pipe_alive = wait_for_booting_pipe(16, Duration::from_millis(100), || {
                ping_existing_daemon(DEFAULT_PIPE_NAME)
            });
            if pipe_alive {
                tracing::info!("vela-engine single-instance mutex already held; exiting");
            } else {
                tracing::error!(
                    "vela-engine single-instance mutex held while IPC pipe is unresponsive"
                );
            }
            return decide_mutex_conflict_result(pipe_alive);
        }
        Err(err) => {
            tracing::warn!(error = %err, "single-instance mutex unavailable; falling back to pipe ping");
            if ping_existing_daemon(DEFAULT_PIPE_NAME) {
                return Ok(());
            }
            return Err(err.to_string());
        }
    };
    if ping_existing_daemon(DEFAULT_PIPE_NAME) {
        tracing::info!("vela-engine daemon is already running; exiting");
        return Ok(());
    }
    let _ = set_below_normal_priority();

    let paths = default_app_paths(force_portable);
    let mut config = match load_config(&paths.config_file) {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::warn!(
                path = %paths.config_file.display(),
                error = %err,
                "failed loading config.toml; using defaults without overwriting file"
            );
            Config::default()
        }
    };
    #[cfg(windows)]
    if let Ok(exe_path) = std::env::current_exe() {
        let mut startup = Win32StartupManager;
        if let Err(err) = sync_startup_on_boot(
            &mut startup,
            config.general.start_with_windows,
            &exe_path,
            paths.portable,
        ) {
            tracing::warn!(error = %err, "failed syncing Start with Windows on daemon startup");
        }
    }
    let initial_backend = renderer_backend_key(config.graphics.renderer);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (crash_state, crash_outcome) =
        evaluate_startup_crash_guard(&crash_state_path(&paths), initial_backend, now_secs);
    let renderer_override =
        apply_crash_outcome_to_config(&mut config, initial_backend, &crash_outcome);
    let safe_mode = matches!(crash_outcome, CrashOutcome::EnterSafeMode { .. });
    if let CrashOutcome::EnterSafeMode {
        restore_default_wallpaper: true,
    } = crash_outcome
    {
        tracing::error!("crash guard entered safe mode after exhausting fallback backends");
        let backup = paths.base_dir.join("original_wallpaper.txt");
        if backup.is_file() {
            let mut wp = Win32WallpaperBackend;
            let _ = restore_original_wallpaper(&mut wp, &backup);
        }
    } else if let CrashOutcome::DowngradeBackend { ref from, ref to } = crash_outcome {
        tracing::warn!(from = %from, to = %to, "crash guard downgraded rendering backend");
    }

    let ram_mb = query_system_memory_mb();
    let vram_mb = query_adapter_vram_mb(&config.graphics.gpu_preference);
    let is_laptop = query_power_status()
        .and_then(|s| s.is_laptop)
        .unwrap_or(false);
    // Always use DXGI-light probe during boot so Named Pipe IPC becomes ready quickly
    // without blocking 3s+ on Vulkan/GL loader hooks before any wallpaper is activated.
    let candidates = crate::platform::windows::d3d11_mf::enumerate_dxgi_adapters();
    let selection =
        vela_core::probe::select_adapter(&candidates, &config.graphics, is_laptop, ram_mb, vram_mb);
    let detected_tier = selection.as_ref().map(|sel| sel.tier).unwrap_or_default();
    if should_persist_dxgi_boot_probe(config.graphics.renderer) {
        if let Some(ref sel) = selection {
            let stale = config
                .graphics
                .cached_probe
                .as_ref()
                .is_none_or(|c| !vela_core::probe::is_cache_valid(c, &candidates));
            if stale {
                config.graphics.cached_probe = Some(vela_core::probe::to_cached_probe(sel));
                if paths.config_file.is_file() {
                    let _ = vela_core::config::save_config(&paths.config_file, &config);
                }
            }
        }
    }

    let detected_monitors: Vec<String> = Win32DesktopBackend
        .enumerate_monitors()
        .map(|list| list.into_iter().map(|m| m.device_name).collect())
        .unwrap_or_default();
    let initial_cap = resolve_configured_fps_cap(
        config.performance.unlimited_fps,
        config.performance.max_fps,
        config.performance.match_video_fps,
        None,
    );
    let mut initial_state = EngineState {
        muted: config.audio.muted,
        master_volume: config.audio.master_volume,
        active_backend: String::new(),
        effective_max_fps: initial_cap,
        unlimited_fps: initial_cap.is_none(),
        safe_mode,
        monitors: detected_monitors,
        ..EngineState::default()
    };
    initial_state.tier = detected_tier;
    let shared = Arc::new(Mutex::new(initial_state));
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel();

    let event_loop = EventLoop::new().map_err(|err| format!("event loop init failed: {err}"))?;
    let proxy = event_loop.create_proxy();
    let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = proxy.send_event(());
    });

    #[cfg(windows)]
    let _tray_guard = {
        crate::platform::windows::tray::set_tray_portable(paths.portable);
        SystemTrayGuard::spawn(
            cmd_tx.clone(),
            Arc::clone(&shared),
            config.general.language,
            Arc::clone(&wake_fn),
        )
    };
    #[cfg(windows)]
    update_tray_hotkeys(&config.general.tray_hotkeys);
    #[cfg(windows)]
    update_drawer_hotkey(
        config
            .desktop_drawer
            .enabled
            .then(|| config.desktop_drawer.hotkey.clone())
            .flatten(),
    );
    #[cfg(windows)]
    sync_desktop_drawer_config(
        &config.desktop_drawer,
        config.general.theme,
        config.general.language,
    );
    #[cfg(windows)]
    let _taskbar_guard = TaskbarGuard::new(&config.taskbar);

    #[cfg(windows)]
    let _ipc_thread = spawn_ipc_server_with_wake(
        DEFAULT_PIPE_NAME.to_string(),
        Arc::clone(&shared),
        cmd_tx,
        Arc::clone(&shutdown_flag),
        Some(wake_fn),
        Some(paths.base_dir.clone()),
    );

    let mut app = DaemonApp::new(
        paths,
        config,
        shared,
        cmd_rx,
        shutdown_flag,
        crash_state,
        safe_mode,
    );
    app.renderer_override = renderer_override;
    let loop_res = event_loop
        .run_app(&mut app)
        .map_err(|err| format!("daemon event loop error: {err}"));
    tracing::info!(ok = loop_res.is_ok(), "daemon event loop exited");
    loop_res
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::atomic::AtomicU64;

    use vela_core::ipc::read_frame;

    use super::*;

    static TEST_PIPE_SEQ: AtomicU64 = AtomicU64::new(0);

    fn connect_with_retry(pipe: &str) -> NamedPipeHandle {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match NamedPipeHandle::connect_client(pipe) {
                Ok(client) => return client,
                Err(_) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("timed out connecting to test pipe {pipe}: {err}"),
            }
        }
    }

    #[test]
    fn ipc_server_handles_ping_state_set_wallpaper_disconnect_and_shutdown() {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(r"\\.\pipe\vela-daemon-test-{}-{seq}", std::process::id());
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();

        let server = spawn_ipc_server(pipe.clone(), Arc::clone(&shared), tx, Arc::clone(&shutdown));

        // 1. Ping -> Pong
        let mut c1 = connect_with_retry(&pipe);
        write_frame(&mut c1, &IpcRequest::Ping).unwrap();
        assert_eq!(
            read_frame::<_, IpcResponse>(&mut c1).unwrap(),
            IpcResponse::Pong
        );
        drop(c1);

        // 2. Abrupt disconnect without sending any frame must not crash the server.
        let c_drop = connect_with_retry(&pipe);
        drop(c_drop);

        // 3. SetActiveWallpaper -> Ack + state updated + DaemonCmd queued
        let tmp_wall = std::env::temp_dir().join(format!(
            "vela_daemon_ipc_wall_{}_{seq}.mp4",
            std::process::id()
        ));
        std::fs::write(&tmp_wall, b"fake").unwrap();
        let mut c2 = connect_with_retry(&pipe);
        write_frame(
            &mut c2,
            &IpcRequest::SetActiveWallpaper {
                entry_id: "night-city".to_string(),
                source_path: tmp_wall.to_string_lossy().into_owned(),
                params: None,
            },
        )
        .unwrap();
        assert_eq!(
            read_frame::<_, IpcResponse>(&mut c2).unwrap(),
            IpcResponse::Ack
        );
        drop(c2);
        let _ = std::fs::remove_file(&tmp_wall);

        // 4. GetState reflects active wallpaper
        let mut c3 = connect_with_retry(&pipe);
        write_frame(&mut c3, &IpcRequest::GetState).unwrap();
        let state_resp: IpcResponse = read_frame(&mut c3).unwrap();
        assert!(matches!(
            state_resp,
            IpcResponse::State(EngineState { active_wallpapers, .. }) if active_wallpapers == vec!["night-city"]
        ));
        drop(c3);

        // 5. UpdatePlaybackParams queues sanitized values over IPC
        let mut c_params = connect_with_retry(&pipe);
        write_frame(
            &mut c_params,
            &IpcRequest::UpdatePlaybackParams(PlaybackParams {
                speed: 2.0,
                brightness: 0.5,
                contrast: 1.5,
                saturation: 2.0,
                sharpness: 1.0,
                fit_mode: vela_core::config::FitMode::Fit,
            }),
        )
        .unwrap();
        assert_eq!(
            read_frame::<_, IpcResponse>(&mut c_params).unwrap(),
            IpcResponse::Ack
        );
        drop(c_params);

        // 6. Shutdown exits server loop cleanly
        let mut c4 = connect_with_retry(&pipe);
        write_frame(&mut c4, &IpcRequest::Shutdown).unwrap();
        assert_eq!(
            read_frame::<_, IpcResponse>(&mut c4).unwrap(),
            IpcResponse::Ack
        );
        drop(c4);

        server.join().unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(DaemonCmd::SetActiveWallpaper { .. })
        ));
        match rx.try_recv() {
            Ok(DaemonCmd::UpdatePlaybackParams(p)) => {
                assert_eq!(p.speed, 2.0);
                assert_eq!(p.brightness, 0.5);
                assert_eq!(p.contrast, 1.5);
                assert_eq!(p.saturation, 2.0);
                assert_eq!(p.sharpness, 1.0);
                assert_eq!(p.fit_mode, vela_core::config::FitMode::Fit);
            }
            other => panic!("expected UpdatePlaybackParams, got {other:?}"),
        }
        assert!(matches!(rx.try_recv(), Ok(DaemonCmd::Shutdown)));
    }

    #[test]
    fn dirty_frame_gating_and_deadline_poll_wait_skip_redundant_draws() {
        let interval = compute_video_frame_interval(60, 1.0);
        // No new frame deadline and clean params -> skips draw/present completely.
        assert_eq!(
            should_render_video_tick(false, Duration::from_millis(5), interval, false),
            (false, false)
        );
        // Dirty params while paused -> redraws immediately without popping new frame.
        assert_eq!(
            should_render_video_tick(true, Duration::from_millis(50), interval, true),
            (false, true)
        );
        // Paused sleeps full IDLE_WAIT (100ms).
        assert_eq!(
            compute_video_poll_wait(true, Duration::from_millis(5), interval),
            IDLE_WAIT
        );
        // Active video sleeps until next exact deadline (~11.6ms remaining for 60fps).
        let wait = compute_video_poll_wait(false, Duration::from_millis(5), interval);
        assert!(wait >= Duration::from_millis(10) && wait <= Duration::from_millis(13));
    }

    #[test]
    fn park_and_wake_policy_sleeps_deeply_when_idle_static_or_paused() {
        let interval = compute_video_frame_interval(60, 1.0);
        // No active wallpaper -> true blocking Wait (0% CPU until IPC/tray event).
        assert_eq!(
            compute_daemon_poll_wait(SleepMediaKind::None, false, Duration::ZERO, interval),
            None
        );
        // Static image uploaded -> parks for 1s guard check (zero 16ms polling).
        assert_eq!(
            compute_daemon_poll_wait(
                SleepMediaKind::StaticImage,
                false,
                Duration::ZERO,
                Duration::from_millis(16)
            ),
            Some(PARK_WAIT)
        );
        // Paused video -> parks for 1s guard check.
        assert_eq!(
            compute_daemon_poll_wait(SleepMediaKind::Video, true, Duration::ZERO, interval),
            Some(PARK_WAIT)
        );
    }

    #[test]
    fn qa_r8_ipc_server_survives_fuzz_20_drops_and_8_concurrent_clients() {
        use std::io::Write;
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(r"\\.\pipe\vela-qa-r8-{}-{seq}", std::process::id());
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = mpsc::channel();
        let server = spawn_ipc_server(pipe.clone(), Arc::clone(&shared), tx, Arc::clone(&shutdown));

        // 1. 20 consecutive abrupt disconnects (broken pipes).
        for _ in 0..20 {
            let c = connect_with_retry(&pipe);
            drop(c);
        }

        // 2. Fuzz frames over the live PID-isolated pipe.
        for raw in [
            0u32.to_le_bytes().to_vec(),
            u32::MAX.to_le_bytes().to_vec(),
            ((vela_core::ipc::MAX_IPC_FRAME_BYTES + 1) as u32)
                .to_le_bytes()
                .to_vec(),
            vec![2, 0, 0, 0, 0xFF, 0xFE],
        ] {
            let mut c = connect_with_retry(&pipe);
            let _ = c.write_all(&raw);
            drop(c);
        }

        // 3. 8 concurrent clients issuing mixed requests.
        let mut handles = Vec::new();
        for i in 0..8 {
            let p = pipe.clone();
            handles.push(thread::spawn(move || {
                let mut c = connect_with_retry(&p);
                let req = match i % 4 {
                    0 => IpcRequest::Ping,
                    1 => IpcRequest::GetState,
                    2 => IpcRequest::SetPaused(i % 2 == 0),
                    _ => IpcRequest::ApplyConfig,
                };
                write_frame(&mut c, &req).unwrap();
                let _ = read_frame::<_, IpcResponse>(&mut c).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        // 4. Clean single-instance ping probe + shutdown.
        assert!(ping_existing_daemon(&pipe));
        let mut end = connect_with_retry(&pipe);
        write_frame(&mut end, &IpcRequest::Shutdown).unwrap();
        let _ = read_frame::<_, IpcResponse>(&mut end).unwrap();
        drop(end);
        server.join().unwrap();
    }

    #[test]
    fn qa_r8_guard_and_shell_hotkeys_and_crash_guard_9_10_11_boundaries() {
        use crate::crash_guard::{record_crash, CrashGuardState, CrashOutcome};
        use crate::guard::{evaluate_guard, GuardDecision, GuardInputs, PauseReason};
        use crate::shell::parse_hotkey;
        use vela_core::config::{HardwareTier, PerformanceConfig};

        let perf = PerformanceConfig {
            process_blacklist: vec![
                "VALORANT-Win64-Shipping.exe".to_string(),
                "  robloxplayerbeta.exe  ".to_string(),
            ],
            ..Default::default()
        };
        assert!(matches!(
            evaluate_guard(
                &GuardInputs {
                    fullscreen_active: true,
                    on_battery: true,
                    battery_saver_on: true,
                    foreground_process: Some("valorant-win64-shipping.exe".to_string()),
                    ..Default::default()
                },
                &perf,
                HardwareTier::Medium,
                144,
            ),
            GuardDecision::Paused {
                reason: PauseReason::BatterySaver,
                ..
            }
        ));
        assert!(matches!(
            evaluate_guard(
                &GuardInputs {
                    foreground_process: Some("RobloxPlayerBeta.exe".to_string()),
                    ..Default::default()
                },
                &perf,
                HardwareTier::Medium,
                144,
            ),
            GuardDecision::Paused {
                reason: PauseReason::BlacklistedProcess,
                ..
            }
        ));

        for bad in ["Ctrl+Ctrl+P", "Ctrl+Alt+Win+Shift+F99"] {
            assert!(parse_hotkey(bad).is_err(), "expected hotkey {bad} rejected");
        }
        assert_eq!(parse_hotkey(""), Ok(None));
        assert_eq!(parse_hotkey("   "), Ok(None));

        // 11s apart stays on current; 10s and 9s apart downgrade.
        let mut st_11 = CrashGuardState::new("dx12");
        assert!(matches!(
            record_crash(&mut st_11, 100),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert!(matches!(
            record_crash(&mut st_11, 111),
            CrashOutcome::StayOnCurrent { .. }
        ));

        let mut st_10 = CrashGuardState::new("dx12");
        assert!(matches!(
            record_crash(&mut st_10, 100),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert!(matches!(
            record_crash(&mut st_10, 110),
            CrashOutcome::DowngradeBackend { .. }
        ));

        let mut st_9 = CrashGuardState::new("dx12");
        assert!(matches!(
            record_crash(&mut st_9, 100),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert!(matches!(
            record_crash(&mut st_9, 109),
            CrashOutcome::DowngradeBackend { .. }
        ));
    }

    #[test]
    fn qa_r8_bug_046_crash_guard_retains_future_timestamp_on_clock_rewind() {
        use crate::crash_guard::{record_crash, CrashGuardState, CrashOutcome};
        let mut st = CrashGuardState::new("dx12");
        // Recorded at future clock 2000, then system clock rewinds to 1000.
        assert!(matches!(
            record_crash(&mut st, 2000),
            CrashOutcome::StayOnCurrent { .. }
        ));
        let outcome = record_crash(&mut st, 1000);
        assert!(
            matches!(outcome, CrashOutcome::StayOnCurrent { .. }),
            "expected clock rewind (2000 -> 1000) to discard future timestamp, got {outcome:?}"
        );
    }

    #[test]
    fn v11_p0_mutex_conflict_and_dxgi_boot_probe_policy() {
        assert!(decide_mutex_conflict_result(true).is_ok());
        assert!(decide_mutex_conflict_result(false).is_err());
        assert!(should_persist_dxgi_boot_probe(RendererBackend::Auto));
        assert!(should_persist_dxgi_boot_probe(RendererBackend::Dx12));
        assert!(!should_persist_dxgi_boot_probe(RendererBackend::Vulkan));
        assert!(!should_persist_dxgi_boot_probe(RendererBackend::Gl));
    }

    #[test]
    fn qa_r8_bug_048_handle_ipc_master_volume_nan_stays_nan() {
        let shared = Mutex::new(EngineState::default());
        let shutdown = AtomicBool::new(false);
        let (tx, _rx) = mpsc::channel();
        let _ = handle_ipc_request(
            IpcRequest::SetMasterVolume(f32::NAN),
            &shared,
            &tx,
            &shutdown,
        );
        let vol = shared.lock().unwrap().master_volume;
        assert!(
            vol.is_finite(),
            "expected NaN master_volume sanitized, got {vol}"
        );
    }

    #[test]
    fn qa_r8_bug_049_set_active_wallpaper_accepts_empty_or_missing_path_with_ack() {
        let shared = Mutex::new(EngineState::default());
        let shutdown = AtomicBool::new(false);
        let (tx, _rx) = mpsc::channel();
        let (resp, _) = handle_ipc_request(
            IpcRequest::SetActiveWallpaper {
                entry_id: "ghost".to_string(),
                source_path: String::new(),
                params: None,
            },
            &shared,
            &tx,
            &shutdown,
        );
        assert!(
            !matches!(resp, IpcResponse::Ack),
            "expected empty source_path rejected instead of Ack, got {resp:?}"
        );
    }

    #[test]
    fn qa_w1_bug_044_startup_crash_guard_downgrades_and_enters_safe_mode() {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_qa_w1_crash_{}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CRASH_STATE_FILE_NAME);

        let (_, o1) = evaluate_startup_crash_guard(&path, "dx12", 100);
        assert!(matches!(o1, CrashOutcome::StayOnCurrent { .. }));
        let (_, o2) = evaluate_startup_crash_guard(&path, "dx12", 105);
        assert_eq!(
            o2,
            CrashOutcome::DowngradeBackend {
                from: "dx12".to_string(),
                to: "vulkan".to_string()
            }
        );
        let mut cfg = Config::default();
        apply_crash_outcome_to_config(&mut cfg, "dx12", &o2);
        assert_eq!(cfg.graphics.renderer, RendererBackend::Vulkan);
        assert_eq!(cfg.performance.video_backend, VideoBackendMode::Ffmpeg);

        // Exhaust gl (2) -> dx12_warp (2) -> Safe Mode (2).
        let mut t = 120u64;
        for _ in 0..5 {
            let _ = evaluate_startup_crash_guard(&path, "dx12", t);
            t += 2;
        }
        let (_, final_out) = evaluate_startup_crash_guard(&path, "dx12", t);
        assert_eq!(
            final_out,
            CrashOutcome::EnterSafeMode {
                restore_default_wallpaper: true
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_w1_bug_045_mf_error_action_backs_off_then_falls_back_to_ffmpeg() {
        assert_eq!(
            decide_mf_error_action(false, 1, true),
            MfRecoveryAction::RetryAfter(Duration::from_millis(250))
        );
        assert_eq!(
            decide_mf_error_action(false, 2, true),
            MfRecoveryAction::RetryAfter(Duration::from_millis(500))
        );
        assert_eq!(
            decide_mf_error_action(false, 3, true),
            MfRecoveryAction::FallbackFfmpeg
        );
        assert_eq!(
            decide_mf_error_action(true, 1, true),
            MfRecoveryAction::FallbackFfmpeg
        );
        assert_eq!(
            decide_mf_error_action(false, 1, false),
            MfRecoveryAction::Detach
        );
    }

    #[test]
    fn qa_w2_wave2_unit_tests_autostart_restore_playlist_uri_tray_and_pipe() {
        use crate::platform::windows::d3d11_mf::windows_path_to_file_uri;
        use crate::platform::windows::tray::{current_tray_language, set_tray_language};
        use crate::platform::windows::wallpaper::{
            backup_original_wallpaper_once, SystemWallpaperBackend, WallpaperError,
        };
        use vela_core::config::Language;
        use vela_core::library::LibraryEntry;
        use vela_core::playlist::{Playlist, RotationInterval, ScheduleRule};

        // 003: mock StartupManager only invoked when toggled.
        struct MockStartup(Vec<bool>);
        impl StartupManager for MockStartup {
            fn set_enabled(&mut self, _: &Path, _: bool, enabled: bool) -> Result<(), String> {
                self.0.push(enabled);
                Ok(())
            }
        }
        let mut mock_s = MockStartup(Vec::new());
        let exe = Path::new(r"C:\Vela\vela-engine.exe");
        assert!(!apply_autostart_if_changed(&mut mock_s, false, false, exe, false).unwrap());
        assert!(apply_autostart_if_changed(&mut mock_s, false, true, exe, true).unwrap());
        assert_eq!(mock_s.0, vec![true]);

        // 017: URI percent-encodes #, %, ?, spaces, &, [, ], Vietnamese UTF-8, strips \\?\.
        let uri = windows_path_to_file_uri(Path::new(
            r"\\?\C:\Hình nền [2026]\bình minh & 100% #1?.mp4",
        ));
        assert!(uri.starts_with("file:///C:/"), "uri={uri}");
        assert!(!uri.contains('#') && !uri.contains(' ') && !uri.contains('?'));
        assert!(uri.contains("%23") && uri.contains("%25") && uri.contains("%3F"));
        assert!(uri.contains("%5B2026%5D") && uri.contains("%26"));

        // 004: backup_original_wallpaper_once + honest error on Restore without backup.
        struct MockWp(String);
        impl SystemWallpaperBackend for MockWp {
            fn get_current_wallpaper(&self) -> Result<String, WallpaperError> {
                Ok(self.0.clone())
            }
            fn set_wallpaper(&mut self, p: &str) -> Result<(), WallpaperError> {
                self.0 = p.to_string();
                Ok(())
            }
        }
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("vela_qa_w2_{}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Mutex::new(EngineState::default());
        let shutdown = AtomicBool::new(false);
        let (tx, _rx) = mpsc::channel();
        let (no_bak, _) = handle_ipc_request_at(
            IpcRequest::RestoreDefaultWallpaper,
            &shared,
            &tx,
            &shutdown,
            Some(&dir),
        );
        assert!(matches!(no_bak, IpcResponse::Error { code, .. } if code == "no_backup"));
        let backup = dir.join("original_wallpaper.txt");
        backup_original_wallpaper_once(&MockWp("C:\\orig.jpg".into()), &backup).unwrap();
        let (ok_restore, _) = handle_ipc_request_at(
            IpcRequest::RestoreDefaultWallpaper,
            &shared,
            &tx,
            &shutdown,
            Some(&dir),
        );
        assert_eq!(ok_restore, IpcResponse::Ack);

        // 030: NextWallpaper returns Error without valid playlist, succeeds with valid entry.
        let (no_pl, _) = handle_ipc_request_at(
            IpcRequest::NextWallpaper,
            &shared,
            &tx,
            &shutdown,
            Some(&dir),
        );
        assert!(matches!(no_pl, IpcResponse::Error { code, .. } if code == "no_playlist"));
        let valid_file = dir.join("ok.mp4");
        std::fs::write(&valid_file, b"mp4").unwrap();
        let mut lib = LibraryIndex::default();
        lib.upsert(LibraryEntry {
            id: "ok".into(),
            title: "Ok".into(),
            author: String::new(),
            kind: PackageKind::Video,
            source_path: valid_file,
            package_dir: None,
            preview_path: None,
            tags: vec![],
            favorite: false,
            volume: 0.0,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: vela_core::config::FitMode::Fill,
            default_fps: 60,
            width: None,
            height: None,
            file_size_bytes: None,
            catalog_id: None,
            missing: false,
        });
        let store = PlaylistStore {
            playlists: vec![Playlist {
                id: "p1".into(),
                name: "P1".into(),
                entry_ids: vec!["missing".into(), "ok".into()],
                interval: RotationInterval::Every1h,
                shuffle: false,
                schedules: vec![ScheduleRule {
                    label: "All".into(),
                    start_minute: 0,
                    end_minute: 0,
                    entry_ids: vec!["ok".into()],
                    days_of_week: Vec::new(),
                }],
            }],
            assignments: vec![],
        };
        let mut idx = 0usize;
        assert_eq!(
            resolve_next_playlist_wallpaper(&store, &lib, 600, &mut idx).map(|(id, _)| id),
            Some("ok".to_string())
        );

        // 047: dynamic tray language switch.
        set_tray_language(Language::Vi);
        assert_eq!(current_tray_language(), Language::Vi);
        set_tray_language(Language::En);
        assert_eq!(current_tray_language(), Language::En);

        // 028: SetActiveWallpaper carries params atomically.
        let p = PlaybackParams {
            brightness: 0.25,
            sharpness: 0.8,
            ..Default::default()
        };
        let (ack, _) = handle_ipc_request_at(
            IpcRequest::SetActiveWallpaper {
                entry_id: "ok".into(),
                source_path: dir.join("ok.mp4").to_string_lossy().into_owned(),
                params: Some(p),
            },
            &shared,
            &tx,
            &shutdown,
            Some(&dir),
        );
        assert_eq!(ack, IpcResponse::Ack);

        // 050: SingleInstanceGuard rejects duplicate acquisition while held; read timeout works.
        let mname = format!(r"Local\VelaQaMutex_{}_{seq}", std::process::id());
        let g1 = SingleInstanceGuard::acquire(&mname).unwrap();
        assert!(g1.is_some());
        let g2 = SingleInstanceGuard::acquire(&mname).unwrap();
        assert!(g2.is_none());
        drop(g1);

        let tpipe = format!(r"\\.\pipe\vela-qa-timeout-{}_{seq}", std::process::id());
        let mut tserver = NamedPipeHandle::create_server(&tpipe).unwrap();
        let tpipe_c = tpipe.clone();
        let th = thread::spawn(move || {
            let _held_client = connect_with_retry(&tpipe_c);
            thread::sleep(Duration::from_millis(200));
        });
        tserver.accept().unwrap();
        let to_err = tserver
            .wait_readable(Duration::from_millis(40))
            .unwrap_err();
        assert_eq!(to_err.kind(), std::io::ErrorKind::TimedOut);
        th.join().unwrap();

        // 026: ReloadConfig preserves active wallpaper fit_mode when last_source is Some.
        let paths = vela_core::paths::resolve_app_paths(&dir, &dir, true);
        let mut cfg = Config::default();
        cfg.display.fit_mode = vela_core::config::FitMode::Stretch;
        let mut app = DaemonApp::new(
            paths,
            Config::default(),
            Arc::new(Mutex::new(EngineState::default())),
            mpsc::channel().1,
            Arc::new(AtomicBool::new(false)),
            CrashGuardState::new("dx12"),
            false,
        );
        app.playback_params.fit_mode = vela_core::config::FitMode::Fit;
        app.last_source = Some(dir.join("ok.mp4"));
        app.apply_reloaded_config(cfg, &mut mock_s);
        assert_eq!(
            app.playback_params.fit_mode,
            vela_core::config::FitMode::Fit
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truth_r6_next_wallpaper_3_calls_sequential_and_shuffle() {
        use vela_core::library::{LibraryEntry, LibraryIndex};
        use vela_core::package::PackageKind;
        use vela_core::playlist::{Playlist, RotationInterval};

        let dir = std::env::temp_dir().join(format!("vela_tr6_pl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lib = LibraryIndex::default();
        let ids = ["wp-a", "wp-b", "wp-c"];
        for id in ids {
            let p = dir.join(format!("{id}.png"));
            std::fs::write(&p, b"fake").unwrap();
            lib.upsert(LibraryEntry {
                id: id.to_string(),
                title: id.to_string(),
                author: String::new(),
                kind: PackageKind::Image,
                source_path: p,
                package_dir: None,
                preview_path: None,
                default_fps: 30,
                tags: Vec::new(),
                favorite: false,
                volume: 1.0,
                speed: 1.0,
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                sharpness: 0.0,
                fit_mode: vela_core::config::FitMode::Fill,
                width: None,
                height: None,
                file_size_bytes: None,
                catalog_id: None,
                missing: false,
            });
        }
        let store_seq = PlaylistStore {
            playlists: vec![Playlist {
                id: "pl".to_string(),
                name: "PL".to_string(),
                entry_ids: ids.iter().map(|s| (*s).to_string()).collect(),
                interval: RotationInterval::Every15m,
                shuffle: false,
                schedules: Vec::new(),
            }],
            assignments: Vec::new(),
        };
        let lib_dir = dir.join("library");
        std::fs::create_dir_all(&lib_dir).unwrap();
        lib.save(&lib_dir.join("library.json")).unwrap();
        store_seq.save(&dir.join("playlists.json")).unwrap();

        let shared = Mutex::new(EngineState::default());
        let (tx, _rx) = mpsc::channel();
        let shutdown = AtomicBool::new(false);
        let mut idx = 0usize;
        let mut picked_seq = Vec::new();
        for _ in 0..4 {
            let (resp, _) = handle_ipc_request_at(
                IpcRequest::NextWallpaper,
                &shared,
                &tx,
                &shutdown,
                Some(&dir),
            );
            assert_eq!(resp, IpcResponse::Ack);
            let (id, _) =
                resolve_next_playlist_wallpaper(&store_seq, &lib, 12 * 60, &mut idx).unwrap();
            picked_seq.push((idx, id));
        }

        let mut store_sh = store_seq.clone();
        store_sh.playlists[0].shuffle = true;
        let mut idx_sh = 0usize;
        let mut picked_sh = Vec::new();
        for _ in 0..4 {
            let (id, _) =
                resolve_next_playlist_wallpaper(&store_sh, &lib, 12 * 60, &mut idx_sh).unwrap();
            picked_sh.push((idx_sh, id));
        }
        let _ = std::fs::remove_dir_all(&dir);
        println!("DAEMON_NEXT_SEQ={picked_seq:?} DAEMON_NEXT_SHUFFLE={picked_sh:?}");
        assert_eq!(
            picked_seq
                .iter()
                .map(|(_, id)| id.as_str())
                .collect::<Vec<_>>(),
            vec!["wp-b", "wp-c", "wp-a", "wp-b"]
        );
    }

    #[test]
    fn wave3_vn_utc_offset_and_boot_autostart_mock() {
        // 15:00 UTC + 420min (VN +7h) => 22:00 (1320 min) local.
        assert_eq!(minute_of_day_from_utc_secs(15 * 3600, 420), 22 * 60);
        // 00:00 UTC + 420min (VN +7h) => 07:00 (420 min) local.
        assert_eq!(minute_of_day_from_utc_secs(0, 420), 7 * 60);

        struct MockBootStartup(Vec<bool>);
        impl StartupManager for MockBootStartup {
            fn set_enabled(&mut self, _: &Path, _: bool, enabled: bool) -> Result<(), String> {
                self.0.push(enabled);
                Ok(())
            }
        }
        let mut s = MockBootStartup(Vec::new());
        let exe = Path::new(r"C:\Vela\vela-engine.exe");
        assert!(sync_startup_on_boot(&mut s, true, exe, false).unwrap());
        assert!(sync_startup_on_boot(&mut s, false, exe, false).unwrap());
        assert_eq!(s.0, vec![true, false]);
    }

    #[test]
    fn sl_r03_slowloris_partial_header_and_unread_reply_do_not_hang_server() {
        use std::io::Write;
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(r"\\.\pipe\vela-sl-r03-slow-{}-{seq}", std::process::id());
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = mpsc::channel();
        let server = spawn_ipc_server_with_timeout(
            pipe.clone(),
            Arc::clone(&shared),
            tx,
            Arc::clone(&shutdown),
            None,
            None,
            Duration::from_millis(80),
        );

        // 1. Partial-header (1 byte), claimed-500B-with-0-body, claimed-10B-with-3-body, silent client.
        let mut held = Vec::new();
        for chunk in [
            &[][..],
            &[0x0A][..],
            &500u32.to_le_bytes()[..],
            &[10, 0, 0, 0, b'{', b'"', b't'][..],
        ] {
            let mut c = connect_with_retry(&pipe);
            if !chunk.is_empty() {
                let _ = c.write_all(chunk);
            }
            held.push(c);
        }

        // 2. Ping written without reading reply must not block worker/FlushFileBuffers forever.
        let mut no_read = connect_with_retry(&pipe);
        write_frame(&mut no_read, &IpcRequest::Ping).unwrap();
        held.push(no_read);

        // 3. Server must remain immediately responsive to a healthy client while slowloris clients linger.
        assert!(ping_existing_daemon(&pipe));

        // 4. Wait past the 80ms read deadline and confirm all 8 worker slots recover cleanly.
        thread::sleep(Duration::from_millis(220));
        drop(held);
        assert!(ping_existing_daemon(&pipe));

        // 5. Verify ping_existing_daemon times out quickly on a silent mock pipe server.
        let wedged = format!(r"\\.\pipe\vela-sl-r03-wedged-{}-{seq}", std::process::id());
        let mut wserver = NamedPipeHandle::create_server(&wedged).unwrap();
        let wedged_c = wedged.clone();
        let wthread = thread::spawn(move || {
            let _ = wserver.accept();
            thread::sleep(Duration::from_millis(650));
        });
        let started = Instant::now();
        assert!(!ping_existing_daemon(&wedged_c));
        assert!(started.elapsed() < Duration::from_secs(2));
        wthread.join().unwrap();

        let mut end = connect_with_retry(&pipe);
        write_frame(&mut end, &IpcRequest::Shutdown).unwrap();
        assert_eq!(
            end.read_frame_timeout::<IpcResponse>(Duration::from_millis(500))
                .unwrap(),
            IpcResponse::Ack
        );
        drop(end);
        server.join().unwrap();
    }

    #[test]
    fn sl_r03_bad_frame_error_and_double_concurrent_shutdown() {
        use std::io::Write;
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(r"\\.\pipe\vela-sl-r03-bad-{}-{seq}", std::process::id());
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = mpsc::channel();
        let server = spawn_ipc_server(pipe.clone(), Arc::clone(&shared), tx, Arc::clone(&shutdown));

        let bad_payloads = [
            0u32.to_le_bytes().to_vec(),
            ((vela_core::ipc::MAX_IPC_FRAME_BYTES + 1) as u32)
                .to_le_bytes()
                .to_vec(),
            {
                let b = br#"{"type":"does_not_exist"}"#;
                let mut v = (b.len() as u32).to_le_bytes().to_vec();
                v.extend_from_slice(b);
                v
            },
        ];
        for raw in bad_payloads {
            let mut c = connect_with_retry(&pipe);
            c.write_all(&raw).unwrap();
            let resp = c
                .read_frame_timeout::<IpcResponse>(Duration::from_millis(500))
                .unwrap();
            assert!(
                matches!(resp, IpcResponse::Error { ref code, .. } if code == "bad_frame"),
                "expected bad_frame Error, got {resp:?}"
            );
            drop(c);
        }

        // Concurrent double-shutdown must exit cleanly without deadlock.
        let mut s_handles = Vec::new();
        for _ in 0..2 {
            let p = pipe.clone();
            s_handles.push(thread::spawn(move || {
                if let Ok(mut c) = NamedPipeHandle::connect_client(&p) {
                    if write_frame(&mut c, &IpcRequest::Shutdown).is_ok() {
                        let _ = c.read_frame_timeout::<IpcResponse>(Duration::from_millis(500));
                    }
                }
            }));
        }
        for h in s_handles {
            h.join().unwrap();
        }
        server.join().unwrap();
    }

    #[test]
    fn sl_r03_four_thread_flood_preserves_state_lockstep_and_responses() {
        use std::io::Write;
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(r"\\.\pipe\vela-sl-r03-flood-{}-{seq}", std::process::id());
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let server = spawn_ipc_server(pipe.clone(), Arc::clone(&shared), tx, Arc::clone(&shutdown));

        let mut handles = Vec::new();
        for t in 0..4usize {
            let p = pipe.clone();
            handles.push(thread::spawn(move || {
                for i in 0..20usize {
                    let mut c = connect_with_retry(&p);
                    match (t + i) % 7 {
                        0 => {
                            write_frame(&mut c, &IpcRequest::Ping).unwrap();
                            assert_eq!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::Pong
                            );
                        }
                        1 => {
                            write_frame(&mut c, &IpcRequest::GetState).unwrap();
                            assert!(matches!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::State(_)
                            ));
                        }
                        2 => {
                            write_frame(&mut c, &IpcRequest::SetMuted(i % 2 == 0)).unwrap();
                            assert_eq!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::Ack
                            );
                        }
                        3 => {
                            let vol = ((t * 20 + i) as f32 / 100.0).clamp(0.0, 1.0);
                            write_frame(&mut c, &IpcRequest::SetMasterVolume(vol)).unwrap();
                            assert_eq!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::Ack
                            );
                        }
                        4 => {
                            write_frame(&mut c, &IpcRequest::ToggleMute).unwrap();
                            assert_eq!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::Ack
                            );
                        }
                        5 => {
                            write_frame(&mut c, &IpcRequest::ApplyConfig).unwrap();
                            assert_eq!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::Ack
                            );
                        }
                        _ => {
                            let bad = b"{bad";
                            let mut raw = (bad.len() as u32).to_le_bytes().to_vec();
                            raw.extend_from_slice(bad);
                            c.write_all(&raw).unwrap();
                            assert!(matches!(
                                c.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                                    .unwrap(),
                                IpcResponse::Error { ref code, .. } if code == "bad_frame"
                            ));
                        }
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let mut end = connect_with_retry(&pipe);
        write_frame(&mut end, &IpcRequest::Shutdown).unwrap();
        assert_eq!(
            end.read_frame_timeout::<IpcResponse>(Duration::from_secs(2))
                .unwrap(),
            IpcResponse::Ack
        );
        drop(end);
        server.join().unwrap();

        // Replay drained FIFO DaemonCmd queue and assert exact lockstep with EngineState.
        let mut replayed_muted = false;
        let mut replayed_vol = 0.5f32;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                DaemonCmd::SetMuted(m) => replayed_muted = m,
                DaemonCmd::SetMasterVolume(v) => replayed_vol = v,
                _ => {}
            }
        }
        let final_state = shared.lock().unwrap();
        assert_eq!(final_state.muted, replayed_muted);
        assert_eq!(final_state.master_volume.to_bits(), replayed_vol.to_bits());
    }

    #[test]
    fn sl_r03_set_active_wallpaper_validation_safe_mode_and_dropped_rx() {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_sl_r03_val_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad_ext = dir.join("note.txt");
        let good_ext = dir.join("clip.mp4");
        std::fs::write(&bad_ext, b"text").unwrap();
        std::fs::write(&good_ext, b"video").unwrap();

        let shared = Mutex::new(EngineState::default());
        let shutdown = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();

        // Unsupported extension rejected without mutating EngineState.
        let (r_bad, _) = handle_ipc_request(
            IpcRequest::SetActiveWallpaper {
                entry_id: "txt".into(),
                source_path: bad_ext.to_string_lossy().into_owned(),
                params: None,
            },
            &shared,
            &tx,
            &shutdown,
        );
        assert!(
            matches!(r_bad, IpcResponse::Error { ref code, .. } if code == "unsupported_format")
        );
        assert!(shared.lock().unwrap().active_wallpapers.is_empty());

        // Safe mode blocks activation without mutating EngineState.
        shared.lock().unwrap().safe_mode = true;
        let (r_safe, _) = handle_ipc_request(
            IpcRequest::SetActiveWallpaper {
                entry_id: "clip".into(),
                source_path: good_ext.to_string_lossy().into_owned(),
                params: None,
            },
            &shared,
            &tx,
            &shutdown,
        );
        assert!(matches!(r_safe, IpcResponse::Error { ref code, .. } if code == "safe_mode"));
        assert!(shared.lock().unwrap().active_wallpapers.is_empty());
        shared.lock().unwrap().safe_mode = false;

        // Negative zero normalizes to +0.0.
        let _ = handle_ipc_request(IpcRequest::SetMasterVolume(-0.0), &shared, &tx, &shutdown);
        let _ = handle_ipc_request(IpcRequest::SetSharpness(-0.0), &shared, &tx, &shutdown);
        assert_eq!(
            shared.lock().unwrap().master_volume.to_bits(),
            0.0f32.to_bits()
        );

        // Dropped cmd_rx returns shutting_down without mutating EngineState.
        drop(rx);
        let (r_down, _) = handle_ipc_request(IpcRequest::SetMuted(true), &shared, &tx, &shutdown);
        assert!(matches!(r_down, IpcResponse::Error { ref code, .. } if code == "shutting_down"));
        assert!(!shared.lock().unwrap().muted);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r05_eight_combo_mutex_pipe_crash_state_matrix() {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_a =
            std::env::temp_dir().join(format!("vela_sl_r05_a_{}_{seq}", std::process::id()));
        let dir_b =
            std::env::temp_dir().join(format!("vela_sl_r05_b_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        // 1. Mutex held + stale dead pipe -> error; mutex held + pipe appears on boot attempt 12 -> Ok.
        let mname = format!(r"Local\VelaSlR05Mutex_{}_{seq}", std::process::id());
        let g1 = SingleInstanceGuard::acquire(&mname).unwrap();
        assert!(g1.is_some());
        assert!(SingleInstanceGuard::acquire(&mname).unwrap().is_none());
        assert!(decide_mutex_conflict_result(false).is_err());
        assert!(decide_mutex_conflict_result(true).is_ok());

        let mut polls = 0usize;
        assert!(wait_for_booting_pipe(16, Duration::ZERO, || {
            polls += 1;
            polls == 12
        }));
        assert_eq!(polls, 12);
        drop(g1);

        // 2. Live pipe check on isolated pipe (simulating shutdown/boot race with mutex free).
        let pipe = format!(r"\\.\pipe\vela-sl-r05-pipe-{}_{seq}", std::process::id());
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = mpsc::channel();
        let server = spawn_ipc_server(pipe.clone(), Arc::clone(&shared), tx, Arc::clone(&shutdown));
        assert!(ping_existing_daemon(&pipe));
        let mut end = connect_with_retry(&pipe);
        write_frame(&mut end, &IpcRequest::Shutdown).unwrap();
        let _ = end.read_frame_timeout::<IpcResponse>(Duration::from_secs(1));
        drop(end);
        server.join().unwrap();

        // 3. crash_state missing, corrupt, and read-only never panic or block boot; A/B dirs stay isolated.
        let crash_a = dir_a.join(CRASH_STATE_FILE_NAME);
        let crash_b = dir_b.join(CRASH_STATE_FILE_NAME);
        let (_, o_missing) = evaluate_startup_crash_guard(&crash_a, "dx12", 100);
        assert!(matches!(o_missing, CrashOutcome::StayOnCurrent { .. }));
        assert!(!crash_b.exists());

        std::fs::write(&crash_a, "{corrupt json").unwrap();
        let (st_corrupt, o_corrupt) = evaluate_startup_crash_guard(&crash_a, "dx12", 200);
        assert!(matches!(o_corrupt, CrashOutcome::StayOnCurrent { .. }));
        assert_eq!(st_corrupt.active_backend, "dx12");

        let mut perm = std::fs::metadata(&crash_a).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&crash_a, perm).unwrap();
        let (st_ro, o_ro) = evaluate_startup_crash_guard(&crash_a, "dx12", 205);
        assert_eq!(
            o_ro,
            CrashOutcome::DowngradeBackend {
                from: "dx12".to_string(),
                to: "vulkan".to_string()
            }
        );
        assert_eq!(st_ro.active_backend, "vulkan");
        assert!(st_ro.crash_timestamps_secs.is_empty());
        // On-disk read-only file remains unmodified at the previous state.
        let disk_ro = load_crash_state(&crash_a, "dx12").unwrap();
        assert_eq!(disk_ro.active_backend, "dx12");
        assert_eq!(disk_ro.crash_timestamps_secs, vec![200]);
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut rw = std::fs::metadata(&crash_a).unwrap().permissions();
            rw.set_readonly(false);
            let _ = std::fs::set_permissions(&crash_a, rw);
        }

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn sl_r05_crash_storm_10x_keeps_downgraded_backend_on_odd_boots_and_resets_cleanly() {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_sl_r05_storm_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CRASH_STATE_FILE_NAME);

        let expected = [
            (RendererBackend::Auto, None, false),   // boot 1: stay dx12
            (RendererBackend::Vulkan, None, false), // boot 2: downgrade -> vulkan
            (RendererBackend::Vulkan, None, false), // boot 3: stay vulkan (must hold!)
            (RendererBackend::Gl, None, false),     // boot 4: downgrade -> gl
            (RendererBackend::Gl, None, false),     // boot 5: stay gl (must hold!)
            (RendererBackend::Dx12, Some("dx12_warp"), false), // boot 6: downgrade -> dx12_warp
            (RendererBackend::Dx12, Some("dx12_warp"), false), // boot 7: stay dx12_warp (must hold!)
            (RendererBackend::Auto, None, true),               // boot 8: safe_mode
            (RendererBackend::Auto, None, true),               // boot 9: stay safe_mode
            (RendererBackend::Auto, None, true),               // boot 10: stay safe_mode
        ];
        let mut last_state = CrashGuardState::new("dx12");
        for (i, (exp_renderer, exp_override, exp_safe)) in expected.into_iter().enumerate() {
            let (st, outcome) = evaluate_startup_crash_guard(&path, "dx12", 1000 + i as u64);
            let mut cfg = Config::default();
            let ovr = apply_crash_outcome_to_config(&mut cfg, "dx12", &outcome);
            let is_safe = matches!(outcome, CrashOutcome::EnterSafeMode { .. });
            assert_eq!(cfg.graphics.renderer, exp_renderer, "boot {}", i + 1);
            assert_eq!(ovr.as_deref(), exp_override, "boot {}", i + 1);
            assert_eq!(is_safe, exp_safe, "boot {}", i + 1);
            last_state = st;
        }

        // Intentional clean shutdown resets safe_mode and attempted_backends for next boot.
        last_state.reset("dx12");
        save_crash_state(&path, &last_state).unwrap();
        let (after, after_out) = evaluate_startup_crash_guard(&path, "dx12", 2000);
        assert!(!after.safe_mode);
        assert_eq!(
            after_out,
            CrashOutcome::StayOnCurrent {
                backend: "dx12".to_string()
            }
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r09_valid_pool_rotation_never_repeats_with_missing_items() {
        use vela_core::library::{LibraryEntry, LibraryIndex};
        use vela_core::package::PackageKind;
        use vela_core::playlist::{Playlist, RotationInterval};

        let dir = std::env::temp_dir().join(format!("vela_sl_r09_rot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lib = LibraryIndex::default();
        for (id, missing) in [("a", false), ("b", true), ("c", false)] {
            let p = dir.join(format!("{id}.png"));
            if !missing {
                std::fs::write(&p, b"png").unwrap();
            }
            lib.upsert(LibraryEntry {
                id: id.to_string(),
                title: id.to_string(),
                author: String::new(),
                kind: PackageKind::Image,
                source_path: p,
                package_dir: None,
                preview_path: None,
                default_fps: 30,
                tags: Vec::new(),
                favorite: false,
                volume: 0.0,
                speed: 1.0,
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                sharpness: 0.0,
                fit_mode: vela_core::config::FitMode::Fill,
                width: None,
                height: None,
                file_size_bytes: None,
                catalog_id: None,
                missing,
            });
        }
        let mut store = PlaylistStore {
            playlists: vec![Playlist {
                id: "p1".to_string(),
                name: "P1".to_string(),
                entry_ids: vec!["a".to_string(), "b".to_string(), "c".to_string()],
                interval: RotationInterval::Every15m,
                shuffle: false,
                schedules: Vec::new(),
            }],
            assignments: Vec::new(),
        };

        let mut idx = 0usize;
        let mut seq = Vec::new();
        for _ in 0..4 {
            let (id, _) =
                resolve_next_playlist_wallpaper_at(&store, &lib, 600, 1, &mut idx, 1).unwrap();
            seq.push(id);
        }
        assert_eq!(seq, vec!["c", "a", "c", "a"]);

        store.playlists[0].shuffle = true;
        let mut idx_sh = 0usize;
        let mut prev = "a".to_string();
        for seed in 1..=20u64 {
            let (id, _) =
                resolve_next_playlist_wallpaper_at(&store, &lib, 600, 1, &mut idx_sh, seed)
                    .unwrap();
            assert_ne!(id, prev, "shuffle repeated {prev} at seed {seed}");
            prev = id;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r09_select_active_playlist_overnight_and_all_missing_guards() {
        use vela_core::library::{LibraryEntry, LibraryIndex};
        use vela_core::package::PackageKind;
        use vela_core::playlist::{Playlist, RotationInterval, ScheduleRule};

        let dir = std::env::temp_dir().join(format!("vela_sl_r09_sel_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let main_p = dir.join("main.png");
        let night_p = dir.join("night.png");
        std::fs::write(&main_p, b"png").unwrap();
        std::fs::write(&night_p, b"png").unwrap();
        let mut lib = LibraryIndex::default();
        for (id, path, missing) in [
            ("main", main_p, false),
            ("night", night_p, false),
            ("vanished", dir.join("gone.png"), false),
        ] {
            lib.upsert(LibraryEntry {
                id: id.to_string(),
                title: id.to_string(),
                author: String::new(),
                kind: PackageKind::Image,
                source_path: path,
                package_dir: None,
                preview_path: None,
                default_fps: 30,
                tags: Vec::new(),
                favorite: false,
                volume: 0.0,
                speed: 1.0,
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                sharpness: 0.0,
                fit_mode: vela_core::config::FitMode::Fill,
                width: None,
                height: None,
                file_size_bytes: None,
                catalog_id: None,
                missing,
            });
        }
        let store = PlaylistStore {
            playlists: vec![
                Playlist {
                    id: "empty".to_string(),
                    name: "Empty".to_string(),
                    entry_ids: Vec::new(),
                    interval: RotationInterval::Custom(0),
                    shuffle: false,
                    schedules: Vec::new(),
                },
                Playlist {
                    id: "dead".to_string(),
                    name: "Dead".to_string(),
                    entry_ids: vec!["vanished".to_string()],
                    interval: RotationInterval::Every1h,
                    shuffle: true,
                    schedules: Vec::new(),
                },
                Playlist {
                    id: "p3".to_string(),
                    name: "Live".to_string(),
                    entry_ids: vec!["main".to_string()],
                    interval: RotationInterval::Every1h,
                    shuffle: false,
                    schedules: vec![ScheduleRule {
                        label: "SatNight".to_string(),
                        start_minute: 22 * 60,
                        end_minute: 6 * 60,
                        entry_ids: vec!["night".to_string()],
                        days_of_week: vec![6],
                    }],
                },
            ],
            assignments: Vec::new(),
        };

        let (m, d) = local_clock_minute_and_weekday();
        assert!(m < 1440 && d <= 6);

        // Sun 01:00 must match SatNight started on Saturday.
        let (pl, key) = select_active_playlist_and_schedule(&store, &lib, 60, 0).unwrap();
        assert_eq!(pl.id, "p3");
        assert_eq!(key.as_deref(), Some("p3::SatNight"));

        // Sat 01:00 must NOT match SatNight (falls back to main).
        let (pl_sat, key_sat) = select_active_playlist_and_schedule(&store, &lib, 60, 6).unwrap();
        assert_eq!(pl_sat.id, "p3");
        assert!(key_sat.is_none());

        // Single-entry playlist returns Some("night") deterministically without looping.
        let mut idx = 0usize;
        assert_eq!(
            resolve_next_playlist_wallpaper_at(&store, &lib, 60, 0, &mut idx, 7).map(|(id, _)| id),
            Some("night".to_string())
        );

        // All-missing playlist returns honest no_playlist error on IPC spam.
        let dead_dir = dir.join("dead_app");
        std::fs::create_dir_all(dead_dir.join("library")).unwrap();
        let dead_store = PlaylistStore {
            playlists: vec![store.playlists[1].clone()],
            assignments: Vec::new(),
        };
        dead_store.save(&dead_dir.join("playlists.json")).unwrap();
        lib.save(&dead_dir.join("library").join("library.json"))
            .unwrap();
        let shared = Mutex::new(EngineState::default());
        let (tx, _rx) = mpsc::channel();
        let shutdown = AtomicBool::new(false);
        for _ in 0..5 {
            let (resp, _) = handle_ipc_request_at(
                IpcRequest::NextWallpaper,
                &shared,
                &tx,
                &shutdown,
                Some(&dead_dir),
            );
            assert!(matches!(resp, IpcResponse::Error { code, .. } if code == "no_playlist"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r10_hotkey_mute_pause_ipc_and_lock_state_symmetry() {
        let shared = Mutex::new(EngineState::default());
        let (tx, rx) = mpsc::channel();
        let shutdown = AtomicBool::new(false);

        // ToggleMute flips shared.muted and emits matching DaemonCmd::SetMuted (ephemeral runtime).
        let (r1, _) = handle_ipc_request(IpcRequest::ToggleMute, &shared, &tx, &shutdown);
        assert_eq!(r1, IpcResponse::Ack);
        assert!(shared.lock().unwrap().muted);
        assert!(matches!(rx.try_recv(), Ok(DaemonCmd::SetMuted(true))));

        let (r2, _) = handle_ipc_request(IpcRequest::ToggleMute, &shared, &tx, &shutdown);
        assert_eq!(r2, IpcResponse::Ack);
        assert!(!shared.lock().unwrap().muted);
        assert!(matches!(rx.try_recv(), Ok(DaemonCmd::SetMuted(false))));

        // SetPaused true/false stays symmetric with GetState.
        let (rp1, _) = handle_ipc_request(IpcRequest::SetPaused(true), &shared, &tx, &shutdown);
        assert_eq!(rp1, IpcResponse::Ack);
        assert!(shared.lock().unwrap().paused);
        assert!(matches!(rx.try_recv(), Ok(DaemonCmd::SetPaused(true))));

        let (rp2, _) = handle_ipc_request(IpcRequest::SetPaused(false), &shared, &tx, &shutdown);
        assert_eq!(rp2, IpcResponse::Ack);
        assert!(!shared.lock().unwrap().paused);
        assert!(matches!(rx.try_recv(), Ok(DaemonCmd::SetPaused(false))));

        // Note for R11 coordination: LockPauseState enforces lock pause independently of manual_paused.
        let mut lock = LockPauseState::default();
        assert!(lock.on_session_lock(true, false));
        assert!(lock.paused_by_lock);
        assert!(!lock.on_session_unlock(true));
        assert!(!lock.paused_by_lock);
    }

    #[test]
    fn sl_r11_lock_reconcile_config_toggles_mid_lock() {
        let mut lock = LockPauseState::default();
        // Unlocked toggles are no-ops.
        assert_eq!(lock.reconcile_config(false, false), LockReconcile::None);
        assert_eq!(lock.reconcile_config(true, false), LockReconcile::None);

        // Lock with pause_on_lock = true -> turn false mid-lock -> resumes cleanly.
        assert!(lock.on_session_lock(true, false));
        assert_eq!(lock.reconcile_config(false, false), LockReconcile::Resume);
        assert!(!lock.paused_by_lock && lock.locked);

        // Re-enable pause_on_lock mid-lock while not manually paused -> pauses cleanly.
        assert_eq!(lock.reconcile_config(true, false), LockReconcile::Pause);
        assert!(lock.paused_by_lock && lock.locked);

        // Turn false mid-lock while manually paused -> clears flag without signaling Resume.
        assert_eq!(lock.reconcile_config(false, true), LockReconcile::None);
        assert!(!lock.paused_by_lock && lock.locked);

        // Re-enable mid-lock while manually paused -> must NOT claim paused_by_lock.
        assert_eq!(lock.reconcile_config(true, true), LockReconcile::None);
        assert!(!lock.paused_by_lock && lock.locked);
    }

    #[test]
    fn sl_r15_ipc_rejects_invalid_wgsl_without_mutating_state() {
        let dir = std::env::temp_dir().join(format!("vela_sl_r15_ipc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let valid_wgsl = "\u{FEFF}@vertex fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> { var p = array<vec2<f32>,3>(vec2(-1.0,-1.0),vec2(3.0,-1.0),vec2(-1.0,3.0)); return vec4<f32>(p[i],0.0,1.0); } @fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.1,0.2,0.3,1.0); }";
        let empty = dir.join("empty.wgsl");
        std::fs::write(&empty, b"").unwrap();
        let bin = dir.join("bin.wgsl");
        std::fs::write(&bin, [0xFFu8, 0xFE, 0x00, 0x01]).unwrap();
        let missing_fs = dir.join("no_fs.wgsl");
        std::fs::write(
            &missing_fs,
            b"@vertex fn vs_main() -> @builtin(position) vec4<f32> { return vec4(0.0); }",
        )
        .unwrap();
        let huge = dir.join("huge.wgsl");
        let mut huge_bytes = valid_wgsl.as_bytes().to_vec();
        huge_bytes.resize((vela_core::package::MAX_WGSL_BYTES as usize) + 1, b' ');
        std::fs::write(&huge, &huge_bytes).unwrap();
        let ok = dir.join("ok.wgsl");
        std::fs::write(&ok, valid_wgsl).unwrap();

        let shared = Mutex::new(EngineState {
            paused: true,
            active_wallpapers: vec!["prev-wp".to_string()],
            ..Default::default()
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let shutdown = AtomicBool::new(false);

        for bad in [&empty, &bin, &missing_fs, &huge] {
            let (resp, _) = handle_ipc_request(
                IpcRequest::SetActiveWallpaper {
                    entry_id: "bad-sh".to_string(),
                    source_path: bad.display().to_string(),
                    params: None,
                },
                &shared,
                &tx,
                &shutdown,
            );
            assert!(
                matches!(resp, IpcResponse::Error { ref code, .. } if code == "invalid_shader"),
                "expected invalid_shader for {}, got {resp:?}",
                bad.display()
            );
            assert!(rx.try_recv().is_err());
            let st = shared.lock().unwrap();
            assert_eq!(st.active_wallpapers, vec!["prev-wp".to_string()]);
            assert!(st.paused);
        }

        let (resp, _) = handle_ipc_request(
            IpcRequest::SetActiveWallpaper {
                entry_id: "ok-sh".to_string(),
                source_path: ok.display().to_string(),
                params: None,
            },
            &shared,
            &tx,
            &shutdown,
        );
        assert_eq!(resp, IpcResponse::Ack);
        assert!(matches!(
            rx.try_recv(),
            Ok(DaemonCmd::SetActiveWallpaper { .. })
        ));
        let st = shared.lock().unwrap();
        assert_eq!(st.active_wallpapers, vec!["ok-sh".to_string()]);
        assert!(!st.paused);
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r16_reattach_backoff_and_shell_overlay_parity() {
        assert_eq!(compute_reattach_backoff(0), Duration::from_millis(500));
        assert_eq!(compute_reattach_backoff(1), Duration::from_millis(1000));
        assert_eq!(compute_reattach_backoff(2), Duration::from_millis(2000));
        assert_eq!(compute_reattach_backoff(3), Duration::from_millis(4000));
        assert_eq!(compute_reattach_backoff(4), Duration::from_millis(5000));
        assert_eq!(
            compute_reattach_backoff(u32::MAX),
            Duration::from_millis(5000)
        );
        assert!(crate::platform::desktop::is_shell_overlay_class(
            "Windows.UI.Core.CoreWindow"
        ));
        assert!(crate::platform::desktop::is_shell_overlay_class(
            "Shell_SecondaryTrayWnd"
        ));
        assert!(!crate::platform::desktop::is_shell_overlay_class(
            "Chrome_WidgetWin_1"
        ));
    }

    #[cfg(windows)]
    fn query_self_process_counters() -> Result<(u32, u32, u64, u64), String> {
        use std::os::windows::process::CommandExt;
        let pid = std::process::id();
        let script = format!(
            "$p = Get-Process -Id {pid}; '{{0}},{{1}},{{2}},{{3}}' -f $p.HandleCount, $p.Threads.Count, $p.WorkingSet64, $p.PrivateMemorySize64"
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .output()
            .map_err(|e| format!("powershell counter query failed: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = Vec::new();
        for s in text.trim().split(',') {
            parts.push(
                s.parse::<u64>()
                    .map_err(|e| format!("invalid counter {s:?} in {text:?}: {e}"))?,
            );
        }
        if parts.len() != 4 {
            return Err(format!("unexpected counter output: {text:?}"));
        }
        Ok((parts[0] as u32, parts[1] as u32, parts[2], parts[3]))
    }

    #[cfg(windows)]
    #[test]
    fn sl_r20_soak_20_cycles_ipc_state_and_metrics() {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sl_r20_soak_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.toml");
        let lib_path = dir.join("library.json");
        let pl_path = dir.join("playlists.json");
        let wall_path = dir.join("wall.mp4");
        std::fs::write(&wall_path, b"dummy").unwrap();

        let mut base_cfg = Config::default();
        base_cfg.audio.muted = true;
        base_cfg.audio.master_volume = 0.0;
        base_cfg.taskbar.style = vela_core::config::TaskbarStyle::Off;
        base_cfg.general.start_with_windows = false;
        vela_core::config::save_config(&cfg_path, &base_cfg).unwrap();
        LibraryIndex::default().save(&lib_path).unwrap();
        PlaylistStore::default().save(&pl_path).unwrap();

        let mut samples = Vec::new();
        for cycle in 1..=20u32 {
            let cfg = vela_core::config::load_config(&cfg_path).unwrap();
            let _lib = LibraryIndex::load(&lib_path).unwrap();
            let _pl = PlaylistStore::load(&pl_path).unwrap();
            assert!(cfg.audio.muted && cfg.audio.master_volume == 0.0);
            assert!(!cfg.general.start_with_windows);

            let pipe = format!(
                r"\\.\pipe\vela-sl-r20-soak-{}-{seq}-{cycle}",
                std::process::id()
            );
            let shared = Arc::new(Mutex::new(EngineState::default()));
            let shutdown = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel();
            let server =
                spawn_ipc_server(pipe.clone(), Arc::clone(&shared), tx, Arc::clone(&shutdown));

            for req in [
                IpcRequest::Ping,
                IpcRequest::GetState,
                IpcRequest::SetPaused(true),
                IpcRequest::SetPaused(false),
                IpcRequest::SetMuted(true),
                IpcRequest::SetMasterVolume(0.0),
                IpcRequest::UpdatePlaybackParams(PlaybackParams {
                    speed: 1.5,
                    brightness: 0.1,
                    contrast: 1.1,
                    saturation: 1.2,
                    sharpness: 0.3,
                    fit_mode: vela_core::config::FitMode::Fill,
                }),
                IpcRequest::ApplyConfig,
                IpcRequest::SetActiveWallpaper {
                    entry_id: "soak-item".to_string(),
                    source_path: wall_path.to_string_lossy().into_owned(),
                    params: None,
                },
                IpcRequest::NextWallpaper,
            ] {
                let mut c = connect_with_retry(&pipe);
                write_frame(&mut c, &req).unwrap();
                let _resp: IpcResponse = read_frame(&mut c).unwrap();
                drop(c);
            }
            // Abrupt disconnect without frame.
            let c_drop = connect_with_retry(&pipe);
            drop(c_drop);

            // Shutdown and measure stop latency <= 3s.
            let stop_start = Instant::now();
            let mut c_stop = connect_with_retry(&pipe);
            write_frame(&mut c_stop, &IpcRequest::Shutdown).unwrap();
            assert_eq!(
                read_frame::<_, IpcResponse>(&mut c_stop).unwrap(),
                IpcResponse::Ack
            );
            drop(c_stop);
            server.join().unwrap();
            let stop_ms = stop_start.elapsed().as_millis();
            assert!(
                stop_ms <= 3000,
                "cycle {cycle} shutdown exceeded 3s: {stop_ms}ms"
            );
            while rx.try_recv().is_ok() {}

            if matches!(cycle, 1 | 5 | 10 | 15 | 20) {
                let (handles, threads, ws, priv_b) = query_self_process_counters().unwrap();
                println!(
                    "SOAK_CYCLE={cycle} HANDLES={handles} THREADS={threads} WS_MB={:.2} PRIV_MB={:.2} STOP_MS={stop_ms}",
                    ws as f64 / (1024.0 * 1024.0),
                    priv_b as f64 / (1024.0 * 1024.0)
                );
                samples.push((cycle, handles, threads, ws, priv_b));
            }
        }

        let (_, h5, t5, _, _) = samples[1];
        let (_, h20, t20, _, _) = samples[4];
        assert!(
            h20.saturating_sub(h5) <= 40,
            "handle drift too high: c5={h5} c20={h20}"
        );
        assert!(
            t20.saturating_sub(t5) <= 2,
            "thread leak detected: c5={t5} c20={t20}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_video_fps_does_not_mutate_config_toml_max_fps() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vela_match_fps_no_overwrite_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = resolve_app_paths_with_config(&dir, &dir, true);
        let mut cfg = Config::default();
        cfg.performance.max_fps = 60;
        cfg.performance.match_video_fps = true;
        vela_core::config::save_config(&paths.config_file, &cfg).unwrap();

        let shared = Arc::new(Mutex::new(EngineState::default()));
        let (_tx, rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut app = DaemonApp::new(
            paths.clone(),
            cfg,
            Arc::clone(&shared),
            rx,
            shutdown,
            CrashGuardState::default(),
            false,
        );
        app.set_source_video_fps(Some(100.0));
        assert_eq!(app.resolve_effective_max_fps(), Some(120));
        assert_eq!(app.effective_cap_fps(), 120);
        let st = shared.lock().unwrap().clone();
        assert_eq!(st.source_video_fps, Some(100.0));
        assert_eq!(st.effective_max_fps, Some(120));
        assert!(!st.unlimited_fps);

        app.set_source_video_fps(None);
        assert_eq!(app.resolve_effective_max_fps(), Some(60));
        let disk = load_config(&paths.config_file).unwrap();
        assert_eq!(disk.performance.max_fps, 60);
        assert!(disk.performance.match_video_fps);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unlimited_fps_bypasses_cap_and_sleep_while_occlusion_wins_and_deadlines_do_not_drift() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_unlimited_fps_{}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = resolve_app_paths_with_config(&dir, &dir, true);
        let mut cfg = Config::default();
        cfg.performance.unlimited_fps = true;
        cfg.performance.max_fps = 60;
        cfg.performance.occlusion_fps = 30;
        let shared = Arc::new(Mutex::new(EngineState::default()));
        let (_tx, rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut app = DaemonApp::new(
            paths,
            cfg,
            Arc::clone(&shared),
            rx,
            shutdown,
            CrashGuardState::default(),
            false,
        );
        app.set_source_video_fps(Some(100.0));
        app.guard_target_fps = Some(144);
        assert!(app.is_unlimited_active());
        assert_eq!(app.effective_cap_fps(), 0);
        let st = shared.lock().unwrap().clone();
        assert!(st.unlimited_fps);
        assert_eq!(st.effective_max_fps, None);

        // Occlusion cap (30 FPS) still beats Unlimited.
        app.guard_occluded_fps = Some(30);
        app.sync_effective_max_fps_state();
        assert!(!app.is_unlimited_active());
        assert_eq!(app.effective_cap_fps(), 30);
        let st = shared.lock().unwrap().clone();
        assert!(!st.unlimited_fps);
        assert_eq!(st.effective_max_fps, Some(30));

        // Disabling Unlimited restores match_video_fps (120 for 100fps video).
        app.guard_occluded_fps = None;
        app.config.performance.unlimited_fps = false;
        app.sync_effective_max_fps_state();
        assert_eq!(app.resolve_effective_max_fps(), Some(120));
        assert_eq!(app.effective_cap_fps(), 120);

        // Shader poll wait honors requested interval instead of hardcoded 16ms.
        assert_eq!(
            compute_daemon_poll_wait(
                SleepMediaKind::Shader,
                false,
                Duration::ZERO,
                Duration::from_millis(1)
            ),
            Some(Duration::from_millis(1))
        );
        // Video poll wait no longer enforces a 2ms floor on 100fps frames.
        assert_eq!(
            compute_video_poll_wait(false, Duration::from_millis(9), Duration::from_millis(10)),
            Duration::from_millis(1)
        );
        // Deadline advancement avoids cumulative wakeup overshoot drift.
        let t0 = Instant::now();
        let next = advance_frame_deadline(
            t0,
            t0 + Duration::from_micros(750),
            Duration::from_millis(10),
        );
        assert_eq!(next, t0 + Duration::from_millis(10));
        let last = advance_last_frame_at(
            t0,
            t0 + Duration::from_micros(10_750),
            Duration::from_millis(10),
        );
        assert_eq!(last, t0 + Duration::from_millis(10));
        // Large stall (>2 frames) resets to now to avoid burst catch-up.
        let stalled_now = t0 + Duration::from_millis(100);
        assert_eq!(
            advance_frame_deadline(t0, stalled_now, Duration::from_millis(10)),
            stalled_now + Duration::from_millis(10)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_boot_wallpaper_and_idle_reattach_wait_behave_safely() {
        let dir = std::env::temp_dir().join(format!(
            "vela_boot_restore_{}_{}",
            std::process::id(),
            TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wp_file = dir.join("clip.mp4");
        std::fs::write(&wp_file, b"mp4").unwrap();
        let bad_ext = dir.join("notes.txt");
        std::fs::write(&bad_ext, b"txt").unwrap();

        let state = LastWallpaperState {
            schema_version: LAST_WALLPAPER_SCHEMA_VERSION,
            entry_id: Some("boot-1".to_string()),
            source_path: wp_file.clone(),
            params: PlaybackParams {
                speed: 1.25,
                brightness: 0.1,
                contrast: 1.0,
                saturation: 1.0,
                sharpness: 0.3,
                fit_mode: vela_core::config::FitMode::Fill,
            },
        };
        save_last_wallpaper_atomic(&last_wallpaper_path(&dir), &state).unwrap();

        assert_eq!(resolve_boot_wallpaper(&dir, false), Some(state));
        assert_eq!(resolve_boot_wallpaper(&dir, true), None);

        std::fs::remove_file(&wp_file).unwrap();
        assert_eq!(resolve_boot_wallpaper(&dir, false), None);

        let bad_state = LastWallpaperState {
            source_path: bad_ext,
            ..LastWallpaperState::default()
        };
        save_last_wallpaper_atomic(&last_wallpaper_path(&dir), &bad_state).unwrap();
        assert_eq!(resolve_boot_wallpaper(&dir, false), None);

        let now = Instant::now();
        assert_eq!(compute_idle_reattach_wait(false, None, now), None);
        assert_eq!(
            compute_idle_reattach_wait(true, None, now),
            Some(Duration::from_millis(50))
        );
        assert_eq!(
            compute_idle_reattach_wait(true, Some(now + Duration::from_millis(750)), now),
            Some(Duration::from_millis(750))
        );
        assert_eq!(
            compute_idle_reattach_wait(true, Some(now), now),
            Some(Duration::from_millis(50))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
