use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vela_core::addons::{resolve_ffmpeg_exe_for_mode, resolve_ffprobe_exe_for_mode};
use vela_core::config::{
    load_config, Config, DisplayMode, HwAccelMode, RendererBackend, VideoBackendMode,
};
use vela_core::ipc::{
    read_frame, write_frame, EngineState, IpcRequest, IpcResponse, PlaybackParams,
    DEFAULT_PIPE_NAME,
};
use vela_core::library::{detect_package_kind, LibraryIndex};
use vela_core::package::PackageKind;
use vela_core::paths::resolve_app_paths_with_config;
use vela_core::playlist::{next_index, resolve_active_wallpaper_filtered, PlaylistStore};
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
};
use crate::media::image::{decode_image_file, AnimatedImage, FrameScheduler};
use crate::media::native_video::{
    compute_hns_frame_delay, select_video_backend_order, should_present_frame, YuvMetadata,
    BACKEND_D3D11_IMAGE, BACKEND_MF_ZEROCOPY, BACKEND_WGPU_SHADER,
};
use crate::media::playback::{clamp_speed, compute_video_frame_interval, PostProcessParams};
use crate::media::video::{
    clamp_video_dimensions, format_ffmpeg_backend_label, probe_video_info_ex, DecodeWorker,
    FfmpegPipeDecoder, VideoPixelFormat, DEFAULT_RING_BUFFER_CAPACITY,
};
use crate::platform::desktop::{
    plan_monitor_sync, replace_guards, should_reattach, AttachedWindowGuard, DesktopBackend,
    DesktopTarget, ReattachTrigger,
};
use crate::platform::windows::d3d11_mf::{query_adapter_vram_mb, D3d11WallpaperHost, MfError};
use crate::platform::windows::pipe::{NamedPipeHandle, SingleInstanceGuard};
use crate::platform::windows::power::query_power_status;
use crate::platform::windows::priority::set_below_normal_priority;
use crate::platform::windows::shell_win32::Win32StartupManager;
use crate::platform::windows::system_guard::{
    get_foreground_process_name, is_desktop_occluded, is_fullscreen_active, query_system_memory_mb,
};
use crate::platform::windows::taskbar::TaskbarCreatedWatcher;
use crate::platform::windows::taskbar_accent::{
    restore_all_taskbars, sync_taskbar_config, TaskbarGuard,
};
use crate::platform::windows::tray::{set_tray_language, take_display_changed, SystemTrayGuard};
use crate::platform::windows::wallpaper::{
    backup_original_wallpaper_once, restore_original_wallpaper, Win32WallpaperBackend,
};
use crate::platform::windows::workerw::{
    local_minute_of_day, primary_monitor_refresh_hz, Win32DesktopBackend,
};
use crate::renderer::post_renderer::MediaGpuRenderer;
use crate::shell::StartupManager;

