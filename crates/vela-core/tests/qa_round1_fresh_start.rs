#![allow(clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vela_core::addons::{default_runtime_specs, detect_addon_status, AddonStatus};
use vela_core::config::{load_config, save_config, Config};
use vela_core::library::LibraryIndex;
use vela_core::paths::{resolve_app_paths, resolve_app_paths_with_config, PORTABLE_FLAG_FILE};
use vela_core::playlist::PlaylistStore;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct IsolatedRoot(PathBuf);

impl IsolatedRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("vela_qa_r1_{label}_{}_{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");
        Self(root)
    }
}

impl Drop for IsolatedRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn qa_r1_fresh_start_empty_dir_loads_defaults_without_creating_files() {
    let root = IsolatedRoot::new("empty");
    let exe_dir = root.0.join("exe");
    let app_data = root.0.join("appdata");
    fs::create_dir_all(&exe_dir).expect("mkdir exe");
    fs::create_dir_all(&app_data).expect("mkdir appdata");

    let paths = resolve_app_paths(&exe_dir, &app_data, false);
    assert!(!paths.portable);
    assert_eq!(paths.base_dir, app_data);

    let cfg = load_config(&paths.config_file).expect("missing config returns default");
    assert_eq!(cfg, Config::default());
    // QA-BUG-002 fixed: auto_setup_addons defaults to false so first launch makes no network calls.
    assert!(!cfg.storage.auto_setup_addons);
    assert!(!cfg.general.start_with_windows);
    assert!(!cfg.storage.portable_mode);

    let lib = LibraryIndex::load(&paths.library_dir.join("library.json")).expect("empty library");
    assert!(lib.entries.is_empty());

    let playlists =
        PlaylistStore::load(&paths.base_dir.join("playlists.json")).expect("empty playlists");
    assert!(playlists.playlists.is_empty());

    // Loading state alone must not materialize files on disk.
    assert!(!paths.config_file.exists());
    assert!(!paths.library_dir.exists());
    assert!(!paths.base_dir.join("playlists.json").exists());
}

#[test]
fn qa_r1_portable_flag_keeps_core_paths_inside_exe_dir() {
    let root = IsolatedRoot::new("portable_flag");
    let exe_dir = root.0.join("Thử nghiệm Vela [portable]");
    let app_data = root.0.join("appdata");
    fs::create_dir_all(&exe_dir).expect("mkdir exe");
    fs::create_dir_all(&app_data).expect("mkdir appdata");
    fs::write(exe_dir.join(PORTABLE_FLAG_FILE), "").expect("write portable.flag");

    let paths = resolve_app_paths(&exe_dir, &app_data, false);
    assert!(paths.portable);
    for p in [
        &paths.base_dir,
        &paths.config_file,
        &paths.library_dir,
        &paths.cache_dir,
        &paths.addons_dir,
    ] {
        assert!(
            p.starts_with(&exe_dir),
            "path leaked outside exe_dir: {p:?}"
        );
        assert!(
            !p.starts_with(&app_data),
            "path leaked into app_data: {p:?}"
        );
    }

    let cfg = Config::default();
    save_config(&paths.config_file, &cfg).expect("save portable config");
    assert!(paths.config_file.is_file());
    assert_eq!(fs::read_dir(&app_data).expect("readdir").count(), 0);
}

#[test]
fn qa_r1_missing_addons_dir_reports_missing_or_system_without_panic() {
    let root = IsolatedRoot::new("missing_addons");
    let specs = default_runtime_specs();
    assert!(!specs.is_empty());
    for spec in &specs {
        let status = detect_addon_status(&root.0.join("tools"), spec);
        assert!(matches!(
            status,
            AddonStatus::Missing | AddonStatus::InstalledSystem { .. }
        ));
    }
}

#[test]
fn qa_r1_bug_001_portable_mode_setting_ignored_without_flag_file() {
    let root = IsolatedRoot::new("portable_setting_ignored");
    let exe_dir = root.0.join("exe");
    let app_data = root.0.join("appdata");
    fs::create_dir_all(&exe_dir).expect("mkdir exe");
    fs::create_dir_all(&app_data).expect("mkdir appdata");

    let mut cfg = Config::default();
    cfg.storage.portable_mode = true;
    save_config(&exe_dir.join("config.toml"), &cfg).expect("save exe config");
    let paths = resolve_app_paths_with_config(&exe_dir, &app_data, false);
    assert!(
        paths.portable,
        "exe_dir/config.toml portable_mode=true must activate portable paths"
    );
    assert_eq!(paths.base_dir, exe_dir);

    fs::remove_file(exe_dir.join("config.toml")).expect("remove exe config");
    save_config(&app_data.join("config.toml"), &cfg).expect("save appdata config");
    let paths2 = resolve_app_paths_with_config(&exe_dir, &app_data, false);
    assert!(
        paths2.portable,
        "app_data/config.toml portable_mode=true must activate portable paths"
    );
    assert_eq!(paths2.base_dir, exe_dir);
}
