use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;

use vela_core::addons::{
    check_github_updates_live, default_runtime_specs, detect_addon_status_for_mode,
    download_and_verify_app_update, download_url_to_file_bounded_with_progress,
    download_url_to_file_with_progress, extract_zip_file_safely_strip_root, local_addon_path,
    remove_addon, resolve_ffmpeg_exe_for_mode, resolve_ffprobe_exe_for_mode,
    resolve_realesrgan_exe_for_mode, resolve_release_live, sha256_file_hex, swap_exe_with_update,
    validate_github_html_url, validate_github_release_asset_url, validate_github_repo_slug,
    validate_realesrgan_models_dir, AddonKind, AddonProgress, AddonSpec, AddonStatus,
    ChecksumSource, ResolvedReleaseAsset, UpdateCheckResult, MAX_REALESRGAN_DOWNLOAD_BYTES,
};
use vela_core::boost::{
    build_optimize_output_path, build_optimize_video_args, compute_boost_addon_requirements,
    BoostFactor, BoostJob, BoostJobState, BoostOutputResolution, BoostSharpen, OptimizePreset,
    TargetFpsMode,
};
use vela_core::catalog::{
    cleanup_catalog_part_files, download_and_verify_catalog_video_with_progress,
    download_catalog_preview_with_validator, fetch_catalog_manifest_live, load_catalog_cache,
    parse_resolution, validate_catalog_repo, CatalogItem, CatalogManifest, CatalogPaths,
};
use vela_core::config::{
    load_config, save_config, Config, DisplayMode, DrawerEdge, FitMode, Language, PauseMode,
    RendererBackend, TaskbarStyle, UiBackgroundMode,
};
use vela_core::diagnostics::{
    build_system_report, clear_dir_contents, dir_size_bytes, SystemReportInput,
};
use vela_core::i18n::Catalog;
use vela_core::ipc::{IpcRequest, IpcResponse, PlaybackParams};
use vela_core::library::{export_package_dir, CatalogMediaImport, LibraryEntry, LibraryIndex};
use vela_core::package::PackageKind;
use vela_core::paths::{resolve_app_paths_with_config, AppPaths};
use vela_core::playlist::PlaylistStore;
use vela_core::progress::{parse_done_total_prefix, ProgressEtaTracker};
use vela_core::upscale::{
    cleanup_stale_upscale_temp_dirs, plan_scale_dimensions, ScaleDirection, UpscaleModel,
    UpscaleProgress, UpscaleTarget,
};

use crate::boost_runner::{
    spawn_boost_meta_probe, spawn_boost_worker, BoostEvent, BoostRunRequest, BoostSourceMeta,
};
use crate::ipc_client::{IpcClient, ENGINE_EXE_MISSING_SENTINEL, ENGINE_START_TIMEOUT};
use crate::theme::ThemeMode;
use crate::thumbnails::{
    load_preview_color_image, safe_preview_stem, spawn_thumbnail_worker, ThumbnailResult,
};
use crate::upscale_runner::{
    execute_upscale_pipeline, ChildAbortHandle, UpscaleEvent, UpscaleRequest, UpscaleTools,
};

pub const RELEASE_REPO_URL: Option<&str> = None;

static ADDON_GEN: AtomicU64 = AtomicU64::new(0);
static BACKUP_SEQ: AtomicU64 = AtomicU64::new(0);

struct ActiveFlagGuard(Arc<AtomicBool>);

impl Drop for ActiveFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn backup_corrupt_file(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_string());
    let bak = path.with_file_name(format!("{file_name}.corrupt-{stamp}-{seq}.bak"));
    std::fs::copy(path, &bak).ok()?;
    Some(bak)
}

fn load_state_file_guarded<T: Default>(
    path: &Path,
    label: &str,
    load: impl FnOnce(&Path) -> Result<T, vela_core::error::VelaError>,
    catalog: &Catalog,
    warnings: &mut Vec<String>,
) -> (T, bool) {
    match load(path) {
        Ok(val) => (val, false),
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "state file failed to load");
            let backup = backup_corrupt_file(path)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| catalog.t("library.none").to_string());
            let msg = catalog.t_args(
                "error.state_file_corrupt",
                &[("file", label), ("backup", &backup)],
            );
            warnings.push(msg);
            (T::default(), true)
        }
    }
}

