use vela_core::config::{Config, HardwareTier, Language};
use vela_core::diagnostics::{build_system_report, redact_personal_paths, SystemReportInput};
use vela_core::i18n::Catalog;

#[test]
fn qa_r9_redact_handles_win_mixed_case_forward_slash_linux_and_5000_log_cap() {
    let cases = [
        (
            r"C:\Users\TenCoDau\Videos\bg.mp4",
            Some("TenCoDau"),
            "TenCoDau",
        ),
        (r"c:\users\gitth\Desktop\wall.mp4", Some("gitth"), "gitth"),
        ("C:/Users/gitth/Videos/clip.mp4", Some("gitth"), "gitth"),
        ("/home/alice/videos/a.mp4", Some("alice"), "alice"),
        (
            r"ffmpeg stderr: cannot open C:\Users\gitth\Movies\secret.mp4",
            Some("gitth"),
            "gitth",
        ),
    ];
    for (raw, hint, needle) in cases {
        let out = redact_personal_paths(raw, hint);
        assert!(
            !out.to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase()),
            "leaked '{needle}' in redacted output: {out}"
        );
    }

    // 5,000 log lines -> capped to exactly last 100, redacted in BOTH TXT and JSON.
    let logs: Vec<String> = (0..5000)
        .map(|i| format!(r"line {i}: C:\Users\gitth\Desktop\clip_{i}.mp4"))
        .collect();
    let mut cfg = Config::default();
    // Clear public default repos ("GitTheFatRat/*") whose owner name shares prefix "gitth".
    cfg.general.catalog_repo = None;
    cfg.general.update_repo = None;
    let report = build_system_report(SystemReportInput {
        adapter_name: "RTX 3060",
        driver_info: "1.0",
        backend: "mf-d3d11-zerocopy",
        os_info: "windows",
        tier: HardwareTier::High,
        config: &cfg,
        log_lines: &logs,
        username_hint: Some("gitth"),
    });
    assert_eq!(report.recent_logs.len(), 100);
    assert!(report.recent_logs[0].contains("line 4900:"));
    assert!(report.recent_logs[99].contains("line 4999:"));
    let txt = report.to_text();
    let json = report.to_json_pretty().expect("json");
    assert!(!txt.to_ascii_lowercase().contains("gitth"));
    assert!(!json.to_ascii_lowercase().contains("gitth"));
}

#[test]
fn qa_r9_locales_en_vi_parity_and_no_bang_or_banned_hype_words() {
    let en = Catalog::load_default(Language::En).expect("en");
    let vi = Catalog::load_default(Language::Vi).expect("vi");
    let en_raw = include_str!("../../../locales/en.toml");
    let vi_raw = include_str!("../../../locales/vi.toml");
    let banned = [
        "blazingly fast",
        "seamless",
        "revolutionary",
        "effortless",
        "unleash",
        "powerhouse",
        "magic",
        "next-gen",
        "supercharged",
        "siêu mượt",
        "đột phá",
        "đỉnh cao",
        "ma thuật",
        "hoàn hảo tuyệt đối",
        "thần tốc",
    ];
    for (name, content) in [("en.toml", en_raw), ("vi.toml", vi_raw)] {
        assert!(!content.contains('!'), "{name} contains '!'");
        let lower = content.to_lowercase();
        for word in banned {
            assert!(
                !lower.contains(word),
                "{name} contains banned word '{word}'"
            );
        }
    }
    assert_ne!(
        en.t("library.volume_unavailable"),
        "library.volume_unavailable"
    );
    assert_ne!(
        vi.t("library.volume_unavailable"),
        "library.volume_unavailable"
    );
}

#[test]
fn qa_r9_bug_051_redact_misses_non_c_drive_and_blacklist_path_and_unicode_case() {
    let mut cfg = Config::default();
    cfg.performance
        .process_blacklist
        .push(r"C:\Users\gitth\Games\mygame.exe".to_string());
    let report = build_system_report(SystemReportInput {
        adapter_name: "GPU",
        driver_info: "1.0",
        backend: "mf",
        os_info: "windows",
        tier: HardwareTier::High,
        config: &cfg,
        log_lines: &[],
        username_hint: Some("gitth"),
    });
    let json = report.to_json_pretty().expect("json");
    let d_drive = redact_personal_paths(r"D:\Users\gitth\clip.mp4", None);
    let vn_case = redact_personal_paths(r"D:\TÊN\clip.mp4", Some("tên"));
    assert!(
        !json.contains("gitth") && !d_drive.contains("gitth") && !vn_case.contains("TÊN"),
        "redaction leak: blacklist_json_has_gitth={} d_drive={d_drive} vn_case={vn_case}",
        json.contains("gitth")
    );
}
