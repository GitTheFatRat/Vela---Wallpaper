#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use vela_core::addons::{default_runtime_specs, download_url_with_progress};
use vela_core::config::{Config, FitMode, HardwareTier};
use vela_core::diagnostics::{
    build_system_report, clear_dir_contents, dir_size_bytes, redact_personal_paths,
    SystemReportInput,
};
use vela_core::library::{export_package_dir, LibraryIndex};
use vela_core::package::{validate_package_dir, PackageKind};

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
fn truth_r8_library_crud_vela_security_cache_clear_and_addons_https() {
    let dir = std::env::temp_dir().join(format!("vela_tr8_lib_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    // 1. Valid synthetic MP4 import, 0-byte & fake .txt->.mp4 rejection, dedup.
    let valid_mp4 = dir.join("wall.mp4");
    fs::write(
        &valid_mp4,
        b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom",
    )
    .expect("mp4");
    let fake_mp4 = dir.join("fake.mp4");
    fs::write(&fake_mp4, b"plain text pretending to be mp4").expect("fake");
    let zero_mp4 = dir.join("zero.mp4");
    fs::write(&zero_mp4, b"").expect("zero");

    let mut lib = LibraryIndex::default();
    assert!(lib.import_media_file(&fake_mp4, None).is_err());
    assert!(lib.import_media_file(&zero_mp4, None).is_err());
    let imported = lib
        .import_media_file(&valid_mp4, Some("My Wall".into()))
        .expect("import valid");
    let imported_dup = lib
        .import_media_file(&valid_mp4, Some("Dup".into()))
        .expect("import dup");
    assert_eq!(imported.id, imported_dup.id);
    assert_eq!(lib.entries.len(), 1);
    assert!(imported.id.len() <= 64);

    // 2. Edit metadata + Relink + Export/Import .vela + bad .vela rejection.
    let entry = lib.get_mut(&imported.id).expect("entry");
    entry.title = "My Wall".into();
    entry.tags = vec!["cozy".into(), "4k".into()];
    entry.favorite = true;
    entry.speed = 1.5;
    entry.brightness = 0.2;
    entry.contrast = 1.25;
    entry.saturation = 1.4;
    entry.sharpness = 0.6;
    entry.fit_mode = FitMode::Fit;

    let export_dir = dir.join("exported.vela");
    export_package_dir(entry, &export_dir).expect("export .vela");
    let mut lib2 = LibraryIndex::default();
    let reimported = lib2.import_package_dir(&export_dir).expect("import .vela");
    assert_eq!(reimported.title, "My Wall");
    assert_eq!(reimported.fit_mode, FitMode::Fit);
    assert_eq!(reimported.kind, PackageKind::Video);
    assert_eq!(reimported.tags, vec!["cozy", "4k"]);
    assert!(reimported.favorite);
    assert_eq!(reimported.speed, 1.5);
    assert_eq!(reimported.brightness, 0.2);
    assert_eq!(reimported.contrast, 1.25);
    assert_eq!(reimported.saturation, 1.4);
    assert_eq!(reimported.sharpness, 0.6);

    // Bad .vela without manifest.toml must be rejected.
    let empty_vela = dir.join("empty.vela");
    fs::create_dir_all(&empty_vela).expect("empty vela");
    assert!(validate_package_dir(&empty_vela).is_err());

    // Traversal manifest must be rejected.
    let evil_vela = dir.join("evil.vela");
    fs::create_dir_all(&evil_vela).expect("evil vela");
    fs::write(
        evil_vela.join("manifest.toml"),
        "id = \"evil\"\ntitle = \"Evil\"\nkind = \"video\"\nentry = \"../../Windows/System32/cmd.exe\"\n",
    )
    .expect("evil manifest");
    assert!(validate_package_dir(&evil_vela).is_err());

    // Relink keeps metadata and clears missing.
    let relink_mp4 = dir.join("moved.mp4");
    fs::write(
        &relink_mp4,
        b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom",
    )
    .expect("moved");
    lib.relink_entry(&imported.id, &relink_mp4).expect("relink");
    let after = lib.get(&imported.id).expect("after");
    assert!(!after.missing);
    assert_eq!(after.tags, vec!["cozy", "4k"]);
    assert_eq!(after.sharpness, 0.6);

    // Remove does not delete user's original file.
    assert!(lib.remove(&imported.id));
    assert!(relink_mp4.is_file());

    // 3. Clear cache leaves library/config untouched.
    let cache = dir.join("cache").join("boost");
    let cfg_file = dir.join("config.toml");
    fs::create_dir_all(&cache).expect("cache");
    fs::write(cache.join("tmp.mp4"), vec![1u8; 512]).expect("tmp");
    fs::write(&cfg_file, "[general]\nlanguage = \"vi\"\n").expect("cfg");
    assert_eq!(dir_size_bytes(&cache), 512);
    let (removed, freed) = clear_dir_contents(&cache).expect("clear");
    assert_eq!((removed, freed), (1, 512));
    assert!(cfg_file.is_file());

    // 4. Addons https-only check (no real network call).
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let res = download_url_with_progress("http://example.invalid/a.zip", 1024, &cancel, |_| {});
    assert!(res.is_err(), "plain http:// addon URL must be rejected");
    assert_eq!(default_runtime_specs().len(), 2);

    let _ = fs::remove_dir_all(&dir);
    println!("TR8_CORE_FLOWS_OK");
}

#[test]
fn truth_r8_redaction_check_d_drive_vietnamese_and_space_username() {
    let mut cfg = Config::default();
    cfg.storage.addons_dir = r"D:\Users\Nguyễn Văn A\Vela\tools".to_string();
    cfg.storage.cache_dir = r"D:\Users\NGUYỄN VĂN A\Vela\cache".to_string();
    cfg.graphics.gpu_preference = r"C:\Users\Nguyễn Văn A\custom".to_string();
    cfg.performance.process_blacklist = vec![r"D:\Users\Nguyễn Văn A\Game.exe".to_string()];
    let logs = vec![
        r"last_wallpaper=D:\Users\Nguyễn Văn A\Videos\clip.mp4".to_string(),
        r"profile=D:\Users\Nguyen Van A".to_string(), // no trailing slash!
    ];
    let report = build_system_report(SystemReportInput {
        adapter_name: "RTX 3060",
        driver_info: "560.94",
        backend: "mf-d3d11-zerocopy",
        os_info: "windows",
        tier: HardwareTier::High,
        config: &cfg,
        log_lines: &logs,
        username_hint: Some("Nguyễn Văn A"),
    });
    let json = report.to_json_pretty().expect("json");
    let txt = report.to_text();
    let leaked_space_no_slash =
        redact_personal_paths(r"profile=D:\Users\Nguyen Van A", Some("Nguyen Van A"));
    println!(
        "TR8_REDACT_JSON_HAS_NGUYEN={}",
        json.contains("Nguyễn") || json.contains("NGUYỄN")
    );
    println!(
        "TR8_REDACT_TXT_HAS_NGUYEN={}",
        txt.contains("Nguyễn") || txt.contains("NGUYỄN")
    );
    println!("TR8_REDACT_NO_SLASH_SPACE={leaked_space_no_slash}");
    assert!(!json.contains("Nguyễn") && !json.contains("NGUYỄN"));
    assert!(!txt.contains("Nguyễn") && !txt.contains("NGUYỄN"));
}

#[test]
fn truth_r8_storage_addons_dir_and_cache_dir_ignored_by_paths_rs() {
    let dir = std::env::temp_dir().join(format!("vela_tr8_paths_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let exe = dir.join("exe");
    let app = dir.join("app");
    fs::create_dir_all(&exe).expect("exe");
    fs::create_dir_all(&app).expect("app");
    fs::write(
        app.join("config.toml"),
        "[storage]\nportable_mode = false\naddons_dir = \"custom_tools\"\ncache_dir = \"custom_cache\"\n",
    )
    .expect("cfg");
    let custom = vela_core::paths::resolve_app_paths_with_config(&exe, &app, false);
    assert_eq!(custom.addons_dir, app.join("custom_tools"));
    assert_eq!(custom.cache_dir, app.join("custom_cache"));
    let portable = vela_core::paths::resolve_app_paths_with_config(&exe, &app, true);
    assert_eq!(portable.addons_dir, exe.join("tools"));
    assert_eq!(portable.cache_dir, exe.join("cache"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truth_r8_system_report_and_updates_and_vela_manifest_gaps() {
    let state_src = read_src("crates/vela-ui/src/state.rs");
    let diag_src = read_src("crates/vela-ui/src/pages/diagnostics.rs");
    let pkg_src = read_src("crates/vela-core/src/package.rs");
    let updates_configurable = state_src.contains("check_github_updates_live")
        && diag_src.contains("diagnostics.update_repo")
        && diag_src.contains("add_enabled(\n            updates_enabled,")
        && diag_src.contains("diagnostics.updates_unconfigured");
    let report_fn_start = state_src
        .find("pub fn save_system_report(")
        .expect("save_system_report");
    let report_fn = &state_src[report_fn_start..(report_fn_start + 1200).min(state_src.len())];
    let report_uses_live_backend = report_fn.contains("engine_active_backend");
    let manifest_keeps_tuning =
        pkg_src.contains("pub default_brightness:") && pkg_src.contains("pub default_sharpness:");
    let leaked = redact_personal_paths(r"profile=D:\Users\Nguyen Van A", Some("Nguyen Van A"));
    assert!(
        updates_configurable
            && report_uses_live_backend
            && manifest_keeps_tuning
            && !leaked.contains("Van A"),
        "TRUTH-022: updates must be configurable via general.update_repo, report uses engine_active_backend, .vela keeps tuning, redaction covers spaced username without trailing slash (got '{leaked}')"
    );
}
