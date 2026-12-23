#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use vela_core::addons::find_system_binary_with_mode;
use vela_core::config::{save_config, Config};
use vela_core::paths::{resolve_app_paths_with_config, PORTABLE_FLAG_FILE};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn read_src(rel: &str) -> String {
    let path = workspace_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()))
}

#[test]
fn truth_r9_portable_priority_vietnamese_special_chars_and_binary_isolation() {
    let root = std::env::temp_dir().join(format!(
        "vela_tr9_Thử nghiệm [2026] & 100%_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let exe_dir = root.join("exe");
    let app_data = root.join("appdata");
    fs::create_dir_all(&exe_dir).expect("exe_dir");
    fs::create_dir_all(&app_data).expect("app_data");

    // 1. Default (no flag, no config) -> app_data.
    let p0 = resolve_app_paths_with_config(&exe_dir, &app_data, false);
    assert!(!p0.portable && p0.base_dir == app_data);

    // 2. app_data/config.toml portable_mode=true -> exe_dir.
    let mut cfg = Config::default();
    assert!(
        !cfg.storage.auto_setup_addons,
        "auto_setup_addons must default false"
    );
    cfg.storage.portable_mode = true;
    save_config(&app_data.join("config.toml"), &cfg).expect("save app_data");
    let p1 = resolve_app_paths_with_config(&exe_dir, &app_data, false);
    assert!(p1.portable && p1.base_dir == exe_dir);

    // 3. exe_dir/config.toml portable_mode=true wins even when app_data portable_mode=false.
    cfg.storage.portable_mode = false;
    save_config(&app_data.join("config.toml"), &cfg).expect("save app_data false");
    cfg.storage.portable_mode = true;
    save_config(&exe_dir.join("config.toml"), &cfg).expect("save exe_dir true");
    let p2 = resolve_app_paths_with_config(&exe_dir, &app_data, false);
    assert!(p2.portable && p2.base_dir == exe_dir);

    // 4. portable.flag wins over exe_dir/config.toml portable_mode=false.
    cfg.storage.portable_mode = false;
    save_config(&exe_dir.join("config.toml"), &cfg).expect("save exe_dir false");
    fs::write(exe_dir.join(PORTABLE_FLAG_FILE), "").expect("flag");
    let p3 = resolve_app_paths_with_config(&exe_dir, &app_data, false);
    assert!(p3.portable && p3.base_dir == exe_dir);

    // 5. find_system_binary_with_mode isolates host PATH when portable=true.
    assert_eq!(find_system_binary_with_mode("cmd.exe", true), None);

    let _ = fs::remove_dir_all(&root);
    println!("TR9_PORTABLE_OK: priority flag > exe_cfg > app_cfg, VN+[2026]+& OK, PATH isolated");
}

#[test]
fn truth_r9_theme_not_persisted_and_set_language_skips_ipc_and_lock() {
    let config_src = read_src("crates/vela-core/src/config.rs");
    let state_src = read_src("crates/vela-ui/src/state.rs");
    let app_src = read_src("crates/vela-ui/src/app.rs");

    let theme_in_config = config_src.contains("pub theme: UiTheme");
    let lang_start = state_src
        .find("pub fn set_language(")
        .expect("set_language");
    let lang_body = &state_src[lang_start..(lang_start + 800).min(state_src.len())];
    let lang_checks_lock = lang_body.contains("config_locked");
    let lang_sends_ipc = lang_body.contains("ApplyConfig");
    let app_calls_set_theme = app_src.contains("self.state.set_theme(");

    assert!(
        theme_in_config && lang_checks_lock && lang_sends_ipc && app_calls_set_theme,
        "TRUTH-023: theme must persist in Config and set_language must check config_locked and send ApplyConfig"
    );
}

#[test]
fn truth_r9_autostart_missed_when_saved_offline_and_workers_partial() {
    let daemon_src = read_src("crates/vela-engine/src/daemon.rs");
    let state_src = read_src("crates/vela-ui/src/state.rs");

    let run_daemon_start = daemon_src.find("pub fn run_daemon(").expect("run_daemon");
    let after_start = &daemon_src[run_daemon_start..];
    let run_daemon_end = after_start
        .find("#[cfg(all(test, windows))]")
        .unwrap_or(after_start.len());
    let run_daemon_body = &after_start[..run_daemon_end];
    let syncs_autostart_on_boot = run_daemon_body.contains("sync_startup_on_boot(");

    let sd_start = state_src
        .find("pub fn shutdown_background_workers(")
        .expect("shutdown_background_workers");
    let sd_after = &state_src[sd_start..];
    let sd_end = sd_after[10..]
        .find("\n    pub fn ")
        .map(|i| i + 10)
        .unwrap_or(sd_after.len());
    let sd_body = &sd_after[..sd_end];
    let waits_thumbs = sd_body.contains("thumb_cancel") && sd_body.contains("thumb_worker_active");

    assert!(
        syncs_autostart_on_boot && waits_thumbs,
        "TRUTH-024: run_daemon must sync autostart on boot and shutdown_background_workers must wait for thumbnails"
    );
}
