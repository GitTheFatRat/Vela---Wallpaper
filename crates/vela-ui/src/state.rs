use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;

use vela_core::addons::{
    default_runtime_specs, detect_addon_status_for_mode, download_url_to_file_with_progress,
    extract_zip_file_safely_strip_root, local_addon_path, remove_addon, resolve_release_live,
    sha256_file_hex, AddonKind, AddonProgress, AddonSpec, AddonStatus, ChecksumSource,
    ResolvedReleaseAsset,
};
use vela_core::boost::{
    build_optimize_output_path, build_optimize_video_args, BoostFactor, BoostJob, BoostJobState,
    BoostOutputResolution, BoostSharpen, OptimizePreset, TargetFpsMode,
};
use vela_core::config::{
    load_config, save_config, Config, DisplayMode, FitMode, Language, PauseMode, RendererBackend,
    TaskbarStyle,
};
use vela_core::diagnostics::{
    build_system_report, clear_dir_contents, dir_size_bytes, SystemReportInput,
};
use vela_core::i18n::Catalog;
use vela_core::ipc::{IpcRequest, IpcResponse, PlaybackParams};
use vela_core::library::{export_package_dir, LibraryEntry, LibraryIndex};
use vela_core::package::PackageKind;
use vela_core::paths::{resolve_app_paths_with_config, AppPaths};
use vela_core::playlist::PlaylistStore;

use crate::boost_runner::{
    spawn_boost_meta_probe, spawn_boost_worker, BoostEvent, BoostRunRequest, BoostSourceMeta,
};
use crate::ipc_client::{IpcClient, ENGINE_EXE_MISSING_SENTINEL};
use crate::theme::ThemeMode;
use crate::thumbnails::{
    load_preview_color_image, safe_preview_stem, spawn_thumbnail_worker, ThumbnailResult,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavPage {
    #[default]
    Library,
    Playlists,
    Displays,
    Performance,
    Graphics,
    Addons,
    Diagnostics,
}

impl NavPage {
    pub const ALL: [Self; 7] = [
        Self::Library,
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
            Self::Playlists => "nav.playlists",
            Self::Displays => "nav.displays",
            Self::Performance => "nav.performance",
            Self::Graphics => "nav.graphics",
            Self::Addons => "nav.addons",
            Self::Diagnostics => "nav.diagnostics",
        }
    }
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
    pub max_fps: u32,
    pub occlusion_fps: u32,
    pub battery_pause: bool,
    pub battery_saver_pause: bool,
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
}

