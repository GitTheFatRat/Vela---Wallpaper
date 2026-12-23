use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use vela_core::config::{save_config, Config};
use vela_core::diagnostics::{
    build_system_report, redact_personal_paths, sanitize_single_line_log, SystemReportInput,
};
use vela_core::paths::{
    exe_parent_dir, resolve_app_paths_with_config, ADDONS_DIR_NAME, CACHE_DIR_NAME,
    PORTABLE_FLAG_FILE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_root(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("vela_sl_r04_{label}_{}_{n}", std::process::id()))
}

#[test]
fn sl_r04_portable_paths_priority_readonly_and_special_win_paths() {
    let root = temp_root("paths");
    let _ = fs::remove_dir_all(&root);
    let exe_dir = root.join("Thư mục [2026] & 100% 'Vela'");
    let app_dir = root.join("appdata_fake");
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();

    // Bare relative filename resolves parent to "." instead of "".
    assert_eq!(exe_parent_dir(Path::new("Vela.exe")), PathBuf::from("."));
    assert_eq!(
        exe_parent_dir(Path::new(r"C:\Apps\Vela.exe")),
        PathBuf::from(r"C:\Apps")
    );

    // Non-portable rejects `..` traversal in custom subdirs.
    let mut std_cfg = Config::default();
    std_cfg.storage.addons_dir = r"..\..\evil".to_string();
    std_cfg.storage.cache_dir = r"..\escape".to_string();
    save_config(&app_dir.join("config.toml"), &std_cfg).unwrap();
    let std_paths = resolve_app_paths_with_config(&exe_dir, &app_dir, false);
    assert!(!std_paths.portable);
    assert_eq!(std_paths.addons_dir, app_dir.join(ADDONS_DIR_NAME));
    assert_eq!(std_paths.cache_dir, app_dir.join(CACHE_DIR_NAME));

    // --portable ignores app_data config and keeps all paths inside exe_dir even if read-only.
    let p_paths = resolve_app_paths_with_config(&exe_dir, &app_dir, true);
    assert!(p_paths.portable);
    assert_eq!(p_paths.base_dir, exe_dir);
    assert_eq!(p_paths.addons_dir, exe_dir.join(ADDONS_DIR_NAME));
    assert_eq!(p_paths.cache_dir, exe_dir.join(CACHE_DIR_NAME));

    let cfg_file = p_paths.config_file.clone();
    fs::write(&cfg_file, "[general]\n").unwrap();
    let mut ro = fs::metadata(&cfg_file).unwrap().permissions();
    ro.set_readonly(true);
    fs::set_permissions(&cfg_file, ro).unwrap();
    assert!(save_config(&cfg_file, &Config::default()).is_err());
    // Must not silently write a fallback config into app_dir.
    assert!(fs::read_to_string(app_dir.join("config.toml"))
        .unwrap()
        .contains("evil"));
    #[allow(clippy::permissions_set_readonly_false)]
    {
        let mut rw = fs::metadata(&cfg_file).unwrap().permissions();
        rw.set_readonly(false);
        let _ = fs::set_permissions(&cfg_file, rw);
    }

    // Verbatim \\?\ prefix + >260 char directory path.
    let deep_name = "a".repeat(80);
    let long_exe = PathBuf::from(format!(
        r"\\?\{}\d1_{deep_name}\d2_{deep_name}\d3_{deep_name}",
        root.display()
    ));
    let long_paths = resolve_app_paths_with_config(&long_exe, &app_dir, true);
    assert!(long_paths.base_dir.to_string_lossy().starts_with(r"\\?\"));
    assert!(long_paths.config_file.to_string_lossy().len() > 260);

    // portable.flag beats non-portable app_data config.
    fs::write(exe_dir.join(PORTABLE_FLAG_FILE), "").unwrap();
    let flag_paths = resolve_app_paths_with_config(&exe_dir, &app_dir, false);
    assert!(flag_paths.portable);
    assert_eq!(flag_paths.base_dir, exe_dir);

    // NTFS junction test (removed via rmdir before recursive cleanup of root).
    #[cfg(windows)]
    {
        let target = root.join("junction_target");
        let link = root.join("junction_link");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(PORTABLE_FLAG_FILE), "").unwrap();
        let status = Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status();
        if status.is_ok_and(|s| s.success()) {
            let jp = resolve_app_paths_with_config(&link, &app_dir, false);
            assert!(jp.portable);
            assert_eq!(jp.base_dir, link);
            let _ = Command::new("cmd.exe")
                .args(["/C", "rmdir", &link.to_string_lossy()])
                .status();
        }
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sl_r04_redact_urls_tokens_bearer_log_injection_and_64kb_cap() {
    let raw = concat!(
        r"\\?\C:\Users\SecretName\Desktop\wall.mp4 ",
        "https://alice:s3cr3t@example.com/dl?token=tok123&api_key=key456&sig=sig789#frag ",
        "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sign"
    );
    let out = redact_personal_paths(raw, Some("SecretName"));
    for leak in [
        "SecretName",
        "alice:s3cr3t",
        "tok123",
        "key456",
        "sig789",
        "eyJhbGciOiJIUzI1NiJ9",
    ] {
        assert!(!out.contains(leak), "leaked '{leak}' in: {out}");
    }
    assert!(out.contains("C:\\Users\\<USER>\\Desktop\\wall.mp4"));
    assert!(out.contains("<REDACTED>@example.com"));
    assert!(out.contains("token=<REDACTED>"));
    assert!(out.contains("api_key=<REDACTED>"));
    assert!(out.contains("sig=<REDACTED>"));
    assert!(out.contains("Bearer <REDACTED>"));

    // CR/LF log injection & >64 KiB multibyte UTF-8 truncation boundary.
    let injected = format!("first\r\nforged\tline\0end {}", "ư".repeat(40_000));
    let safe = sanitize_single_line_log(&injected, 4096);
    assert!(
        !safe.contains('\r')
            && !safe.contains('\n')
            && !safe.contains('\0')
            && !safe.contains('\t')
    );
    assert!(safe.len() <= 4096);

    let cfg = Config::default();
    let lines = vec!["ok\r\nINJECTED: line https://u:p@x.test/?access_token=abc".to_string()];
    let report = build_system_report(SystemReportInput {
        adapter_name: "GPU",
        driver_info: "1.0",
        backend: "dx12",
        os_info: "win10",
        tier: vela_core::config::HardwareTier::High,
        config: &cfg,
        log_lines: &lines,
        username_hint: Some("SecretName"),
    });
    assert!(!report.recent_logs[0].contains('\r') && !report.recent_logs[0].contains('\n'));
    assert!(!report.recent_logs[0].contains("u:p"));
    assert!(!report.recent_logs[0].contains("abc"));
}