const GUARD_POLL_INTERVAL: Duration = Duration::from_secs(1);
const IDLE_WAIT: Duration = Duration::from_millis(100);
const PARK_WAIT: Duration = Duration::from_secs(1);
const ACTIVE_POLL_SLEEP: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepMediaKind {
    None,
    StaticImage,
    AnimatedImage,
    Video,
    Shader,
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
    remaining.clamp(Duration::from_millis(2), Duration::from_millis(50))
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
        SleepMediaKind::Shader => Some(ACTIVE_POLL_SLEEP),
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

fn current_minute_of_day() -> u16 {
    local_minute_of_day()
}

fn resolve_next_playlist_wallpaper(
    store: &PlaylistStore,
    library: &LibraryIndex,
    now_minutes: u16,
    current_index: &mut usize,
) -> Option<(String, PathBuf)> {
    resolve_next_playlist_wallpaper_with_seed(
        store,
        library,
        now_minutes,
        current_index,
        next_shuffle_seed(),
    )
}

fn resolve_next_playlist_wallpaper_with_seed(
    store: &PlaylistStore,
    library: &LibraryIndex,
    now_minutes: u16,
    current_index: &mut usize,
    shuffle_seed: u64,
) -> Option<(String, PathBuf)> {
    for playlist in &store.playlists {
        let pool_len = playlist
            .schedules
            .iter()
            .find(|r| r.matches_minute(now_minutes) && !r.entry_ids.is_empty())
            .map(|r| r.entry_ids.len())
            .unwrap_or(playlist.entry_ids.len());
        let Some(next_idx) = next_index(pool_len, *current_index, playlist.shuffle, shuffle_seed)
        else {
            continue;
        };
        if let Some(entry_id) =
            resolve_active_wallpaper_filtered(playlist, now_minutes, next_idx, library)
        {
            if let Some(entry) = library.get(entry_id) {
                *current_index = next_idx;
                return Some((entry.id.clone(), entry.source_path.clone()));
            }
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
        } => {
            let trimmed = source_path.trim();
            let path = PathBuf::from(trimmed);
            if trimmed.is_empty() || !path.is_file() {
                return (
                    IpcResponse::Error {
                        code: "invalid_source".to_string(),
                        message: format!("wallpaper source missing or empty: '{trimmed}'"),
                    },
                    false,
                );
            }
            if let Ok(mut s) = shared.lock() {
                s.active_wallpapers = vec![entry_id.clone()];
                s.paused = false;
            }
            let _ = cmd_tx.send(DaemonCmd::SetActiveWallpaper {
                entry_id,
                source_path: path,
                params: params.map(PlaybackParams::sanitized),
            });
            (IpcResponse::Ack, false)
        }
        IpcRequest::SetPaused(paused) => {
            if let Ok(mut s) = shared.lock() {
                s.paused = paused;
            }
            let _ = cmd_tx.send(DaemonCmd::SetPaused(paused));
            (IpcResponse::Ack, false)
        }
        IpcRequest::NextWallpaper => {
            if let Some(dir) = base_dir {
                let store = PlaylistStore::load(&dir.join("playlists.json")).unwrap_or_default();
                let lib = LibraryIndex::load(&dir.join("library").join("library.json"))
                    .unwrap_or_default();
                let mut idx = 0usize;
                if resolve_next_playlist_wallpaper(&store, &lib, current_minute_of_day(), &mut idx)
                    .is_none()
                {
                    return (
                        IpcResponse::Error {
                            code: "no_playlist".to_string(),
                            message: "no playlist with available wallpapers configured".to_string(),
                        },
                        false,
                    );
                }
            }
            let _ = cmd_tx.send(DaemonCmd::NextWallpaper);
            (IpcResponse::Ack, false)
        }
        IpcRequest::SetMuted(_) => (
            IpcResponse::Error {
                code: "unsupported".to_string(),
                message: "Audio playback is not supported in Vela v1.0".to_string(),
            },
            false,
        ),
        IpcRequest::SetMasterVolume(_) => (
            IpcResponse::Error {
                code: "unsupported".to_string(),
                message: "Audio playback is not supported in Vela v1.0".to_string(),
            },
            false,
        ),
        IpcRequest::SetSharpness(value) => {
            let clamped = if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let _ = cmd_tx.send(DaemonCmd::SetSharpness(clamped));
            (IpcResponse::Ack, false)
        }
        IpcRequest::UpdatePlaybackParams(params) => {
            let _ = cmd_tx.send(DaemonCmd::UpdatePlaybackParams(params.sanitized()));
            (IpcResponse::Ack, false)
        }
        IpcRequest::ApplyConfig => {
            let _ = cmd_tx.send(DaemonCmd::ReloadConfig);
            (IpcResponse::Ack, false)
        }
        IpcRequest::RestoreDefaultWallpaper => {
            if let Some(dir) = base_dir {
                let backup = dir.join("original_wallpaper.txt");
                if !backup.is_file() {
                    return (
                        IpcResponse::Error {
                            code: "no_backup".to_string(),
                            message: "original wallpaper backup file not found".to_string(),
                        },
                        false,
                    );
                }
            }
            if let Ok(mut s) = shared.lock() {
                s.active_wallpapers.clear();
            }
            let _ = cmd_tx.send(DaemonCmd::RestoreDefaultWallpaper);
            (IpcResponse::Ack, false)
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
    let Ok(mut client) = NamedPipeHandle::connect_client(pipe_name) else {
        return false;
    };
    if write_frame(&mut client, &IpcRequest::Ping).is_err() {
        return false;
    }
    matches!(
        read_frame::<_, IpcResponse>(&mut client),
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
pub fn spawn_ipc_server_with_wake(
    pipe_name: String,
    shared: Arc<Mutex<EngineState>>,
    cmd_tx: Sender<DaemonCmd>,
    shutdown_flag: Arc<AtomicBool>,
    wake_fn: Option<Arc<dyn Fn() + Send + Sync>>,
    base_dir: Option<PathBuf>,
) -> JoinHandle<()> {
    use std::sync::atomic::AtomicUsize;
    const MAX_CONCURRENT_CLIENTS: usize = 8;
    const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(2);

    let active_clients = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        while !shutdown_flag.load(Ordering::Relaxed) {
            let mut server = match NamedPipeHandle::create_server(&pipe_name) {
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
            if shutdown_flag.load(Ordering::Relaxed) {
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
                continue;
            }
            let shared_c = Arc::clone(&shared);
            let cmd_tx_c = cmd_tx.clone();
            let shutdown_c = Arc::clone(&shutdown_flag);
            let wake_c = wake_fn.clone();
            let base_c = base_dir.clone();
            let active_c = Arc::clone(&active_clients);
            let pipe_c = pipe_name.clone();
            active_c.fetch_add(1, Ordering::AcqRel);
            thread::spawn(move || {
                if server.wait_readable(CLIENT_READ_TIMEOUT).is_ok() {
                    if let Ok(req) = read_frame::<_, IpcRequest>(&mut server) {
                        let (resp, stop) = handle_ipc_request_at(
                            req,
                            &shared_c,
                            &cmd_tx_c,
                            &shutdown_c,
                            base_c.as_deref(),
                        );
                        let _ = write_frame(&mut server, &resp);
                        if let Some(ref wake) = wake_c {
                            wake();
                        }
                        if stop {
                            shutdown_c.store(true, Ordering::Relaxed);
                            // Unblock any pending `ConnectNamedPipe` in the listener loop.
                            let _ = NamedPipeHandle::connect_client(&pipe_c);
                        }
                    }
                }
                active_c.fetch_sub(1, Ordering::AcqRel);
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
        .and_then(|p| p.parent().map(Path::to_path_buf))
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

fn apply_crash_outcome_to_config(config: &mut Config, outcome: &CrashOutcome) -> Option<String> {
    if let CrashOutcome::DowngradeBackend { to, .. } = outcome {
        config.performance.video_backend = VideoBackendMode::Ffmpeg;
        config.graphics.renderer = match to.as_str() {
            "vulkan" => RendererBackend::Vulkan,
            "gl" => RendererBackend::Gl,
            "dx12" | "dx12_warp" => RendererBackend::Dx12,
            _ => config.graphics.renderer,
        };
        if to == "dx12_warp" {
            return Some("dx12_warp".to_string());
        }
    }
    None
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
    last_source: Option<PathBuf>,
    playback_params: PlaybackParams,
    force_redraw: bool,
    manual_paused: bool,
    guard_paused: bool,
    guard_target_fps: Option<u32>,
    last_guard_poll: Instant,
    last_liveness_check: Instant,
    mf_consecutive_errors: u32,
    crash_state: CrashGuardState,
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
        let playback_params = PlaybackParams {
            fit_mode: config.display.fit_mode,
            ..Default::default()
        };
        let playlists =
            PlaylistStore::load(&paths.base_dir.join("playlists.json")).unwrap_or_default();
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
            last_source: None,
            playback_params,
            force_redraw: false,
            manual_paused: false,
            guard_paused: false,
            guard_target_fps: None,
            last_guard_poll: Instant::now(),
            last_liveness_check: Instant::now(),
            mf_consecutive_errors: 0,
            crash_state,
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
        if let Ok(store) = PlaylistStore::load(&self.paths.base_dir.join("playlists.json")) {
            self.playlists = store;
        }
        self.config = cfg;
        self.force_redraw = true;
    }

    fn set_active_backend_label(&self, label: &str) {
        if let Ok(mut st) = self.shared.lock() {
            st.active_backend = label.to_string();
        }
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
        tracing::info!(
            swapchains = targets.len(),
            "native D3D11 + Media Foundation host initialized (wgpu/ffmpeg skipped)"
        );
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
        self.gpu = ActiveGpuBackend::WgpuFallback(renderer);
        Ok(())
    }

    fn detach_desktop(&mut self) {
        self.stop_video_worker();
        self.media = ActiveMedia::None;
        // Drop GPU backend (and MF SourceReader/DXGI swapchains) before detaching child HWNDs.
        self.gpu = ActiveGpuBackend::None;
        replace_guards(&mut self.guards, Vec::new());
        self.windows.clear();
        self.monitor_dims.clear();
        self.target = None;
        self.set_active_backend_label("");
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
        self.stop_video_worker();
        self.last_source = Some(source.clone());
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
                        Ok(()) => return,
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
                let image = match decode_image_file(&source) {
                    Ok(img) => img,
                    Err(err) => {
                        tracing::error!(error = %err, "failed decoding image wallpaper");
                        return;
                    }
                };
                let (post, fit, _) = self.current_post_params();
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
            PackageKind::Shader => {
                let Ok(wgsl) = std::fs::read_to_string(&source) else {
                    tracing::error!(path = %source.display(), "failed reading WGSL shader");
                    return;
                };
                if let Err(err) = self.ensure_wgpu_host(event_loop) {
                    tracing::error!(error = %err, "failed initializing wgpu shader host");
                    return;
                }
                let label = if let ActiveGpuBackend::WgpuFallback(ref mut r) = self.gpu {
                    if let Err(err) = r.try_replace_shader(&wgsl) {
                        tracing::error!(error = %err, "rejected invalid WGSL shader");
                        return;
                    }
                    format!("{} ({})", BACKEND_WGPU_SHADER, r.resolved_backend)
                } else {
                    BACKEND_WGPU_SHADER.to_string()
                };
                self.set_active_backend_label(&label);
                self.media = ActiveMedia::Shader {
                    last_presented_at: None,
                };
            }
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
                    self.activate_wallpaper(event_loop, source_path);
                }
                DaemonCmd::SetPaused(p) => {
                    self.manual_paused = p;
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
                DaemonCmd::SetSharpness(value) => {
                    self.playback_params.sharpness = if value.is_finite() {
                        value.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.force_redraw = true;
                }
                DaemonCmd::UpdatePlaybackParams(params) => {
                    self.playback_params = params.sanitized();
                    self.force_redraw = true;
                }
                DaemonCmd::NextWallpaper => {
                    let lib_path = self.paths.library_dir.join("library.json");
                    let library = LibraryIndex::load(&lib_path).unwrap_or_default();
                    if let Some((entry_id, path)) = resolve_next_playlist_wallpaper(
                        &self.playlists,
                        &library,
                        current_minute_of_day(),
                        &mut self.playlist_index,
                    ) {
                        if let Ok(mut s) = self.shared.lock() {
                            s.active_wallpapers = vec![entry_id];
                            s.paused = false;
                        }
                        self.manual_paused = false;
                        self.activate_wallpaper(event_loop, path);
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
                    self.last_source = None;
                    self.detach_desktop();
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
        let user_cap = self.config.performance.max_fps;
        match (user_cap, self.guard_target_fps) {
            (0, Some(guard_fps)) => guard_fps,
            (0, None) => 0,
            (cap, Some(guard_fps)) => cap.min(guard_fps.max(1)),
            (cap, None) => cap,
        }
    }

    fn update_guard(&mut self) {
        if self.last_guard_poll.elapsed() < GUARD_POLL_INTERVAL {
            return;
        }
        self.last_guard_poll = Instant::now();
        let power = query_power_status();
        let inputs = GuardInputs {
            fullscreen_active: is_fullscreen_active(),
            occluded: is_desktop_occluded(),
            on_battery: power.and_then(|p| p.ac_line_online) == Some(false),
            battery_saver_on: power.and_then(|p| p.battery_saver_on) == Some(true),
            foreground_process: get_foreground_process_name(),
        };
        let tier = self.shared.lock().map(|s| s.tier).unwrap_or_default();
        let refresh_hz = primary_monitor_refresh_hz();
        match evaluate_guard(&inputs, &self.config.performance, tier, refresh_hz) {
            GuardDecision::Paused { mode, .. } => {
                self.guard_paused = true;
                if mode == EffectivePauseMode::Deep {
                    self.stop_video_worker();
                    self.release_mf_pause_sample();
                }
            }
            GuardDecision::Active { target_fps } | GuardDecision::Occluded { target_fps } => {
                self.guard_paused = false;
                self.guard_target_fps = Some(target_fps);
            }
        }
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
        let is_paused = self.manual_paused || self.guard_paused;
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
                            *next_frame_at = now + delay;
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

    fn render_tick_wgpu(
        &mut self,
        is_paused: bool,
        force_redraw: bool,
        params: PostProcessParams,
        fit: vela_core::config::FitMode,
        speed: f32,
    ) {
        let resume_source = if !is_paused {
            match &self.media {
                ActiveMedia::Video {
                    source,
                    worker: None,
                    ..
                } => Some(source.clone()),
                _ => None,
            }
        } else {
            None
        };
        if let Some(source) = resume_source {
            if let Ok((w, detected_fps, detected_yuv)) = self.start_video_decoder(&source) {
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
                        *last_frame_at = now;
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
        self.crash_state.crash_timestamps_secs.clear();
        let crash_path = crash_state_path(&self.paths);
        if let Err(err) = save_crash_state(&crash_path, &self.crash_state) {
            tracing::warn!(path = %crash_path.display(), error = %err, "failed clearing crash timestamps on clean exit");
        }
        self.detach_desktop();
        #[cfg(windows)]
        restore_all_taskbars();
        self.taskbar_watcher = None;
        event_loop.exit();
    }

    fn tick_playlists(&mut self, event_loop: &ActiveEventLoop) {
        if self.manual_paused
            || self.guard_paused
            || self.playlists.playlists.is_empty()
            || self.last_schedule_check.elapsed() < Duration::from_secs(5)
        {
            return;
        }
        self.last_schedule_check = Instant::now();
        let now_min = current_minute_of_day();
        let Some(pl) = self.playlists.playlists.first() else {
            return;
        };
        let active_schedule = pl
            .schedules
            .iter()
            .find(|r| r.matches_minute(now_min) && !r.entry_ids.is_empty())
            .map(|r| r.label.clone());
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
        let lib_path = self.paths.library_dir.join("library.json");
        let library = LibraryIndex::load(&lib_path).unwrap_or_default();
        if let Some((entry_id, path)) = resolve_next_playlist_wallpaper(
            &self.playlists,
            &library,
            now_min,
            &mut self.playlist_index,
        ) {
            self.last_rotation_at = Instant::now();
            if let Ok(mut s) = self.shared.lock() {
                s.active_wallpapers = vec![entry_id];
            }
            self.activate_wallpaper(event_loop, path);
        }
    }
}

impl Drop for DaemonApp {
    fn drop(&mut self) {
        self.detach_desktop();
    }
}

impl ApplicationHandler for DaemonApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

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
        if self.gpu.is_some() {
            self.update_guard();
            self.tick_playlists(event_loop);
            let taskbar_created = self
                .taskbar_watcher
                .as_ref()
                .is_some_and(TaskbarCreatedWatcher::take_taskbar_created);
            let display_changed = take_display_changed();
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
                if let Some(src) = prev_source {
                    self.activate_wallpaper(event_loop, src);
                }
            }
            self.render_tick(event_loop);
            let is_paused = self.manual_paused || self.guard_paused;
            let sleep_plan = match &self.media {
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
                    let shader_wait = match self.effective_cap_fps() {
                        0 => ACTIVE_POLL_SLEEP,
                        cap => Duration::from_secs_f64(1.0 / f64::from(cap.max(1)))
                            .clamp(Duration::from_millis(8), PARK_WAIT),
                    };
                    compute_daemon_poll_wait(
                        SleepMediaKind::Shader,
                        is_paused,
                        Duration::ZERO,
                        shader_wait,
                    )
                }
            };
            match sleep_plan {
                Some(wait) => {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + wait));
                }
                None => event_loop.set_control_flow(ControlFlow::Wait),
            }
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

/// Runs the background `vela-engine` daemon with Named Pipe IPC server and WorkerW attachment.
pub fn run_daemon(force_portable: bool) -> Result<(), String> {
    #[cfg(windows)]
    let _single_instance = match SingleInstanceGuard::acquire(r"Local\VelaEngineSingleInstance") {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            tracing::info!("vela-engine single-instance mutex already held; exiting");
            return Ok(());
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
    let initial_backend = match config.graphics.renderer {
        RendererBackend::Vulkan => "vulkan",
        RendererBackend::Gl => "gl",
        RendererBackend::Auto | RendererBackend::Dx12 => "dx12",
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (crash_state, crash_outcome) =
        evaluate_startup_crash_guard(&crash_state_path(&paths), initial_backend, now_secs);
    let renderer_override = apply_crash_outcome_to_config(&mut config, &crash_outcome);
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
    let candidates = if matches!(
        config.graphics.renderer,
        RendererBackend::Vulkan | RendererBackend::Gl
    ) {
        vela_core::probe::enumerate_adapters()
    } else {
        crate::platform::windows::d3d11_mf::enumerate_dxgi_adapters()
    };
    let selection =
        vela_core::probe::select_adapter(&candidates, &config.graphics, is_laptop, ram_mb, vram_mb);
    let detected_tier = selection.as_ref().map(|sel| sel.tier).unwrap_or_default();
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

    let mut initial_state = EngineState {
        muted: config.audio.muted,
        master_volume: config.audio.master_volume,
        active_backend: String::new(),
        safe_mode,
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
    let _tray_guard = SystemTrayGuard::spawn(
        cmd_tx.clone(),
        Arc::clone(&shared),
        config.general.language,
        Arc::clone(&wake_fn),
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
    event_loop
        .run_app(&mut app)
        .map_err(|err| format!("daemon event loop error: {err}"))
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::atomic::AtomicU64;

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
        apply_crash_outcome_to_config(&mut cfg, &o2);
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
}