fn validate_staged_preview_image(path: &Path) -> Result<(), vela_core::error::VelaError> {
    let reader = image::ImageReader::open(path)
        .map_err(|err| vela_core::error::VelaError::InvalidPackageManifest {
            reason: format!("preview image open failed: {err}"),
        })?
        .with_guessed_format()
        .map_err(|err| vela_core::error::VelaError::InvalidPackageManifest {
            reason: format!("preview image format sniff failed: {err}"),
        })?;
    reader
        .decode()
        .map(|_| ())
        .map_err(|err| vela_core::error::VelaError::InvalidPackageManifest {
            reason: format!("preview image decode failed: {err}"),
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavPage {
    #[default]
    Library,
    Catalog,
    Playlists,
    Displays,
    Performance,
    Graphics,
    Addons,
    Diagnostics,
}

impl NavPage {
    pub const ALL: [Self; 8] = [
        Self::Library,
        Self::Catalog,
        Self::Playlists,
        Self::Displays,
        Self::Performance,
        Self::Graphics,
        Self::Addons,
        Self::Diagnostics,
    ];

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Library => "nav.library",
            Self::Catalog => "nav.catalog",
            Self::Playlists => "nav.playlists",
            Self::Displays => "nav.displays",
            Self::Performance => "nav.performance",
            Self::Graphics => "nav.graphics",
            Self::Addons => "nav.addons",
            Self::Diagnostics => "nav.diagnostics",
        }
    }
}

#[derive(Debug, Clone)]
pub enum UpdateDownloadEvent {
    Progress { downloaded: u64, total: u64 },
    Completed { path: PathBuf },
    Cancelled,
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogActionState {
    Install,
    Downloading {
        downloaded: u64,
        total: u64,
        stage: String,
    },
    Apply {
        entry_id: String,
    },
}

#[derive(Debug, Clone)]
pub enum CatalogInstallEvent {
    Progress {
        id: String,
        stage: String,
        downloaded: u64,
        total: u64,
    },
    Completed {
        item: Box<CatalogItem>,
        video_path: PathBuf,
        preview_path: Option<PathBuf>,
    },
    Cancelled,
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct InspectorDraft {
    pub title: String,
    pub tags_text: String,
    pub favorite: bool,
    pub volume: f32,
    pub fit_mode: FitMode,
    pub speed: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub sharpness: f32,
}

impl Default for InspectorDraft {
    fn default() -> Self {
        Self {
            title: String::new(),
            tags_text: String::new(),
            favorite: false,
            volume: 0.0,
            fit_mode: FitMode::Fill,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsForm {
    pub display_mode: DisplayMode,
    pub fit_mode: FitMode,
    pub crossfade_ms: u32,
    pub pause_mode: PauseMode,
    pub adaptive_fps: bool,
    pub match_video_fps: bool,
    pub unlimited_fps: bool,
    pub max_fps: u32,
    pub occlusion_fps: u32,
    pub battery_pause: bool,
    pub battery_saver_pause: bool,
    pub pause_on_lock: bool,
    pub hotkeys_enabled: bool,
    pub hotkey_pause: String,
    pub hotkey_next: String,
    pub hotkey_mute: String,
    pub process_blacklist: Vec<String>,
    pub blacklist_draft: String,
    pub renderer: RendererBackend,
    pub gpu_preference: String,
    pub master_volume: f32,
    pub muted: bool,
    pub auto_mute_fullscreen: bool,
    pub auto_mute_other_audio: bool,
    pub portable_mode: bool,
    pub auto_setup_addons: bool,
    pub start_with_windows: bool,
    pub taskbar_style: TaskbarStyle,
    pub taskbar_tint: [u8; 3],
    pub taskbar_opacity: u8,
    pub taskbar_opaque_when_maximized: bool,
    pub taskbar_center_icons: bool,
    pub taskbar_hide_start_button: bool,
    pub taskbar_hide_search: bool,
    pub taskbar_hide_task_view: bool,
    pub taskbar_hide_tray_icons: bool,
    pub taskbar_hide_clock: bool,
    pub taskbar_hide_action_center: bool,
    pub taskbar_hide_show_desktop: bool,
    pub drawer_enabled: bool,
    pub drawer_hide_native_icons: bool,
    pub drawer_edge: DrawerEdge,
    pub drawer_show_edge_handle: bool,
    pub drawer_include_recycle_bin: bool,
    pub drawer_hotkey: String,
    pub ui_background_mode: UiBackgroundMode,
    pub ui_custom_background_path: String,
    pub ui_glass_opacity: u8,
    pub ui_blur_strength: u8,
    pub ui_scrim_opacity: u8,
    pub ui_reduce_transparency: bool,
}

impl SettingsForm {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            display_mode: cfg.display.mode,
            fit_mode: cfg.display.fit_mode,
            crossfade_ms: cfg.display.crossfade_ms,
            pause_mode: cfg.performance.pause_mode,
            adaptive_fps: cfg.performance.adaptive_fps,
            match_video_fps: cfg.performance.match_video_fps,
            unlimited_fps: cfg.performance.unlimited_fps,
            max_fps: cfg.performance.max_fps,
            occlusion_fps: cfg.performance.occlusion_fps,
            battery_pause: cfg.performance.battery_pause,
            battery_saver_pause: cfg.performance.battery_saver_pause,
            pause_on_lock: cfg.performance.pause_on_lock,
            hotkeys_enabled: !cfg.general.tray_hotkeys.is_empty(),
            hotkey_pause: cfg
                .general
                .tray_hotkeys
                .get(vela_core::hotkeys::HOTKEY_PAUSE)
                .cloned()
                .unwrap_or_default(),
            hotkey_next: cfg
                .general
                .tray_hotkeys
                .get(vela_core::hotkeys::HOTKEY_NEXT)
                .cloned()
                .unwrap_or_default(),
            hotkey_mute: cfg
                .general
                .tray_hotkeys
                .get(vela_core::hotkeys::HOTKEY_MUTE)
                .cloned()
                .unwrap_or_default(),
            process_blacklist: cfg.performance.process_blacklist.clone(),
            blacklist_draft: String::new(),
            renderer: cfg.graphics.renderer,
            gpu_preference: cfg.graphics.gpu_preference.clone(),
            master_volume: cfg.audio.master_volume,
            muted: cfg.audio.muted,
            auto_mute_fullscreen: cfg.audio.auto_mute_fullscreen,
            auto_mute_other_audio: cfg.audio.auto_mute_other_audio,
            portable_mode: cfg.storage.portable_mode,
            auto_setup_addons: cfg.storage.auto_setup_addons,
            start_with_windows: cfg.general.start_with_windows,
            taskbar_style: cfg.taskbar.style,
            taskbar_tint: cfg.taskbar.tint_color,
            taskbar_opacity: cfg.taskbar.opacity,
            taskbar_opaque_when_maximized: cfg.taskbar.opaque_when_maximized,
            taskbar_center_icons: cfg.taskbar.center_icons,
            taskbar_hide_start_button: cfg.taskbar.hide_start_button,
            taskbar_hide_search: cfg.taskbar.hide_search,
            taskbar_hide_task_view: cfg.taskbar.hide_task_view,
            taskbar_hide_tray_icons: cfg.taskbar.hide_tray_icons,
            taskbar_hide_clock: cfg.taskbar.hide_clock,
            taskbar_hide_action_center: cfg.taskbar.hide_action_center,
            taskbar_hide_show_desktop: cfg.taskbar.hide_show_desktop,
            drawer_enabled: cfg.desktop_drawer.enabled,
            drawer_hide_native_icons: cfg.desktop_drawer.hide_native_icons,
            drawer_edge: cfg.desktop_drawer.edge,
            drawer_show_edge_handle: cfg.desktop_drawer.show_edge_handle,
            drawer_include_recycle_bin: cfg.desktop_drawer.include_recycle_bin,
            drawer_hotkey: cfg.desktop_drawer.hotkey.clone().unwrap_or_default(),
            ui_background_mode: cfg.ui.background_mode,
            ui_custom_background_path: cfg.ui.custom_background_path.clone().unwrap_or_default(),
            ui_glass_opacity: cfg.ui.glass_opacity,
            ui_blur_strength: cfg.ui.blur_strength,
            ui_scrim_opacity: cfg.ui.scrim_opacity,
            ui_reduce_transparency: cfg.ui.reduce_transparency,
        }
    }

    pub fn apply_to_config(&self, cfg: &mut Config) {
        cfg.display.mode = self.display_mode;
        cfg.display.fit_mode = self.fit_mode;
        cfg.display.crossfade_ms = self.crossfade_ms;

        cfg.performance.pause_mode = self.pause_mode;
        cfg.performance.adaptive_fps = self.adaptive_fps;
        cfg.performance.match_video_fps = self.match_video_fps;
        cfg.performance.unlimited_fps = self.unlimited_fps;
        cfg.performance.max_fps = self.max_fps;
        cfg.performance.occlusion_fps = self.occlusion_fps;
        cfg.performance.battery_pause = self.battery_pause;
        cfg.performance.battery_saver_pause = self.battery_saver_pause;
        cfg.performance.pause_on_lock = self.pause_on_lock;
        cfg.performance.process_blacklist = self.process_blacklist.clone();

        cfg.general.tray_hotkeys.clear();
        if self.hotkeys_enabled {
            let mut seen = std::collections::BTreeSet::new();
            for (action, raw) in [
                (vela_core::hotkeys::HOTKEY_PAUSE, self.hotkey_pause.as_str()),
                (vela_core::hotkeys::HOTKEY_NEXT, self.hotkey_next.as_str()),
                (vela_core::hotkeys::HOTKEY_MUTE, self.hotkey_mute.as_str()),
            ] {
                if let Ok(Some(binding)) = vela_core::hotkeys::parse_hotkey(raw) {
                    let formatted = vela_core::hotkeys::format_hotkey(binding);
                    if seen.insert(formatted.clone()) {
                        cfg.general
                            .tray_hotkeys
                            .insert(action.to_string(), formatted);
                    }
                }
            }
        }

        cfg.graphics.renderer = self.renderer;
        cfg.graphics.gpu_preference = self.gpu_preference.clone();

        cfg.audio.master_volume = self.master_volume;
        cfg.audio.muted = self.muted;
        cfg.audio.auto_mute_fullscreen = self.auto_mute_fullscreen;
        cfg.audio.auto_mute_other_audio = self.auto_mute_other_audio;

        cfg.storage.portable_mode = self.portable_mode;
        cfg.storage.auto_setup_addons = self.auto_setup_addons;
        cfg.general.start_with_windows = self.start_with_windows;
        cfg.taskbar.style = self.taskbar_style;
        cfg.taskbar.tint_color = self.taskbar_tint;
        cfg.taskbar.opacity = self.taskbar_opacity;
        cfg.taskbar.opaque_when_maximized = self.taskbar_opaque_when_maximized;
        cfg.taskbar.center_icons = self.taskbar_center_icons;
        cfg.taskbar.hide_start_button = self.taskbar_hide_start_button;
        cfg.taskbar.hide_search = self.taskbar_hide_search;
        cfg.taskbar.hide_task_view = self.taskbar_hide_task_view;
        cfg.taskbar.hide_tray_icons = self.taskbar_hide_tray_icons;
        cfg.taskbar.hide_clock = self.taskbar_hide_clock;
        cfg.taskbar.hide_action_center = self.taskbar_hide_action_center;
        cfg.taskbar.hide_show_desktop = self.taskbar_hide_show_desktop;
        cfg.desktop_drawer.enabled = self.drawer_enabled;
        cfg.desktop_drawer.hide_native_icons = self.drawer_hide_native_icons;
        cfg.desktop_drawer.edge = self.drawer_edge;
        cfg.desktop_drawer.show_edge_handle = self.drawer_show_edge_handle;
        cfg.desktop_drawer.include_recycle_bin = self.drawer_include_recycle_bin;
        cfg.desktop_drawer.hotkey = {
            let trimmed = self.drawer_hotkey.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        cfg.ui.background_mode = self.ui_background_mode;
        cfg.ui.custom_background_path = {
            let trimmed = self.ui_custom_background_path.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        cfg.ui.glass_opacity = self.ui_glass_opacity;
        cfg.ui.blur_strength = self.ui_blur_strength;
        cfg.ui.scrim_opacity = self.ui_scrim_opacity;
        cfg.ui.reduce_transparency = self.ui_reduce_transparency;

        cfg.normalize();
    }

    pub fn validate_hotkeys(&self) -> Result<(), (String, vela_core::hotkeys::HotkeyError)> {
        let mut map = std::collections::BTreeMap::new();
        if self.hotkeys_enabled {
            map.insert(
                vela_core::hotkeys::HOTKEY_PAUSE.to_string(),
                self.hotkey_pause.clone(),
            );
            map.insert(
                vela_core::hotkeys::HOTKEY_NEXT.to_string(),
                self.hotkey_next.clone(),
            );
            map.insert(
                vela_core::hotkeys::HOTKEY_MUTE.to_string(),
                self.hotkey_mute.clone(),
            );
        }
        if self.drawer_enabled && !self.drawer_hotkey.trim().is_empty() {
            map.insert(
                vela_core::hotkeys::HOTKEY_DRAWER.to_string(),
                self.drawer_hotkey.clone(),
            );
        }
        vela_core::hotkeys::validate_hotkey_map(&map).map(|_| ())
    }

    pub fn add_blacklist_draft(&mut self) {
        let trimmed = self.blacklist_draft.trim();
        if trimmed.is_empty() {
            return;
        }
        let exists = self
            .process_blacklist
            .iter()
            .any(|p| p.eq_ignore_ascii_case(trimmed));
        if !exists {
            self.process_blacklist.push(trimmed.to_string());
        }
        self.blacklist_draft.clear();
    }
}

type OptimizeResult = Result<(String, PathBuf, u32), String>;

#[derive(Debug, Clone)]
pub struct ScheduleDraft {
    pub label: String,
    pub start_hhmm: String,
    pub end_hhmm: String,
    pub days: [bool; 7],
    pub entry_ids: Vec<String>,
}

impl Default for ScheduleDraft {
    fn default() -> Self {
        Self {
            label: String::new(),
            start_hhmm: "08:00".to_string(),
            end_hhmm: "18:00".to_string(),
            days: [false; 7],
            entry_ids: Vec::new(),
        }
    }
}

pub struct UiState {
    pub paths: AppPaths,
    pub page: NavPage,
    pub theme: ThemeMode,
    pub catalog: Catalog,
    pub config: Config,
    pub settings: SettingsForm,
    pub library: LibraryIndex,
    pub playlist_store: PlaylistStore,
    pub selected_playlist_id: Option<String>,
    pub new_playlist_name: String,
    pub selected_entry_id: Option<String>,
    pub active_entry_id: Option<String>,
    pub inspector: InspectorDraft,
    pub search_query: String,
    pub active_tag: Option<String>,
    pub favorites_only: bool,
    pub daemon_connected: bool,
    pub engine_error: Option<String>,
    pub status_message: Option<String>,
    pub status_is_error: bool,
    pub addon_specs: Vec<AddonSpec>,
    pub addon_statuses: Vec<AddonStatus>,
    pub addon_rx: Option<Receiver<AddonProgress>>,
    pub addon_cancel: Option<Arc<AtomicBool>>,
    pub addon_worker_active: Option<Arc<AtomicBool>>,
    pub addon_target_ids: Vec<String>,
    pub addon_setup_status: Option<AddonProgress>,
    pub addon_progress_pct: f32,
    pub addon_running: bool,
    pub config_locked: bool,
    pub library_locked: bool,
    pub playlists_locked: bool,
    pub boost_job: BoostJob,
    pub boost_rx: Option<Receiver<BoostEvent>>,
    pub boost_cancel: Option<Arc<AtomicBool>>,
    pub boost_worker_active: Option<Arc<AtomicBool>>,
    pub boost_meta_rx: Option<Receiver<BoostSourceMeta>>,
    pub boost_video_meta: Option<BoostSourceMeta>,
    pub boost_free_disk_bytes: Option<u64>,
    pub boost_detail: String,
    pub boost_eta: ProgressEtaTracker,
    #[allow(dead_code)]
    pub boost_factor: BoostFactor,
    pub boost_target_mode: TargetFpsMode,
    pub boost_custom_fps_text: String,
    pub boost_output_res: BoostOutputResolution,
    pub boost_sharpen: BoostSharpen,
    pub boost_video_path: Option<PathBuf>,
    pub boost_warning: Option<String>,
    pub detected_display_size: (u32, u32),
    pub detected_is_igpu: bool,
    pub detected_vram_mb: Option<u64>,
    pub cache_used_bytes: u64,
    pub preview_cache_bytes: u64,
    pub recent_logs: Vec<String>,
    pub ipc: IpcClient,
    pub thumb_rx: Option<Receiver<ThumbnailResult>>,
    pub thumb_running: bool,
    pub thumb_cancel: Option<Arc<AtomicBool>>,
    pub thumb_worker_active: Option<Arc<AtomicBool>>,
    pub thumb_ffmpeg_missing: bool,
    pub preview_textures: HashMap<String, (PathBuf, egui::TextureHandle)>,
    pub failed_previews: HashSet<(String, PathBuf)>,
    pub thumb_errors: HashMap<String, String>,
    pub meta_probed_ids: HashSet<String>,
    pub engine_active_backend: Option<String>,
    pub engine_renderer_backend: Option<String>,
    pub engine_adapter_name: Option<String>,
    pub engine_source_video_fps: Option<f64>,
    pub engine_effective_max_fps: Option<u32>,
    pub engine_unlimited_fps: bool,
    pub ui_renderer_backend: String,
    pub ui_adapter_name: String,
    pub pending_engine_state_refresh: Option<Instant>,
    pub engine_safe_mode: bool,
    pub last_engine_poll: Option<Instant>,
    pub last_params_ipc_sent: Option<Instant>,
    pub windows_transparency_enabled: Option<bool>,
    pub optimize_preset: OptimizePreset,
    pub optimize_rx: Option<Receiver<OptimizeResult>>,
    pub optimize_cancel: Option<Arc<AtomicBool>>,
    pub optimize_worker_active: Option<Arc<AtomicBool>>,
    pub optimize_source_id: Option<String>,
    pub optimize_running: bool,
    pub schedule_drafts: HashMap<String, ScheduleDraft>,
    pub assign_monitor_draft: String,
    pub assign_target_is_entry: bool,
    pub assign_target_id: String,
    pub engine_monitors: Vec<String>,
    pub update_repo_draft: String,
    pub update_check_rx: Option<Receiver<Result<UpdateCheckResult, String>>>,
    pub update_check_running: bool,
    pub update_check_message: Option<String>,
    pub update_check_is_error: bool,
    pub update_latest: Option<UpdateCheckResult>,
    pub update_download_running: bool,
    pub update_download_downloaded: u64,
    pub update_download_total: u64,
    pub update_download_ready_path: Option<PathBuf>,
    pub update_download_rx: Option<Receiver<UpdateDownloadEvent>>,
    pub update_download_cancel: Option<Arc<AtomicBool>>,
    pub update_download_active: Option<Arc<AtomicBool>>,
    pub remote_catalog_manifest: Option<CatalogManifest>,
    pub remote_catalog_selected_id: Option<String>,
    pub remote_catalog_repo_draft: String,
    pub remote_catalog_search: String,
    pub remote_catalog_fetching: bool,
    pub remote_catalog_fetch_rx: Option<Receiver<Result<(CatalogManifest, bool), String>>>,
    pub remote_catalog_fetch_cancel: Option<Arc<AtomicBool>>,
    pub remote_catalog_fetch_active: Option<Arc<AtomicBool>>,
    pub remote_catalog_preview_rx: Option<Receiver<(String, Result<PathBuf, String>)>>,
    pub remote_catalog_preview_cancel: Option<Arc<AtomicBool>>,
    pub remote_catalog_preview_active: Option<Arc<AtomicBool>>,
    pub remote_catalog_preview_failed: HashSet<String>,
    pub remote_catalog_preview_textures: HashMap<String, (PathBuf, egui::TextureHandle)>,
    pub hover_preview: crate::catalog_preview::HoverPreviewState,
    pub backdrop: crate::backdrop::BackdropState,
    pub ui_preview: Option<vela_core::config::UiAppearanceConfig>,
    pub remote_catalog_install_id: Option<String>,
    pub remote_catalog_install_rx: Option<Receiver<CatalogInstallEvent>>,
    pub remote_catalog_install_cancel: Option<Arc<AtomicBool>>,
    pub remote_catalog_install_active: Option<Arc<AtomicBool>>,
    pub remote_catalog_install_downloaded: u64,
    pub remote_catalog_install_total: u64,
    pub remote_catalog_install_stage: String,
    pub remote_catalog_error: Option<String>,
    pub remote_catalog_loaded_from_cache: bool,
    pub remote_catalog_loaded_once: bool,
    pub upscale_target: UpscaleTarget,
    pub upscale_model: UpscaleModel,
    pub upscale_auto_apply: bool,
    pub upscale_running: bool,
    pub upscale_stage: Option<UpscaleProgress>,
    pub upscale_done_frames: u64,
    pub upscale_total_frames: u64,
    pub upscale_eta: ProgressEtaTracker,
    pub upscale_last_error: Option<String>,
    pub upscale_rx: Option<Receiver<UpscaleEvent>>,
    pub upscale_cancel: Option<Arc<AtomicBool>>,
    pub upscale_active: Option<Arc<AtomicBool>>,
    pub upscale_abort_handle: Option<ChildAbortHandle>,
}

impl Drop for UiState {
    fn drop(&mut self) {
        if let Some(ref cancel) = self.boost_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.addon_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.optimize_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.upscale_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref abort) = self.upscale_abort_handle {
            abort.abort();
        }
        if let Some(ref cancel) = self.remote_catalog_fetch_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.remote_catalog_preview_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.remote_catalog_install_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.update_download_cancel {
            cancel.store(true, Ordering::Release);
        }
        self.hover_preview.stop_and_clear();
        self.backdrop.clear();
    }
}

pub struct UiInstanceLock {
    _file: std::fs::File,
}

static ACTIVE_UI_LOCK: std::sync::Mutex<Option<UiInstanceLock>> = std::sync::Mutex::new(None);

pub fn store_ui_instance_lock(lock: UiInstanceLock) {
    if let Ok(mut slot) = ACTIVE_UI_LOCK.lock() {
        *slot = Some(lock);
    }
}

/// Releases the single-instance lock file immediately before spawning a restarted updated binary.
pub fn release_ui_instance_lock() {
    if let Ok(mut slot) = ACTIVE_UI_LOCK.lock() {
        slot.take();
    }
}

pub fn try_acquire_ui_instance_lock(lock_path: &Path) -> std::io::Result<Option<UiInstanceLock>> {
    if let Some(parent) = lock_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(UiInstanceLock { _file: file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err),
    }
}

pub(crate) fn default_app_paths() -> AppPaths {
    let exe_dir = std::env::current_exe()
        .ok()
        .map(|p| vela_core::paths::exe_parent_dir(&p))
        .unwrap_or_else(|| PathBuf::from("."));
    let app_data_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Vela"))
        .unwrap_or_else(|| exe_dir.clone());
    let force_portable = cfg!(feature = "single-file-portable")
        || std::env::args().skip(1).any(|a| a == "--portable");
    resolve_app_paths_with_config(&exe_dir, &app_data_dir, force_portable)
}

fn load_catalog(language: Language) -> Catalog {
    Catalog::load_default(language).unwrap_or_else(|_| {
        Catalog::from_toml_str(Language::En, "").unwrap_or_else(|_| unreachable!())
    })
}

fn detect_primary_adapter_is_igpu(config: &Config) -> bool {
    let Some(ref cached) = config.graphics.cached_probe else {
        return false;
    };
    let name = cached.adapter_name.to_ascii_lowercase();
    if name.contains("rtx") || name.contains("gtx") || name.contains("geforce") {
        return false;
    }
    name.contains("intel")
        && (name.contains("uhd") || name.contains("hd graphics") || name.contains("iris"))
        || name.contains("radeon(tm) graphics")
        || name.contains("vega")
}

/// Parses `reg.exe query ... /v EnableTransparency` output without touching the registry.
pub fn parse_enable_transparency_reg_output(output: &str) -> Option<bool> {
    for line in output.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with("enabletransparency") || !lower.contains("reg_dword") {
            continue;
        }
        let hex_token = trimmed.split_whitespace().last()?;
        let digits = hex_token
            .strip_prefix("0x")
            .or_else(|| hex_token.strip_prefix("0X"))?;
        let val = u32::from_str_radix(digits, 16).ok()?;
        return Some(val != 0);
    }
    None
}

fn cleanup_stale_optimize_parts(optimized_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(optimized_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".part.mp4"))
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn format_stderr_tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut tail = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            tail.push(vela_core::diagnostics::sanitize_single_line_log(
                trimmed, 240,
            ));
            if tail.len() > 8 {
                tail.remove(0);
            }
        }
    }
    tail.join(" | ")
}

fn commit_optimized_file(part_out: &Path, final_out: &Path) -> Result<(), String> {
    vela_core::library::validate_media_file_header(part_out, PackageKind::Video).map_err(
        |err| {
            let _ = std::fs::remove_file(part_out);
            format!("invalid optimized output: {err}")
        },
    )?;
    if final_out.exists() {
        let backup = final_out.with_extension(format!("bak.{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&backup);
        if let Err(err) = std::fs::rename(final_out, &backup) {
            let _ = std::fs::remove_file(part_out);
            return Err(format!("backup existing optimized copy: {err}"));
        }
        return match std::fs::rename(part_out, final_out) {
            Ok(()) => {
                let _ = std::fs::remove_file(&backup);
                Ok(())
            }
            Err(err) => {
                let _ = std::fs::rename(&backup, final_out);
                let _ = std::fs::remove_file(part_out);
                Err(format!("commit optimized copy: {err}"))
            }
        };
    }
    std::fs::rename(part_out, final_out).map_err(|e| {
        let _ = std::fs::remove_file(part_out);
        format!("commit optimized copy: {e}")
    })
}

fn run_optimize_ffmpeg(
    ffmpeg_exe: &Path,
    args: &[String],
    part_out: &Path,
    final_out: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let _ = std::fs::remove_file(part_out);
    let mut cmd = Command::new(ffmpeg_exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_4000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn ffmpeg: {e}"))?;
    let stderr_handle = child
        .stderr
        .take()
        .map(|err| crate::thumbnails::spawn_stderr_tail_drainer(err, 256 * 1024));
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.and_then(|h| h.join().ok());
            let _ = std::fs::remove_file(part_out);
            return Err("cancelled".to_string());
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_handle.and_then(|h| h.join().ok());
                let _ = std::fs::remove_file(part_out);
                return Err(format!("wait ffmpeg: {e}"));
            }
        }
    };
    let tail_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() {
        let _ = std::fs::remove_file(part_out);
        let detail = format_stderr_tail(&tail_bytes);
        return Err(if detail.is_empty() {
            format!("exit {status}")
        } else {
            detail
        });
    }
    commit_optimized_file(part_out, final_out)
}

fn query_windows_transparency_enabled() -> Option<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let output = Command::new("reg.exe")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "/v",
                "EnableTransparency",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_enable_transparency_reg_output(&String::from_utf8_lossy(&output.stdout))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

impl UiState {
    pub fn new() -> Self {
        let mut state = Self::new_with_paths(default_app_paths());
        if state.config.storage.auto_setup_addons {
            state.start_addon_setup(false);
        }
        state.refresh_windows_transparency();
        state.backfill_thumbnails();
        state.refresh_engine_state(true);
        state
    }

    pub fn new_with_paths(paths: AppPaths) -> Self {
        let mut warnings = Vec::new();
        let fallback_catalog = load_catalog(Language::En);
        let (config, config_locked) = load_state_file_guarded(
            &paths.config_file,
            "config.toml",
            load_config,
            &fallback_catalog,
            &mut warnings,
        );
        let catalog = load_catalog(config.general.language);
        let settings = SettingsForm::from_config(&config);
        let lib_path = paths.library_dir.join("library.json");
        let (mut library, library_locked) = load_state_file_guarded(
            &lib_path,
            "library.json",
            LibraryIndex::load,
            &catalog,
            &mut warnings,
        );
        let _ = library.refresh_missing_flags();
        let _ = library.backfill_missing_file_sizes();
        let pl_path = paths.base_dir.join("playlists.json");
        let (playlist_store, playlists_locked) = load_state_file_guarded(
            &pl_path,
            "playlists.json",
            PlaylistStore::load,
            &catalog,
            &mut warnings,
        );
        let addon_specs = default_runtime_specs();
        let addon_statuses = addon_specs
            .iter()
            .map(|spec| detect_addon_status_for_mode(&paths.addons_dir, spec, paths.portable))
            .collect();
        let (status_message, status_is_error) = if warnings.is_empty() {
            (None, false)
        } else {
            (Some(warnings.join(" | ")), true)
        };

        let detected_is_igpu = detect_primary_adapter_is_igpu(&config);
        let update_repo_draft = config.general.update_repo.clone().unwrap_or_default();
        let remote_catalog_repo_draft = config.general.catalog_repo.clone().unwrap_or_default();
        let initial_theme = match config.general.theme {
            vela_core::config::UiTheme::Dark => ThemeMode::Dark,
            vela_core::config::UiTheme::Light => ThemeMode::Light,
        };
        let mut state = Self {
            paths,
            page: NavPage::Library,
            theme: initial_theme,
            catalog,
            config,
            settings,
            library,
            playlist_store,
            selected_playlist_id: None,
            new_playlist_name: String::new(),
            selected_entry_id: None,
            active_entry_id: None,
            inspector: InspectorDraft::default(),
            search_query: String::new(),
            active_tag: None,
            favorites_only: false,
            daemon_connected: false,
            engine_error: None,
            status_message,
            status_is_error,
            addon_specs,
            addon_statuses,
            addon_rx: None,
            addon_cancel: None,
            addon_worker_active: None,
            addon_target_ids: Vec::new(),
            addon_setup_status: None,
            addon_progress_pct: 0.0,
            addon_running: false,
            config_locked,
            library_locked,
            playlists_locked,
            boost_job: BoostJob::default(),
            boost_rx: None,
            boost_cancel: None,
            boost_worker_active: None,
            boost_meta_rx: None,
            boost_video_meta: None,
            boost_free_disk_bytes: None,
            boost_detail: String::new(),
            boost_eta: ProgressEtaTracker::new(),
            boost_factor: BoostFactor::X2,
            boost_target_mode: TargetFpsMode::Fps60,
            boost_custom_fps_text: "60".to_string(),
            boost_output_res: BoostOutputResolution::Source,
            boost_sharpen: BoostSharpen::Off,
            boost_video_path: None,
            boost_warning: None,
            detected_display_size: (1920, 1080),
            detected_is_igpu,
            detected_vram_mb: None,
            cache_used_bytes: 0,
            preview_cache_bytes: 0,
            recent_logs: Vec::new(),
            ipc: IpcClient::default(),
            thumb_rx: None,
            thumb_running: false,
            thumb_cancel: None,
            thumb_worker_active: None,
            thumb_ffmpeg_missing: false,
            preview_textures: HashMap::new(),
            failed_previews: HashSet::new(),
            thumb_errors: HashMap::new(),
            meta_probed_ids: HashSet::new(),
            engine_active_backend: None,
            engine_renderer_backend: None,
            engine_adapter_name: None,
            engine_source_video_fps: None,
            engine_effective_max_fps: None,
            engine_unlimited_fps: false,
            ui_renderer_backend: String::new(),
            ui_adapter_name: String::new(),
            pending_engine_state_refresh: None,
            engine_safe_mode: false,
            last_engine_poll: None,
            last_params_ipc_sent: None,
            windows_transparency_enabled: None,
            update_repo_draft,
            update_check_rx: None,
            update_check_running: false,
            update_check_message: None,
            update_check_is_error: false,
            update_latest: None,
            update_download_running: false,
            update_download_downloaded: 0,
            update_download_total: 0,
            update_download_ready_path: None,
            update_download_rx: None,
            update_download_cancel: None,
            update_download_active: None,
            remote_catalog_manifest: None,
            remote_catalog_selected_id: None,
            remote_catalog_repo_draft,
            remote_catalog_search: String::new(),
            remote_catalog_fetching: false,
            remote_catalog_fetch_rx: None,
            remote_catalog_fetch_cancel: None,
            remote_catalog_fetch_active: None,
            remote_catalog_preview_rx: None,
            remote_catalog_preview_cancel: None,
            remote_catalog_preview_active: None,
            remote_catalog_preview_failed: HashSet::new(),
            remote_catalog_preview_textures: HashMap::new(),
            hover_preview: crate::catalog_preview::HoverPreviewState::default(),
            backdrop: crate::backdrop::BackdropState::default(),
            ui_preview: None,
            remote_catalog_install_id: None,
            remote_catalog_install_rx: None,
            remote_catalog_install_cancel: None,
            remote_catalog_install_active: None,
            remote_catalog_install_downloaded: 0,
            remote_catalog_install_total: 0,
            remote_catalog_install_stage: String::new(),
            remote_catalog_error: None,
            remote_catalog_loaded_from_cache: false,
            remote_catalog_loaded_once: false,
            upscale_target: UpscaleTarget::Off,
            upscale_model: UpscaleModel::Anime2D,
            upscale_auto_apply: true,
            upscale_running: false,
            upscale_stage: None,
            upscale_done_frames: 0,
            upscale_total_frames: 0,
            upscale_eta: ProgressEtaTracker::new(),
            upscale_last_error: None,
            upscale_rx: None,
            upscale_cancel: None,
            upscale_active: None,
            upscale_abort_handle: None,
            optimize_preset: OptimizePreset::default(),
            optimize_rx: None,
            optimize_cancel: None,
            optimize_worker_active: None,
            optimize_source_id: None,
            optimize_running: false,
            schedule_drafts: HashMap::new(),
            assign_monitor_draft: r"\\.\DISPLAY1".to_string(),
            assign_target_is_entry: false,
            assign_target_id: String::new(),
            engine_monitors: Vec::new(),
        };
        cleanup_stale_optimize_parts(&state.paths.cache_dir.join("optimized"));
        cleanup_stale_upscale_temp_dirs(&state.paths.base_dir);
        state.refresh_cache_sizes();
        state
    }

    pub fn library_index_path(&self) -> PathBuf {
        self.paths.library_dir.join("library.json")
    }

    pub fn playlists_path(&self) -> PathBuf {
        self.paths.base_dir.join("playlists.json")
    }

    pub fn boost_cache_dir(&self) -> PathBuf {
        self.paths.cache_dir.join("boost")
    }

    pub fn preview_cache_dir(&self) -> PathBuf {
        self.paths.cache_dir.join("previews")
    }

    pub fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        let text = msg.into();
        self.recent_logs.push(text.clone());
        if self.recent_logs.len() > 200 {
            let drain = self.recent_logs.len() - 200;
            self.recent_logs.drain(..drain);
        }
        self.status_message = Some(text);
        self.status_is_error = is_error;
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        let mut candidate = self.config.clone();
        candidate.general.theme = match theme {
            ThemeMode::Dark => vela_core::config::UiTheme::Dark,
            ThemeMode::Light => vela_core::config::UiTheme::Light,
        };
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            self.set_status(err.to_string(), true);
            return;
        }
        self.config = candidate;
        self.theme = theme;
    }

    pub fn effective_ui_config(&self) -> &vela_core::config::UiAppearanceConfig {
        self.ui_preview.as_ref().unwrap_or(&self.config.ui)
    }

    pub fn cycle_ui_background_mode(&mut self) {
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        // Only count a persisted custom image path so config.toml never saves an empty CustomImage.
        let has_custom = self
            .config
            .ui
            .custom_background_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        let (next, show_hint) = match self.config.ui.background_mode {
            UiBackgroundMode::Solid => (UiBackgroundMode::SyncWallpaper, false),
            UiBackgroundMode::SyncWallpaper if has_custom => (UiBackgroundMode::CustomImage, false),
            UiBackgroundMode::SyncWallpaper => (UiBackgroundMode::Solid, true),
            UiBackgroundMode::CustomImage => (UiBackgroundMode::Solid, false),
        };
        let mut candidate = self.config.clone();
        candidate.ui.background_mode = next;
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            self.set_status(err.to_string(), true);
            return;
        }
        self.config = candidate;
        self.settings.ui_background_mode = next;
        if let Some(ref mut preview) = self.ui_preview {
            preview.background_mode = next;
        }
        if show_hint {
            self.set_status(
                self.catalog.t("common.backdrop_custom_hint").to_string(),
                false,
            );
        }
    }

    pub fn apply_ui_appearance_preview(&mut self) {
        let mut preview = vela_core::config::UiAppearanceConfig {
            background_mode: self.settings.ui_background_mode,
            custom_background_path: {
                let trimmed = self.settings.ui_custom_background_path.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            },
            glass_opacity: self.settings.ui_glass_opacity,
            blur_strength: self.settings.ui_blur_strength,
            scrim_opacity: self.settings.ui_scrim_opacity,
            reduce_transparency: self.settings.ui_reduce_transparency,
        };
        preview.normalize();
        self.ui_preview = Some(preview);
    }

    pub fn discard_ui_appearance_preview(&mut self) {
        self.ui_preview = None;
        self.settings.ui_background_mode = self.config.ui.background_mode;
        self.settings.ui_custom_background_path = self
            .config
            .ui
            .custom_background_path
            .clone()
            .unwrap_or_default();
        self.settings.ui_glass_opacity = self.config.ui.glass_opacity;
        self.settings.ui_blur_strength = self.config.ui.blur_strength;
        self.settings.ui_scrim_opacity = self.config.ui.scrim_opacity;
        self.settings.ui_reduce_transparency = self.config.ui.reduce_transparency;
    }

    pub fn is_media_tool_busy(&self) -> bool {
        self.is_boost_worker_busy() || self.is_upscale_worker_busy() || self.optimize_running
    }

    pub fn toggle_entry_favorite(&mut self, id: &str) {
        if self.library_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "library.json")]);
            self.set_status(msg, true);
            return;
        }
        let Some(entry) = self.library.get_mut(id) else {
            return;
        };
        let next_fav = !entry.favorite;
        entry.favorite = next_fav;
        if self.selected_entry_id.as_deref() == Some(id) {
            self.inspector.favorite = next_fav;
        }
        if let Err(err) = self.save_library() {
            if let Some(entry) = self.library.get_mut(id) {
                entry.favorite = !next_fav;
            }
            if self.selected_entry_id.as_deref() == Some(id) {
                self.inspector.favorite = !next_fav;
            }
            self.set_status(err, true);
        }
    }

    pub fn set_language(&mut self, language: Language) {
        self.catalog = load_catalog(language);
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        let mut candidate = self.config.clone();
        candidate.general.language = language;
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            self.set_status(err.to_string(), true);
            return;
        }
        self.config = candidate;
        match map_ipc_ack(self.ipc.send(&IpcRequest::ApplyConfig)) {
            IpcAckOutcome::Ok => self.daemon_connected = true,
            IpcAckOutcome::Rejected(reason) => {
                self.daemon_connected = true;
                self.set_status(reason, true);
            }
            IpcAckOutcome::Offline(_) => self.daemon_connected = false,
        }
    }

    pub fn set_check_updates(&mut self, enabled: bool) {
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        let mut candidate = self.config.clone();
        candidate.general.check_updates = enabled;
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            self.set_status(err.to_string(), true);
            return;
        }
        self.config = candidate;
        self.set_status(self.catalog.t("settings.saved").to_string(), false);
    }

    pub fn set_auto_setup_addons(&mut self, enabled: bool) {
        if self.config_locked {
            self.settings.auto_setup_addons = self.config.storage.auto_setup_addons;
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        let mut candidate = self.config.clone();
        candidate.storage.auto_setup_addons = enabled;
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            self.settings.auto_setup_addons = self.config.storage.auto_setup_addons;
            self.set_status(err.to_string(), true);
            return;
        }
        self.config = candidate;
        self.settings.auto_setup_addons = enabled;
        self.set_status(self.catalog.t("settings.saved").to_string(), false);
    }

    pub fn all_tags(&self) -> Vec<String> {
        let mut tags = BTreeSet::new();
        for entry in &self.library.entries {
            for tag in &entry.tags {
                let t = tag.trim();
                if !t.is_empty() {
                    tags.insert(t.to_string());
                }
            }
        }
        tags.into_iter().collect()
    }

    pub fn select_entry(&mut self, id: &str) {
        if let Some(entry) = self.library.get(id) {
            let entry_dims = entry.width.zip(entry.height);
            self.selected_entry_id = Some(entry.id.clone());
            self.inspector = InspectorDraft {
                title: entry.title.clone(),
                tags_text: entry.tags.join(", "),
                favorite: entry.favorite,
                volume: entry.volume,
                fit_mode: entry.fit_mode,
                speed: entry.speed,
                brightness: entry.brightness,
                contrast: entry.contrast,
                saturation: entry.saturation,
                sharpness: entry.sharpness,
            };
            if let Some((w, h)) = entry_dims {
                self.sync_upscale_target_for_dims((w, h));
            }
        }
    }

    pub fn sync_upscale_target_for_dims(&mut self, dims: (u32, u32)) {
        if self.upscale_target == UpscaleTarget::Off {
            return;
        }
        if matches!(
            plan_scale_dimensions(dims.0, dims.1, self.upscale_target),
            Ok(Some(planned)) if planned.direction == ScaleDirection::Same
        ) {
            self.upscale_target = UpscaleTarget::Off;
        }
    }

    pub fn sync_boost_output_res_for_dims(&mut self, dims: (u32, u32)) {
        let Some(target) = self.boost_output_res.as_upscale_target() else {
            return;
        };
        if matches!(
            plan_scale_dimensions(dims.0, dims.1, target),
            Ok(Some(planned)) if planned.direction == ScaleDirection::Same
        ) {
            self.boost_output_res = BoostOutputResolution::Source;
        }
    }

    pub fn scale_direction_for_entry(&self, entry: &LibraryEntry) -> Option<ScaleDirection> {
        let (w, h) = (entry.width?, entry.height?);
        plan_scale_dimensions(w, h, self.upscale_target)
            .ok()
            .flatten()
            .map(|d| d.direction)
    }

    pub fn save_library(&mut self) -> Result<(), String> {
        if self.library_locked {
            return Err(self
                .catalog
                .t_args("error.state_file_locked", &[("file", "library.json")]));
        }
        self.library
            .save(&self.library_index_path())
            .map_err(|err| err.to_string())
    }

    pub fn save_playlists(&mut self) -> Result<(), String> {
        if self.playlists_locked {
            return Err(self
                .catalog
                .t_args("error.state_file_locked", &[("file", "playlists.json")]));
        }
        self.playlist_store
            .save(&self.playlists_path())
            .map_err(|err| err.to_string())
    }

    pub fn import_paths(&mut self, paths: &[PathBuf]) -> usize {
        let mut imported = 0usize;
        let mut newly_added = Vec::new();
        for path in paths {
            let res = if path.is_dir() {
                self.library.import_package_dir(path)
            } else {
                self.library.import_media_file(path, None)
            };
            match res {
                Ok(entry) => {
                    imported += 1;
                    newly_added.push(entry.clone());
                    let msg = self
                        .catalog
                        .t_args("library.imported", &[("title", &entry.title)]);
                    self.set_status(msg, false);
                }
                Err(err) => {
                    self.set_status(err.to_string(), true);
                }
            }
        }
        if imported > 0 {
            if let Err(err) = self.save_library() {
                self.set_status(err, true);
            }
            self.enqueue_thumbnails(newly_added);
        }
        imported
    }

    pub fn backfill_thumbnails(&mut self) {
        self.backfill_thumbnails_filtered(!self.thumb_ffmpeg_missing);
    }

    fn backfill_thumbnails_filtered(&mut self, include_videos: bool) {
        let missing: Vec<LibraryEntry> = self
            .library
            .entries
            .iter()
            .filter(|e| {
                if e.missing {
                    return false;
                }
                let allowed_kind = matches!(e.kind, PackageKind::Image)
                    || (include_videos && e.kind == PackageKind::Video);
                if !allowed_kind {
                    return false;
                }
                let missing_preview = e.preview_path.as_ref().is_none_or(|p| !p.is_file());
                let missing_dims = (e.width.is_none() || e.height.is_none())
                    && !self.meta_probed_ids.contains(&e.id);
                missing_preview || missing_dims
            })
            .cloned()
            .collect();
        self.enqueue_thumbnails(missing);
    }

    pub fn enqueue_thumbnails(&mut self, entries: Vec<LibraryEntry>) {
        if entries.is_empty() || self.thumb_running {
            return;
        }
        for entry in &entries {
            self.meta_probed_ids.insert(entry.id.clone());
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        self.thumb_rx = Some(rx);
        self.thumb_running = true;
        self.thumb_cancel = Some(Arc::clone(&cancel));
        self.thumb_worker_active = Some(Arc::clone(&active));
        spawn_thumbnail_worker(
            entries,
            self.paths.addons_dir.clone(),
            self.preview_cache_dir(),
            self.paths.portable,
            tx,
            cancel,
            active,
        );
    }

    pub fn poll_thumbnails(&mut self) {
        let Some(ref rx) = self.thumb_rx else {
            return;
        };
        let mut results = Vec::new();
        let mut closed = false;
        loop {
            match rx.try_recv() {
                Ok(res) => results.push(res),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }

        let mut dirty = false;
        let cache_dir = self.preview_cache_dir();
        for res in results {
            if res.ffmpeg_missing {
                self.thumb_ffmpeg_missing = true;
            }
            if let Some(entry) = self.library.get_mut(&res.id) {
                if let Some(path) = res.preview_path {
                    self.failed_previews.retain(|(id, _)| id != &res.id);
                    self.thumb_errors.remove(&res.id);
                    entry.preview_path = Some(path);
                    dirty = true;
                } else if res.failed {
                    self.failed_previews
                        .insert((res.id.clone(), res.source_path));
                    if let Some(err) = res.error {
                        self.thumb_errors.insert(res.id.clone(), err);
                    }
                } else if let Some(err) = res.error {
                    self.thumb_errors.insert(res.id.clone(), err);
                }
                if let Some(fps) = res.fps {
                    entry.default_fps = fps;
                    dirty = true;
                }
                if let (Some(w), Some(h)) = (res.width, res.height) {
                    if w > 0 && h > 0 && (entry.width != Some(w) || entry.height != Some(h)) {
                        entry.width = Some(w);
                        entry.height = Some(h);
                        dirty = true;
                    }
                }
                if let Some(bytes) = res.file_size_bytes {
                    if bytes > 0 && entry.file_size_bytes != Some(bytes) {
                        entry.file_size_bytes = Some(bytes);
                        dirty = true;
                    }
                }
            } else if let Some(orphan) = res.preview_path {
                // Entry was removed while the worker was generating its thumbnail; clean up.
                if orphan.parent() == Some(cache_dir.as_path()) {
                    let _ = std::fs::remove_file(&orphan);
                }
            }
        }
        if dirty {
            let _ = self.save_library();
        }
        if closed {
            self.thumb_rx = None;
            self.thumb_running = false;
            self.thumb_cancel = None;
            self.thumb_worker_active = None;
            self.backfill_thumbnails_filtered(!self.thumb_ffmpeg_missing);
        }
    }

    pub fn sync_backdrop(&mut self, ctx: &egui::Context) -> bool {
        let updated = self.backdrop.poll(ctx);
        let active_entry = self
            .active_entry_id
            .as_deref()
            .and_then(|id| self.library.get(id));
        let ui_cfg = self.ui_preview.as_ref().unwrap_or(&self.config.ui);
        self.backdrop.sync(ctx, ui_cfg, active_entry);
        updated
    }

    pub fn texture_for_entry(
        &mut self,
        ctx: &egui::Context,
        entry: &LibraryEntry,
    ) -> Option<egui::TextureId> {
        let preview_path = entry
            .preview_path
            .as_ref()
            .filter(|p| p.is_file())
            .or_else(|| {
                (entry.kind == PackageKind::Image && entry.source_path.is_file())
                    .then_some(&entry.source_path)
            })?;

        if self
            .failed_previews
            .contains(&(entry.id.clone(), preview_path.clone()))
        {
            return None;
        }
        if let Some((cached_path, handle)) = self.preview_textures.get(&entry.id) {
            if cached_path == preview_path {
                return Some(handle.id());
            }
        }

        let Some(image) = load_preview_color_image(preview_path) else {
            self.failed_previews
                .insert((entry.id.clone(), preview_path.clone()));
            return None;
        };
        let handle = ctx.load_texture(
            format!("vela_thumb_{}", entry.id),
            image,
            egui::TextureOptions::LINEAR,
        );
        let tex_id = handle.id();
        self.preview_textures
            .insert(entry.id.clone(), (preview_path.clone(), handle));
        Some(tex_id)
    }

    pub fn relink_entry(&mut self, id: &str, new_path: &Path) -> Result<(), String> {
        self.library
            .relink_entry(id, new_path)
            .map_err(|err| err.to_string())?;
        let safe_id = safe_preview_stem(id);
        let cached_preview = self.preview_cache_dir().join(format!("{safe_id}.jpg"));
        if cached_preview.parent() == Some(self.preview_cache_dir().as_path()) {
            let _ = std::fs::remove_file(&cached_preview);
        }
        self.preview_textures.remove(id);
        self.failed_previews.retain(|(k, _)| k != id);
        self.thumb_errors.remove(id);
        self.meta_probed_ids.remove(id);
        self.save_library()?;
        if let Some(entry) = self.library.get(id).cloned() {
            self.enqueue_thumbnails(vec![entry]);
        }
        let msg = self.catalog.t_args("library.relinked", &[("id", id)]);
        self.set_status(msg, false);
        Ok(())
    }

    pub fn remove_entry(&mut self, id: &str) {
        if self.library.remove(id) {
            if self.selected_entry_id.as_deref() == Some(id) {
                self.selected_entry_id = None;
            }
            if self.active_entry_id.as_deref() == Some(id) {
                self.active_entry_id = None;
            }
            if self.optimize_source_id.as_deref() == Some(id) {
                if let Some(ref cancel) = self.optimize_cancel {
                    cancel.store(true, Ordering::Release);
                }
            }
            let safe_id = safe_preview_stem(id);
            let cache_dir = self.preview_cache_dir();
            let cached_preview = cache_dir.join(format!("{safe_id}.jpg"));
            if cached_preview.parent() == Some(cache_dir.as_path()) {
                let _ = std::fs::remove_file(&cached_preview);
            }
            self.preview_textures.remove(id);
            self.failed_previews.retain(|(k, _)| k != id);
            self.thumb_errors.remove(id);
            self.meta_probed_ids.remove(id);
            if vela_core::playlist::remove_entry_references(&mut self.playlist_store, id) {
                let _ = self.save_playlists();
                self.notify_engine_playlists_saved();
            }
            if let Err(err) = self.save_library() {
                self.set_status(err, true);
            }
        }
    }

    pub fn commit_inspector(&mut self) {
        let Some(id) = self.selected_entry_id.clone() else {
            return;
        };
        if let Some(entry) = self.library.get_mut(&id) {
            let trimmed_title = self.inspector.title.trim();
            if !trimmed_title.is_empty() {
                entry.title = trimmed_title.to_string();
            }
            entry.tags = self
                .inspector
                .tags_text
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            entry.favorite = self.inspector.favorite;
            let clamp = |v: f32, lo: f32, hi: f32, def: f32| {
                let out = if v.is_finite() { v.clamp(lo, hi) } else { def };
                if out == 0.0 {
                    0.0
                } else {
                    out
                }
            };
            entry.volume = clamp(self.inspector.volume, 0.0, 1.0, 0.0);
            entry.speed = clamp(self.inspector.speed, 0.5, 2.0, 1.0);
            entry.brightness = clamp(self.inspector.brightness, -0.5, 0.5, 0.0);
            entry.contrast = clamp(self.inspector.contrast, 0.5, 1.5, 1.0);
            entry.saturation = clamp(self.inspector.saturation, 0.0, 2.0, 1.0);
            entry.sharpness = clamp(self.inspector.sharpness, 0.0, 1.0, 0.0);
            entry.fit_mode = self.inspector.fit_mode;
        }
        if let Err(err) = self.save_library() {
            self.set_status(err, true);
        }
    }

    pub fn notify_engine_active_config_changed(&mut self) {
        if !self.daemon_connected {
            return;
        }
        match map_ipc_ack(self.ipc.send(&IpcRequest::ApplyConfig)) {
            IpcAckOutcome::Ok => {
                self.pending_engine_state_refresh =
                    Some(Instant::now() + Duration::from_millis(150));
            }
            IpcAckOutcome::Rejected(reason) => self.set_status(reason, true),
            IpcAckOutcome::Offline(_) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
                self.engine_source_video_fps = None;
                self.engine_effective_max_fps = None;
                self.engine_unlimited_fps = false;
            }
        }
    }

    pub fn notify_engine_playlists_saved(&mut self) {
        if self.daemon_connected {
            match map_ipc_ack(self.ipc.send(&IpcRequest::ApplyConfig)) {
                IpcAckOutcome::Ok => {}
                IpcAckOutcome::Rejected(reason) => {
                    self.set_status(reason, true);
                    return;
                }
                IpcAckOutcome::Offline(_) => {
                    self.daemon_connected = false;
                    self.engine_active_backend = None;
                }
            }
        }
        self.set_status(self.catalog.t("playlists.saved").to_string(), false);
    }

    /// Persists only unsaved `graphics.renderer` / `graphics.gpu_preference` edits to `config.toml`
    /// atomically before reloading or activating a wallpaper so dropdown and engine never lag by one beat.
    pub fn flush_pending_graphics_config_if_dirty(&mut self) -> Result<bool, String> {
        let dirty = self.settings.renderer != self.config.graphics.renderer
            || self.settings.gpu_preference.trim() != self.config.graphics.gpu_preference;
        if !dirty {
            return Ok(false);
        }
        if self.config_locked {
            return Err(self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]));
        }
        let mut candidate = self.config.clone();
        candidate.graphics.renderer = self.settings.renderer;
        candidate.graphics.gpu_preference = self.settings.gpu_preference.clone();
        candidate.normalize();
        save_config(&self.paths.config_file, &candidate).map_err(|err| err.to_string())?;
        self.config = candidate;
        self.settings.renderer = self.config.graphics.renderer;
        self.settings.gpu_preference = self.config.graphics.gpu_preference.clone();
        Ok(true)
    }

    pub fn apply_selected_wallpaper(&mut self) {
        let Some(id) = self.selected_entry_id.clone() else {
            return;
        };
        self.commit_inspector();
        let Some(source_path) = self
            .library
            .get(&id)
            .map(|e| e.source_path.to_string_lossy().into_owned())
        else {
            return;
        };
        let graphics_flushed = match self.flush_pending_graphics_config_if_dirty() {
            Ok(flushed) => flushed,
            Err(err) => {
                self.set_status(err, true);
                return;
            }
        };

        let base_dir = self.paths.base_dir.clone();
        if let Err(reason) = self
            .ipc
            .ensure_engine_running_with_logs(ENGINE_START_TIMEOUT, Some(&base_dir))
        {
            self.daemon_connected = false;
            self.engine_active_backend = None;
            self.engine_renderer_backend = None;
            self.engine_adapter_name = None;
            self.engine_source_video_fps = None;
            self.engine_effective_max_fps = None;
            self.engine_unlimited_fps = false;
            let msg = if reason == ENGINE_EXE_MISSING_SENTINEL {
                self.catalog.t("common.engine_exe_missing").to_string()
            } else {
                self.catalog
                    .t_args("common.engine_start_failed", &[("reason", &reason)])
            };
            self.engine_error = Some(msg.clone());
            self.set_status(msg, true);
            return;
        }
        self.engine_error = None;
        if graphics_flushed {
            if let IpcAckOutcome::Rejected(reason) =
                map_ipc_ack(self.ipc.send(&IpcRequest::ApplyConfig))
            {
                self.daemon_connected = true;
                self.set_status(reason, true);
                return;
            }
        }

        let params = self.current_playback_params();
        match map_ipc_ack(self.ipc.send(&IpcRequest::SetActiveWallpaper {
            entry_id: id.clone(),
            source_path,
            params: Some(params),
        })) {
            IpcAckOutcome::Ok => {
                self.daemon_connected = true;
                self.active_entry_id = Some(id);
                self.last_params_ipc_sent = Some(Instant::now());
                self.pending_engine_state_refresh =
                    Some(Instant::now() + Duration::from_millis(350));
                self.set_status(self.catalog.t("library.applied_online").to_string(), false);
            }
            IpcAckOutcome::Rejected(reason) => {
                self.daemon_connected = true;
                self.set_status(reason, true);
            }
            IpcAckOutcome::Offline(_) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
                self.set_status(self.catalog.t("library.applied_offline").to_string(), false);
            }
        }
    }

    pub fn current_playback_params(&self) -> PlaybackParams {
        PlaybackParams {
            speed: self.inspector.speed,
            brightness: self.inspector.brightness,
            contrast: self.inspector.contrast,
            saturation: self.inspector.saturation,
            sharpness: self.inspector.sharpness,
            fit_mode: self.inspector.fit_mode,
        }
        .sanitized()
    }

    /// Sends live playback/color/CAS/fit updates to `vela-engine`, throttled during slider drags.
    pub fn send_live_playback_params(&mut self, force: bool) {
        if !self.daemon_connected {
            return;
        }
        if !force
            && self
                .last_params_ipc_sent
                .is_some_and(|t| t.elapsed() < Duration::from_millis(65))
        {
            return;
        }
        let params = self.current_playback_params();
        self.last_params_ipc_sent = Some(Instant::now());
        match map_ipc_ack(self.ipc.send(&IpcRequest::UpdatePlaybackParams(params))) {
            IpcAckOutcome::Ok => {}
            IpcAckOutcome::Rejected(reason) => {
                self.daemon_connected = true;
                let msg = self
                    .catalog
                    .t_args("library.params_ipc_failed", &[("reason", &reason)]);
                self.set_status(msg, true);
            }
            IpcAckOutcome::Offline(err) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
                let msg = self
                    .catalog
                    .t_args("library.params_ipc_failed", &[("reason", &err)]);
                self.set_status(msg, true);
            }
        }
    }

    /// Lists bundled `rife*` model folder names inside `addons_dir/rife-ncnn-vulkan`.
    pub fn installed_rife_models(&self) -> Vec<String> {
        let dir = self.paths.addons_dir.join("rife-ncnn-vulkan");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.to_ascii_lowercase().starts_with("rife")
                    && !name.to_ascii_lowercase().contains("windows")
                {
                    names.push(name);
                }
            }
        }
        names.sort();
        names
    }

    pub fn apply_engine_state_response(&mut self, res: Result<IpcResponse, String>) {
        match res {
            Ok(IpcResponse::State(engine)) => {
                self.daemon_connected = true;
                self.engine_safe_mode = engine.safe_mode;
                self.engine_error = if engine.safe_mode {
                    Some("safe_mode: wallpaper activation disabled until clean restart".to_string())
                } else {
                    None
                };
                self.engine_active_backend =
                    (!engine.active_backend.is_empty()).then_some(engine.active_backend);
                self.engine_renderer_backend =
                    (!engine.renderer_backend.is_empty()).then_some(engine.renderer_backend);
                self.engine_adapter_name =
                    (!engine.adapter_name.is_empty()).then_some(engine.adapter_name);
                self.engine_source_video_fps = engine.source_video_fps;
                self.engine_effective_max_fps = engine.effective_max_fps;
                self.engine_unlimited_fps = engine.unlimited_fps;
                if !engine.monitors.is_empty() {
                    self.engine_monitors = engine.monitors;
                }
            }
            Ok(IpcResponse::Error { code, message }) => {
                self.daemon_connected = true;
                self.engine_error = Some(format!("{code}: {message}"));
            }
            Ok(other) => {
                self.daemon_connected = true;
                self.engine_error = Some(format!("unexpected IPC response: {other:?}"));
            }
            Err(_) => {
                self.daemon_connected = false;
                self.engine_safe_mode = false;
                self.engine_active_backend = None;
                self.engine_renderer_backend = None;
                self.engine_adapter_name = None;
                self.engine_source_video_fps = None;
                self.engine_effective_max_fps = None;
                self.engine_unlimited_fps = false;
            }
        }
    }

    pub fn refresh_engine_state(&mut self, force: bool) {
        if !force {
            if let Some(last) = self.last_engine_poll {
                if last.elapsed() < Duration::from_secs(3) {
                    return;
                }
            }
        }
        self.last_engine_poll = Some(Instant::now());
        let res = self.ipc.send(&IpcRequest::GetState);
        self.apply_engine_state_response(res);
    }

    pub fn start_engine(&mut self) {
        let base_dir = self.paths.base_dir.clone();
        match self
            .ipc
            .ensure_engine_running_with_logs(ENGINE_START_TIMEOUT, Some(&base_dir))
        {
            Ok(()) => {
                self.engine_error = None;
                self.refresh_engine_state(true);
                self.set_status(self.catalog.t("common.engine_running").to_string(), false);
            }
            Err(reason) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
                self.engine_source_video_fps = None;
                self.engine_effective_max_fps = None;
                self.engine_unlimited_fps = false;
                let msg = if reason == ENGINE_EXE_MISSING_SENTINEL {
                    self.catalog.t("common.engine_exe_missing").to_string()
                } else {
                    self.catalog
                        .t_args("common.engine_start_failed", &[("reason", &reason)])
                };
                self.engine_error = Some(msg.clone());
                self.set_status(msg, true);
            }
        }
    }

    pub fn stop_engine(&mut self) {
        match map_ipc_ack(self.ipc.send(&IpcRequest::Shutdown)) {
            IpcAckOutcome::Ok => {
                self.daemon_connected = false;
                self.engine_safe_mode = false;
                self.engine_active_backend = None;
                self.engine_source_video_fps = None;
                self.engine_effective_max_fps = None;
                self.engine_unlimited_fps = false;
                self.engine_error = None;
                self.set_status(self.catalog.t("common.engine_offline").to_string(), false);
            }
            IpcAckOutcome::Rejected(reason) => {
                self.daemon_connected = true;
                let msg = self
                    .catalog
                    .t_args("common.engine_stop_failed", &[("reason", &reason)]);
                self.engine_error = Some(msg.clone());
                self.set_status(msg, true);
            }
            IpcAckOutcome::Offline(err) => {
                let msg = self
                    .catalog
                    .t_args("common.engine_stop_failed", &[("reason", &err)]);
                self.engine_error = Some(msg.clone());
                self.set_status(msg, true);
            }
        }
    }

    pub fn export_selected_package(&mut self, dest_dir: &Path) -> Result<PathBuf, String> {
        let id = self
            .selected_entry_id
            .clone()
            .ok_or_else(|| self.catalog.t("library.no_selection").to_string())?;
        let entry = self
            .library
            .get(&id)
            .cloned()
            .ok_or_else(|| self.catalog.t("library.selection_missing").to_string())?;
        let out = export_package_dir(&entry, dest_dir).map_err(|err| err.to_string())?;
        let msg = self
            .catalog
            .t_args("library.exported", &[("path", &out.display().to_string())]);
        self.set_status(msg, false);
        Ok(out)
    }

    pub fn refresh_windows_transparency(&mut self) {
        self.windows_transparency_enabled = query_windows_transparency_enabled();
    }

    pub fn save_settings(&mut self) {
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        if let Err((action, err)) = self.settings.validate_hotkeys() {
            let msg = format!(
                "{}: {action} ({err})",
                self.catalog.t("settings.hotkeys.invalid")
            );
            self.set_status(msg, true);
            return;
        }
        self.refresh_windows_transparency();
        let mut candidate = self.config.clone();
        self.settings.apply_to_config(&mut candidate);
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            self.set_status(err.to_string(), true);
            return;
        }
        let blacklist_draft = std::mem::take(&mut self.settings.blacklist_draft);
        self.config = candidate;
        self.ui_preview = None;
        self.settings = SettingsForm::from_config(&self.config);
        self.settings.blacklist_draft = blacklist_draft;
        match map_ipc_ack(self.ipc.send(&IpcRequest::ApplyConfig)) {
            IpcAckOutcome::Ok => {
                self.daemon_connected = true;
                self.pending_engine_state_refresh =
                    Some(Instant::now() + Duration::from_millis(350));
                self.set_status(self.catalog.t("settings.saved_applied").to_string(), false);
            }
            IpcAckOutcome::Rejected(reason) => {
                self.daemon_connected = true;
                self.set_status(reason, true);
            }
            IpcAckOutcome::Offline(_) => {
                self.daemon_connected = false;
                self.set_status(self.catalog.t("settings.saved_offline").to_string(), false);
            }
        }
    }

    pub fn refresh_cache_sizes(&mut self) {
        self.cache_used_bytes = dir_size_bytes(&self.boost_cache_dir());
        self.preview_cache_bytes = dir_size_bytes(&self.preview_cache_dir());
    }

    pub fn clear_cache_dir(&mut self, target: &Path) {
        if target == self.boost_cache_dir() && self.is_boost_worker_busy() {
            self.set_status(self.catalog.t("addons.worker_busy").to_string(), false);
            return;
        }
        match clear_dir_contents(target) {
            Ok((count, freed)) => {
                let mb = freed / (1024 * 1024);
                let msg = self.catalog.t_args(
                    "addons.cache_cleared",
                    &[("count", &count.to_string()), ("mb", &mb.to_string())],
                );
                self.refresh_cache_sizes();
                self.set_status(msg, false);
            }
            Err(err) => self.set_status(err.to_string(), true),
        }
    }

    pub fn refresh_addon_statuses(&mut self) {
        let was_missing_ffmpeg = !self.is_ffmpeg_installed();
        self.addon_statuses = self
            .addon_specs
            .iter()
            .map(|spec| {
                detect_addon_status_for_mode(&self.paths.addons_dir, spec, self.paths.portable)
            })
            .collect();
        if was_missing_ffmpeg && self.is_ffmpeg_installed() {
            self.retry_video_thumbnails_after_ffmpeg_install();
        }
    }

    pub fn is_ffmpeg_ready(&self) -> bool {
        self.is_ffmpeg_installed()
    }

    fn resolve_ffmpeg_exe_path(&self) -> Option<PathBuf> {
        let status = self.addon_statuses.first()?;
        let base = match status {
            AddonStatus::InstalledLocal { path, .. } | AddonStatus::InstalledSystem { path } => {
                path
            }
            _ => return None,
        };
        if base.is_file() {
            return Some(base.clone());
        }
        let candidate = base.join("bin").join("ffmpeg.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
        let flat = base.join("ffmpeg.exe");
        flat.is_file().then_some(flat)
    }

    pub fn start_optimize_copy(&mut self) {
        let worker_busy = self
            .optimize_worker_active
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Acquire));
        if self.optimize_running || worker_busy {
            return;
        }
        let Some(ffmpeg_exe) = self.resolve_ffmpeg_exe_path() else {
            self.set_status(
                self.catalog
                    .t("library.optimize_requires_ffmpeg")
                    .to_string(),
                true,
            );
            return;
        };
        let Some(entry) = self
            .selected_entry_id
            .as_deref()
            .and_then(|id| self.library.get(id))
            .filter(|e| e.kind == PackageKind::Video)
            .cloned()
        else {
            return;
        };
        let preset = self.optimize_preset;
        let out_dir = self.paths.cache_dir.join("optimized");
        if let Err(err) = std::fs::create_dir_all(&out_dir) {
            self.set_status(err.to_string(), true);
            return;
        }
        let final_out = build_optimize_output_path(&entry.source_path, &out_dir, preset);
        if let (Ok(src_canon), Ok(out_canon)) = (
            std::fs::canonicalize(&entry.source_path),
            std::fs::canonicalize(&final_out),
        ) {
            if src_canon == out_canon {
                self.set_status(
                    self.catalog.t("library.optimize_same_file").to_string(),
                    true,
                );
                return;
            }
        }
        let part_out = final_out.with_extension("part.mp4");
        let args = match build_optimize_video_args(
            &entry.source_path,
            &part_out,
            preset,
            self.detected_display_size,
        ) {
            Ok(a) => a,
            Err(err) => {
                self.set_status(err, true);
                return;
            }
        };
        let title = format!("{} ({})", entry.title, preset.tag());
        let target_fps = preset.target_fps();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let worker_cancel = Arc::clone(&cancel);
        let worker_active = Arc::clone(&active);
        let (tx, rx) = mpsc::channel();
        self.optimize_rx = Some(rx);
        self.optimize_cancel = Some(cancel);
        self.optimize_worker_active = Some(active);
        self.optimize_source_id = Some(entry.id);
        self.optimize_running = true;
        thread::spawn(move || {
            let res =
                run_optimize_ffmpeg(&ffmpeg_exe, &args, &part_out, &final_out, &worker_cancel)
                    .map(|()| (title, final_out, target_fps));
            worker_active.store(false, Ordering::Release);
            let _ = tx.send(res);
        });
    }

    fn clear_optimize_state(&mut self) {
        self.optimize_rx = None;
        self.optimize_cancel = None;
        self.optimize_worker_active = None;
        self.optimize_source_id = None;
        self.optimize_running = false;
    }

    pub fn poll_optimize_progress(&mut self) {
        let Some(ref rx) = self.optimize_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((title, out_path, target_fps))) => {
                let source_removed = self
                    .optimize_source_id
                    .as_deref()
                    .is_some_and(|src_id| self.library.get(src_id).is_none());
                self.clear_optimize_state();
                if source_removed {
                    let managed_dir = self.paths.cache_dir.join("optimized");
                    if out_path.parent() == Some(managed_dir.as_path()) {
                        let _ = std::fs::remove_file(&out_path);
                    }
                    return;
                }
                match self.library.import_media_file(&out_path, None) {
                    Ok(imported) => {
                        if let Some(slot) = self.library.get_mut(&imported.id) {
                            slot.title = title.clone();
                            slot.default_fps = target_fps;
                        }
                        let _ = self.save_library();
                        self.backfill_thumbnails();
                        let msg = self
                            .catalog
                            .t_args("library.optimize_done", &[("title", &title)]);
                        self.set_status(msg, false);
                    }
                    Err(err) => {
                        let msg = self
                            .catalog
                            .t_args("library.optimize_failed", &[("reason", &err.to_string())]);
                        self.set_status(msg, true);
                    }
                }
            }
            Ok(Err(reason)) => {
                let source_removed = self
                    .optimize_source_id
                    .as_deref()
                    .is_some_and(|src_id| self.library.get(src_id).is_none());
                self.clear_optimize_state();
                if source_removed && reason == "cancelled" {
                    return;
                }
                let msg = self
                    .catalog
                    .t_args("library.optimize_failed", &[("reason", &reason)]);
                self.set_status(msg, true);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.clear_optimize_state();
                let msg = self
                    .catalog
                    .t_args("library.optimize_failed", &[("reason", "worker exited")]);
                self.set_status(msg, true);
            }
        }
    }

    fn is_ffmpeg_installed(&self) -> bool {
        self.addon_statuses.first().is_some_and(|s| {
            matches!(
                s,
                AddonStatus::InstalledLocal { .. } | AddonStatus::InstalledSystem { .. }
            )
        })
    }

    fn retry_video_thumbnails_after_ffmpeg_install(&mut self) {
        self.thumb_ffmpeg_missing = false;
        let video_ids: HashSet<String> = self
            .library
            .entries
            .iter()
            .filter(|e| e.kind == PackageKind::Video)
            .map(|e| e.id.clone())
            .collect();
        self.failed_previews
            .retain(|(id, _)| !video_ids.contains(id));
        for id in &video_ids {
            self.thumb_errors.remove(id);
            self.meta_probed_ids.remove(id);
        }
        self.backfill_thumbnails();
    }

    /// Signals background addon/boost workers to cancel and waits briefly so child processes exit cleanly.
    pub fn shutdown_background_workers(&mut self) {
        self.signal_all_background_cancels();
        self.hover_preview.stop_and_clear();
        self.backdrop.clear();
        self.update_check_rx = None;
        self.update_check_running = false;
        self.boost_meta_rx = None;
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline && self.has_active_background_workers() {
            self.poll_thumbnails();
            self.poll_optimize_progress();
            self.poll_remote_catalog();
            self.poll_upscale_progress();
            self.poll_update_download();
            thread::sleep(Duration::from_millis(25));
        }
        self.clear_upscale_worker_state();
        self.boost_eta.reset();
        self.remote_catalog_fetch_rx = None;
        self.remote_catalog_fetching = false;
        self.remote_catalog_preview_rx = None;
        self.remote_catalog_install_rx = None;
        self.remote_catalog_install_id = None;
        self.update_download_rx = None;
        self.update_download_running = false;
        cleanup_catalog_part_files(&self.catalog_paths());
        cleanup_stale_upscale_temp_dirs(&self.paths.base_dir);
    }

    fn signal_all_background_cancels(&self) {
        if let Some(ref cancel) = self.boost_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.addon_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.optimize_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.upscale_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref abort) = self.upscale_abort_handle {
            abort.abort();
        }
        if let Some(ref cancel) = self.thumb_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.remote_catalog_fetch_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.remote_catalog_preview_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.remote_catalog_install_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref cancel) = self.update_download_cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    fn has_active_background_workers(&self) -> bool {
        let active =
            |opt: &Option<Arc<AtomicBool>>| opt.as_ref().is_some_and(|f| f.load(Ordering::Acquire));
        active(&self.boost_worker_active)
            || active(&self.addon_worker_active)
            || active(&self.optimize_worker_active)
            || active(&self.thumb_worker_active)
            || active(&self.upscale_active)
            || active(&self.update_download_active)
            || self.is_remote_catalog_fetch_busy()
            || self.is_remote_catalog_preview_busy()
            || self.is_remote_catalog_install_busy()
            || self.hover_preview.is_busy()
    }

    pub fn is_realesrgan_ready(&self) -> bool {
        let status_ok =
            self.addon_specs
                .iter()
                .zip(self.addon_statuses.iter())
                .any(|(spec, status)| {
                    spec.kind == AddonKind::RealEsrgan
                        && matches!(
                            status,
                            AddonStatus::InstalledLocal { .. }
                                | AddonStatus::InstalledSystem { .. }
                        )
                });
        status_ok
            && resolve_realesrgan_exe_for_mode(&self.paths.addons_dir, self.paths.portable)
                .is_some()
    }

    pub fn is_ffmpeg_tools_ready(&self) -> bool {
        self.is_ffmpeg_ready()
            && resolve_ffmpeg_exe_for_mode(&self.paths.addons_dir, self.paths.portable).is_some()
            && resolve_ffprobe_exe_for_mode(&self.paths.addons_dir, self.paths.portable).is_some()
    }

    pub fn is_upscale_tools_ready(&self) -> bool {
        self.is_ffmpeg_tools_ready() && self.is_realesrgan_ready()
    }

    pub fn is_upscale_worker_busy(&self) -> bool {
        self.upscale_running
            || self.upscale_rx.is_some()
            || self
                .upscale_active
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire))
    }

    fn resolve_tools_for_scale(&mut self, is_downscale: bool) -> Option<UpscaleTools> {
        let (Some(ffmpeg_exe), Some(ffprobe_exe)) = (
            resolve_ffmpeg_exe_for_mode(&self.paths.addons_dir, self.paths.portable),
            resolve_ffprobe_exe_for_mode(&self.paths.addons_dir, self.paths.portable),
        ) else {
            let key = if is_downscale {
                "upscale.requires_ffmpeg"
            } else {
                "upscale.requires_tools"
            };
            self.set_status(self.catalog.t(key).to_string(), true);
            return None;
        };
        let realesrgan_exe = if is_downscale {
            None
        } else {
            let Some(exe) =
                resolve_realesrgan_exe_for_mode(&self.paths.addons_dir, self.paths.portable)
            else {
                self.set_status(self.catalog.t("upscale.requires_tools").to_string(), true);
                return None;
            };
            Some(exe)
        };
        Some(UpscaleTools {
            ffmpeg_exe,
            ffprobe_exe,
            realesrgan_exe,
        })
    }

    pub fn start_video_upscale(&mut self) {
        if self.is_upscale_worker_busy() {
            self.set_status(self.catalog.t("upscale.worker_busy").to_string(), false);
            return;
        }
        if self.library_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "library.json")]);
            self.set_status(msg, true);
            return;
        }
        if self.upscale_target == UpscaleTarget::Off {
            return;
        }
        let Some(entry) = self
            .selected_entry_id
            .as_deref()
            .and_then(|id| self.library.get(id))
            .filter(|e| e.kind == PackageKind::Video && !e.missing)
            .cloned()
        else {
            return;
        };
        let direction = self.scale_direction_for_entry(&entry);
        if direction == Some(ScaleDirection::Same) {
            self.set_status(
                self.catalog.t("upscale.same_resolution_hint").to_string(),
                false,
            );
            return;
        }
        let is_downscale = direction == Some(ScaleDirection::Downscale);
        let Some(tools) = self.resolve_tools_for_scale(is_downscale) else {
            return;
        };
        let (stage, phase) = if is_downscale {
            (UpscaleProgress::Downscaling, "downscaling")
        } else {
            (UpscaleProgress::Extracting, "extracting")
        };
        self.spawn_upscale_worker(entry.source_path, tools, stage, phase);
    }

    fn spawn_upscale_worker(
        &mut self,
        source_path: PathBuf,
        tools: UpscaleTools,
        initial_stage: UpscaleProgress,
        initial_phase: &'static str,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        let abort_handle = ChildAbortHandle::default();
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        let req = UpscaleRequest {
            base_dir: self.paths.base_dir.clone(),
            source_path,
            target: self.upscale_target,
            style: self.upscale_model,
            tools,
            username_hint: std::env::var("USERNAME").ok(),
        };
        self.upscale_cancel = Some(Arc::clone(&cancel));
        self.upscale_abort_handle = Some(abort_handle.clone());
        self.upscale_active = Some(Arc::clone(&active));
        self.upscale_rx = Some(rx);
        self.upscale_running = true;
        self.upscale_stage = Some(initial_stage);
        self.upscale_done_frames = 0;
        self.upscale_total_frames = 0;
        self.upscale_eta.reset();
        self.upscale_eta
            .update_at(initial_phase, 0, None, Instant::now());
        self.upscale_last_error = None;
        thread::spawn(move || {
            let _guard = ActiveFlagGuard(active);
            let tx_ev = tx.clone();
            let res = execute_upscale_pipeline(req, cancel, abort_handle, move |ev| {
                let _ = tx_ev.send(ev);
            });
            if let Err(err_ev) = res {
                let _ = tx.send(err_ev);
            }
        });
    }

    pub fn cancel_video_upscale(&mut self) {
        if let Some(ref cancel) = self.upscale_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref abort) = self.upscale_abort_handle {
            abort.abort();
        }
        self.upscale_running = false;
        self.upscale_stage = None;
        self.upscale_rx = None;
        self.upscale_cancel = None;
        self.upscale_abort_handle = None;
        self.upscale_done_frames = 0;
        self.upscale_total_frames = 0;
        self.upscale_eta.reset();
        self.set_status(self.catalog.t("upscale.cancelled").to_string(), false);
    }

    fn finish_upscale_completed(&mut self, out_path: &Path) {
        match self.library.import_media_file(out_path, None) {
            Ok(entry) => {
                let title = entry.title.clone();
                let entry_id = entry.id.clone();
                let _ = self.save_library();
                self.backfill_thumbnails();
                self.upscale_last_error = None;
                let msg = self
                    .catalog
                    .t_args("upscale.completed", &[("title", &title)]);
                self.set_status(msg, false);
                if self.upscale_auto_apply {
                    self.select_entry(&entry_id);
                    self.apply_selected_wallpaper();
                }
            }
            Err(err) => {
                let reason = err.to_string();
                self.upscale_last_error = Some(reason.clone());
                let msg = self
                    .catalog
                    .t_args("upscale.failed", &[("reason", &reason)]);
                self.set_status(msg, true);
            }
        }
    }

    fn clear_upscale_worker_state(&mut self) {
        self.upscale_rx = None;
        self.upscale_cancel = None;
        self.upscale_abort_handle = None;
        self.upscale_running = false;
        self.upscale_stage = None;
        self.upscale_done_frames = 0;
        self.upscale_total_frames = 0;
        self.upscale_eta.reset();
    }

    fn apply_upscale_event(&mut self, ev: UpscaleEvent) -> bool {
        match ev {
            UpscaleEvent::Progress(UpscaleProgress::Extracting) => {
                self.upscale_stage = Some(UpscaleProgress::Extracting);
                self.upscale_done_frames = 0;
                self.upscale_total_frames = 0;
                self.upscale_eta
                    .update_at("extracting", 0, None, Instant::now());
                false
            }
            UpscaleEvent::Progress(UpscaleProgress::Upscaling {
                done_frames,
                total_frames,
            }) => {
                self.upscale_done_frames = done_frames;
                self.upscale_total_frames = total_frames;
                self.upscale_eta.update_at(
                    "upscaling",
                    done_frames,
                    Some(total_frames),
                    Instant::now(),
                );
                self.upscale_stage = Some(UpscaleProgress::Upscaling {
                    done_frames,
                    total_frames,
                });
                false
            }
            UpscaleEvent::Progress(UpscaleProgress::Downscaling) => {
                self.upscale_stage = Some(UpscaleProgress::Downscaling);
                self.upscale_eta
                    .update_at("downscaling", 0, None, Instant::now());
                false
            }
            UpscaleEvent::Progress(UpscaleProgress::Encoding) => {
                self.upscale_stage = Some(UpscaleProgress::Encoding);
                self.upscale_eta
                    .update_at("encoding", 0, None, Instant::now());
                false
            }
            UpscaleEvent::Progress(UpscaleProgress::Completed(out_path)) => {
                self.clear_upscale_worker_state();
                self.finish_upscale_completed(&out_path);
                true
            }
            UpscaleEvent::Cancelled => {
                self.clear_upscale_worker_state();
                self.set_status(self.catalog.t("upscale.cancelled").to_string(), false);
                true
            }
            UpscaleEvent::Failed(reason) => {
                self.clear_upscale_worker_state();
                self.upscale_last_error = Some(reason.clone());
                let msg = self
                    .catalog
                    .t_args("upscale.failed", &[("reason", &reason)]);
                self.set_status(msg, true);
                true
            }
        }
    }

    pub fn poll_upscale_progress(&mut self) {
        let Some(ref rx) = self.upscale_rx else {
            return;
        };
        let mut events = Vec::new();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => events.push(ev),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let mut finished = false;
        for ev in events {
            finished |= self.apply_upscale_event(ev);
        }
        if disconnected && !finished {
            self.clear_upscale_worker_state();
            let reason = self.catalog.t("addons.worker_disconnected").to_string();
            self.upscale_last_error = Some(reason.clone());
            self.set_status(reason, true);
        }
    }

    pub fn catalog_paths(&self) -> CatalogPaths {
        CatalogPaths::from_base_dir(&self.paths.base_dir)
    }

    pub fn configured_catalog_repo(&self) -> Option<String> {
        self.config
            .general
            .catalog_repo
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| validate_catalog_repo(s).ok())
    }

    pub fn save_catalog_repo(&mut self) -> Result<(), String> {
        let trimmed = self.remote_catalog_repo_draft.trim();
        let normalized = if trimmed.is_empty() {
            Some(String::new())
        } else {
            match validate_catalog_repo(trimmed) {
                Ok(slug) => Some(slug),
                Err(_) => {
                    let msg = self.catalog.t("catalog.repo_invalid").to_string();
                    self.set_status(msg.clone(), true);
                    return Err(msg);
                }
            }
        };
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg.clone(), true);
            return Err(msg);
        }
        let mut candidate = self.config.clone();
        candidate.general.catalog_repo = normalized.clone();
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            let msg = err.to_string();
            self.set_status(msg.clone(), true);
            return Err(msg);
        }
        self.config = candidate;
        self.remote_catalog_repo_draft = normalized.unwrap_or_default();
        self.remote_catalog_loaded_once = false;
        self.set_status(self.catalog.t("settings.saved").to_string(), false);
        Ok(())
    }

    pub fn is_remote_catalog_fetch_busy(&self) -> bool {
        self.remote_catalog_fetching
            || self
                .remote_catalog_fetch_active
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire))
    }

    pub fn is_remote_catalog_preview_busy(&self) -> bool {
        self.remote_catalog_preview_active
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Acquire))
    }

    pub fn is_remote_catalog_install_busy(&self) -> bool {
        self.remote_catalog_install_id.is_some()
            || self
                .remote_catalog_install_active
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire))
    }

    pub fn open_catalog_page(&mut self) {
        if self.remote_catalog_manifest.is_none() {
            if let Ok(Some(cached)) = load_catalog_cache(&self.catalog_paths().cache_file) {
                self.remote_catalog_manifest = Some(cached);
                self.remote_catalog_loaded_from_cache = true;
                self.start_catalog_previews();
            }
        }
        if !self.remote_catalog_loaded_once && self.configured_catalog_repo().is_some() {
            self.remote_catalog_loaded_once = true;
            self.refresh_remote_catalog();
        }
    }

    pub fn refresh_remote_catalog(&mut self) {
        if self.is_remote_catalog_fetch_busy() {
            return;
        }
        let Some(repo) = self.configured_catalog_repo() else {
            self.remote_catalog_error =
                Some(self.catalog.t("catalog.unconfigured_hint").to_string());
            return;
        };
        let cache_file = self.catalog_paths().cache_file;
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        self.remote_catalog_fetching = true;
        self.remote_catalog_error = None;
        self.remote_catalog_preview_failed.clear();
        self.hover_preview.clear_failed();
        self.hover_preview.stop_and_clear();
        self.remote_catalog_fetch_rx = Some(rx);
        self.remote_catalog_fetch_cancel = Some(Arc::clone(&cancel));
        self.remote_catalog_fetch_active = Some(Arc::clone(&active));
        thread::spawn(move || {
            let res = fetch_catalog_manifest_live(&repo, &cache_file)
                .map(|m| (m, false))
                .or_else(|live_err| match load_catalog_cache(&cache_file) {
                    Ok(Some(cached)) => Ok((cached, true)),
                    _ => Err(live_err.to_string()),
                });
            active.store(false, Ordering::Release);
            let _ = tx.send(res);
        });
    }

    pub fn start_catalog_previews(&mut self) {
        if self.is_remote_catalog_preview_busy() {
            return;
        }
        let Some(ref manifest) = self.remote_catalog_manifest else {
            return;
        };
        let paths = self.catalog_paths();
        let pending: Vec<CatalogItem> = manifest
            .items
            .iter()
            .filter(|item| {
                !self.remote_catalog_preview_failed.contains(&item.id)
                    && !paths.preview_path_for(item).is_file()
            })
            .cloned()
            .collect();
        if pending.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        self.remote_catalog_preview_rx = Some(rx);
        self.remote_catalog_preview_cancel = Some(Arc::clone(&cancel));
        self.remote_catalog_preview_active = Some(Arc::clone(&active));
        thread::spawn(move || {
            for item in pending {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                let res = download_catalog_preview_with_validator(
                    &item,
                    &paths,
                    &cancel,
                    validate_staged_preview_image,
                )
                .map_err(|e| e.to_string());
                if tx.send((item.id, res)).is_err() {
                    break;
                }
            }
            active.store(false, Ordering::Release);
        });
    }

    pub fn catalog_item_action_state(&self, item: &CatalogItem) -> CatalogActionState {
        if self.remote_catalog_install_id.as_deref() == Some(item.id.as_str()) {
            return CatalogActionState::Downloading {
                downloaded: self.remote_catalog_install_downloaded,
                total: self.remote_catalog_install_total.max(item.size_bytes),
                stage: self.remote_catalog_install_stage.clone(),
            };
        }
        if let Some(entry) = self.library.find_by_catalog_id(&item.id) {
            if !entry.missing && entry.source_path.is_file() {
                return CatalogActionState::Apply {
                    entry_id: entry.id.clone(),
                };
            }
        }
        CatalogActionState::Install
    }

    pub fn filtered_catalog_items(&self) -> Vec<CatalogItem> {
        let Some(ref manifest) = self.remote_catalog_manifest else {
            return Vec::new();
        };
        let q = self.remote_catalog_search.trim().to_lowercase();
        manifest
            .items
            .iter()
            .filter(|item| {
                if q.is_empty() {
                    return true;
                }
                item.id.to_lowercase().contains(&q)
                    || item.title_en.to_lowercase().contains(&q)
                    || item.title_vi.to_lowercase().contains(&q)
                    || item.tags.iter().any(|t| t.to_lowercase().contains(&q))
            })
            .cloned()
            .collect()
    }

    pub fn selected_catalog_item(&self) -> Option<CatalogItem> {
        let id = self.remote_catalog_selected_id.as_deref()?;
        self.remote_catalog_manifest
            .as_ref()?
            .items
            .iter()
            .find(|i| i.id == id)
            .cloned()
    }

    pub fn start_catalog_install(&mut self, item: CatalogItem) {
        if self.is_remote_catalog_install_busy() {
            self.set_status(self.catalog.t("catalog.worker_busy").to_string(), true);
            return;
        }
        let paths = self.catalog_paths();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        let item_id = item.id.clone();
        self.remote_catalog_install_id = Some(item_id.clone());
        self.remote_catalog_install_downloaded = 0;
        self.remote_catalog_install_total = item.size_bytes;
        self.remote_catalog_install_stage = "download".to_string();
        self.remote_catalog_install_rx = Some(rx);
        self.remote_catalog_install_cancel = Some(Arc::clone(&cancel));
        self.remote_catalog_install_active = Some(Arc::clone(&active));
        thread::spawn(move || {
            let preview = paths.preview_path_for(&item);
            let preview_opt = preview.is_file().then_some(preview);
            let res = download_and_verify_catalog_video_with_progress(
                &item,
                &paths,
                &cancel,
                |stage, downloaded, total| {
                    let _ = tx.send(CatalogInstallEvent::Progress {
                        id: item.id.clone(),
                        stage: stage.to_string(),
                        downloaded,
                        total,
                    });
                },
            );
            active.store(false, Ordering::Release);
            let event = match res {
                Ok(video_path) => CatalogInstallEvent::Completed {
                    item: Box::new(item),
                    video_path,
                    preview_path: preview_opt,
                },
                Err(_) if cancel.load(Ordering::Acquire) => CatalogInstallEvent::Cancelled,
                Err(err) => CatalogInstallEvent::Failed {
                    reason: err.to_string(),
                },
            };
            let _ = tx.send(event);
        });
    }

    pub fn cancel_catalog_install(&mut self) {
        if let Some(ref cancel) = self.remote_catalog_install_cancel {
            cancel.store(true, Ordering::Release);
        }
        cleanup_catalog_part_files(&self.catalog_paths());
        self.remote_catalog_install_id = None;
        self.remote_catalog_install_rx = None;
        self.remote_catalog_install_downloaded = 0;
        self.remote_catalog_install_total = 0;
        self.remote_catalog_install_stage.clear();
        self.set_status(self.catalog.t("catalog.cancelled").to_string(), false);
    }

    pub fn apply_catalog_item(&mut self, catalog_id: &str) {
        let Some(entry_id) = self
            .library
            .find_by_catalog_id(catalog_id)
            .filter(|e| !e.missing && e.source_path.is_file())
            .map(|e| e.id.clone())
        else {
            return;
        };
        self.select_entry(&entry_id);
        self.apply_selected_wallpaper();
    }

    pub fn texture_for_catalog_item(
        &mut self,
        ctx: &egui::Context,
        item: &CatalogItem,
    ) -> Option<egui::TextureId> {
        let path = self.catalog_paths().preview_path_for(item);
        if !path.is_file() || self.remote_catalog_preview_failed.contains(&item.id) {
            return None;
        }
        if let Some((cached_path, handle)) = self.remote_catalog_preview_textures.get(&item.id) {
            if *cached_path == path {
                return Some(handle.id());
            }
        }
        let img = load_preview_color_image(&path)?;
        let handle = ctx.load_texture(
            format!("catalog_preview_{}", item.id),
            img,
            egui::TextureOptions::LINEAR,
        );
        let tex_id = handle.id();
        self.remote_catalog_preview_textures
            .insert(item.id.clone(), (path, handle));
        Some(tex_id)
    }

    pub fn sync_hover_preview(&mut self, ctx: &egui::Context) -> Option<Duration> {
        let paths = self.catalog_paths();
        let items = self
            .remote_catalog_manifest
            .as_ref()
            .map(|m| m.items.as_slice())
            .unwrap_or(&[]);
        self.hover_preview.sync_and_advance(ctx, &paths, items)
    }

    pub fn poll_remote_catalog(&mut self) {
        self.poll_remote_catalog_fetch();
        self.poll_remote_catalog_previews();
        self.poll_remote_catalog_install();
    }

    fn poll_remote_catalog_fetch(&mut self) {
        let Some(ref rx) = self.remote_catalog_fetch_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((manifest, from_cache))) => {
                self.remote_catalog_fetch_rx = None;
                self.remote_catalog_fetching = false;
                self.remote_catalog_manifest = Some(manifest);
                self.remote_catalog_loaded_from_cache = from_cache;
                self.remote_catalog_error = None;
                self.start_catalog_previews();
            }
            Ok(Err(reason)) => {
                self.remote_catalog_fetch_rx = None;
                self.remote_catalog_fetching = false;
                let msg = self
                    .catalog
                    .t_args("catalog.fetch_failed", &[("reason", &reason)]);
                self.remote_catalog_error = Some(msg.clone());
                self.set_status(msg, true);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.remote_catalog_fetch_rx = None;
                self.remote_catalog_fetching = false;
                self.remote_catalog_error =
                    Some(self.catalog.t("addons.worker_disconnected").to_string());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn poll_remote_catalog_previews(&mut self) {
        let Some(ref rx) = self.remote_catalog_preview_rx else {
            return;
        };
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok((id, Ok(_))) => {
                    self.remote_catalog_preview_failed.remove(&id);
                    self.remote_catalog_preview_textures.remove(&id);
                }
                Ok((id, Err(err))) => {
                    tracing::warn!(catalog_id = %id, error = %err, "catalog preview download failed");
                    self.remote_catalog_preview_failed.insert(id);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if disconnected {
            self.remote_catalog_preview_rx = None;
        }
    }

    fn handle_catalog_install_event(&mut self, ev: CatalogInstallEvent) -> bool {
        match ev {
            CatalogInstallEvent::Progress {
                id,
                stage,
                downloaded,
                total,
            } => {
                self.remote_catalog_install_id = Some(id);
                self.remote_catalog_install_stage = stage;
                self.remote_catalog_install_downloaded = downloaded;
                self.remote_catalog_install_total = total;
                false
            }
            CatalogInstallEvent::Completed {
                item,
                video_path,
                preview_path,
            } => {
                let title = item
                    .localized_title(self.config.general.language)
                    .to_string();
                let dims = parse_resolution(&item.resolution);
                match self.library.upsert_catalog_media_entry(CatalogMediaImport {
                    catalog_id: item.id,
                    title: title.clone(),
                    source_path: video_path,
                    preview_path,
                    fps: item.fps,
                    dimensions: dims,
                    tags: item.tags,
                }) {
                    Ok(_) => {
                        let _ = self.save_library();
                        let msg = self
                            .catalog
                            .t_args("catalog.installed", &[("title", &title)]);
                        self.set_status(msg, false);
                    }
                    Err(err) => {
                        let msg = self
                            .catalog
                            .t_args("catalog.install_failed", &[("reason", &err.to_string())]);
                        self.set_status(msg, true);
                    }
                }
                true
            }
            CatalogInstallEvent::Cancelled => {
                self.set_status(self.catalog.t("catalog.cancelled").to_string(), false);
                true
            }
            CatalogInstallEvent::Failed { reason } => {
                let msg = self
                    .catalog
                    .t_args("catalog.install_failed", &[("reason", &reason)]);
                self.set_status(msg, true);
                true
            }
        }
    }

    fn poll_remote_catalog_install(&mut self) {
        let Some(ref rx) = self.remote_catalog_install_rx else {
            return;
        };
        let mut events = Vec::new();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => events.push(ev),
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        let mut finished = false;
        for ev in events {
            finished |= self.handle_catalog_install_event(ev);
        }
        if disconnected && !finished {
            let msg = self.catalog.t("addons.worker_disconnected").to_string();
            self.set_status(msg, true);
            finished = true;
        }
        if finished {
            self.remote_catalog_install_rx = None;
            self.remote_catalog_install_id = None;
            self.remote_catalog_install_cancel = None;
            self.remote_catalog_install_downloaded = 0;
            self.remote_catalog_install_total = 0;
            self.remote_catalog_install_stage.clear();
        }
    }

    pub fn addons_ready_for_boost_plan(
        &self,
        fps_enabled: bool,
        scale_dir: Option<ScaleDirection>,
    ) -> bool {
        let is_installed = |idx: usize| {
            self.addon_statuses.get(idx).is_some_and(|s| {
                matches!(
                    s,
                    AddonStatus::InstalledLocal { .. } | AddonStatus::InstalledSystem { .. }
                )
            })
        };
        let reqs = compute_boost_addon_requirements(fps_enabled, scale_dir);
        let ffmpeg_ok = !reqs.needs_ffmpeg || is_installed(0);
        let rife_ok = !reqs.needs_rife || is_installed(1);
        let esrgan_ok = !reqs.needs_realesrgan || self.is_realesrgan_ready();
        ffmpeg_ok && rife_ok && esrgan_ok
    }

    pub fn open_directory(&mut self, path: &Path) {
        if let Err(err) = std::fs::create_dir_all(path) {
            let msg = self
                .catalog
                .t_args("addons.open_folder_failed", &[("reason", &err.to_string())]);
            self.set_status(msg, true);
            return;
        }
        #[cfg(windows)]
        let spawn_res = std::process::Command::new("explorer").arg(path).spawn();
        #[cfg(not(windows))]
        let spawn_res = std::process::Command::new("xdg-open").arg(path).spawn();
        if let Err(err) = spawn_res {
            let msg = self
                .catalog
                .t_args("addons.open_folder_failed", &[("reason", &err.to_string())]);
            self.set_status(msg, true);
        }
    }

    pub fn locate_addon_exe(&mut self, idx: usize, chosen_exe: &Path) -> Result<(), String> {
        if self.is_addon_worker_busy() || self.is_media_tool_busy() {
            return Err(self.catalog.t("addons.worker_busy").to_string());
        }
        let spec = self
            .addon_specs
            .get(idx)
            .cloned()
            .ok_or_else(|| self.catalog.t("addons.invalid_index").to_string())?;
        let meta = std::fs::metadata(chosen_exe)
            .map_err(|_| self.catalog.t("addons.file_missing").to_string())?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(self.catalog.t("addons.file_missing").to_string());
        }
        let file_name = chosen_exe
            .file_name()
            .ok_or_else(|| self.catalog.t("addons.invalid_filename").to_string())?;
        if !file_name
            .to_string_lossy()
            .eq_ignore_ascii_case(&spec.system_exe_name)
        {
            return Err(self.catalog.t("addons.invalid_filename").to_string());
        }
        if spec.kind == AddonKind::RealEsrgan {
            let parent = chosen_exe
                .parent()
                .ok_or_else(|| self.catalog.t("upscale.missing_models").to_string())?;
            validate_realesrgan_models_dir(parent)
                .map_err(|_| self.catalog.t("upscale.missing_models").to_string())?;
            stage_and_swap_realesrgan(chosen_exe, parent, &self.paths.addons_dir, &spec)?;
        } else {
            let dest_dir = self.paths.addons_dir.join(&spec.id);
            std::fs::create_dir_all(&dest_dir).map_err(|err| err.to_string())?;
            let final_exe = dest_dir.join(&spec.system_exe_name);
            let part_exe = dest_dir.join(format!("{}.part", spec.system_exe_name));
            std::fs::copy(chosen_exe, &part_exe).map_err(|err| {
                let _ = std::fs::remove_file(&part_exe);
                err.to_string()
            })?;
            std::fs::rename(&part_exe, &final_exe).map_err(|err| {
                let _ = std::fs::remove_file(&part_exe);
                err.to_string()
            })?;
            if spec.kind == AddonKind::Ffmpeg {
                if let Some(parent) = chosen_exe.parent() {
                    copy_ffmpeg_sibling_dlls(parent, &dest_dir);
                }
            }
        }
        if let Some(slot) = self.addon_statuses.get_mut(idx) {
            *slot =
                detect_addon_status_for_mode(&self.paths.addons_dir, &spec, self.paths.portable);
        }
        if spec.kind == AddonKind::Ffmpeg && self.is_ffmpeg_installed() {
            self.retry_video_thumbnails_after_ffmpeg_install();
        }
        let msg = self.catalog.t_args("addons.located", &[("id", &spec.id)]);
        self.set_status(msg, false);
        Ok(())
    }

    pub fn start_addon_setup(&mut self, force_all: bool) {
        if self.is_addon_worker_busy() {
            self.set_status(self.catalog.t("addons.worker_busy").to_string(), false);
            return;
        }
        let targets: Vec<(AddonSpec, Option<ResolvedReleaseAsset>)> = self
            .addon_specs
            .iter()
            .filter(|spec| {
                force_all
                    || matches!(
                        detect_addon_status_for_mode(
                            &self.paths.addons_dir,
                            spec,
                            self.paths.portable
                        ),
                        AddonStatus::Missing
                    )
            })
            .map(|spec| (spec.clone(), None))
            .collect();
        if targets.is_empty() {
            self.refresh_addon_statuses();
            return;
        }
        self.spawn_addon_worker(targets, false);
    }

    fn is_addon_worker_busy(&self) -> bool {
        self.addon_running
            || self.addon_rx.is_some()
            || self
                .addon_worker_active
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    pub fn start_addon_install_one(&mut self, idx: usize, allow_no_digest: bool) {
        if self.is_addon_worker_busy() {
            self.set_status(self.catalog.t("addons.worker_busy").to_string(), false);
            return;
        }
        let Some(spec) = self.addon_specs.get(idx).cloned() else {
            return;
        };
        let pre_resolved = match self.addon_statuses.get(idx) {
            Some(AddonStatus::NeedsConsent {
                asset_name,
                size_bytes,
                download_url,
                tag_name,
            }) if allow_no_digest => Some(ResolvedReleaseAsset {
                tag_name: tag_name.clone(),
                asset_name: asset_name.clone(),
                download_url: download_url.clone(),
                size_bytes: *size_bytes,
                sha256_hex: None,
                checksum_source: ChecksumSource::None,
            }),
            _ => None,
        };
        self.spawn_addon_worker(vec![(spec, pre_resolved)], allow_no_digest);
    }

    fn spawn_addon_worker(
        &mut self,
        targets: Vec<(AddonSpec, Option<ResolvedReleaseAsset>)>,
        allow_no_digest: bool,
    ) {
        if self.is_addon_worker_busy() {
            self.set_status(self.catalog.t("addons.worker_busy").to_string(), false);
            return;
        }
        let addons_dir = self.paths.addons_dir.clone();
        let portable = self.paths.portable;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let active = Arc::new(AtomicBool::new(true));
        let active_bg = Arc::clone(&active);
        let gen = ADDON_GEN.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();

        self.addon_target_ids = targets.iter().map(|(s, _)| s.id.clone()).collect();
        self.addon_cancel = Some(cancel);
        self.addon_worker_active = Some(active);
        self.addon_rx = Some(rx);
        self.addon_running = true;
        self.addon_progress_pct = 0.0;
        self.addon_setup_status = None;

        thread::spawn(move || {
            let _guard = ActiveFlagGuard(active_bg);
            for (spec, pre_resolved) in targets {
                if cancel_bg.load(Ordering::Relaxed) {
                    let _ = tx.send(AddonProgress::Cancelled);
                    return;
                }
                if pre_resolved.is_none() {
                    match detect_addon_status_for_mode(&addons_dir, &spec, portable) {
                        AddonStatus::InstalledLocal { path, .. }
                        | AddonStatus::InstalledSystem { path } => {
                            let _ = tx.send(AddonProgress::SkippedExisting {
                                id: spec.id.clone(),
                                path,
                            });
                            continue;
                        }
                        _ => {}
                    }
                }
                run_addon_task(
                    &addons_dir,
                    &spec,
                    pre_resolved,
                    allow_no_digest,
                    gen,
                    &cancel_bg,
                    &tx,
                );
            }
        });
    }

    pub fn cancel_addon_setup(&mut self) {
        if let Some(ref cancel) = self.addon_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.addon_rx = None;
        self.addon_cancel = None;
        self.addon_running = false;
        self.addon_setup_status = Some(AddonProgress::Cancelled);
    }

    pub fn poll_addon_progress(&mut self) {
        let Some(ref rx) = self.addon_rx else {
            return;
        };
        let mut events = Vec::new();
        let mut channel_closed = false;
        let mut cancelled = false;
        loop {
            match rx.try_recv() {
                Ok(msg) => events.push(msg),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    channel_closed = true;
                    break;
                }
            }
        }
        for msg in events {
            self.apply_addon_event(msg, &mut cancelled);
        }
        if channel_closed || cancelled {
            let ended_unexpectedly = channel_closed
                && !cancelled
                && !matches!(
                    self.addon_setup_status,
                    Some(
                        AddonProgress::Completed { .. }
                            | AddonProgress::SkippedExisting { .. }
                            | AddonProgress::NeedsConsent { .. }
                            | AddonProgress::Failed { .. }
                            | AddonProgress::Cancelled
                    )
                );
            if ended_unexpectedly {
                self.record_unexpected_addon_disconnect();
            }
            self.addon_rx = None;
            self.addon_cancel = None;
            self.addon_running = false;
        }
    }

    fn record_unexpected_addon_disconnect(&mut self) {
        let failed_id = match &self.addon_setup_status {
            Some(
                AddonProgress::Checking { id }
                | AddonProgress::Downloading { id, .. }
                | AddonProgress::Verifying { id }
                | AddonProgress::Extracting { id },
            ) => id.clone(),
            _ => "addon".to_string(),
        };
        let reason = self.catalog.t("addons.worker_disconnected").to_string();
        if failed_id != "addon" {
            self.set_addon_status_by_id(
                &failed_id,
                AddonStatus::Error {
                    reason: reason.clone(),
                },
            );
        } else {
            let targets = self.addon_target_ids.clone();
            for target_id in targets {
                self.set_addon_status_by_id(
                    &target_id,
                    AddonStatus::Error {
                        reason: reason.clone(),
                    },
                );
            }
        }
        self.addon_setup_status = Some(AddonProgress::Failed {
            id: failed_id.clone(),
            reason: reason.clone(),
        });
        self.set_status(format!("{failed_id}: {reason}"), true);
    }

    fn apply_addon_event(&mut self, msg: AddonProgress, disconnected: &mut bool) {
        match &msg {
            AddonProgress::Downloading { percent, .. } => {
                self.addon_progress_pct = *percent;
            }
            AddonProgress::Verifying { .. } => self.addon_progress_pct = 96.0,
            AddonProgress::Extracting { .. } => self.addon_progress_pct = 98.0,
            AddonProgress::SkippedExisting { id, .. } | AddonProgress::Completed { id, .. } => {
                self.addon_progress_pct = 100.0;
                self.refresh_single_addon_status(id);
                if id == "ffmpeg" && self.is_ffmpeg_installed() {
                    self.retry_video_thumbnails_after_ffmpeg_install();
                }
            }
            AddonProgress::NeedsConsent {
                id,
                asset_name,
                size_bytes,
                download_url,
                tag_name,
            } => {
                self.set_addon_status_by_id(
                    id,
                    AddonStatus::NeedsConsent {
                        asset_name: asset_name.clone(),
                        size_bytes: *size_bytes,
                        download_url: download_url.clone(),
                        tag_name: tag_name.clone(),
                    },
                );
            }
            AddonProgress::Failed { id, reason } => {
                self.set_addon_status_by_id(
                    id,
                    AddonStatus::Error {
                        reason: reason.clone(),
                    },
                );
            }
            AddonProgress::Cancelled => {
                *disconnected = true;
            }
            AddonProgress::Checking { .. } => {}
        }
        self.addon_setup_status = Some(msg);
    }

    fn set_addon_status_by_id(&mut self, id: &str, status: AddonStatus) {
        if let Some(idx) = self.addon_specs.iter().position(|s| s.id == id) {
            if let Some(slot) = self.addon_statuses.get_mut(idx) {
                *slot = status;
            }
        }
    }

    fn refresh_single_addon_status(&mut self, id: &str) {
        if let Some(idx) = self.addon_specs.iter().position(|s| s.id == id) {
            let detected = detect_addon_status_for_mode(
                &self.paths.addons_dir,
                &self.addon_specs[idx],
                self.paths.portable,
            );
            if let Some(slot) = self.addon_statuses.get_mut(idx) {
                *slot = detected;
            }
        }
    }

    pub fn is_boost_worker_busy(&self) -> bool {
        self.boost_rx.is_some()
            || self
                .boost_worker_active
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    pub fn request_boost_source_meta(&mut self, path: Option<PathBuf>) {
        self.boost_video_path = path.clone();
        self.boost_video_meta = None;
        self.boost_meta_rx = None;
        if let Some(ref p) = path {
            if let Some(dims) = self
                .library
                .entries
                .iter()
                .find(|e| &e.source_path == p)
                .and_then(|e| e.width.zip(e.height))
            {
                self.sync_boost_output_res_for_dims(dims);
            }
        }
        let Some(source_path) = path else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.boost_meta_rx = Some(rx);
        spawn_boost_meta_probe(
            self.paths.addons_dir.clone(),
            self.boost_cache_dir(),
            source_path,
            self.paths.portable,
            tx,
        );
    }

    pub fn poll_boost_meta(&mut self) {
        let Some(ref rx) = self.boost_meta_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(meta) => {
                if self.boost_video_path.as_ref() == Some(&meta.source_path) {
                    if let Ok((dims, _, _)) = meta.meta {
                        self.sync_boost_output_res_for_dims(dims);
                    }
                    self.boost_free_disk_bytes = meta.free_disk_bytes;
                    self.boost_video_meta = Some(meta);
                }
                self.boost_meta_rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.boost_meta_rx = None;
            }
        }
    }

    pub fn start_boost_job(&mut self) {
        if self.is_boost_worker_busy() {
            self.boost_warning = Some(self.catalog.t("addons.worker_busy").to_string());
            return;
        }
        let Some(source_path) = self.boost_video_path.clone() else {
            self.boost_warning = Some(self.catalog.t("addons.boost_select_video").to_string());
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        self.boost_warning = None;
        self.boost_detail.clear();
        let src_dims = self
            .boost_video_meta
            .as_ref()
            .and_then(|m| m.meta.as_ref().ok().map(|v| v.0))
            .or_else(|| {
                self.library
                    .entries
                    .iter()
                    .find(|e| e.source_path == source_path)
                    .and_then(|e| e.width.zip(e.height))
            });
        let initial_stage = resolve_boost_initial_stage(
            self.boost_target_mode.is_enabled(),
            self.boost_output_res,
            src_dims,
        );
        self.boost_eta.reset();
        self.boost_eta
            .update_at(initial_stage, 0, None, Instant::now());
        self.boost_job.start(initial_stage);
        self.boost_cancel = Some(Arc::clone(&cancel));
        self.boost_worker_active = Some(Arc::clone(&active));
        self.boost_rx = Some(rx);
        spawn_boost_worker(
            BoostRunRequest {
                addons_dir: self.paths.addons_dir.clone(),
                cache_dir: self.paths.cache_dir.clone(),
                source_path,
                target_mode: self.boost_target_mode,
                output_res: self.boost_output_res,
                upscale_model: self.upscale_model,
                sharpen: self.boost_sharpen,
                display_size: self.detected_display_size,
                is_igpu: self.detected_is_igpu,
                vram_mb: self.detected_vram_mb,
                max_cache_bytes: self
                    .config
                    .storage
                    .boost_cache_max_mb
                    .saturating_mul(1024 * 1024),
                portable: self.paths.portable,
                username_hint: std::env::var("USERNAME").ok(),
            },
            cancel,
            active,
            tx,
        );
    }

    pub fn cancel_boost_job(&mut self) {
        if let Some(ref cancel) = self.boost_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.boost_job.cancel();
        self.boost_detail.clear();
        self.boost_eta.reset();
        self.boost_rx = None;
        self.boost_cancel = None;
        self.refresh_cache_sizes();
    }

    fn update_boost_eta(&mut self, stage: &str, detail: &str) {
        let (done, total) = match parse_done_total_prefix(detail) {
            Some((d, t)) => (d, Some(t)),
            None => (0, None),
        };
        self.boost_eta.update_at(stage, done, total, Instant::now());
    }

    fn apply_boost_event(&mut self, ev: BoostEvent) -> bool {
        match ev {
            BoostEvent::Progress {
                stage,
                overall,
                detail,
                ..
            } => {
                self.update_boost_eta(stage.as_str(), &detail);
                self.boost_detail = detail;
                self.boost_job.update_progress(overall, stage.as_str());
                false
            }
            BoostEvent::Completed { output_path } => {
                let path_str = output_path.display().to_string();
                self.boost_job.complete(output_path);
                self.boost_detail.clear();
                self.boost_warning = None;
                let msg = self
                    .catalog
                    .t_args("addons.boost_completed", &[("path", &path_str)]);
                self.set_status(msg, false);
                self.refresh_cache_sizes();
                true
            }
            BoostEvent::Cancelled => {
                self.boost_job.cancel();
                self.boost_detail.clear();
                self.refresh_cache_sizes();
                true
            }
            BoostEvent::Failed { stage, reason } => {
                self.boost_job.state = BoostJobState::Failed {
                    reason: reason.clone(),
                };
                self.boost_detail.clear();
                let msg = self.catalog.t_args(
                    "addons.boost_failed",
                    &[("stage", &stage), ("reason", &reason)],
                );
                self.boost_warning = Some(msg.clone());
                self.set_status(msg, true);
                self.refresh_cache_sizes();
                true
            }
        }
    }

    pub fn poll_boost_progress(&mut self) {
        let Some(ref rx) = self.boost_rx else {
            return;
        };
        let mut events = Vec::new();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => events.push(ev),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let mut finished = false;
        for ev in events {
            finished |= self.apply_boost_event(ev);
        }
        if disconnected && !finished {
            let reason = self
                .catalog
                .t("addons.boost_worker_disconnected")
                .to_string();
            self.boost_job.state = BoostJobState::Failed {
                reason: reason.clone(),
            };
            self.boost_detail.clear();
            self.boost_warning = Some(reason.clone());
            self.set_status(reason, true);
            self.refresh_cache_sizes();
            finished = true;
        }
        if finished {
            self.boost_eta.reset();
            self.boost_rx = None;
            self.boost_cancel = None;
        }
    }

    pub fn remove_addon_by_index(&mut self, idx: usize) {
        if self.is_addon_worker_busy() || self.is_media_tool_busy() {
            self.set_status(self.catalog.t("addons.worker_busy").to_string(), false);
            return;
        }
        if let Some(spec) = self.addon_specs.get(idx) {
            match remove_addon(&self.paths.addons_dir, spec) {
                Ok(true) => {
                    let msg = self
                        .catalog
                        .t_args("addons.removed_id", &[("id", &spec.id)]);
                    self.set_status(msg, false);
                }
                Ok(false) => {
                    let msg = self
                        .catalog
                        .t_args("addons.not_installed_local", &[("id", &spec.id)]);
                    self.set_status(msg, false);
                }
                Err(err) => self.set_status(err.to_string(), true),
            }
            self.refresh_addon_statuses();
        }
    }

    pub fn save_system_report(&mut self, dest: &Path) -> Result<(), String> {
        let adapter = self
            .config
            .graphics
            .cached_probe
            .as_ref()
            .map(|p| p.adapter_name.as_str())
            .unwrap_or("unknown");
        let driver = self
            .config
            .graphics
            .cached_probe
            .as_ref()
            .map(|p| p.driver_info.as_str())
            .unwrap_or("unknown");
        let backend = self
            .engine_active_backend
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.config
                    .graphics
                    .cached_probe
                    .as_ref()
                    .map(|p| p.resolved_backend.as_str())
            })
            .unwrap_or("unknown");
        let tier = self
            .config
            .graphics
            .cached_probe
            .as_ref()
            .map(|p| p.tier)
            .unwrap_or(vela_core::config::HardwareTier::Medium);
        let username = std::env::var("USERNAME").ok();

        let report = build_system_report(SystemReportInput {
            adapter_name: adapter,
            driver_info: driver,
            backend,
            os_info: std::env::consts::OS,
            tier,
            config: &self.config,
            log_lines: &self.recent_logs,
            username_hint: username.as_deref(),
        });

        let content = if dest
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            report.to_json_pretty().map_err(|err| err.to_string())?
        } else {
            report.to_text()
        };

        std::fs::write(dest, content).map_err(|err| err.to_string())?;
        let msg = self.catalog.t_args(
            "diagnostics.report_saved",
            &[("path", &dest.display().to_string())],
        );
        self.set_status(msg, false);
        Ok(())
    }

    pub fn save_update_repo(&mut self) -> Result<(), String> {
        let trimmed = self.update_repo_draft.trim();
        let normalized = if trimmed.is_empty() {
            Some(String::new())
        } else {
            match validate_github_repo_slug(trimmed) {
                Ok(slug) => Some(slug),
                Err(_) => {
                    let msg = self
                        .catalog
                        .t("diagnostics.updates_repo_invalid")
                        .to_string();
                    self.set_status(msg.clone(), true);
                    return Err(msg);
                }
            }
        };
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg.clone(), true);
            return Err(msg);
        }
        let mut candidate = self.config.clone();
        candidate.general.update_repo = normalized.clone();
        if let Err(err) = save_config(&self.paths.config_file, &candidate) {
            let msg = err.to_string();
            self.set_status(msg.clone(), true);
            return Err(msg);
        }
        self.config = candidate;
        self.update_repo_draft = normalized.unwrap_or_default();
        self.set_status(self.catalog.t("settings.saved").to_string(), false);
        Ok(())
    }

    pub fn configured_update_repo(&self) -> Option<String> {
        self.config
            .general
            .update_repo
            .as_deref()
            .and_then(|s| validate_github_repo_slug(s).ok())
            .or_else(|| RELEASE_REPO_URL.and_then(|s| validate_github_repo_slug(s).ok()))
    }

    pub fn check_updates_now(&mut self) {
        if self.update_check_running {
            return;
        }
        let Some(repo) = self.configured_update_repo() else {
            let msg = self
                .catalog
                .t("diagnostics.updates_unconfigured")
                .to_string();
            self.update_check_message = Some(msg.clone());
            self.update_check_is_error = false;
            self.set_status(msg, false);
            return;
        };
        let checking = self
            .catalog
            .t_args("diagnostics.updates_checking", &[("repo", &repo)]);
        self.update_check_message = Some(checking.clone());
        self.update_check_is_error = false;
        self.update_check_running = true;
        self.update_latest = None;
        self.update_download_ready_path = None;
        self.set_status(checking, false);
        let (tx, rx) = mpsc::channel();
        self.update_check_rx = Some(rx);
        thread::spawn(move || {
            let res =
                check_github_updates_live(&repo, vela_core::VERSION).map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
    }

    pub fn poll_update_check(&mut self) {
        let Some(ref rx) = self.update_check_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(res)) => {
                self.update_check_rx = None;
                self.update_check_running = false;
                let msg = if res.no_releases_yet {
                    let repo = self.configured_update_repo().unwrap_or_default();
                    self.catalog
                        .t_args("diagnostics.updates_no_releases", &[("repo", &repo)])
                } else if res.update_available {
                    self.catalog.t_args(
                        "diagnostics.updates_available",
                        &[
                            ("latest", &res.latest_tag),
                            ("current", &res.current_version),
                            ("url", &res.html_url),
                        ],
                    )
                } else {
                    self.catalog.t_args(
                        "diagnostics.updates_up_to_date",
                        &[
                            ("current", &res.current_version),
                            ("latest", &res.latest_tag),
                        ],
                    )
                };
                self.update_latest = Some(res);
                self.update_check_message = Some(msg.clone());
                self.update_check_is_error = false;
                self.set_status(msg, false);
            }
            Ok(Err(reason)) => {
                self.update_check_rx = None;
                self.update_check_running = false;
                let msg = self
                    .catalog
                    .t_args("diagnostics.updates_failed", &[("reason", &reason)]);
                self.update_check_message = Some(msg.clone());
                self.update_check_is_error = true;
                self.set_status(msg, true);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.update_check_rx = None;
                self.update_check_running = false;
                let msg = self
                    .catalog
                    .t("diagnostics.updates_worker_disconnected")
                    .to_string();
                self.update_check_message = Some(msg.clone());
                self.update_check_is_error = true;
                self.set_status(msg, true);
            }
        }
    }

    pub fn start_update_download(&mut self) {
        if self.update_download_running {
            return;
        }
        let Some(update) = self.update_latest.clone() else {
            return;
        };
        if !update.has_verified_binary() {
            return;
        }
        let Ok(exe_path) = std::env::current_exe() else {
            let msg = self.catalog.t_args(
                "diagnostics.updates_download_failed",
                &[("reason", "current_exe unavailable")],
            );
            self.update_check_message = Some(msg.clone());
            self.update_check_is_error = true;
            self.set_status(msg, true);
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        self.update_download_running = true;
        self.update_download_downloaded = 0;
        self.update_download_total = update.exe_size_bytes;
        self.update_download_ready_path = None;
        self.update_download_rx = Some(rx);
        self.update_download_cancel = Some(Arc::clone(&cancel));
        self.update_download_active = Some(Arc::clone(&active));
        thread::spawn(move || {
            let _guard = ActiveFlagGuard(active);
            let res = download_and_verify_app_update(&exe_path, &update, &cancel, |done, total| {
                let _ = tx.send(UpdateDownloadEvent::Progress {
                    downloaded: done,
                    total,
                });
            });
            let ev = match res {
                Ok(path) => UpdateDownloadEvent::Completed { path },
                Err(_) if cancel.load(Ordering::Acquire) => UpdateDownloadEvent::Cancelled,
                Err(err) => UpdateDownloadEvent::Failed {
                    reason: err.to_string(),
                },
            };
            let _ = tx.send(ev);
        });
    }

    pub fn cancel_update_download(&mut self) {
        if let Some(ref cancel) = self.update_download_cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    pub fn poll_update_download(&mut self) {
        let Some(ref rx) = self.update_download_rx else {
            return;
        };
        let mut events = Vec::new();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => events.push(ev),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        for ev in events {
            self.handle_update_download_event(ev);
        }
        if disconnected && self.update_download_running {
            self.update_download_rx = None;
            self.update_download_cancel = None;
            self.update_download_running = false;
            let msg = self
                .catalog
                .t("diagnostics.updates_worker_disconnected")
                .to_string();
            self.update_check_message = Some(msg.clone());
            self.update_check_is_error = true;
            self.set_status(msg, true);
        }
    }

    fn handle_update_download_event(&mut self, ev: UpdateDownloadEvent) {
        match ev {
            UpdateDownloadEvent::Progress { downloaded, total } => {
                self.update_download_downloaded = downloaded;
                if total > 0 {
                    self.update_download_total = total;
                }
            }
            UpdateDownloadEvent::Completed { path } => {
                self.update_download_rx = None;
                self.update_download_cancel = None;
                self.update_download_running = false;
                self.update_download_ready_path = Some(path);
                let latest = self
                    .update_latest
                    .as_ref()
                    .map(|u| u.latest_tag.as_str())
                    .unwrap_or("");
                let msg = self
                    .catalog
                    .t_args("diagnostics.updates_ready", &[("latest", latest)]);
                self.update_check_message = Some(msg.clone());
                self.update_check_is_error = false;
                self.set_status(msg, false);
            }
            UpdateDownloadEvent::Cancelled => {
                self.update_download_rx = None;
                self.update_download_cancel = None;
                self.update_download_running = false;
                let msg = self.catalog.t("diagnostics.updates_cancelled").to_string();
                self.update_check_message = Some(msg.clone());
                self.update_check_is_error = false;
                self.set_status(msg, false);
            }
            UpdateDownloadEvent::Failed { reason } => {
                self.update_download_rx = None;
                self.update_download_cancel = None;
                self.update_download_running = false;
                let msg = self.catalog.t_args(
                    "diagnostics.updates_download_failed",
                    &[("reason", &reason)],
                );
                self.update_check_message = Some(msg.clone());
                self.update_check_is_error = true;
                self.set_status(msg, true);
            }
        }
    }

    pub fn open_update_release_page(&mut self, raw_url: &str) {
        let Ok(clean) = validate_github_html_url(raw_url) else {
            return;
        };
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("explorer.exe")
                .arg(clean)
                .spawn();
        }
    }

    pub fn apply_update_and_restart(&mut self) {
        let Some(staged) = self.update_download_ready_path.clone() else {
            return;
        };
        let Ok(current_exe) = std::env::current_exe() else {
            let msg = self.catalog.t_args(
                "diagnostics.updates_apply_failed",
                &[("reason", "current_exe unavailable")],
            );
            self.set_status(msg, true);
            return;
        };
        if let Err(err) = swap_exe_with_update(&current_exe, &staged) {
            let msg = self.catalog.t_args(
                "diagnostics.updates_apply_failed",
                &[("reason", &err.to_string())],
            );
            self.update_check_message = Some(msg.clone());
            self.update_check_is_error = true;
            self.set_status(msg, true);
            return;
        }
        if self.daemon_connected {
            let _ = self.ipc.send(&IpcRequest::Shutdown);
            let deadline = Instant::now() + Duration::from_millis(2500);
            while Instant::now() < deadline {
                if self.ipc.send(&IpcRequest::Ping).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        release_ui_instance_lock();
        let mut cmd = std::process::Command::new(&current_exe);
        if self.paths.portable || std::env::args().skip(1).any(|a| a == "--portable") {
            cmd.arg("--portable");
        }
        if let Err(err) = cmd.spawn() {
            let msg = self.catalog.t_args(
                "diagnostics.updates_apply_failed",
                &[("reason", &err.to_string())],
            );
            self.update_check_message = Some(msg.clone());
            self.update_check_is_error = true;
            self.set_status(msg, true);
            return;
        }
        self.shutdown_background_workers();
        std::process::exit(0);
    }

    pub fn restore_windows_wallpaper(&mut self) {
        match map_ipc_ack(self.ipc.send(&IpcRequest::RestoreDefaultWallpaper)) {
            IpcAckOutcome::Ok => {
                self.daemon_connected = true;
                self.set_status(
                    self.catalog.t("diagnostics.restore_wallpaper").to_string(),
                    false,
                );
            }
            IpcAckOutcome::Rejected(reason) => {
                self.daemon_connected = true;
                self.set_status(reason, true);
            }
            IpcAckOutcome::Offline(_) => {
                self.daemon_connected = false;
                self.set_status(
                    self.catalog.t("diagnostics.restore_offline").to_string(),
                    true,
                );
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IpcAckOutcome {
    Ok,
    Rejected(String),
    Offline(String),
}

fn map_ipc_ack(result: Result<IpcResponse, String>) -> IpcAckOutcome {
    match result {
        Ok(IpcResponse::Ack) => IpcAckOutcome::Ok,
        Ok(IpcResponse::Error { code, message }) => {
            IpcAckOutcome::Rejected(format!("{code}: {message}"))
        }
        Ok(other) => IpcAckOutcome::Rejected(format!("unexpected IPC response: {other:?}")),
        Err(err) => IpcAckOutcome::Offline(err),
    }
}

fn copy_ffmpeg_sibling_dlls(src_dir: &Path, dest_dir: &Path) {
    let prefixes = [
        "avcodec",
        "avformat",
        "avutil",
        "avfilter",
        "avdevice",
        "swscale",
        "swresample",
        "postproc",
    ];
    let Ok(entries) = std::fs::read_dir(src_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".dll") && prefixes.iter().any(|p| name.starts_with(p)) {
            let _ = std::fs::copy(&path, dest_dir.join(entry.file_name()));
        }
    }
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if path.is_file() {
            std::fs::copy(&path, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn stage_and_swap_realesrgan(
    chosen_exe: &Path,
    src_parent: &Path,
    addons_dir: &Path,
    spec: &AddonSpec,
) -> Result<(), String> {
    let gen = ADDON_GEN.fetch_add(1, Ordering::Relaxed);
    let staging = addons_dir.join(format!(".locate-realesrgan-{}-{gen}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let copy_res = (|| -> Result<(), String> {
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        std::fs::copy(chosen_exe, staging.join(&spec.system_exe_name))
            .map_err(|e| e.to_string())?;
        if let Ok(entries) = std::fs::read_dir(src_parent) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                {
                    std::fs::copy(&p, staging.join(entry.file_name()))
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        copy_dir_recursive(&src_parent.join("models"), &staging.join("models"))?;
        validate_realesrgan_models_dir(&staging).map_err(|e| e.to_string())?;
        swap_commit_addon_dir(addons_dir, spec, &staging, gen)?;
        Ok(())
    })();
    if copy_res.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    copy_res
}

fn download_addon_archive(
    spec: &AddonSpec,
    asset: &ResolvedReleaseAsset,
    zip_path: &Path,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<AddonProgress>,
) -> Result<u64, vela_core::error::VelaError> {
    let mut last_pct = -1i32;
    let mut emit_pct = |p: f32| {
        let whole = p.round() as i32;
        if whole != last_pct {
            last_pct = whole;
            let _ = tx.send(AddonProgress::Downloading {
                id: spec.id.clone(),
                percent: p,
            });
        }
    };
    if spec.kind == AddonKind::RealEsrgan {
        download_url_to_file_bounded_with_progress(
            &asset.download_url,
            zip_path,
            asset.size_bytes,
            MAX_REALESRGAN_DOWNLOAD_BYTES,
            &validate_github_release_asset_url,
            cancel,
            &mut emit_pct,
        )
    } else {
        download_url_to_file_with_progress(
            &asset.download_url,
            zip_path,
            asset.size_bytes,
            cancel,
            &mut emit_pct,
        )
    }
}

fn verify_addon_archive_sha256(
    spec: &AddonSpec,
    asset: &ResolvedReleaseAsset,
    zip_path: &Path,
    staging_root: &Path,
    tx: &mpsc::Sender<AddonProgress>,
) -> bool {
    let Some(ref expected) = asset.sha256_hex else {
        return true;
    };
    let _ = tx.send(AddonProgress::Verifying {
        id: spec.id.clone(),
    });
    match sha256_file_hex(zip_path) {
        Ok(actual) if actual == *expected => true,
        Ok(_) => {
            let _ = std::fs::remove_dir_all(staging_root);
            let _ = tx.send(AddonProgress::Failed {
                id: spec.id.clone(),
                reason: "SHA-256 checksum mismatch".to_string(),
            });
            false
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(staging_root);
            let _ = tx.send(AddonProgress::Failed {
                id: spec.id.clone(),
                reason: err.to_string(),
            });
            false
        }
    }
}

fn run_addon_task(
    addons_dir: &Path,
    spec: &AddonSpec,
    pre_resolved: Option<ResolvedReleaseAsset>,
    allow_no_digest: bool,
    gen: u64,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<AddonProgress>,
) {
    let _ = tx.send(AddonProgress::Checking {
        id: spec.id.clone(),
    });
    let asset = match pre_resolved {
        Some(a) => a,
        None => match resolve_release_live(spec) {
            Ok(a) => a,
            Err(err) => {
                let _ = tx.send(AddonProgress::Failed {
                    id: spec.id.clone(),
                    reason: err.to_string(),
                });
                return;
            }
        },
    };
    if asset.sha256_hex.is_none() && !allow_no_digest {
        let _ = tx.send(AddonProgress::NeedsConsent {
            id: spec.id.clone(),
            asset_name: asset.asset_name,
            size_bytes: asset.size_bytes,
            download_url: asset.download_url,
            tag_name: asset.tag_name,
        });
        return;
    }
    let staging_root =
        addons_dir.join(format!(".staging-{}-{}-{gen}", spec.id, std::process::id()));
    let _ = std::fs::remove_dir_all(&staging_root);
    let zip_path = staging_root.join("archive.zip");
    if let Err(err) = download_addon_archive(spec, &asset, &zip_path, cancel, tx) {
        let _ = std::fs::remove_dir_all(&staging_root);
        let msg = if cancel.load(Ordering::Relaxed) {
            AddonProgress::Cancelled
        } else {
            AddonProgress::Failed {
                id: spec.id.clone(),
                reason: err.to_string(),
            }
        };
        let _ = tx.send(msg);
        return;
    }
    if !verify_addon_archive_sha256(spec, &asset, &zip_path, &staging_root, tx) {
        return;
    }
    extract_and_commit_addon(addons_dir, spec, &staging_root, &zip_path, gen, cancel, tx);
}

fn extracted_dir_has_exe(extracted_dir: &Path, spec: &AddonSpec) -> bool {
    if extracted_dir.join(&spec.exe_rel_path).is_file() {
        return true;
    }
    Path::new(&spec.exe_rel_path)
        .file_name()
        .is_some_and(|name| extracted_dir.join(name).is_file())
}

fn swap_commit_addon_dir(
    addons_dir: &Path,
    spec: &AddonSpec,
    extracted_dir: &Path,
    gen: u64,
) -> Result<PathBuf, String> {
    let final_dir = addons_dir.join(&spec.id);
    let backup_dir = addons_dir.join(format!(".backup-{}-{}-{gen}", spec.id, std::process::id()));
    let _ = std::fs::remove_dir_all(&backup_dir);
    let had_existing = final_dir.exists();
    if had_existing {
        std::fs::rename(&final_dir, &backup_dir).map_err(|err| err.to_string())?;
    }
    if let Err(err) = std::fs::rename(extracted_dir, &final_dir) {
        if had_existing {
            let _ = std::fs::rename(&backup_dir, &final_dir);
        }
        return Err(err.to_string());
    }
    if had_existing {
        let _ = std::fs::remove_dir_all(&backup_dir);
    }
    Ok(local_addon_path(addons_dir, spec).unwrap_or(final_dir))
}

fn extract_and_commit_addon(
    addons_dir: &Path,
    spec: &AddonSpec,
    staging_root: &Path,
    zip_path: &Path,
    gen: u64,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<AddonProgress>,
) {
    let _ = tx.send(AddonProgress::Extracting {
        id: spec.id.clone(),
    });
    let extracted_dir = staging_root.join("extracted");
    if let Err(err) = extract_zip_file_safely_strip_root(zip_path, &extracted_dir, true) {
        let _ = std::fs::remove_dir_all(staging_root);
        let _ = tx.send(AddonProgress::Failed {
            id: spec.id.clone(),
            reason: err.to_string(),
        });
        return;
    }
    if !extracted_dir_has_exe(&extracted_dir, spec) {
        let _ = std::fs::remove_dir_all(staging_root);
        let _ = tx.send(AddonProgress::Failed {
            id: spec.id.clone(),
            reason: format!(
                "downloaded archive missing expected executable '{}'",
                spec.exe_rel_path
            ),
        });
        return;
    }
    if spec.kind == AddonKind::RealEsrgan {
        if let Err(err) = validate_realesrgan_models_dir(&extracted_dir) {
            let _ = std::fs::remove_dir_all(staging_root);
            let _ = tx.send(AddonProgress::Failed {
                id: spec.id.clone(),
                reason: err.to_string(),
            });
            return;
        }
    }
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_dir_all(staging_root);
        let _ = tx.send(AddonProgress::Cancelled);
        return;
    }
    match swap_commit_addon_dir(addons_dir, spec, &extracted_dir, gen) {
        Ok(installed) => {
            let _ = std::fs::remove_dir_all(staging_root);
            let _ = tx.send(AddonProgress::Completed {
                id: spec.id.clone(),
                path: installed,
            });
        }
        Err(reason) => {
            let _ = std::fs::remove_dir_all(staging_root);
            let _ = tx.send(AddonProgress::Failed {
                id: spec.id.clone(),
                reason,
            });
        }
    }
}

fn resolve_boost_initial_stage(
    fps_enabled: bool,
    output_res: BoostOutputResolution,
    src_dims: Option<(u32, u32)>,
) -> &'static str {
    if fps_enabled {
        return "extract";
    }
    if let (Some(target), Some((w, h))) = (output_res.as_upscale_target(), src_dims) {
        if let Ok(Some(planned)) = plan_scale_dimensions(w, h, target) {
            if planned.direction == ScaleDirection::Downscale {
                return "downscale";
            }
        }
    }
    "extract"
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_paths(label: &str) -> AppPaths {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "vela_ui_state_{label}_{}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        vela_core::paths::resolve_app_paths(&root, &root, true)
    }

    #[test]
    fn nav_pages_map_to_valid_en_and_vi_i18n_keys() {
        let en = Catalog::load_default(Language::En).unwrap();
        let vi = Catalog::load_default(Language::Vi).unwrap();
        for page in NavPage::ALL {
            let key = page.i18n_key();
            assert_ne!(en.t(key), key, "missing EN key: {key}");
            assert_ne!(vi.t(key), key, "missing VI key: {key}");
        }
    }

    #[test]
    fn settings_form_applies_and_normalizes_into_config() {
        let mut cfg = Config::default();
        let mut form = SettingsForm::from_config(&cfg);
        form.display_mode = DisplayMode::Clone;
        form.fit_mode = FitMode::Fit;
        form.crossfade_ms = 500;
        form.pause_mode = PauseMode::Deep;
        form.adaptive_fps = false;
        form.max_fps = 120;
        form.occlusion_fps = 0; // normalized to 1
        form.blacklist_draft = "game.exe".to_string();
        form.add_blacklist_draft();
        form.blacklist_draft = "GAME.EXE".to_string();
        form.add_blacklist_draft();
        form.renderer = RendererBackend::Vulkan;
        form.gpu_preference = "   ".to_string(); // normalized to "auto"
        form.master_volume = 1.7; // clamped to 1.0
        form.muted = true;
        form.auto_setup_addons = false;

        form.apply_to_config(&mut cfg);
        assert_eq!(cfg.display.mode, DisplayMode::Clone);
        assert_eq!(cfg.performance.occlusion_fps, 1);
        assert_eq!(
            cfg.performance.process_blacklist,
            vec!["game.exe".to_string()]
        );
        assert_eq!(cfg.graphics.gpu_preference, "auto");
        assert_eq!(cfg.audio.master_volume, 1.0);
        assert!(!cfg.storage.auto_setup_addons);
    }

    #[test]
    fn end_to_end_import_persist_clear_cache_and_report_actions() {
        let paths = temp_paths("e2e");
        let media = paths.base_dir.join("scene.mp4");
        fs::write(&media, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        fs::create_dir_all(paths.cache_dir.join("boost")).unwrap();
        fs::write(paths.cache_dir.join("boost/temp.mp4"), vec![0u8; 2048]).unwrap();

        let mut state = UiState::new_with_paths(paths.clone());
        assert_eq!(state.import_paths(std::slice::from_ref(&media)), 1);
        assert_eq!(state.library.entries.len(), 1);
        let id = state.library.entries[0].id.clone();

        state.select_entry(&id);
        state.inspector.title = "Renamed Scene".to_string();
        state.inspector.tags_text = "night, calm".to_string();
        state.inspector.favorite = true;
        state.commit_inspector();

        let reloaded = LibraryIndex::load(&state.library_index_path()).unwrap();
        assert_eq!(reloaded.get(&id).unwrap().title, "Renamed Scene");
        assert!(reloaded.get(&id).unwrap().favorite);

        state.save_settings();
        assert!(paths.config_file.is_file());

        state.clear_cache_dir(&state.boost_cache_dir());
        assert_eq!(state.cache_used_bytes, 0);

        let report_path = paths.base_dir.join("report.json");
        state.save_system_report(&report_path).unwrap();
        assert!(report_path.is_file());

        state.check_updates_now();
        assert!(state.status_message.is_some());

        state.remove_entry(&id);
        assert!(state.library.entries.is_empty());
        assert!(
            media.is_file(),
            "removing from library must not delete user's original file"
        );

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn needs_consent_and_locate_addon_update_statuses_cleanly() {
        let paths = temp_paths("addons_consent");
        let mut state = UiState::new_with_paths(paths.clone());

        let mut disconnected = false;
        state.apply_addon_event(
            AddonProgress::NeedsConsent {
                id: "rife-ncnn-vulkan".to_string(),
                asset_name: "rife-ncnn-vulkan-20221029-windows.zip".to_string(),
                size_bytes: 431_540_241,
                download_url: "https://example/rife.zip".to_string(),
                tag_name: "20221029".to_string(),
            },
            &mut disconnected,
        );
        assert!(matches!(
            state.addon_statuses.get(1),
            Some(AddonStatus::NeedsConsent { tag_name, .. }) if tag_name == "20221029"
        ));

        let fake_exe_name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        let fake_exe = paths.base_dir.join(fake_exe_name);
        fs::write(&fake_exe, b"bin").unwrap();
        state.locate_addon_exe(0, &fake_exe).unwrap();
        assert!(matches!(
            state.addon_statuses.first(),
            Some(AddonStatus::InstalledLocal { .. })
        ));

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn boost_poll_reports_disconnect_error_and_handles_cancel() {
        let paths = temp_paths("boost_disconnect");
        let mut state = UiState::new_with_paths(paths.clone());

        let (tx, rx) = mpsc::channel();
        tx.send(BoostEvent::Progress {
            stage: vela_core::boost::BoostStage::Extract,
            overall: 0.05,
            detail: "25/100 frames".to_string(),
        })
        .unwrap();
        drop(tx);

        state.boost_job.start("extract");
        state.boost_rx = Some(rx);
        state.poll_boost_progress();
        assert!(state.boost_rx.is_none());
        assert!(matches!(
            state.boost_job.state,
            BoostJobState::Failed { .. }
        ));
        assert!(state.status_is_error);

        // Cancel clears running state immediately and flips shared cancel flag.
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx2, rx2) = mpsc::channel();
        state.boost_job.start("interpolate");
        state.boost_cancel = Some(Arc::clone(&cancel));
        state.boost_rx = Some(rx2);
        state.cancel_boost_job();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(state.boost_rx.is_none());
        assert_eq!(state.boost_job.state, BoostJobState::Cancelled);

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn addon_poll_reports_error_when_worker_disconnects_unexpectedly() {
        let paths = temp_paths("addons_disconnect");
        let mut state = UiState::new_with_paths(paths.clone());

        // Case 1: worker dropped right after sending Checking (simulates panic mid-request).
        let (tx, rx) = mpsc::channel();
        tx.send(AddonProgress::Checking {
            id: "ffmpeg".to_string(),
        })
        .unwrap();
        drop(tx);
        state.addon_rx = Some(rx);
        state.addon_running = true;
        state.poll_addon_progress();

        assert!(!state.addon_running);
        assert!(state.addon_rx.is_none());
        assert!(state.status_is_error);
        assert!(matches!(
            state.addon_statuses.first(),
            Some(AddonStatus::Error { reason }) if reason.contains("unexpectedly")
        ));

        // Case 2: worker dropped before sending any event.
        let (tx2, rx2) = mpsc::channel();
        drop(tx2);
        state.addon_rx = Some(rx2);
        state.addon_running = true;
        state.addon_setup_status = None;
        state.poll_addon_progress();

        assert!(!state.addon_running);
        assert!(matches!(
            state.addon_setup_status,
            Some(AddonProgress::Failed { .. })
        ));

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_r3_zombie_selection_remove_then_inspector_and_export_do_not_panic() {
        let paths = temp_paths("qa_r3_zombie");
        let media = paths.base_dir.join("clip.mp4");
        fs::write(&media, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();

        let mut state = UiState::new_with_paths(paths.clone());
        assert_eq!(state.import_paths(std::slice::from_ref(&media)), 1);
        let id = state.library.entries[0].id.clone();
        state.select_entry(&id);
        state.active_entry_id = Some(id.clone());
        state.remove_entry(&id);

        assert!(state.selected_entry_id.is_none());
        // Edit inspector draft & commit after removal: must not panic or resurrect entry.
        state.inspector.sharpness = 1.0;
        state.inspector.volume = 0.8;
        state.inspector.title = "Ghost".to_string();
        state.commit_inspector();
        assert!(state.library.entries.is_empty());
        assert!(state
            .export_selected_package(&paths.base_dir.join("out"))
            .is_err());

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_r3_bug_022_corrupt_library_json_silently_wiped_on_next_save() {
        let paths = temp_paths("qa_r3_corrupt_wipe");
        fs::create_dir_all(&paths.library_dir).unwrap();
        let lib_file = paths.library_dir.join("library.json");
        let corrupt = r#"{"entries":[{"id":"keep-me","title":"Keep","kind":"video","source_path":"a.mp4"},{"id":"broken"}]}"#;
        fs::write(&lib_file, corrupt).unwrap();

        let mut state = UiState::new_with_paths(paths.clone());
        assert!(state.status_is_error);
        assert!(state.library_locked);
        assert!(
            state.status_is_error || !state.library.entries.is_empty(),
            "expected corrupt library.json to raise error or preserve backup instead of silent empty state"
        );
        let has_bak = fs::read_dir(&paths.library_dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".bak"));
        assert!(
            has_bak,
            "expected timestamped .bak backup next to library.json"
        );
        assert!(
            state.save_library().is_err(),
            "locked corrupt library must refuse overwrite"
        );
        assert_eq!(fs::read_to_string(&lib_file).unwrap(), corrupt);
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_r3_bug_023_remove_entry_leaves_stale_active_entry_id() {
        let paths = temp_paths("qa_r3_stale_active");
        let media = paths.base_dir.join("clip.mp4");
        fs::write(&media, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        let mut state = UiState::new_with_paths(paths.clone());
        assert_eq!(state.import_paths(std::slice::from_ref(&media)), 1);
        let id = state.library.entries[0].id.clone();
        state.active_entry_id = Some(id.clone());
        state.remove_entry(&id);
        assert!(
            state.active_entry_id.is_none(),
            "expected active_entry_id cleared when removing entry, got {:?}",
            state.active_entry_id
        );
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_r6_addon_disconnect_at_downloading_verifying_extracting_recovers_cleanly() {
        let paths = temp_paths("qa_r6_disc_phases");
        let mut state = UiState::new_with_paths(paths.clone());
        for ev in [
            AddonProgress::Downloading {
                id: "ffmpeg".to_string(),
                percent: 42.0,
            },
            AddonProgress::Verifying {
                id: "ffmpeg".to_string(),
            },
            AddonProgress::Extracting {
                id: "ffmpeg".to_string(),
            },
        ] {
            let (tx, rx) = mpsc::channel();
            tx.send(ev).unwrap();
            drop(tx);
            state.addon_rx = Some(rx);
            state.addon_running = true;
            state.addon_setup_status = None;
            state.poll_addon_progress();
            assert!(!state.addon_running);
            assert!(state.addon_rx.is_none());
            assert!(matches!(
                state.addon_statuses.first(),
                Some(AddonStatus::Error { .. })
            ));
        }
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_r6_bug_036_cancel_addon_setup_clears_running_without_joining_or_clearing_rx() {
        let paths = temp_paths("qa_r6_cancel_race");
        let mut state = UiState::new_with_paths(paths.clone());
        let (_tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(true));
        state.addon_rx = Some(rx);
        state.addon_cancel = Some(Arc::clone(&cancel));
        state.addon_worker_active = Some(Arc::clone(&active));
        state.addon_running = true;

        state.cancel_addon_setup();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!state.addon_running && state.addon_rx.is_none());
        // While old worker thread is still unwinding (`active == true`), retry is blocked.
        state.start_addon_install_one(0, false);
        assert!(!state.addon_running && state.addon_rx.is_none());

        active.store(false, Ordering::Release);
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_w1_addon_disconnect_marks_targets_and_swap_commit_preserves_old() {
        let paths = temp_paths("qa_w1_addon_swap");
        let mut state = UiState::new_with_paths(paths.clone());

        // Disconnect before Checking marks addon_target_ids as Error (QA-BUG-009).
        let (tx, rx) = mpsc::channel::<AddonProgress>();
        drop(tx);
        state.addon_rx = Some(rx);
        state.addon_running = true;
        state.addon_target_ids = vec!["ffmpeg".to_string()];
        state.addon_setup_status = None;
        state.poll_addon_progress();
        assert!(matches!(
            state.addon_statuses.first(),
            Some(AddonStatus::Error { .. })
        ));

        // Backup-swap commit preserves existing addon dir when new archive lacks expected exe.
        let spec = default_runtime_specs()[0].clone();
        let existing_exe = paths.addons_dir.join(&spec.id).join(&spec.exe_rel_path);
        fs::create_dir_all(existing_exe.parent().unwrap()).unwrap();
        fs::write(&existing_exe, b"old-good-ffmpeg").unwrap();

        let staging = paths.addons_dir.join(".staging-test");
        fs::create_dir_all(&staging).unwrap();
        let bad_zip = staging.join("bad.zip");
        fs::write(&bad_zip, b"not a zip archive").unwrap();
        let (tx2, rx2) = mpsc::channel();
        extract_and_commit_addon(
            &paths.addons_dir,
            &spec,
            &staging,
            &bad_zip,
            99,
            &AtomicBool::new(false),
            &tx2,
        );
        assert_eq!(fs::read(&existing_exe).unwrap(), b"old-good-ffmpeg");
        assert!(matches!(
            rx2.try_recv(),
            Ok(AddonProgress::Extracting { .. })
        ));
        assert!(matches!(rx2.try_recv(), Ok(AddonProgress::Failed { .. })));

        // Direct backup-swap rollback check when source extracted dir is missing + exe gate.
        let empty_dir = paths.addons_dir.join(".empty-ext");
        fs::create_dir_all(&empty_dir).unwrap();
        assert!(!extracted_dir_has_exe(&empty_dir, &spec));
        assert!(swap_commit_addon_dir(
            &paths.addons_dir,
            &spec,
            &paths.addons_dir.join(".missing-ext"),
            100
        )
        .is_err());
        assert_eq!(fs::read(&existing_exe).unwrap(), b"old-good-ffmpeg");

        // stop_engine on dead pipe reports error instead of fake offline (QA-BUG-055).
        state.daemon_connected = true;
        state.ipc =
            IpcClient::with_pipe_name(format!(r"\\.\pipe\vela-nonexistent-{}", std::process::id()));
        state.stop_engine();
        assert!(state.status_is_error);
        assert!(state.daemon_connected);

        // 005: missing sibling vela-engine.exe returns None and never falls back to PATH.
        assert!(crate::ipc_client::resolve_engine_exe_in_dir(&paths.base_dir).is_none());
        let media = paths.base_dir.join("test.mp4");
        fs::write(&media, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        assert_eq!(state.import_paths(&[media]), 1);
        let id = state.library.entries[0].id.clone();
        state.select_entry(&id);
        state.active_entry_id = None;
        state.apply_selected_wallpaper();
        assert!(
            state.active_entry_id.is_none(),
            "failed apply must not mark entry active"
        );
        assert!(state.status_is_error);

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_w3_state_relink_negative_cache_boost_busy_and_locale_parity() {
        let paths = temp_paths("qa_w3_state");
        let mut state = UiState::new_with_paths(paths.clone());

        // 018: failed thumbnail result caches negative entry so UI skips re-decoding every frame.
        let src = paths.base_dir.join("bad.png");
        fs::write(&src, b"not-a-png").unwrap();
        let entry = LibraryEntry {
            id: "bad-img".to_string(),
            title: "Bad".to_string(),
            author: String::new(),
            kind: PackageKind::Image,
            source_path: src.clone(),
            package_dir: None,
            preview_path: None,
            tags: Vec::new(),
            favorite: false,
            volume: 0.0,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: FitMode::Fill,
            default_fps: 60,
            width: None,
            height: None,
            file_size_bytes: None,
            catalog_id: None,
            missing: false,
        };
        state.library.upsert(entry);
        let (tx, rx) = mpsc::channel();
        tx.send(ThumbnailResult {
            id: "bad-img".to_string(),
            preview_path: None,
            source_path: src.clone(),
            fps: None,
            width: None,
            height: None,
            file_size_bytes: None,
            ffmpeg_missing: false,
            failed: true,
            error: Some("bad image".to_string()),
        })
        .unwrap();
        drop(tx);
        state.thumb_rx = Some(rx);
        state.thumb_running = true;
        state.poll_thumbnails();
        assert!(state
            .failed_previews
            .contains(&("bad-img".to_string(), src)));

        // 012: relink deletes stale cached jpg and clears negative cache.
        fs::create_dir_all(state.preview_cache_dir()).unwrap();
        let stale_jpg = state.preview_cache_dir().join("bad-img.jpg");
        fs::write(&stale_jpg, b"stale").unwrap();
        let good_mp4 = paths.base_dir.join("good.mp4");
        fs::write(&good_mp4, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        state.relink_entry("bad-img", &good_mp4).unwrap();
        assert!(!stale_jpg.exists());
        assert!(!state.failed_previews.iter().any(|(id, _)| id == "bad-img"));

        // 043: cancelling boost while worker flag stays true blocks immediate restart.
        let active = Arc::new(AtomicBool::new(true));
        state.boost_worker_active = Some(Arc::clone(&active));
        state.boost_video_path = Some(good_mp4);
        state.start_boost_job();
        assert!(state.boost_rx.is_none());
        assert!(state.boost_warning.is_some());
        active.store(false, Ordering::Release);

        // 052: verify Wave 3 locale keys exist in both EN and VI.
        let en = Catalog::load_default(Language::En).unwrap();
        let vi = Catalog::load_default(Language::Vi).unwrap();
        for key in [
            "library.kind_video",
            "library.kind_shader",
            "library.kind_image",
            "library.relinked",
            "library.no_selection",
            "library.selection_missing",
            "library.none",
            "enum.display.per_monitor",
            "enum.fit.fill",
            "enum.pause.auto",
            "enum.renderer.dx12",
            "addons.invalid_index",
            "addons.worker_disconnected",
            "addons.removed_id",
            "addons.boost_disk_insufficient",
            "playlists.custom_option",
            "diagnostics.offline",
            "diagnostics.report_json",
            "diagnostics.report_txt",
            "taskbar.transparency_disabled_hint",
            "library.speed_overdecode_hint",
            "library.optimize_title",
            "library.optimize_preset_display_30",
            "library.optimize_preset_display_60",
            "library.optimize_preset_4k_30",
            "library.optimize_create",
            "library.optimize_running",
            "library.optimize_requires_ffmpeg",
            "library.optimize_done",
            "library.optimize_failed",
        ] {
            assert_ne!(en.t(key), key, "missing EN key {key}");
            assert_ne!(vi.t(key), key, "missing VI key {key}");
        }

        assert_eq!(
            parse_enable_transparency_reg_output(
                "HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\r\n    EnableTransparency    REG_DWORD    0x0\r\n"
            ),
            Some(false)
        );
        assert_eq!(
            parse_enable_transparency_reg_output("    EnableTransparency    REG_DWORD    0x1\n"),
            Some(true)
        );
        assert_eq!(
            parse_enable_transparency_reg_output("ERROR: not found"),
            None
        );

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn qa_v11_r2_cleanup_parts_remove_entry_playlist_refs_and_optimize_guards() {
        let paths = temp_paths("qa_v11_r2");
        let opt_dir = paths.cache_dir.join("optimized");
        fs::create_dir_all(&opt_dir).unwrap();
        let stale_part = opt_dir.join("clip_1080p30.part.mp4");
        let keep_mp4 = opt_dir.join("clip_1080p30.mp4");
        fs::write(&stale_part, b"partial").unwrap();
        fs::write(&keep_mp4, b"complete").unwrap();
        cleanup_stale_optimize_parts(&opt_dir);
        assert!(!stale_part.exists());
        assert!(keep_mp4.is_file());

        let media = paths.base_dir.join("clip.mp4");
        fs::write(&media, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        let mut state = UiState::new_with_paths(paths.clone());
        assert_eq!(state.import_paths(std::slice::from_ref(&media)), 1);
        let id = state.library.entries[0].id.clone();
        state
            .playlist_store
            .playlists
            .push(vela_core::playlist::Playlist {
                id: "pl-1".to_string(),
                name: "Main".to_string(),
                entry_ids: vec![id.clone()],
                interval: vela_core::playlist::RotationInterval::Every1h,
                shuffle: false,
                schedules: vec![vela_core::playlist::ScheduleRule {
                    label: "Day".to_string(),
                    start_minute: 0,
                    end_minute: 60,
                    entry_ids: vec![id.clone()],
                    days_of_week: Vec::new(),
                }],
            });
        state
            .playlist_store
            .assignments
            .push(vela_core::playlist::MonitorAssignment {
                monitor_name: "DISPLAY1".to_string(),
                mode: DisplayMode::PerMonitor,
                playlist_id: None,
                entry_id: Some(id.clone()),
            });
        state.remove_entry(&id);
        assert!(state.playlist_store.playlists[0].entry_ids.is_empty());
        assert!(state.playlist_store.playlists[0].schedules.is_empty());
        assert!(state.playlist_store.assignments.is_empty());

        // Double-click guard & disconnected optimize worker recovery.
        state.optimize_running = true;
        state.start_optimize_copy();
        assert!(state.optimize_rx.is_none());

        let (tx, rx) = mpsc::channel();
        drop(tx);
        state.optimize_rx = Some(rx);
        state.optimize_cancel = Some(Arc::new(AtomicBool::new(false)));
        state.optimize_worker_active = Some(Arc::new(AtomicBool::new(true)));
        state.poll_optimize_progress();
        assert!(!state.optimize_running);
        assert!(state.optimize_rx.is_none());
        assert!(state.optimize_cancel.is_none());
        assert!(state.optimize_worker_active.is_none());
        assert!(state.status_is_error);

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn v11_r5_optimize_blocks_overlap_while_worker_active() {
        let paths = temp_paths("v11_r5_opt_busy");
        let mut state = UiState::new_with_paths(paths.clone());
        let active = Arc::new(AtomicBool::new(true));
        state.optimize_running = false;
        state.optimize_worker_active = Some(Arc::clone(&active));
        state.start_optimize_copy();
        assert!(state.optimize_rx.is_none());
        assert!(!state.optimize_running);
        active.store(false, Ordering::Release);
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r02_settings_idempotency_preserves_all_non_form_config_fields() {
        let paths = temp_paths("sl_r02_idem");
        let mut cfg = Config::default();
        cfg.graphics.cached_probe = Some(vela_core::config::CachedProbe {
            resolved_backend: "dx12".to_string(),
            adapter_name: "RTX 3060".to_string(),
            vendor_id: 0x10DE,
            device_id: 0x2504,
            driver_info: "560.94".to_string(),
            tier: vela_core::config::HardwareTier::High,
        });
        cfg.performance.hwaccel_mode = vela_core::config::HwAccelMode::D3d11va;
        cfg.performance.video_backend = vela_core::config::VideoBackendMode::NativeMf;
        cfg.storage.boost_cache_max_mb = 2048;
        cfg.storage.addons_dir = "custom_tools".to_string();
        cfg.storage.cache_dir = "custom_cache".to_string();
        cfg.general.update_repo = Some("Owner/Repo".to_string());
        cfg.general.check_updates = false;
        cfg.general.language = Language::Vi;
        cfg.general.theme = vela_core::config::UiTheme::Light;
        cfg.general
            .tray_hotkeys
            .insert("pause".to_string(), "Ctrl+Alt+P".to_string());
        cfg.taskbar.style = vela_core::config::TaskbarStyle::Clear;
        cfg.taskbar.tint_color = [0, 0, 0];
        cfg.taskbar.opacity = 0;
        cfg.audio.master_volume = -0.0;
        cfg.normalize();

        let baseline = cfg.clone();
        for _ in 0..10 {
            let form = SettingsForm::from_config(&cfg);
            form.apply_to_config(&mut cfg);
            save_config(&paths.config_file, &cfg).unwrap();
            cfg = load_config(&paths.config_file).unwrap();
        }
        assert_eq!(cfg, baseline);
        assert_eq!(cfg.taskbar.tint_color, [0, 0, 0]);
        assert_eq!(cfg.taskbar.opacity, 0);
        assert_eq!(cfg.audio.master_volume.to_bits(), 0.0f32.to_bits());
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r02_quick_toggles_do_not_flush_unsaved_settings_drafts() {
        let paths = temp_paths("sl_r02_drafts");
        let mut state = UiState::new_with_paths(paths.clone());
        state.settings.max_fps = 240;
        state.settings.renderer = RendererBackend::Vulkan;
        state.settings.hotkey_pause = "Ctrl+Banana".to_string();

        state.set_theme(ThemeMode::Light);
        state.set_language(Language::Vi);
        state.set_check_updates(false);
        state.set_auto_setup_addons(true);
        state.update_repo_draft = "  GitTheFatRat/Vela  ".to_string();
        state.save_update_repo().unwrap();

        let disk = load_config(&paths.config_file).unwrap();
        assert_eq!(disk.general.theme, vela_core::config::UiTheme::Light);
        assert_eq!(disk.general.language, Language::Vi);
        assert!(!disk.general.check_updates);
        assert!(disk.storage.auto_setup_addons);
        assert_eq!(
            disk.general.update_repo.as_deref(),
            Some("GitTheFatRat/Vela")
        );
        // Unsaved drafts from Performance / Graphics must NOT leak to disk.
        assert_eq!(disk.performance.max_fps, 60);
        assert_eq!(disk.graphics.renderer, RendererBackend::Auto);
        assert_eq!(state.settings.max_fps, 240);
        assert_eq!(state.settings.renderer, RendererBackend::Vulkan);
        assert_eq!(state.settings.hotkey_pause, "Ctrl+Banana");
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r02_invalid_hotkey_and_readonly_save_preserve_previous_config() {
        let paths = temp_paths("sl_r02_rollback");
        let mut state = UiState::new_with_paths(paths.clone());
        state.settings.hotkeys_enabled = true;
        state.settings.hotkey_pause = "ctrl+alt+p".to_string();
        state.save_settings();
        assert_eq!(
            state
                .config
                .general
                .tray_hotkeys
                .get("pause")
                .map(String::as_str),
            Some("Ctrl+Alt+P")
        );
        assert_eq!(state.settings.hotkey_pause, "Ctrl+Alt+P");

        // Invalid hotkey must NOT overwrite disk or wipe previous pause hotkey.
        state.settings.hotkey_pause = "Ctrl+Banana".to_string();
        state.save_settings();
        assert!(state.status_is_error);
        let disk = load_config(&paths.config_file).unwrap();
        assert_eq!(
            disk.general.tray_hotkeys.get("pause").map(String::as_str),
            Some("Ctrl+Alt+P")
        );

        // Fix invalid hotkey -> error clears and duplicate binding is also rejected.
        state.settings.hotkey_pause = "Ctrl+Alt+P".to_string();
        state.settings.hotkey_next = "ctrl+alt+p".to_string();
        state.save_settings();
        assert!(state.status_is_error);
        assert_eq!(
            load_config(&paths.config_file)
                .unwrap()
                .general
                .tray_hotkeys
                .get("pause")
                .map(String::as_str),
            Some("Ctrl+Alt+P")
        );
        state.settings.hotkey_next.clear();
        state.settings.max_fps = 144;
        state.save_settings();
        assert!(!state.status_is_error);
        assert_eq!(state.config.performance.max_fps, 144);

        // Read-only config.toml must fail without mutating in-memory config.
        let mut perm = fs::metadata(&paths.config_file).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&paths.config_file, perm).unwrap();
        state.settings.max_fps = 240;
        state.save_settings();
        assert!(state.status_is_error);
        assert_eq!(state.config.performance.max_fps, 144);
        state.set_theme(ThemeMode::Light);
        assert_eq!(state.config.general.theme, vela_core::config::UiTheme::Dark);
        assert_eq!(state.theme, ThemeMode::Dark);
        state.update_repo_draft = "Owner/NewRepo".to_string();
        assert!(state.save_update_repo().is_err());
        assert_eq!(
            state.config.general.update_repo.as_deref(),
            Some(vela_core::config::DEFAULT_UPDATE_REPO)
        );

        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut p2 = fs::metadata(&paths.config_file).unwrap().permissions();
            p2.set_readonly(false);
            let _ = fs::set_permissions(&paths.config_file, p2);
        }
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r03_map_ipc_ack_distinguishes_ack_error_unexpected_and_offline() {
        assert!(matches!(
            map_ipc_ack(Ok(IpcResponse::Ack)),
            IpcAckOutcome::Ok
        ));
        match map_ipc_ack(Ok(IpcResponse::Error {
            code: "server_busy".to_string(),
            message: "too many clients".to_string(),
        })) {
            IpcAckOutcome::Rejected(msg) => {
                assert!(msg.contains("server_busy") && msg.contains("too many clients"));
            }
            _ => panic!("expected Rejected"),
        }
        assert!(matches!(
            map_ipc_ack(Ok(IpcResponse::Pong)),
            IpcAckOutcome::Rejected(_)
        ));
        assert!(matches!(
            map_ipc_ack(Err("pipe offline".to_string())),
            IpcAckOutcome::Offline(ref s) if s == "pipe offline"
        ));
    }

    #[test]
    fn sl_r05_engine_safe_mode_surfaced_and_cleared_on_recovery_or_offline() {
        let paths = temp_paths("sl_r05_safe");
        let mut state = UiState::new_with_paths(paths.clone());
        assert!(!state.engine_safe_mode);

        let safe = vela_core::ipc::EngineState {
            safe_mode: true,
            active_backend: String::new(),
            ..Default::default()
        };
        state.apply_engine_state_response(Ok(IpcResponse::State(safe)));
        assert!(state.daemon_connected);
        assert!(state.engine_safe_mode);
        assert!(state
            .engine_error
            .as_deref()
            .is_some_and(|e| e.contains("safe_mode")));

        let healthy = vela_core::ipc::EngineState {
            safe_mode: false,
            active_backend: "mf-d3d11-zerocopy".to_string(),
            ..Default::default()
        };
        state.apply_engine_state_response(Ok(IpcResponse::State(healthy)));
        assert!(!state.engine_safe_mode);
        assert!(state.engine_error.is_none());

        state.engine_safe_mode = true;
        state.apply_engine_state_response(Err("offline".to_string()));
        assert!(!state.daemon_connected);
        assert!(!state.engine_safe_mode);
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r06_remove_active_entry_cleans_cache_playlists_keeps_user_file() {
        let paths = temp_paths("sl_r06_remove");
        let user_dir = paths.base_dir.join("user_media");
        fs::create_dir_all(&user_dir).unwrap();
        let src = user_dir.join("wall.png");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";
        fs::write(&src, png).unwrap();

        let mut state = UiState::new_with_paths(paths.clone());
        assert_eq!(state.import_paths(std::slice::from_ref(&src)), 1);
        let id = state.library.entries[0].id.clone();
        state.selected_entry_id = Some(id.clone());
        state.active_entry_id = Some(id.clone());

        let cache_dir = state.preview_cache_dir();
        fs::create_dir_all(&cache_dir).unwrap();
        let cached_thumb = cache_dir.join(format!("{}.jpg", safe_preview_stem(&id)));
        fs::write(&cached_thumb, b"thumb").unwrap();

        state.playlist_store = vela_core::playlist::PlaylistStore {
            playlists: vec![vela_core::playlist::Playlist {
                id: "pl1".to_string(),
                name: "PL1".to_string(),
                entry_ids: vec![id.clone()],
                interval: vela_core::playlist::RotationInterval::Every15m,
                shuffle: false,
                schedules: vec![vela_core::playlist::ScheduleRule {
                    label: "Day".to_string(),
                    start_minute: 0,
                    end_minute: 0,
                    entry_ids: vec![id.clone()],
                    days_of_week: Vec::new(),
                }],
            }],
            assignments: vec![vela_core::playlist::MonitorAssignment {
                monitor_name: r"\\.\DISPLAY1".to_string(),
                mode: vela_core::config::DisplayMode::PerMonitor,
                playlist_id: None,
                entry_id: Some(id.clone()),
            }],
        };

        state.remove_entry(&id);
        assert!(state.library.get(&id).is_none());
        assert!(state.selected_entry_id.is_none());
        assert!(state.active_entry_id.is_none());
        assert!(!cached_thumb.exists());
        assert!(state.playlist_store.playlists[0].entry_ids.is_empty());
        assert!(state.playlist_store.playlists[0].schedules.is_empty());
        assert!(state.playlist_store.assignments.is_empty());
        // User source file must remain untouched on disk.
        assert_eq!(fs::read(&src).unwrap(), png);

        // R05 #5 check: real Start engine error is not cleared by offline poll.
        state.engine_error = Some("daemon exited early (exit code 2)".to_string());
        state.apply_engine_state_response(Err("engine unavailable".to_string()));
        assert_eq!(
            state.engine_error.as_deref(),
            Some("daemon exited early (exit code 2)")
        );
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r07_removed_entry_orphan_thumb_cleaned_and_batch_b_images_backfilled() {
        let paths = temp_paths("sl_r07_race");
        let mut state = UiState::new_with_paths(paths.clone());
        let cache_dir = state.preview_cache_dir();
        fs::create_dir_all(&cache_dir).unwrap();

        // 1. Orphan thumbnail returned after remove_entry inside cache_dir must be deleted,
        //    while an external .vela preview outside cache_dir must never be touched.
        let orphan = cache_dir.join("removed-id.jpg");
        fs::write(&orphan, b"orphan").unwrap();
        let external_pkg = paths.base_dir.join("external.vela");
        fs::create_dir_all(&external_pkg).unwrap();
        let ext_preview = external_pkg.join("preview.png");
        fs::write(&ext_preview, b"ext").unwrap();

        let (tx, rx) = mpsc::channel();
        tx.send(ThumbnailResult {
            id: "removed-id".to_string(),
            preview_path: Some(orphan.clone()),
            source_path: paths.base_dir.join("gone.mp4"),
            fps: None,
            width: None,
            height: None,
            file_size_bytes: None,
            ffmpeg_missing: true,
            failed: false,
            error: None,
        })
        .unwrap();
        tx.send(ThumbnailResult {
            id: "removed-ext".to_string(),
            preview_path: Some(ext_preview.clone()),
            source_path: external_pkg.join("bg.png"),
            fps: None,
            width: None,
            height: None,
            file_size_bytes: None,
            ffmpeg_missing: false,
            failed: false,
            error: None,
        })
        .unwrap();
        drop(tx);
        state.thumb_rx = Some(rx);
        state.thumb_running = true;

        // Add an unprobed image (simulating Batch B imported while ffmpeg was missing).
        let img_src = paths.base_dir.join("batch_b.png");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";
        fs::write(&img_src, png).unwrap();
        state.import_paths(&[img_src]);

        state.poll_thumbnails();
        assert!(!orphan.exists(), "orphan cached thumb must be deleted");
        assert!(ext_preview.exists(), "external .vela preview must survive");
        assert!(
            state.thumb_running,
            "Batch B image backfill must start even when thumb_ffmpeg_missing=true"
        );
        // Shutdown cancels thumbnail worker cleanly and clears quickly.
        let started = Instant::now();
        state.shutdown_background_workers();
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r08_inspector_isolation_and_minus_zero_sanitize() {
        let paths = temp_paths("sl_r08_inspector_iso");
        let mut state = UiState::new_with_paths(paths.clone());
        let a_file = paths.base_dir.join("alpha.mp4");
        let b_file = paths.base_dir.join("beta.mp4");
        let valid_mp4 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
        fs::write(&a_file, valid_mp4).unwrap();
        fs::write(&b_file, valid_mp4).unwrap();
        state.import_paths(&[a_file, b_file]);
        assert_eq!(state.library.entries.len(), 2);
        let id_a = state.library.entries[0].id.clone();
        let id_b = state.library.entries[1].id.clone();

        state.select_entry(&id_a);
        state.inspector.title = "  Alpha Edited  ".to_string();
        state.inspector.tags_text = " dark , , neon ".to_string();
        state.inspector.favorite = true;
        state.inspector.volume = -0.0;
        state.inspector.brightness = -0.0;
        state.inspector.sharpness = -0.0;
        state.inspector.speed = f32::NAN;
        state.inspector.contrast = f32::INFINITY;
        state.inspector.saturation = 99.0;
        state.inspector.fit_mode = FitMode::Fit;
        state.commit_inspector();

        let saved_a = state.library.get(&id_a).unwrap();
        assert_eq!(saved_a.title, "Alpha Edited");
        assert_eq!(saved_a.tags, vec!["dark", "neon"]);
        assert!(saved_a.favorite);
        assert_eq!(saved_a.volume, 0.0);
        assert!(!saved_a.volume.is_sign_negative());
        assert!(!saved_a.brightness.is_sign_negative());
        assert!(!saved_a.sharpness.is_sign_negative());
        assert_eq!(saved_a.speed, 1.0);
        assert_eq!(saved_a.contrast, 1.0);
        assert_eq!(saved_a.saturation, 2.0);
        assert_eq!(saved_a.fit_mode, FitMode::Fit);

        let reloaded = LibraryIndex::load(&state.library_index_path()).unwrap();
        let reloaded_a = reloaded.get(&id_a).unwrap();
        assert_eq!(reloaded_a.title, "Alpha Edited");
        assert!(!reloaded_a.brightness.is_sign_negative());

        state.select_entry(&id_b);
        assert_eq!(
            state.inspector.title,
            state.library.get(&id_b).unwrap().title
        );
        assert_eq!(state.inspector.fit_mode, FitMode::Fill);
        assert!(!state.inspector.favorite);
        assert_eq!(state.inspector.saturation, 1.0);

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r08_speed_overdecode_warning_boundaries() {
        use crate::pages::inspector::speed_overdecode_warning;

        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, 2.0, 0),
            None,
            "max_fps = 0 means unlimited and must not warn"
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, 1.0, 60),
            None
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, 1.5, 60),
            Some((90, 60))
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, 2.0, 144),
            None
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 144, 2.0, 240),
            Some((288, 240))
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 0, 2.0, 30),
            None
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Image, 60, 2.0, 30),
            None
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, f32::NAN, 30),
            Some((60, 30))
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, f32::INFINITY, 30),
            Some((60, 30))
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, -5.0, 60),
            None
        );
        assert_eq!(
            speed_overdecode_warning(PackageKind::Video, 60, 999.0, 144),
            None
        );
    }

    #[test]
    fn sl_r08_commit_optimized_file_preserves_existing_on_bad_part() {
        let paths = temp_paths("sl_r08_commit_opt");
        fs::create_dir_all(&paths.base_dir).unwrap();
        let final_out = paths.base_dir.join("clip_opt_display60.mp4");
        let part_out = paths.base_dir.join("clip_opt_display60.part.mp4");
        let old_bytes = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42OLD!";
        fs::write(&final_out, old_bytes).unwrap();

        fs::write(&part_out, b"").unwrap();
        assert!(commit_optimized_file(&part_out, &final_out).is_err());
        assert!(!part_out.exists());
        assert_eq!(fs::read(&final_out).unwrap(), old_bytes);

        fs::write(&part_out, b"not an mp4 file at all").unwrap();
        assert!(commit_optimized_file(&part_out, &final_out).is_err());
        assert!(!part_out.exists());
        assert_eq!(fs::read(&final_out).unwrap(), old_bytes);

        let new_bytes = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomNEW!";
        fs::write(&part_out, new_bytes).unwrap();
        assert!(commit_optimized_file(&part_out, &final_out).is_ok());
        assert!(!part_out.exists());
        assert_eq!(fs::read(&final_out).unwrap(), new_bytes);
        let bak = final_out.with_extension(format!("bak.{}.mp4", std::process::id()));
        assert!(!bak.exists());

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r08_stderr_tail_drainer_caps_large_single_line() {
        let mut payload = vec![b'x'; 512 * 1024];
        payload.extend_from_slice(b"FATAL_END");
        let captured =
            crate::thumbnails::spawn_stderr_tail_drainer(std::io::Cursor::new(payload), 256 * 1024)
                .join()
                .unwrap();
        assert_eq!(captured.len(), 256 * 1024);
        assert!(captured.ends_with(b"FATAL_END"));
        let formatted = format_stderr_tail(&captured);
        assert!(!formatted.is_empty());
        assert!(formatted.len() <= 240);
    }

    #[test]
    fn sl_r08_optimize_remove_source_cancels_and_discards_without_resurrection() {
        let paths = temp_paths("sl_r08_opt_race");
        let mut state = UiState::new_with_paths(paths.clone());
        let a_file = paths.base_dir.join("src_a.mp4");
        let b_file = paths.base_dir.join("src_b.mp4");
        let valid_mp4 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
        fs::write(&a_file, valid_mp4).unwrap();
        fs::write(&b_file, valid_mp4).unwrap();
        state.import_paths(&[a_file, b_file]);
        let id_a = state.library.entries[0].id.clone();
        let id_b = state.library.entries[1].id.clone();

        let opt_dir = paths.cache_dir.join("optimized");
        fs::create_dir_all(&opt_dir).unwrap();
        let managed_out = opt_dir.join("src_a_opt_display60.mp4");
        fs::write(&managed_out, valid_mp4).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        state.optimize_rx = Some(rx);
        state.optimize_cancel = Some(Arc::clone(&cancel));
        state.optimize_worker_active = Some(Arc::new(AtomicBool::new(false)));
        state.optimize_source_id = Some(id_a.clone());
        state.optimize_running = true;

        // Removing an unrelated entry must not cancel the active optimize job.
        state.remove_entry(&id_b);
        assert!(!cancel.load(Ordering::Acquire));

        // Removing the optimize source entry cancels the job and prevents resurrection.
        state.remove_entry(&id_a);
        assert!(cancel.load(Ordering::Acquire));
        tx.send(Ok((
            "A (opt_display60)".to_string(),
            managed_out.clone(),
            60,
        )))
        .unwrap();
        state.poll_optimize_progress();
        assert!(
            !managed_out.exists(),
            "managed orphan output must be removed"
        );
        assert!(state.library.entries.is_empty());
        assert!(!state.optimize_running);
        assert!(state.optimize_source_id.is_none());

        // External output outside cache_dir/optimized must never be deleted on race.
        let ext_out = paths.base_dir.join("external_keep.mp4");
        fs::write(&ext_out, valid_mp4).unwrap();
        let (tx2, rx2) = mpsc::channel();
        state.optimize_rx = Some(rx2);
        state.optimize_source_id = Some("deleted-id".to_string());
        state.optimize_running = true;
        tx2.send(Ok(("Ext".to_string(), ext_out.clone(), 60)))
            .unwrap();
        state.poll_optimize_progress();
        assert!(ext_out.exists(), "external file must never be deleted");

        // Cancelled error for a removed source stays quiet (no bogus error banner).
        state.set_status(String::new(), false);
        let (tx3, rx3) = mpsc::channel();
        state.optimize_rx = Some(rx3);
        state.optimize_source_id = Some("deleted-id".to_string());
        state.optimize_running = true;
        tx3.send(Err("cancelled".to_string())).unwrap();
        state.poll_optimize_progress();
        assert!(!state.status_is_error);

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r08_apply_offline_and_ipc_rejection_mapping() {
        let paths = temp_paths("sl_r08_apply_ipc");
        let mut state = UiState::new_with_paths(paths.clone());
        let a_file = paths.base_dir.join("wall.mp4");
        fs::write(&a_file, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom").unwrap();
        state.import_paths(&[a_file]);
        let id_a = state.library.entries[0].id.clone();
        state.select_entry(&id_a);
        state.inspector.sharpness = 0.75;
        state.ipc = IpcClient::with_pipe_name(format!(
            r"\\.\pipe\vela-sl-r08-missing-{}",
            std::process::id()
        ));

        state.apply_selected_wallpaper();
        assert!(!state.daemon_connected);
        assert!(state.active_entry_id.is_none());
        assert!(state.status_is_error);
        assert_eq!(state.library.get(&id_a).unwrap().sharpness, 0.75);

        assert_eq!(
            map_ipc_ack(Ok(IpcResponse::Error {
                code: "safe_mode".to_string(),
                message: "safe mode active".to_string(),
            })),
            IpcAckOutcome::Rejected("safe_mode: safe mode active".to_string())
        );
        assert_eq!(
            map_ipc_ack(Ok(IpcResponse::Error {
                code: "server_busy".to_string(),
                message: "busy".to_string(),
            })),
            IpcAckOutcome::Rejected("server_busy: busy".to_string())
        );
        assert_eq!(map_ipc_ack(Ok(IpcResponse::Ack)), IpcAckOutcome::Ok);

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r08_optimize_path_case_insensitive_and_display_zero_bounds() {
        let out_dir = Path::new(r"C:\Cache\Optimized");
        let long_stem = "A".repeat(100);
        let src_upper = PathBuf::from(format!(r"C:\CACHE\OPTIMIZED\{long_stem}_OPT_DISPLAY60.mp4"));
        let out = build_optimize_output_path(&src_upper, out_dir, OptimizePreset::MatchDisplay60);
        assert!(
            !out.to_string_lossy()
                .eq_ignore_ascii_case(&src_upper.to_string_lossy()),
            "expected collision guard to emit _copy.mp4, got {}",
            out.display()
        );
        assert!(out.to_string_lossy().ends_with("_copy.mp4"));
        let args_zero =
            build_optimize_video_args(&src_upper, &out, OptimizePreset::MatchDisplay30, (0, 0))
                .unwrap();
        assert!(args_zero.iter().any(|a| a.contains("min(iw\\,2)")));
    }

    #[test]
    fn sl_r08_ffmpeg_install_resets_thumb_ffmpeg_missing() {
        let paths = temp_paths("sl_r08_ff_reset");
        let mut state = UiState::new_with_paths(paths.clone());
        let a_file = paths.base_dir.join("vid.mp4");
        fs::write(&a_file, b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom").unwrap();
        state.import_paths(std::slice::from_ref(&a_file));
        let id_a = state.library.entries[0].id.clone();

        state.thumb_ffmpeg_missing = true;
        state.failed_previews.insert((id_a.clone(), a_file));
        state
            .thumb_errors
            .insert(id_a.clone(), "missing".to_string());
        state.meta_probed_ids.insert(id_a.clone());

        let fake_ff = paths.addons_dir.join("ffmpeg").join("ffmpeg.exe");
        fs::create_dir_all(fake_ff.parent().unwrap()).unwrap();
        fs::write(&fake_ff, b"MZ").unwrap();

        state.refresh_addon_statuses();
        assert!(!state.thumb_ffmpeg_missing);
        assert!(state.failed_previews.is_empty());
        assert!(!state.thumb_errors.contains_key(&id_a));
        assert!(!state.meta_probed_ids.contains(&id_a));
        state.shutdown_background_workers();

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r10_settings_hotkey_bare_key_and_corrupt_config_preserved() {
        let paths = temp_paths("sl_r10_hk_cfg");
        fs::create_dir_all(&paths.base_dir).unwrap();
        let mut cfg = Config::default();
        cfg.general
            .tray_hotkeys
            .insert("pause".to_string(), "Ctrl+Banana".to_string());
        save_config(&paths.config_file, &cfg).unwrap();

        let mut state = UiState::new_with_paths(paths.clone());
        assert!(state.settings.hotkeys_enabled);
        assert_eq!(state.settings.hotkey_pause, "Ctrl+Banana");
        assert!(state.settings.validate_hotkeys().is_err());

        // Saving invalid hotkey (or bare key without modifier) must preserve disk config.
        state.save_settings();
        assert!(state.status_is_error);
        let on_disk = load_config(&paths.config_file).unwrap();
        assert_eq!(
            on_disk
                .general
                .tray_hotkeys
                .get("pause")
                .map(String::as_str),
            Some("Ctrl+Banana")
        );

        state.settings.hotkey_pause = "Space".to_string();
        assert!(state.settings.validate_hotkeys().is_err());
        state.save_settings();
        assert!(state.status_is_error);

        // Disabling hotkeys clears tray_hotkeys cleanly on save.
        state.settings.hotkeys_enabled = false;
        assert!(state.settings.validate_hotkeys().is_ok());
        state.save_settings();
        assert!(!state.status_is_error);
        assert!(load_config(&paths.config_file)
            .unwrap()
            .general
            .tray_hotkeys
            .is_empty());

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r18_addon_worker_race_cancel_and_locate_edge_cases() {
        let paths = temp_paths("sl_r18_addons");
        let mut state = UiState::new_with_paths(paths.clone());

        // 1. Seed existing working ffmpeg.exe and verify invalid locates preserve it untouched.
        let orig_exe = paths.addons_dir.join("ffmpeg").join("ffmpeg.exe");
        fs::create_dir_all(orig_exe.parent().unwrap()).unwrap();
        fs::write(&orig_exe, b"WORKING_FFMPEG_V1").unwrap();

        let empty_exe = paths.base_dir.join("ffmpeg.exe");
        fs::write(&empty_exe, b"").unwrap();
        assert!(state.locate_addon_exe(0, &empty_exe).is_err());
        assert_eq!(fs::read(&orig_exe).unwrap(), b"WORKING_FFMPEG_V1");

        let wrong_name = paths.base_dir.join("notepad.exe");
        fs::write(&wrong_name, b"MZfake").unwrap();
        assert!(state.locate_addon_exe(0, &wrong_name).is_err());
        assert_eq!(fs::read(&orig_exe).unwrap(), b"WORKING_FFMPEG_V1");

        assert!(state
            .locate_addon_exe(0, &paths.base_dir.join("missing.exe"))
            .is_err());
        assert_eq!(fs::read(&orig_exe).unwrap(), b"WORKING_FFMPEG_V1");

        // 2. Valid ffmpeg.exe in Vietnamese / % / [2026] / & / ' directory commits atomically.
        let vn_dir = paths.base_dir.join("Hình nền & 100% [2026] 'test'");
        fs::create_dir_all(&vn_dir).unwrap();
        let vn_exe = vn_dir.join("ffmpeg.exe");
        fs::write(&vn_exe, b"WORKING_FFMPEG_V2").unwrap();
        assert!(state.locate_addon_exe(0, &vn_exe).is_ok());
        assert_eq!(fs::read(&orig_exe).unwrap(), b"WORKING_FFMPEG_V2");
        assert!(!paths
            .addons_dir
            .join("ffmpeg")
            .join("ffmpeg.exe.part")
            .exists());

        // 3. start_addon_setup must refuse spawning a second worker while old worker flag is still active
        //    even after cancel_addon_setup cleared addon_running/addon_rx.
        let active_flag = Arc::new(AtomicBool::new(true));
        state.addon_worker_active = Some(Arc::clone(&active_flag));
        state.thumb_ffmpeg_missing = true;
        state.cancel_addon_setup();
        assert!(!state.addon_running);
        assert!(state.thumb_ffmpeg_missing);
        assert_eq!(state.addon_setup_status, Some(AddonProgress::Cancelled));

        state.start_addon_setup(true);
        assert!(
            !state.addon_running,
            "start_addon_setup must respect addon_worker_active"
        );
        assert!(state.addon_rx.is_none());

        active_flag.store(false, Ordering::Release);
        state.shutdown_background_workers();
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn sl_r19_ui_instance_lock_and_dirty_update_repo_guards() {
        let paths = temp_paths("sl_r19_lock_repo");
        let lock_path = paths.base_dir.join("vela-ui.lock");

        let lock1 = try_acquire_ui_instance_lock(&lock_path)
            .unwrap()
            .expect("first lock should succeed");
        assert!(
            try_acquire_ui_instance_lock(&lock_path).unwrap().is_none(),
            "second concurrent lock must return None"
        );
        drop(lock1);
        let lock3 = try_acquire_ui_instance_lock(&lock_path)
            .unwrap()
            .expect("lock after drop should succeed");
        drop(lock3);

        let mut state = UiState::new_with_paths(paths.clone());
        for bad_repo in ["../a", "a/b?x=1", "a b/c", "https://github.com/a/b"] {
            state.update_repo_draft = bad_repo.to_string();
            assert!(
                state.save_update_repo().is_err(),
                "dirty repo should be rejected: {bad_repo}"
            );
            state.config.general.update_repo = Some(bad_repo.to_string());
            assert_eq!(
                state.configured_update_repo(),
                None,
                "configured_update_repo must reject dirty slug: {bad_repo}"
            );
        }

        // Shutdown cleanly detaches update/meta receivers and clears running flags.
        let (_utx, urx) = mpsc::channel();
        let (_mtx, mrx) = mpsc::channel();
        state.update_check_rx = Some(urx);
        state.update_check_running = true;
        state.boost_meta_rx = Some(mrx);
        state.shutdown_background_workers();
        assert!(state.update_check_rx.is_none());
        assert!(!state.update_check_running);
        assert!(state.boost_meta_rx.is_none());

        // Same-source optimize refusal must be localized in VI mode.
        state.set_language(Language::Vi);
        assert_eq!(
            state.catalog.t("library.optimize_same_file"),
            "Không thể ghi đè trực tiếp lên tệp video gốc."
        );
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn catalog_ui_state_install_downloading_apply_remove_and_cleanup() {
        let paths = temp_paths("catalog_ui_state");
        let mut state = UiState::new_with_paths(paths.clone());

        // Default catalog repo is preconfigured, zero network at boot, and clearing disables it.
        assert_eq!(
            state.configured_catalog_repo().as_deref(),
            Some(vela_core::config::DEFAULT_CATALOG_REPO)
        );
        assert!(!state.remote_catalog_fetching);
        state.remote_catalog_repo_draft = "../bad-repo".to_string();
        assert!(state.save_catalog_repo().is_err());
        state.remote_catalog_repo_draft.clear();
        assert!(state.save_catalog_repo().is_ok());
        assert!(state.configured_catalog_repo().is_none());
        let reloaded = load_config(&paths.config_file).unwrap();
        assert_eq!(reloaded.general.catalog_repo.as_deref(), Some(""));

        // Offline cache fallback loads manifest without network.
        let cat_paths = state.catalog_paths();
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom";
        let item = CatalogItem {
            id: "rain-city".to_string(),
            title_en: "Rain City".to_string(),
            title_vi: "Phố mưa".to_string(),
            kind: PackageKind::Video,
            resolution: "1920x1080".to_string(),
            fps: 60,
            duration_sec: 10.0,
            has_audio: false,
            size_bytes: mp4.len() as u64,
            sha256: vela_core::addons::sha256_hex(mp4),
            download_url: "https://github.com/o/r/releases/download/v1/rain.mp4".to_string(),
            preview_url: "https://github.com/o/r/releases/download/v1/rain.jpg".to_string(),
            preview_video_url: None,
            preview_video_bytes: None,
            tags: vec!["rain".to_string()],
            license: "CC0".to_string(),
        };
        let manifest = CatalogManifest {
            schema_version: 1,
            items: vec![item.clone()],
        };
        vela_core::catalog::save_catalog_cache(&cat_paths.cache_file, &manifest).unwrap();
        state.open_catalog_page();
        assert!(state.remote_catalog_loaded_from_cache);
        assert_eq!(state.filtered_catalog_items().len(), 1);
        assert_eq!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Install
        );

        // Downloading state reflects byte progress and blocks overlapping install worker.
        let active = Arc::new(AtomicBool::new(true));
        state.remote_catalog_install_active = Some(Arc::clone(&active));
        state.remote_catalog_install_id = Some(item.id.clone());
        state.remote_catalog_install_downloaded = 8;
        state.remote_catalog_install_total = item.size_bytes;
        state.remote_catalog_install_stage = "download".to_string();
        assert!(matches!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Downloading {
                downloaded: 8,
                total,
                ..
            } if total == item.size_bytes
        ));
        assert!(state.is_remote_catalog_install_busy());

        // Cancel cleans .part files and returns card to Install.
        fs::create_dir_all(&cat_paths.media_dir).unwrap();
        let part = cat_paths.media_dir.join("rain-city.mp4.part");
        fs::write(&part, b"partial").unwrap();
        state.cancel_catalog_install();
        active.store(false, Ordering::Release);
        assert!(!part.exists());
        assert_eq!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Install
        );

        // Installed valid MP4 transitions to Apply; missing or removed returns to Install.
        let media = cat_paths.media_path_for("rain-city");
        fs::write(&media, mp4).unwrap();
        let entry = state
            .library
            .upsert_catalog_media_entry(CatalogMediaImport {
                catalog_id: "rain-city".to_string(),
                title: "Rain City".to_string(),
                source_path: media.clone(),
                preview_path: None,
                fps: 60,
                dimensions: Some((1920, 1080)),
                tags: vec!["rain".to_string()],
            })
            .unwrap();
        assert_eq!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Apply {
                entry_id: entry.id.clone()
            }
        );

        fs::remove_file(&media).unwrap();
        state.library.refresh_missing_flags();
        assert_eq!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Install
        );

        fs::write(&media, mp4).unwrap();
        state.library.refresh_missing_flags();
        assert!(matches!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Apply { .. }
        ));
        state.remove_entry(&entry.id);
        assert_eq!(
            state.catalog_item_action_state(&item),
            CatalogActionState::Install
        );

        // Shutdown cleans leftover .part files and detaches receivers.
        fs::write(&part, b"stale").unwrap();
        state.shutdown_background_workers();
        assert!(!part.exists());
        assert!(state.remote_catalog_fetch_rx.is_none());
        assert!(state.remote_catalog_install_rx.is_none());

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn upscale_ui_state_idle_to_completed_auto_apply_and_corrupt_rejected() {
        let paths = temp_paths("upscale_ui");
        let mut state = UiState::new_with_paths(paths.clone());
        state.ipc = IpcClient::with_pipe_name(format!(
            r"\\.\pipe\vela-upscale-ui-test-{}",
            std::process::id()
        ));
        assert!(!state.is_upscale_worker_busy());
        assert!(state.upscale_auto_apply);

        let src_dir = paths.base_dir.join("media");
        fs::create_dir_all(&src_dir).unwrap();
        let src_mp4 = src_dir.join("clip.mp4");
        let out_mp4 = src_dir.join("clip [2K].mp4");
        let bad_mp4 = src_dir.join("corrupt [2K].mp4");
        let mut valid_mp4 = vec![0u8; 32];
        valid_mp4[4..8].copy_from_slice(b"ftyp");
        fs::write(&src_mp4, &valid_mp4).unwrap();
        fs::write(&out_mp4, &valid_mp4).unwrap();
        fs::write(&bad_mp4, b"garbage").unwrap();
        let src_entry = state.library.import_media_file(&src_mp4, None).unwrap();
        state.select_entry(&src_entry.id);

        // Corrupt output must never enter LibraryIndex.
        let (tx_bad, rx_bad) = mpsc::channel();
        state.upscale_rx = Some(rx_bad);
        state.upscale_running = true;
        assert!(state.is_upscale_worker_busy());
        tx_bad
            .send(UpscaleEvent::Progress(UpscaleProgress::Completed(bad_mp4)))
            .unwrap();
        state.poll_upscale_progress();
        assert!(!state.is_upscale_worker_busy());
        assert_eq!(state.library.entries.len(), 1);
        assert!(state.upscale_last_error.is_some());

        // Valid Idle -> Upscaling -> Completed + AutoApply imports and selects the new entry.
        let (tx, rx) = mpsc::channel();
        state.upscale_rx = Some(rx);
        state.upscale_running = true;
        tx.send(UpscaleEvent::Progress(UpscaleProgress::Upscaling {
            done_frames: 5,
            total_frames: 10,
        }))
        .unwrap();
        state.poll_upscale_progress();
        assert_eq!(state.upscale_done_frames, 5);
        assert_eq!(state.upscale_total_frames, 10);

        tx.send(UpscaleEvent::Progress(UpscaleProgress::Completed(out_mp4)))
            .unwrap();
        state.poll_upscale_progress();
        assert!(!state.is_upscale_worker_busy());
        assert_eq!(state.library.entries.len(), 2);
        let selected = state.selected_entry_id.clone().unwrap();
        assert_ne!(selected, src_entry.id);
        let entry = state.library.get(&selected).unwrap();
        assert!(entry.source_path.ends_with("clip [2K].mp4"));
        assert!(state.library_index_path().is_file());

        // Shutdown cleans leftover temp upscale_* directory.
        let leftover_dir = paths.base_dir.join("temp").join("upscale_stale_1");
        fs::create_dir_all(&leftover_dir).unwrap();
        state.shutdown_background_workers();
        assert!(!leftover_dir.exists());

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn flush_graphics_writes_config_before_reload_and_tracks_live_engine_renderer() {
        let paths = temp_paths("graphics_flush");
        let mut state = UiState::new_with_paths(paths.clone());
        state.settings.renderer = RendererBackend::Vulkan;
        state.settings.gpu_preference = "rtx 3060".to_string();
        // Leave unrelated draft dirty to ensure only graphics fields flush here.
        state.settings.max_fps = 144;

        let flushed = state.flush_pending_graphics_config_if_dirty().unwrap();
        assert!(flushed);
        let disk = load_config(&paths.config_file).unwrap();
        assert_eq!(disk.graphics.renderer, RendererBackend::Vulkan);
        assert_eq!(disk.graphics.gpu_preference, "rtx 3060");
        assert_eq!(disk.performance.max_fps, 60);
        assert!(!state.flush_pending_graphics_config_if_dirty().unwrap());

        state.apply_engine_state_response(Ok(IpcResponse::State(vela_core::ipc::EngineState {
            active_backend: "ffmpeg-pipe (d3d11va)".to_string(),
            renderer_backend: "vulkan".to_string(),
            adapter_name: "NVIDIA GeForce RTX 3060".to_string(),
            source_video_fps: Some(100.0),
            effective_max_fps: Some(120),
            ..Default::default()
        })));
        assert_eq!(state.engine_renderer_backend.as_deref(), Some("vulkan"));
        assert_eq!(
            state.engine_adapter_name.as_deref(),
            Some("NVIDIA GeForce RTX 3060")
        );
        assert_eq!(
            state.engine_active_backend.as_deref(),
            Some("ffmpeg-pipe (d3d11va)")
        );
        assert_eq!(state.engine_source_video_fps, Some(100.0));
        assert_eq!(state.engine_effective_max_fps, Some(120));

        state.apply_engine_state_response(Err("offline".to_string()));
        assert!(state.engine_renderer_backend.is_none());
        assert!(state.engine_adapter_name.is_none());
        assert!(state.engine_active_backend.is_none());
        assert!(state.engine_source_video_fps.is_none());
        assert!(state.engine_effective_max_fps.is_none());
        assert!(!state.engine_unlimited_fps);
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn settings_form_roundtrips_match_video_fps_and_300_cap() {
        let mut cfg = Config::default();
        assert!(cfg.performance.match_video_fps);
        assert!(!cfg.performance.unlimited_fps);
        cfg.performance.match_video_fps = false;
        cfg.performance.unlimited_fps = true;
        cfg.performance.max_fps = 300;
        let form = SettingsForm::from_config(&cfg);
        assert!(!form.match_video_fps);
        assert!(form.unlimited_fps);
        assert_eq!(form.max_fps, 300);
        let mut out = Config::default();
        form.apply_to_config(&mut out);
        out.normalize();
        assert!(!out.performance.match_video_fps);
        assert!(out.performance.unlimited_fps);
        assert_eq!(out.performance.max_fps, 300);
    }

    #[test]
    fn catalog_preview_validator_decodes_part_extension_via_magic_bytes() {
        let paths = temp_paths("catalog_preview_part");
        let cat_paths = CatalogPaths::from_base_dir(&paths.base_dir);
        let jpg_part = cat_paths.previews_dir.join("demo.jpg.part");
        fs::create_dir_all(&cat_paths.previews_dir).unwrap();
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([40, 120, 200]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Jpeg).unwrap();
        fs::write(&jpg_part, cursor.into_inner()).unwrap();

        // Regression: `image::open` fails on `.part`, whereas content sniffing succeeds.
        assert!(image::open(&jpg_part).is_err());
        assert!(validate_staged_preview_image(&jpg_part).is_ok());

        // Corrupt bytes written into a `.jpg.part` file must still be rejected.
        let bad_part = cat_paths.previews_dir.join("bad.jpg.part");
        fs::write(&bad_part, b"not-a-jpeg").unwrap();
        assert!(validate_staged_preview_image(&bad_part).is_err());

        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn bidirectional_scale_auto_resets_same_tier_and_gates_addons() {
        let paths = temp_paths("bidir_scale_ui");
        let mut state = UiState::new_with_paths(paths.clone());
        let vid_4k = paths.base_dir.join("v4k.mp4");
        let vid_1080 = paths.base_dir.join("v1080.mp4");
        let mut mp4 = vec![0u8; 32];
        mp4[4..8].copy_from_slice(b"ftyp");
        fs::write(&vid_4k, &mp4).unwrap();
        fs::write(&vid_1080, &mp4).unwrap();

        let e4k = state.library.import_media_file(&vid_4k, None).unwrap();
        let e1080 = state.library.import_media_file(&vid_1080, None).unwrap();
        if let Some(e) = state.library.get_mut(&e4k.id) {
            e.width = Some(3840);
            e.height = Some(2160);
        }
        if let Some(e) = state.library.get_mut(&e1080.id) {
            e.width = Some(1920);
            e.height = Some(1080);
        }

        // Switching from 4K (target 1080p downscale) to a 1080p video auto-resets target to Off.
        state.select_entry(&e4k.id);
        state.upscale_target = UpscaleTarget::Fhd1080p;
        state.select_entry(&e1080.id);
        assert_eq!(state.upscale_target, UpscaleTarget::Off);

        // Boost output_res also auto-resets when video dims match the chosen tier.
        state.boost_output_res = BoostOutputResolution::Fhd1080p;
        state.sync_boost_output_res_for_dims((1920, 1080));
        assert_eq!(state.boost_output_res, BoostOutputResolution::Source);

        // Only ffmpeg installed: Downscale-only passes, Upscale-only fails, RIFE fails.
        state.addon_statuses = vec![
            AddonStatus::InstalledSystem {
                path: PathBuf::from("ffmpeg.exe"),
            },
            AddonStatus::Missing,
            AddonStatus::Missing,
        ];
        assert!(state.addons_ready_for_boost_plan(false, Some(ScaleDirection::Downscale)));
        assert!(!state.addons_ready_for_boost_plan(false, Some(ScaleDirection::Upscale)));
        assert!(!state.addons_ready_for_boost_plan(true, Some(ScaleDirection::Downscale)));
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn settings_form_roundtrips_ui_appearance_config() {
        let mut cfg = Config::default();
        cfg.ui.background_mode = UiBackgroundMode::CustomImage;
        cfg.ui.custom_background_path = Some("  C:/wall/bg.png  ".to_string());
        cfg.ui.glass_opacity = 62;
        cfg.ui.blur_strength = 18;
        cfg.ui.scrim_opacity = 72;
        cfg.ui.reduce_transparency = true;

        let mut form = SettingsForm::from_config(&cfg);
        assert_eq!(form.ui_background_mode, UiBackgroundMode::CustomImage);
        assert_eq!(form.ui_glass_opacity, 62);
        assert_eq!(form.ui_blur_strength, 18);
        assert_eq!(form.ui_scrim_opacity, 72);
        assert!(form.ui_reduce_transparency);

        form.ui_glass_opacity = 5;
        form.ui_blur_strength = 99;
        form.ui_scrim_opacity = 250;
        let mut out = Config::default();
        form.apply_to_config(&mut out);
        assert_eq!(out.ui.background_mode, UiBackgroundMode::CustomImage);
        assert_eq!(
            out.ui.custom_background_path.as_deref(),
            Some("C:/wall/bg.png")
        );
        assert_eq!(out.ui.glass_opacity, 40);
        assert_eq!(out.ui.blur_strength, 24);
        assert_eq!(out.ui.scrim_opacity, 95);
        assert!(out.ui.reduce_transparency);
    }

    #[test]
    fn round1_sidebar_toggles_preserve_ui_preview_and_settings_drafts() {
        let paths = temp_paths("round1_ui_preview");
        let mut state = UiState::new_with_paths(paths.clone());
        let defaults = Config::default();

        state.settings.max_fps = 144;
        state.settings.ui_background_mode = UiBackgroundMode::CustomImage;
        state.settings.ui_custom_background_path = "C:/unsaved/bg.png".to_string();
        state.settings.ui_blur_strength = 22;
        state.settings.ui_scrim_opacity = 30;
        state.settings.ui_glass_opacity = 48;
        state.settings.ui_reduce_transparency = false;
        state.apply_ui_appearance_preview();

        state.set_theme(ThemeMode::Light);
        state.set_language(Language::Vi);
        state.cycle_ui_background_mode();

        let disk = load_config(&paths.config_file).unwrap();
        assert_eq!(disk.general.theme, vela_core::config::UiTheme::Light);
        assert_eq!(disk.general.language, Language::Vi);
        assert_eq!(disk.ui.background_mode, UiBackgroundMode::SyncWallpaper);
        assert_eq!(disk.ui.custom_background_path, None);
        assert_eq!(disk.ui.blur_strength, defaults.ui.blur_strength);
        assert_eq!(disk.ui.scrim_opacity, defaults.ui.scrim_opacity);
        assert_eq!(disk.ui.glass_opacity, defaults.ui.glass_opacity);
        assert_eq!(disk.performance.max_fps, defaults.performance.max_fps);
        assert_eq!(state.settings.max_fps, 144);
        assert_eq!(
            state.effective_ui_config().background_mode,
            UiBackgroundMode::SyncWallpaper
        );
        assert_eq!(state.effective_ui_config().blur_strength, 22);

        // No persisted custom image -> SyncWallpaper cycles back to Solid and shows hint.
        state.cycle_ui_background_mode();
        let disk_after = load_config(&paths.config_file).unwrap();
        assert_eq!(disk_after.ui.background_mode, UiBackgroundMode::Solid);
        assert_eq!(disk_after.ui.custom_background_path, None);
        assert!(!state.status_is_error);
        assert_eq!(
            state.status_message.as_deref(),
            Some(state.catalog.t("common.backdrop_custom_hint"))
        );

        // Locked config must error before emitting any hint.
        state.config.ui.background_mode = UiBackgroundMode::SyncWallpaper;
        state.config_locked = true;
        state.status_message = None;
        state.status_is_error = false;
        state.cycle_ui_background_mode();
        assert!(state.status_is_error);
        assert_ne!(
            state.status_message.as_deref(),
            Some(state.catalog.t("common.backdrop_custom_hint"))
        );

        // Saving persists preview edits and clears ui_preview override.
        state.config_locked = false;
        state.settings.ui_background_mode = UiBackgroundMode::CustomImage;
        state.settings.ui_custom_background_path = "C:/saved/bg.png".to_string();
        state.save_settings();
        assert!(state.ui_preview.is_none());
        let saved = load_config(&paths.config_file).unwrap();
        assert_eq!(saved.ui.background_mode, UiBackgroundMode::CustomImage);
        assert_eq!(
            saved.ui.custom_background_path.as_deref(),
            Some("C:/saved/bg.png")
        );
        assert_eq!(saved.ui.blur_strength, 22);
        let _ = fs::remove_dir_all(&paths.base_dir);
    }

    #[test]
    fn round2_boost_initial_stage_distinguishes_upscale_downscale_and_fps() {
        assert_eq!(
            resolve_boost_initial_stage(false, BoostOutputResolution::Uhd4K, Some((1920, 1080))),
            "extract"
        );
        assert_eq!(
            resolve_boost_initial_stage(false, BoostOutputResolution::Fhd1080p, Some((3840, 2160))),
            "downscale"
        );
        assert_eq!(
            resolve_boost_initial_stage(true, BoostOutputResolution::Fhd1080p, Some((3840, 2160))),
            "extract"
        );
        assert_eq!(
            resolve_boost_initial_stage(false, BoostOutputResolution::Uhd4K, None),
            "extract"
        );
    }

    #[test]
    fn round3_discard_ui_preview_and_busy_guards_for_cache_and_addons() {
        let paths = temp_paths("round3_guards");
        let mut state = UiState::new_with_paths(paths.clone());

        state.settings.ui_background_mode = UiBackgroundMode::CustomImage;
        state.settings.ui_custom_background_path = "C:/unsaved/test.png".to_string();
        state.settings.ui_blur_strength = 23;
        state.settings.ui_reduce_transparency = true;
        state.apply_ui_appearance_preview();
        assert!(state.ui_preview.is_some());

        state.discard_ui_appearance_preview();
        assert!(state.ui_preview.is_none());
        assert_eq!(
            state.effective_ui_config().background_mode,
            state.config.ui.background_mode
        );
        assert_eq!(
            state.settings.ui_custom_background_path,
            state
                .config
                .ui
                .custom_background_path
                .clone()
                .unwrap_or_default()
        );
        assert_eq!(
            state.settings.ui_blur_strength,
            state.config.ui.blur_strength
        );
        assert_eq!(
            state.settings.ui_reduce_transparency,
            state.config.ui.reduce_transparency
        );

        let boost_dir = state.boost_cache_dir();
        fs::create_dir_all(&boost_dir).unwrap();
        let boost_file = boost_dir.join("active.mp4");
        fs::write(&boost_file, b"keep-me").unwrap();

        let fake_addon = paths.addons_dir.join("ffmpeg").join("ffmpeg.exe");
        fs::create_dir_all(fake_addon.parent().unwrap()).unwrap();
        fs::write(&fake_addon, b"keep-bin").unwrap();

        let flag = Arc::new(AtomicBool::new(true));
        state.boost_worker_active = Some(Arc::clone(&flag));
        assert!(state.is_media_tool_busy());

        state.clear_cache_dir(&boost_dir);
        assert!(boost_file.exists());
        state.remove_addon_by_index(0);
        assert!(fake_addon.exists());
        assert!(state.locate_addon_exe(0, &fake_addon).is_err());

        flag.store(false, Ordering::Release);
        assert!(!state.is_media_tool_busy());
        state.clear_cache_dir(&boost_dir);
        assert!(!boost_file.exists());
        let _ = fs::remove_dir_all(&paths.base_dir);
    }
}