impl SettingsForm {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            display_mode: cfg.display.mode,
            fit_mode: cfg.display.fit_mode,
            crossfade_ms: cfg.display.crossfade_ms,
            pause_mode: cfg.performance.pause_mode,
            adaptive_fps: cfg.performance.adaptive_fps,
            max_fps: cfg.performance.max_fps,
            occlusion_fps: cfg.performance.occlusion_fps,
            battery_pause: cfg.performance.battery_pause,
            battery_saver_pause: cfg.performance.battery_saver_pause,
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
        }
    }

    pub fn apply_to_config(&self, cfg: &mut Config) {
        cfg.display.mode = self.display_mode;
        cfg.display.fit_mode = self.fit_mode;
        cfg.display.crossfade_ms = self.crossfade_ms;

        cfg.performance.pause_mode = self.pause_mode;
        cfg.performance.adaptive_fps = self.adaptive_fps;
        cfg.performance.max_fps = self.max_fps;
        cfg.performance.occlusion_fps = self.occlusion_fps;
        cfg.performance.battery_pause = self.battery_pause;
        cfg.performance.battery_saver_pause = self.battery_saver_pause;
        cfg.performance.process_blacklist = self.process_blacklist.clone();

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

        cfg.normalize();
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

pub struct UiState {
    pub paths: AppPaths,
    pub page: NavPage,
    pub theme: ThemeMode,
    pub catalog: Catalog,
    pub config: Config,
    pub settings: SettingsForm,
    pub library: LibraryIndex,
    pub playlist_store: PlaylistStore,
    pub new_playlist_name: String,
    pub selected_entry_id: Option<String>,
    pub active_entry_id: Option<String>,
    pub inspector: InspectorDraft,
    pub search_query: String,
    pub active_tag: Option<String>,
    pub favorites_only: bool,
    pub daemon_connected: bool,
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
    pub thumb_ffmpeg_missing: bool,
    pub preview_textures: HashMap<String, (PathBuf, egui::TextureHandle)>,
    pub failed_previews: HashSet<(String, PathBuf)>,
    pub thumb_errors: HashMap<String, String>,
    pub engine_active_backend: Option<String>,
    pub last_engine_poll: Option<Instant>,
    pub last_params_ipc_sent: Option<Instant>,
    pub windows_transparency_enabled: Option<bool>,
    pub optimize_preset: OptimizePreset,
    pub optimize_rx: Option<Receiver<OptimizeResult>>,
    pub optimize_running: bool,
}

impl Drop for UiState {
    fn drop(&mut self) {
        if let Some(ref cancel) = self.boost_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.addon_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn default_app_paths() -> AppPaths {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let app_data_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Vela"))
        .unwrap_or_else(|| exe_dir.clone());
    resolve_app_paths_with_config(
        &exe_dir,
        &app_data_dir,
        cfg!(feature = "single-file-portable"),
    )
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

fn run_optimize_ffmpeg(
    ffmpeg_exe: &Path,
    args: &[String],
    part_out: &Path,
    final_out: &Path,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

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
    let stderr_handle = child.stderr.take().map(|err| {
        thread::spawn(move || {
            let mut tail = Vec::new();
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                tail.push(line);
                if tail.len() > 8 {
                    tail.remove(0);
                }
            }
            tail
        })
    });
    let status = child.wait().map_err(|e| format!("wait ffmpeg: {e}"))?;
    let tail = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() {
        let _ = std::fs::remove_file(part_out);
        let detail = if tail.is_empty() {
            format!("exit {status}")
        } else {
            tail.join(" | ")
        };
        return Err(detail);
    }
    if final_out.exists() {
        let _ = std::fs::remove_file(final_out);
    }
    std::fs::rename(part_out, final_out).map_err(|e| {
        let _ = std::fs::remove_file(part_out);
        format!("commit optimized copy: {e}")
    })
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
            new_playlist_name: String::new(),
            selected_entry_id: None,
            active_entry_id: None,
            inspector: InspectorDraft::default(),
            search_query: String::new(),
            active_tag: None,
            favorites_only: false,
            daemon_connected: false,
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
            boost_factor: BoostFactor::X2,
            boost_target_mode: TargetFpsMode::Fps60,
            boost_custom_fps_text: "60".to_string(),
            boost_output_res: BoostOutputResolution::MatchDisplay,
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
            thumb_ffmpeg_missing: false,
            preview_textures: HashMap::new(),
            failed_previews: HashSet::new(),
            thumb_errors: HashMap::new(),
            engine_active_backend: None,
            last_engine_poll: None,
            last_params_ipc_sent: None,
            windows_transparency_enabled: None,
            optimize_preset: OptimizePreset::default(),
            optimize_rx: None,
            optimize_running: false,
        };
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
        self.theme = theme;
        if self.config_locked {
            let msg = self
                .catalog
                .t_args("error.state_file_locked", &[("file", "config.toml")]);
            self.set_status(msg, true);
            return;
        }
        self.config.general.theme = match theme {
            ThemeMode::Dark => vela_core::config::UiTheme::Dark,
            ThemeMode::Light => vela_core::config::UiTheme::Light,
        };
        if let Err(err) = save_config(&self.paths.config_file, &self.config) {
            self.set_status(err.to_string(), true);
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
        self.config.general.language = language;
        if let Err(err) = save_config(&self.paths.config_file, &self.config) {
            self.set_status(err.to_string(), true);
            return;
        }
        match self.ipc.send(&IpcRequest::ApplyConfig) {
            Ok(_) => self.daemon_connected = true,
            Err(_) => self.daemon_connected = false,
        }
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
        }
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
        let missing: Vec<LibraryEntry> = self
            .library
            .entries
            .iter()
            .filter(|e| {
                !e.missing
                    && matches!(e.kind, PackageKind::Video | PackageKind::Image)
                    && e.preview_path.as_ref().is_none_or(|p| !p.is_file())
            })
            .cloned()
            .collect();
        self.enqueue_thumbnails(missing);
    }

    pub fn enqueue_thumbnails(&mut self, entries: Vec<LibraryEntry>) {
        if entries.is_empty() || self.thumb_running {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.thumb_rx = Some(rx);
        self.thumb_running = true;
        spawn_thumbnail_worker(
            entries,
            self.paths.addons_dir.clone(),
            self.preview_cache_dir(),
            self.paths.portable,
            tx,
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
            }
        }
        if dirty {
            let _ = self.save_library();
        }
        if closed {
            self.thumb_rx = None;
            self.thumb_running = false;
        }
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
            self.preview_textures.remove(id);
            self.failed_previews.retain(|(k, _)| k != id);
            self.thumb_errors.remove(id);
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
                if v.is_finite() {
                    v.clamp(lo, hi)
                } else {
                    def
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

    pub fn notify_engine_playlists_saved(&mut self) {
        if self.daemon_connected && self.ipc.send(&IpcRequest::ApplyConfig).is_err() {
            self.daemon_connected = false;
            self.engine_active_backend = None;
        }
        self.set_status(self.catalog.t("playlists.saved").to_string(), false);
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

        if let Err(reason) = self.ipc.ensure_engine_running(Duration::from_secs(2)) {
            self.daemon_connected = false;
            self.engine_active_backend = None;
            let msg = if reason == ENGINE_EXE_MISSING_SENTINEL {
                self.catalog.t("common.engine_exe_missing").to_string()
            } else {
                self.catalog
                    .t_args("common.engine_start_failed", &[("reason", &reason)])
            };
            self.set_status(msg, true);
            return;
        }

        let params = self.current_playback_params();
        match self.ipc.send(&IpcRequest::SetActiveWallpaper {
            entry_id: id.clone(),
            source_path,
            params: Some(params),
        }) {
            Ok(IpcResponse::Error { message, .. }) => {
                self.daemon_connected = true;
                self.set_status(message, true);
            }
            Ok(_) => {
                self.daemon_connected = true;
                self.active_entry_id = Some(id);
                self.last_params_ipc_sent = Some(Instant::now());
                self.set_status(self.catalog.t("library.applied_online").to_string(), false);
            }
            Err(_) => {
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
        if let Err(err) = self.ipc.send(&IpcRequest::UpdatePlaybackParams(params)) {
            self.daemon_connected = false;
            self.engine_active_backend = None;
            let msg = self
                .catalog
                .t_args("library.params_ipc_failed", &[("reason", &err)]);
            self.set_status(msg, true);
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

    pub fn refresh_engine_state(&mut self, force: bool) {
        if !force {
            if let Some(last) = self.last_engine_poll {
                if last.elapsed() < Duration::from_secs(3) {
                    return;
                }
            }
        }
        self.last_engine_poll = Some(Instant::now());
        match self.ipc.send(&IpcRequest::GetState) {
            Ok(IpcResponse::State(engine)) => {
                self.daemon_connected = true;
                self.engine_active_backend =
                    (!engine.active_backend.is_empty()).then_some(engine.active_backend);
            }
            Ok(_) => {
                self.daemon_connected = true;
            }
            Err(_) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
            }
        }
    }

    pub fn start_engine(&mut self) {
        match self.ipc.ensure_engine_running(Duration::from_secs(2)) {
            Ok(()) => {
                self.refresh_engine_state(true);
                self.set_status(self.catalog.t("common.engine_running").to_string(), false);
            }
            Err(reason) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
                let msg = if reason == ENGINE_EXE_MISSING_SENTINEL {
                    self.catalog.t("common.engine_exe_missing").to_string()
                } else {
                    self.catalog
                        .t_args("common.engine_start_failed", &[("reason", &reason)])
                };
                self.set_status(msg, true);
            }
        }
    }

    pub fn stop_engine(&mut self) {
        match self.ipc.send(&IpcRequest::Shutdown) {
            Ok(_) => {
                self.daemon_connected = false;
                self.engine_active_backend = None;
                self.set_status(self.catalog.t("common.engine_offline").to_string(), false);
            }
            Err(err) => {
                let msg = self
                    .catalog
                    .t_args("common.engine_stop_failed", &[("reason", &err)]);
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
        self.refresh_windows_transparency();
        self.settings.apply_to_config(&mut self.config);
        if let Err(err) = save_config(&self.paths.config_file, &self.config) {
            self.set_status(err.to_string(), true);
            return;
        }
        match self.ipc.send(&IpcRequest::ApplyConfig) {
            Ok(_) => {
                self.daemon_connected = true;
                self.set_status(self.catalog.t("settings.saved_applied").to_string(), false);
            }
            Err(_) => {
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
        if self.optimize_running {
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
        let (tx, rx) = mpsc::channel();
        self.optimize_rx = Some(rx);
        self.optimize_running = true;
        thread::spawn(move || {
            let res = run_optimize_ffmpeg(&ffmpeg_exe, &args, &part_out, &final_out)
                .map(|()| (title, final_out, target_fps));
            let _ = tx.send(res);
        });
    }

    pub fn poll_optimize_progress(&mut self) {
        let Some(ref rx) = self.optimize_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((title, out_path, target_fps))) => {
                self.optimize_rx = None;
                self.optimize_running = false;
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
                self.optimize_rx = None;
                self.optimize_running = false;
                let msg = self
                    .catalog
                    .t_args("library.optimize_failed", &[("reason", &reason)]);
                self.set_status(msg, true);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.optimize_rx = None;
                self.optimize_running = false;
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
        }
        self.backfill_thumbnails();
    }

    /// Signals background addon/boost workers to cancel and waits briefly so child processes exit cleanly.
    pub fn shutdown_background_workers(&mut self) {
        if let Some(ref cancel) = self.boost_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref cancel) = self.addon_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            let boost_busy = self
                .boost_worker_active
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire));
            let addon_busy = self
                .addon_worker_active
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire));
            if !boost_busy && !addon_busy && !self.thumb_running && !self.optimize_running {
                break;
            }
            self.poll_thumbnails();
            self.poll_optimize_progress();
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn addons_ready_for_boost(&self) -> bool {
        let is_installed = |idx: usize| {
            self.addon_statuses.get(idx).is_some_and(|s| {
                matches!(
                    s,
                    AddonStatus::InstalledLocal { .. } | AddonStatus::InstalledSystem { .. }
                )
            })
        };
        is_installed(0) && is_installed(1)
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
        let spec = self
            .addon_specs
            .get(idx)
            .cloned()
            .ok_or_else(|| self.catalog.t("addons.invalid_index").to_string())?;
        if !chosen_exe.is_file() {
            return Err(self.catalog.t("addons.file_missing").to_string());
        }
        let file_name = chosen_exe
            .file_name()
            .ok_or_else(|| self.catalog.t("addons.invalid_filename").to_string())?;
        let dest_dir = self.paths.addons_dir.join(&spec.id);
        std::fs::create_dir_all(&dest_dir).map_err(|err| err.to_string())?;
        std::fs::copy(chosen_exe, dest_dir.join(file_name)).map_err(|err| err.to_string())?;

        if spec.kind == AddonKind::Ffmpeg {
            if let Some(parent) = chosen_exe.parent() {
                copy_ffmpeg_sibling_dlls(parent, &dest_dir);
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
        if self.addon_running {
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
        self.boost_job.start("extract");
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
        self.boost_rx = None;
        self.boost_cancel = None;
        self.refresh_cache_sizes();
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
            match ev {
                BoostEvent::Progress {
                    stage,
                    overall,
                    detail,
                    ..
                } => {
                    self.boost_detail = detail;
                    self.boost_job.update_progress(overall, stage.as_str());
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
                    finished = true;
                }
                BoostEvent::Cancelled => {
                    self.boost_job.cancel();
                    self.boost_detail.clear();
                    self.refresh_cache_sizes();
                    finished = true;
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
                    finished = true;
                }
            }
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
            self.boost_rx = None;
            self.boost_cancel = None;
        }
    }

    pub fn remove_addon_by_index(&mut self, idx: usize) {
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

    pub fn check_updates_now(&mut self) {
        if RELEASE_REPO_URL.is_none() {
            self.set_status(
                self.catalog
                    .t("diagnostics.updates_unconfigured")
                    .to_string(),
                false,
            );
        }
    }

    pub fn restore_windows_wallpaper(&mut self) {
        match self.ipc.send(&IpcRequest::RestoreDefaultWallpaper) {
            Ok(IpcResponse::Error { message, .. }) => {
                self.daemon_connected = true;
                self.set_status(message, true);
            }
            Ok(_) => {
                self.daemon_connected = true;
                self.set_status(
                    self.catalog.t("diagnostics.restore_wallpaper").to_string(),
                    false,
                );
            }
            Err(_) => {
                self.daemon_connected = false;
                self.set_status(
                    self.catalog.t("diagnostics.restore_offline").to_string(),
                    true,
                );
            }
        }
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
    let mut last_pct = -1i32;
    if let Err(err) = download_url_to_file_with_progress(
        &asset.download_url,
        &zip_path,
        asset.size_bytes,
        cancel,
        |p| {
            let whole = p.round() as i32;
            if whole != last_pct {
                last_pct = whole;
                let _ = tx.send(AddonProgress::Downloading {
                    id: spec.id.clone(),
                    percent: p,
                });
            }
        },
    ) {
        let _ = std::fs::remove_dir_all(&staging_root);
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(AddonProgress::Cancelled);
        } else {
            let _ = tx.send(AddonProgress::Failed {
                id: spec.id.clone(),
                reason: err.to_string(),
            });
        }
        return;
    }

    if let Some(ref expected) = asset.sha256_hex {
        let _ = tx.send(AddonProgress::Verifying {
            id: spec.id.clone(),
        });
        match sha256_file_hex(&zip_path) {
            Ok(actual) if actual == *expected => {}
            Ok(_) => {
                let _ = std::fs::remove_dir_all(&staging_root);
                let _ = tx.send(AddonProgress::Failed {
                    id: spec.id.clone(),
                    reason: "SHA-256 checksum mismatch".to_string(),
                });
                return;
            }
            Err(err) => {
                let _ = std::fs::remove_dir_all(&staging_root);
                let _ = tx.send(AddonProgress::Failed {
                    id: spec.id.clone(),
                    reason: err.to_string(),
                });
                return;
            }
        }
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
            missing: false,
        };
        state.library.upsert(entry);
        let (tx, rx) = mpsc::channel();
        tx.send(ThumbnailResult {
            id: "bad-img".to_string(),
            preview_path: None,
            source_path: src.clone(),
            fps: None,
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
}
