use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::VelaError;

const DEFAULT_MASTER_VOLUME: f32 = 0.5;
const DEFAULT_MAX_FPS: u32 = 60;
pub const VIDEO_FPS_HEADROOM: u32 = 20;
pub const MAX_CONFIGURED_FPS: u32 = 300;
const MIN_EFFECTIVE_MATCH_FPS: u32 = 30;
const MIN_VALID_VIDEO_FPS: f64 = 1.0;
const MAX_VALID_VIDEO_FPS: f64 = 240.0;
const DEFAULT_OCCLUSION_FPS: u32 = 30;
const DEFAULT_CROSSFADE_MS: u32 = 400;
const DEFAULT_BOOST_CACHE_MAX_MB: u64 = 5120;
const DEFAULT_GPU_PREFERENCE: &str = "auto";
const DEFAULT_ADDONS_DIR: &str = "tools";
const DEFAULT_CACHE_DIR: &str = "cache";
pub const DEFAULT_CATALOG_REPO: &str = "GitTheFatRat/video";
pub const DEFAULT_UPDATE_REPO: &str = "GitTheFatRat/Vela---Wallpaper";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub graphics: GraphicsConfig,
    pub performance: PerformanceConfig,
    pub display: DisplayConfig,
    pub audio: AudioConfig,
    pub storage: StorageConfig,
    pub general: GeneralConfig,
    pub taskbar: TaskbarConfig,
    pub desktop_drawer: DesktopDrawerConfig,
    pub ui: UiAppearanceConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiBackgroundMode {
    #[default]
    Solid,
    SyncWallpaper,
    CustomImage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiAppearanceConfig {
    pub background_mode: UiBackgroundMode,
    pub custom_background_path: Option<String>,
    pub glass_opacity: u8,
    pub blur_strength: u8,
    pub scrim_opacity: u8,
    pub reduce_transparency: bool,
}

pub const DEFAULT_UI_GLASS_OPACITY: u8 = 78;
pub const MIN_UI_GLASS_OPACITY: u8 = 40;
pub const MAX_UI_GLASS_OPACITY: u8 = 100;
pub const DEFAULT_UI_BLUR_STRENGTH: u8 = 14;
pub const MAX_UI_BLUR_STRENGTH: u8 = 24;
pub const DEFAULT_UI_SCRIM_OPACITY: u8 = 58;
pub const MIN_UI_SCRIM_OPACITY: u8 = 20;
pub const MAX_UI_SCRIM_OPACITY: u8 = 95;

impl Default for UiAppearanceConfig {
    fn default() -> Self {
        Self {
            background_mode: UiBackgroundMode::Solid,
            custom_background_path: None,
            glass_opacity: DEFAULT_UI_GLASS_OPACITY,
            blur_strength: DEFAULT_UI_BLUR_STRENGTH,
            scrim_opacity: DEFAULT_UI_SCRIM_OPACITY,
            reduce_transparency: false,
        }
    }
}

impl UiAppearanceConfig {
    pub fn normalize(&mut self) {
        self.glass_opacity = self
            .glass_opacity
            .clamp(MIN_UI_GLASS_OPACITY, MAX_UI_GLASS_OPACITY);
        self.blur_strength = self.blur_strength.min(MAX_UI_BLUR_STRENGTH);
        self.scrim_opacity = self
            .scrim_opacity
            .clamp(MIN_UI_SCRIM_OPACITY, MAX_UI_SCRIM_OPACITY);
        self.custom_background_path = self
            .custom_background_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DrawerEdge {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl DrawerEdge {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Left => "drawer.edge_left",
            Self::Right => "drawer.edge_right",
            Self::Top => "drawer.edge_top",
            Self::Bottom => "drawer.edge_bottom",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopDrawerConfig {
    pub enabled: bool,
    pub hide_native_icons: bool,
    pub edge: DrawerEdge,
    pub show_edge_handle: bool,
    pub include_recycle_bin: bool,
    pub hotkey: Option<String>,
}

impl Default for DesktopDrawerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            hide_native_icons: false,
            edge: DrawerEdge::Right,
            show_edge_handle: true,
            include_recycle_bin: true,
            hotkey: None,
        }
    }
}

impl DesktopDrawerConfig {
    pub fn is_edge_handle_active(&self) -> bool {
        self.enabled && self.show_edge_handle
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskbarStyle {
    #[default]
    Off,
    Clear,
    Blur,
    Acrylic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskbarConfig {
    pub style: TaskbarStyle,
    pub tint_color: [u8; 3],
    pub opacity: u8,
    pub opaque_when_maximized: bool,
    pub center_icons: bool,
    pub hide_start_button: bool,
    pub hide_search: bool,
    pub hide_task_view: bool,
    pub hide_tray_icons: bool,
    pub hide_clock: bool,
    pub hide_action_center: bool,
    pub hide_show_desktop: bool,
}

impl Default for TaskbarConfig {
    fn default() -> Self {
        Self {
            style: TaskbarStyle::Off,
            tint_color: [0, 0, 0],
            opacity: 0,
            opaque_when_maximized: false,
            center_icons: false,
            hide_start_button: false,
            hide_search: false,
            hide_task_view: false,
            hide_tray_icons: false,
            hide_clock: false,
            hide_action_center: false,
            hide_show_desktop: false,
        }
    }
}

impl TaskbarConfig {
    pub fn has_any_hidden_element(&self) -> bool {
        self.hide_start_button
            || self.hide_search
            || self.hide_task_view
            || self.hide_tray_icons
            || self.hide_clock
            || self.hide_action_center
            || self.hide_show_desktop
    }

    pub fn is_active(&self) -> bool {
        self.style != TaskbarStyle::Off || self.center_icons || self.has_any_hidden_element()
    }
}

/// Converts `(style, tint_rgb, opacity_pct)` into `(accent_state, abgr_color)` for Win32 `ACCENT_POLICY`.
///
/// Packs bytes as `0xAABBGGRR` (ABGR, not ARGB). `Acrylic` clamps alpha to at least `1` to avoid
/// solid-color glitches on certain Windows 10 builds; `Clear` allows `alpha = 0`.
pub fn build_taskbar_accent_policy(
    style: TaskbarStyle,
    tint_rgb: [u8; 3],
    opacity: u8,
) -> (u32, u32) {
    let clamped_pct = u32::from(opacity.min(100));
    let mut alpha = (clamped_pct * 255 + 50) / 100;
    let state = match style {
        TaskbarStyle::Off => return (0, 0),
        TaskbarStyle::Clear => 2,
        TaskbarStyle::Blur => 3,
        TaskbarStyle::Acrylic => {
            if alpha == 0 {
                alpha = 1;
            }
            4
        }
    };
    let r = u32::from(tint_rgb[0]);
    let g = u32::from(tint_rgb[1]);
    let b = u32::from(tint_rgb[2]);
    let abgr = (alpha << 24) | (b << 16) | (g << 8) | r;
    (state, abgr)
}

/// Returns the effective taskbar style for a monitor given whether a maximized window covers it.
pub fn resolve_monitor_taskbar_style(config: &TaskbarConfig, has_maximized: bool) -> TaskbarStyle {
    if config.style == TaskbarStyle::Off || (config.opaque_when_maximized && has_maximized) {
        TaskbarStyle::Off
    } else {
        config.style
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RendererBackend {
    #[default]
    Auto,
    Dx12,
    Vulkan,
    Gl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HardwareTier {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphicsConfig {
    pub renderer: RendererBackend,
    pub gpu_preference: String,
    pub cached_probe: Option<CachedProbe>,
}

impl Default for GraphicsConfig {
    fn default() -> Self {
        Self {
            renderer: RendererBackend::default(),
            gpu_preference: DEFAULT_GPU_PREFERENCE.to_string(),
            cached_probe: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CachedProbe {
    pub resolved_backend: String,
    pub adapter_name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub driver_info: String,
    pub tier: HardwareTier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PauseMode {
    #[default]
    Auto,
    Soft,
    Deep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HwAccelMode {
    #[default]
    Auto,
    D3d11va,
    Sw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VideoBackendMode {
    #[default]
    Auto,
    NativeMf,
    Ffmpeg,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceConfig {
    pub pause_mode: PauseMode,
    pub adaptive_fps: bool,
    #[serde(default = "default_true")]
    pub match_video_fps: bool,
    #[serde(default)]
    pub unlimited_fps: bool,
    pub max_fps: u32,
    pub battery_pause: bool,
    pub battery_saver_pause: bool,
    pub process_blacklist: Vec<String>,
    pub occlusion_fps: u32,
    pub hwaccel_mode: HwAccelMode,
    pub video_backend: VideoBackendMode,
    #[serde(default = "default_true")]
    pub pause_on_lock: bool,
}

fn default_true() -> bool {
    true
}

/// Computes the effective FPS cap for playback pacing without mutating `config.performance.max_fps`.
///
/// When `match_video_fps` is enabled and `source_fps` is a finite rate in `1.0..=240.0`,
/// returns `(ceil(source_fps) + VIDEO_FPS_HEADROOM)` clamped to `30..=300` without capping
/// against `configured_max_fps`. Otherwise returns `configured_max_fps.min(MAX_CONFIGURED_FPS)`.
pub fn compute_effective_max_fps(
    configured_max_fps: u32,
    match_video_fps: bool,
    source_fps: Option<f64>,
) -> u32 {
    let fallback = configured_max_fps.min(MAX_CONFIGURED_FPS);
    if !match_video_fps {
        return fallback;
    }
    let Some(fps) = source_fps else {
        return fallback;
    };
    if !fps.is_finite() || !(MIN_VALID_VIDEO_FPS..=MAX_VALID_VIDEO_FPS).contains(&fps) {
        return fallback;
    }
    let matched = (fps.ceil() as u32).saturating_add(VIDEO_FPS_HEADROOM);
    matched.clamp(MIN_EFFECTIVE_MATCH_FPS, MAX_CONFIGURED_FPS)
}

/// Returns `true` when app-level FPS capping is disabled (`unlimited_fps = true` or `max_fps = 0`).
pub fn is_unlimited_fps_requested(unlimited_fps: bool, configured_max_fps: u32) -> bool {
    unlimited_fps || configured_max_fps == 0
}

/// Returns `None` when app-level FPS capping is disabled (`unlimited_fps` or `max_fps == 0`),
/// otherwise returns the active cap from `compute_effective_max_fps`.
pub fn resolve_configured_fps_cap(
    unlimited_fps: bool,
    configured_max_fps: u32,
    match_video_fps: bool,
    source_fps: Option<f64>,
) -> Option<u32> {
    if is_unlimited_fps_requested(unlimited_fps, configured_max_fps) {
        return None;
    }
    Some(compute_effective_max_fps(
        configured_max_fps,
        match_video_fps,
        source_fps,
    ))
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            pause_mode: PauseMode::default(),
            adaptive_fps: true,
            match_video_fps: true,
            unlimited_fps: false,
            max_fps: DEFAULT_MAX_FPS,
            battery_pause: true,
            battery_saver_pause: true,
            process_blacklist: Vec::new(),
            occlusion_fps: DEFAULT_OCCLUSION_FPS,
            hwaccel_mode: HwAccelMode::default(),
            video_backend: VideoBackendMode::default(),
            pause_on_lock: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DisplayMode {
    #[default]
    PerMonitor,
    Clone,
    Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FitMode {
    #[default]
    Fill,
    Fit,
    Stretch,
    Center,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub mode: DisplayMode,
    pub fit_mode: FitMode,
    pub crossfade_ms: u32,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            mode: DisplayMode::default(),
            fit_mode: FitMode::default(),
            crossfade_ms: DEFAULT_CROSSFADE_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub master_volume: f32,
    pub muted: bool,
    pub auto_mute_fullscreen: bool,
    pub auto_mute_other_audio: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            master_volume: DEFAULT_MASTER_VOLUME,
            muted: false,
            auto_mute_fullscreen: true,
            auto_mute_other_audio: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub portable_mode: bool,
    pub auto_setup_addons: bool,
    pub boost_cache_max_mb: u64,
    pub addons_dir: String,
    pub cache_dir: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            portable_mode: false,
            auto_setup_addons: false,
            boost_cache_max_mb: DEFAULT_BOOST_CACHE_MAX_MB,
            addons_dir: DEFAULT_ADDONS_DIR.to_string(),
            cache_dir: DEFAULT_CACHE_DIR.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    En,
    Vi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiTheme {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub language: Language,
    pub theme: UiTheme,
    pub start_with_windows: bool,
    pub check_updates: bool,
    #[serde(default = "default_update_repo")]
    pub update_repo: Option<String>,
    #[serde(default = "default_catalog_repo")]
    pub catalog_repo: Option<String>,
    pub tray_hotkeys: BTreeMap<String, String>,
}

fn default_update_repo() -> Option<String> {
    Some(DEFAULT_UPDATE_REPO.to_string())
}

fn default_catalog_repo() -> Option<String> {
    Some(DEFAULT_CATALOG_REPO.to_string())
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            language: Language::default(),
            theme: UiTheme::default(),
            start_with_windows: false,
            check_updates: true,
            update_repo: default_update_repo(),
            catalog_repo: default_catalog_repo(),
            tray_hotkeys: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Clamps numeric bounds and normalizes string fields in place.
    pub fn normalize(&mut self) {
        if self.audio.master_volume.is_finite() {
            let v = self.audio.master_volume.clamp(0.0, 1.0);
            self.audio.master_volume = if v == 0.0 { 0.0 } else { v };
        } else {
            self.audio.master_volume = DEFAULT_MASTER_VOLUME;
        }

        if self.performance.occlusion_fps < 1 {
            self.performance.occlusion_fps = 1;
        }
        self.performance.occlusion_fps = self.performance.occlusion_fps.clamp(1, 120);
        self.performance.max_fps = self.performance.max_fps.min(MAX_CONFIGURED_FPS);
        self.display.crossfade_ms = self.display.crossfade_ms.min(5000);
        self.taskbar.opacity = self.taskbar.opacity.min(100);

        let mut seen = HashSet::new();
        let mut cleaned = Vec::with_capacity(self.performance.process_blacklist.len());
        for entry in self.performance.process_blacklist.drain(..) {
            let trimmed = entry.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
                cleaned.push(trimmed.to_string());
            }
        }
        self.performance.process_blacklist = cleaned;

        let gpu_pref = self.graphics.gpu_preference.trim();
        self.graphics.gpu_preference = if gpu_pref.is_empty() {
            DEFAULT_GPU_PREFERENCE.to_string()
        } else {
            gpu_pref.to_string()
        };

        let addons_dir = self.storage.addons_dir.trim();
        self.storage.addons_dir = if addons_dir.is_empty() {
            DEFAULT_ADDONS_DIR.to_string()
        } else {
            addons_dir.to_string()
        };

        let cache_dir = self.storage.cache_dir.trim();
        self.storage.cache_dir = if cache_dir.is_empty() {
            DEFAULT_CACHE_DIR.to_string()
        } else {
            cache_dir.to_string()
        };

        self.general.update_repo = self
            .general
            .update_repo
            .as_deref()
            .map(str::trim)
            .map(str::to_string);

        self.general.catalog_repo = self
            .general
            .catalog_repo
            .as_deref()
            .map(str::trim)
            .map(str::to_string);

        self.desktop_drawer.hotkey = self
            .desktop_drawer
            .hotkey
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        self.ui.normalize();
    }
}

/// Strips a single leading UTF-8 BOM (`\u{FEFF}`) written by Windows Notepad / PowerShell 5.1.
pub fn strip_utf8_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{FEFF}').unwrap_or(raw)
}

/// Generates a collision-free sibling temp path using PID and an atomic monotonic counter.
pub fn atomic_temp_path(target: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.tmp".to_string());
    let tmp_name = format!("{file_name}.tmp.{}.{seq}", std::process::id());
    match target.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

/// Atomically writes `bytes` to `path` via unique sibling temp file, `sync_all`, and `rename`.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), VelaError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| VelaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }
    let tmp_path = atomic_temp_path(path);
    write_and_sync(&tmp_path, bytes)?;
    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(VelaError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Loads `config.toml`, returning `Config::default()` if the file does not exist yet.
pub fn load_config(path: &Path) -> Result<Config, VelaError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Config::default()),
        Err(source) => {
            return Err(VelaError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let mut config: Config =
        toml::from_str(strip_utf8_bom(&raw)).map_err(|source| VelaError::ConfigParse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
    config.normalize();
    Ok(config)
}

/// Atomically writes `config.toml` via a sibling temporary file, flush, and rename.
pub fn save_config(path: &Path, config: &Config) -> Result<(), VelaError> {
    let mut normalized = config.clone();
    normalized.normalize();
    let serialized = toml::to_string_pretty(&normalized)
        .map_err(|source| VelaError::ConfigSerialize { source })?;
    atomic_write_bytes(path, serialized.as_bytes())
}

fn write_and_sync(path: &Path, bytes: &[u8]) -> Result<(), VelaError> {
    let result = (|| -> std::io::Result<()> {
        let mut file = File::create(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(source) = result {
        let _ = fs::remove_file(path);
        return Err(VelaError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "vela_core_config_test_{label}_{}_{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn round_trip_preserves_all_fields() {
        let temp = TempDir::new("round_trip");
        let cfg_path = temp.path().join("nested").join("config.toml");

        let mut expected = Config::default();
        expected.graphics.renderer = RendererBackend::Vulkan;
        expected.graphics.gpu_preference = "high_performance".to_string();
        expected.graphics.cached_probe = Some(CachedProbe {
            resolved_backend: "vulkan".to_string(),
            adapter_name: "RTX Test".to_string(),
            vendor_id: 0x10DE,
            device_id: 0x2684,
            driver_info: "560.94".to_string(),
            tier: HardwareTier::High,
        });
        expected.performance.pause_mode = PauseMode::Deep;
        expected.performance.adaptive_fps = false;
        expected.performance.max_fps = 144;
        expected.performance.battery_pause = false;
        expected.performance.battery_saver_pause = false;
        expected.performance.process_blacklist = vec!["game.exe".to_string()];
        expected.performance.occlusion_fps = 24;
        expected.display.mode = DisplayMode::Clone;
        expected.display.fit_mode = FitMode::Fit;
        expected.display.crossfade_ms = 600;
        expected.audio.master_volume = 0.75;
        expected.audio.muted = true;
        expected.audio.auto_mute_fullscreen = false;
        expected.audio.auto_mute_other_audio = false;
        expected.storage.portable_mode = true;
        expected.storage.auto_setup_addons = false;
        expected.storage.boost_cache_max_mb = 2048;
        expected.storage.addons_dir = "custom_tools".to_string();
        expected.storage.cache_dir = "custom_cache".to_string();
        expected.general.language = Language::Vi;
        expected.general.start_with_windows = true;
        expected.general.check_updates = false;
        expected
            .general
            .tray_hotkeys
            .insert("pause".to_string(), "Ctrl+Alt+P".to_string());

        save_config(&cfg_path, &expected).unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded, expected);
    }

    #[test]
    fn missing_fields_fallback_to_defaults() {
        let temp = TempDir::new("partial");
        let cfg_path = temp.path().join("config.toml");
        fs::write(
            &cfg_path,
            "[audio]\nmaster_volume = 0.25\n[general]\nlanguage = \"vi\"\n",
        )
        .unwrap();

        let loaded = load_config(&cfg_path).unwrap();
        let defaults = Config::default();
        assert_eq!(loaded.audio.master_volume, 0.25);
        assert_eq!(loaded.general.language, Language::Vi);
        assert_eq!(loaded.graphics, defaults.graphics);
        assert_eq!(loaded.performance, defaults.performance);
        assert_eq!(loaded.display, defaults.display);
        assert_eq!(loaded.storage, defaults.storage);
        assert!(loaded.general.check_updates);
    }

    #[test]
    fn missing_file_returns_default() {
        let temp = TempDir::new("missing");
        let cfg_path = temp.path().join("does_not_exist.toml");

        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded, Config::default());
    }

    #[test]
    fn corrupt_toml_returns_parse_error() {
        let temp = TempDir::new("corrupt");
        let cfg_path = temp.path().join("config.toml");
        fs::write(&cfg_path, "[graphics\nrenderer = ???").unwrap();

        let err = load_config(&cfg_path).unwrap_err();
        assert!(matches!(err, VelaError::ConfigParse { .. }));
    }

    #[test]
    fn clamps_and_normalizes_out_of_bounds_values() {
        let mut cfg = Config::default();
        cfg.audio.master_volume = 2.5;
        cfg.performance.occlusion_fps = 0;
        cfg.performance.process_blacklist = vec![
            "  game.exe  ".to_string(),
            "".to_string(),
            "   ".to_string(),
            "GAME.EXE".to_string(),
            "editor.exe".to_string(),
        ];
        cfg.graphics.gpu_preference = "   ".to_string();
        cfg.storage.addons_dir = "".to_string();
        cfg.storage.cache_dir = "  ".to_string();

        cfg.normalize();

        assert_eq!(cfg.audio.master_volume, 1.0);
        assert_eq!(cfg.performance.occlusion_fps, 1);
        assert_eq!(
            cfg.performance.process_blacklist,
            vec!["game.exe".to_string(), "editor.exe".to_string()]
        );
        assert_eq!(cfg.graphics.gpu_preference, "auto");
        assert_eq!(cfg.storage.addons_dir, "tools");
        assert_eq!(cfg.storage.cache_dir, "cache");

        cfg.audio.master_volume = -0.4;
        cfg.normalize();
        assert_eq!(cfg.audio.master_volume, 0.0);

        cfg.audio.master_volume = f32::NAN;
        cfg.normalize();
        assert_eq!(cfg.audio.master_volume, DEFAULT_MASTER_VOLUME);
    }

    #[test]
    fn save_config_overwrites_cleanly_on_second_save() {
        let temp = TempDir::new("overwrite");
        let cfg_path = temp.path().join("config.toml");

        let mut first = Config::default();
        first.performance.max_fps = 60;
        save_config(&cfg_path, &first).unwrap();

        let mut second = Config::default();
        second.performance.max_fps = 120;
        second.audio.master_volume = 0.9;
        save_config(&cfg_path, &second).unwrap();

        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded, second);

        let entries: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["config.toml".to_string()]);
    }

    #[test]
    fn taskbar_config_backwards_compat_clamp_and_abgr_accent_policy() {
        let temp = TempDir::new("taskbar_compat");
        let cfg_path = temp.path().join("config.toml");
        fs::write(&cfg_path, "[display]\nfit_mode = \"fill\"\n").unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded.taskbar, TaskbarConfig::default());
        assert_eq!(loaded.taskbar.style, TaskbarStyle::Off);

        let mut cfg = loaded;
        cfg.taskbar.style = TaskbarStyle::Acrylic;
        cfg.taskbar.tint_color = [0x11, 0x22, 0x33];
        cfg.taskbar.opacity = 250;
        cfg.taskbar.opaque_when_maximized = true;
        cfg.normalize();
        assert_eq!(cfg.taskbar.opacity, 100);
        assert_eq!(
            resolve_monitor_taskbar_style(&cfg.taskbar, true),
            TaskbarStyle::Off
        );
        assert_eq!(
            resolve_monitor_taskbar_style(&cfg.taskbar, false),
            TaskbarStyle::Acrylic
        );

        assert_eq!(
            build_taskbar_accent_policy(TaskbarStyle::Off, [0xAA, 0xBB, 0xCC], 50),
            (0, 0)
        );
        assert_eq!(
            build_taskbar_accent_policy(TaskbarStyle::Clear, [0, 0, 0], 0),
            (2, 0x0000_0000)
        );
        assert_eq!(
            build_taskbar_accent_policy(TaskbarStyle::Blur, [0x11, 0x22, 0x33], 100),
            (3, 0xFF33_2211)
        );
        assert_eq!(
            build_taskbar_accent_policy(TaskbarStyle::Acrylic, [0x11, 0x22, 0x33], 0),
            (4, 0x0133_2211)
        );
        assert!(cfg.taskbar.is_active());
        assert!(!cfg.taskbar.has_any_hidden_element());

        let mut layout_only = TaskbarConfig::default();
        assert!(!layout_only.is_active());
        layout_only.center_icons = true;
        assert!(layout_only.is_active());
        assert!(!layout_only.has_any_hidden_element());
        layout_only.center_icons = false;
        layout_only.hide_clock = true;
        assert!(layout_only.has_any_hidden_element());
        assert!(layout_only.is_active());
    }

    #[test]
    fn compute_effective_max_fps_covers_rates_fallbacks_and_compat() {
        for (src, expected) in [
            (24.0, 44),
            (29.97, 50),
            (60.0, 80),
            (100.0, 120),
            (144.0, 164),
            (240.0, 260),
            (1.0, 30),
        ] {
            assert_eq!(
                compute_effective_max_fps(60, true, Some(src)),
                expected,
                "source_fps={src}"
            );
        }
        for bad in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(1000.0),
            Some(90_000.0),
        ] {
            assert_eq!(compute_effective_max_fps(60, true, bad), 60, "bad={bad:?}");
        }
        assert_eq!(compute_effective_max_fps(60, false, Some(100.0)), 60);
        assert_eq!(compute_effective_max_fps(280, false, Some(100.0)), 280);
        assert_eq!(compute_effective_max_fps(999, false, None), 300);

        let temp = TempDir::new("match_video_fps_compat");
        let cfg_path = temp.path().join("config.toml");
        fs::write(&cfg_path, "[performance]\nmax_fps = 280\n").unwrap();
        let mut loaded = load_config(&cfg_path).unwrap();
        assert!(loaded.performance.match_video_fps);
        assert_eq!(loaded.performance.max_fps, 280);
        loaded.performance.max_fps = 999;
        loaded.normalize();
        assert_eq!(loaded.performance.max_fps, 300);
    }

    #[test]
    fn unlimited_fps_defaults_false_disables_cap_and_restores_previous_mode() {
        let temp = TempDir::new("unlimited_fps_compat");
        let cfg_path = temp.path().join("config.toml");
        fs::write(&cfg_path, "[performance]\nmax_fps = 60\n").unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert!(!loaded.performance.unlimited_fps);
        assert_eq!(
            resolve_configured_fps_cap(
                loaded.performance.unlimited_fps,
                loaded.performance.max_fps,
                loaded.performance.match_video_fps,
                Some(100.0),
            ),
            Some(120)
        );
        // Enabling unlimited removes cap completely (even with match_video_fps = true).
        assert_eq!(
            resolve_configured_fps_cap(true, 60, true, Some(100.0)),
            None
        );
        // Legacy max_fps = 0 also disables cap safely.
        assert_eq!(
            resolve_configured_fps_cap(false, 0, true, Some(100.0)),
            None
        );
        // Disabling unlimited restores match_video_fps or manual max_fps.
        assert_eq!(
            resolve_configured_fps_cap(false, 60, true, Some(100.0)),
            Some(120)
        );
        assert_eq!(
            resolve_configured_fps_cap(false, 60, false, Some(100.0)),
            Some(60)
        );
    }

    #[test]
    fn desktop_drawer_config_defaults_and_legacy_toml_compat() {
        let temp = TempDir::new("drawer_cfg_compat");
        let cfg_path = temp.path().join("config.toml");
        fs::write(&cfg_path, "[general]\nlanguage = \"vi\"\n").unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded.desktop_drawer, DesktopDrawerConfig::default());
        assert!(!loaded.desktop_drawer.enabled);
        assert!(!loaded.desktop_drawer.hide_native_icons);
        assert_eq!(loaded.desktop_drawer.edge, DrawerEdge::Right);
        assert!(loaded.desktop_drawer.show_edge_handle);
        assert!(loaded.desktop_drawer.include_recycle_bin);
        assert_eq!(loaded.desktop_drawer.hotkey, None);

        let mut custom = Config::default();
        custom.desktop_drawer.enabled = true;
        custom.desktop_drawer.hide_native_icons = true;
        custom.desktop_drawer.edge = DrawerEdge::Left;
        custom.desktop_drawer.hotkey = Some("  Ctrl+Alt+D  ".to_string());
        custom.normalize();
        assert_eq!(custom.desktop_drawer.hotkey.as_deref(), Some("Ctrl+Alt+D"));
        save_config(&cfg_path, &custom).unwrap();
        let round = load_config(&cfg_path).unwrap();
        assert_eq!(round.desktop_drawer, custom.desktop_drawer);

        custom.desktop_drawer.hotkey = Some("   ".to_string());
        custom.normalize();
        assert_eq!(custom.desktop_drawer.hotkey, None);
    }

    #[test]
    fn ui_appearance_config_defaults_legacy_compat_and_normalize_bounds() {
        let temp = TempDir::new("ui_appearance_compat");
        let cfg_path = temp.path().join("config.toml");
        fs::write(&cfg_path, "[general]\nlanguage = \"vi\"\n").unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded.ui, UiAppearanceConfig::default());
        assert_eq!(loaded.ui.background_mode, UiBackgroundMode::Solid);
        assert_eq!(loaded.ui.custom_background_path, None);
        assert_eq!(loaded.ui.glass_opacity, 78);
        assert_eq!(loaded.ui.blur_strength, 14);
        assert_eq!(loaded.ui.scrim_opacity, 58);
        assert!(!loaded.ui.reduce_transparency);

        let mut custom = Config::default();
        custom.ui.background_mode = UiBackgroundMode::CustomImage;
        custom.ui.custom_background_path = Some("  C:/img/bg.png  ".to_string());
        custom.ui.glass_opacity = 5;
        custom.ui.blur_strength = 99;
        custom.ui.scrim_opacity = 250;
        custom.ui.reduce_transparency = true;
        custom.normalize();
        assert_eq!(
            custom.ui.custom_background_path.as_deref(),
            Some("C:/img/bg.png")
        );
        assert_eq!(custom.ui.glass_opacity, 40);
        assert_eq!(custom.ui.blur_strength, 24);
        assert_eq!(custom.ui.scrim_opacity, 95);

        save_config(&cfg_path, &custom).unwrap();
        let round = load_config(&cfg_path).unwrap();
        assert_eq!(round.ui, custom.ui);

        custom.ui.glass_opacity = 200;
        custom.ui.scrim_opacity = 1;
        custom.ui.custom_background_path = Some("   ".to_string());
        custom.normalize();
        assert_eq!(custom.ui.glass_opacity, 100);
        assert_eq!(custom.ui.scrim_opacity, 20);
        assert_eq!(custom.ui.custom_background_path, None);
    }

    #[test]
    fn round3_whitespace_drawer_hotkey_and_custom_bg_normalize_to_none() {
        let temp = TempDir::new("round3_ws");
        let cfg_path = temp.path().join("config.toml");
        let mut cfg = Config::default();
        cfg.ui.background_mode = UiBackgroundMode::CustomImage;
        cfg.ui.custom_background_path = Some("   \t  ".to_string());
        cfg.desktop_drawer.hotkey = Some("   ".to_string());
        save_config(&cfg_path, &cfg).unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded.ui.custom_background_path, None);
        assert_eq!(loaded.desktop_drawer.hotkey, None);
    }
}
