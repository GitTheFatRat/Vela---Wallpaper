#![allow(clippy::expect_used)]

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

use vela_core::config::{load_config, save_config, Config};
use vela_core::library::{LibraryEntry, LibraryIndex};
use vela_core::playlist::PlaylistStore;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> std::path::PathBuf {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("vela_qa_r10_{label}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn qa_r10_corrupt_empty_binary_truncated_and_missing_fields_state_files() {
    let dir = temp_dir("corrupt");

    // 1. config.toml: empty -> defaults, binary junk & truncated TOML -> Err, missing new field -> defaults.
    let cfg_path = dir.join("config.toml");
    fs::write(&cfg_path, "").expect("write empty config");
    assert_eq!(
        load_config(&cfg_path).expect("empty toml parses"),
        Config::default()
    );

    fs::write(&cfg_path, [0x00u8, 0xFF, 0xFE, 0x80]).expect("write binary config");
    assert!(load_config(&cfg_path).is_err(), "binary config must error");

    fs::write(&cfg_path, "[audio]\nmaster_volume = 0.5\n[storage\n").expect("write truncated");
    assert!(load_config(&cfg_path).is_err(), "truncated toml must error");

    fs::write(&cfg_path, "[storage]\nportable_mode = true\n").expect("write missing auto_setup");
    let loaded_cfg = load_config(&cfg_path).expect("missing field config");
    assert!(loaded_cfg.storage.portable_mode);
    assert!(!loaded_cfg.storage.auto_setup_addons);

    // 2. config.toml extreme master_volume: -999, nan, inf all normalize cleanly.
    let default_vol = Config::default().audio.master_volume;
    for (raw, expected) in [
        ("[audio]\nmaster_volume = -999.0\n", 0.0),
        ("[audio]\nmaster_volume = nan\n", default_vol),
        ("[audio]\nmaster_volume = inf\n", default_vol),
    ] {
        fs::write(&cfg_path, raw).expect("write extreme vol");
        let cfg = load_config(&cfg_path).expect("extreme vol parses");
        assert_eq!(cfg.audio.master_volume, expected, "raw={raw}");
    }

    // 3. library.json: empty, binary junk, truncated JSON -> Err; missing sharpness -> 0.0.
    let lib_path = dir.join("library.json");
    for (name, bytes) in [
        ("empty", b"".as_slice()),
        ("binary", &[0x00u8, 0xFF, 0xFE, 0x80]),
        ("truncated", br#"{"entries":[{"id":"a""#),
    ] {
        fs::write(&lib_path, bytes).expect("write bad lib");
        assert!(
            LibraryIndex::load(&lib_path).is_err(),
            "library {name} must error"
        );
    }

    let old_lib =
        r#"{"entries":[{"id":"old","title":"Old","kind":"video","source_path":"a.mp4"}]}"#;
    fs::write(&lib_path, old_lib).expect("write old lib");
    let lib = LibraryIndex::load(&lib_path).expect("old lib loads");
    assert_eq!(lib.entries.len(), 1);
    assert_eq!(lib.entries[0].sharpness, 0.0);

    // 4. playlists.json: empty, binary junk, truncated JSON -> Err.
    let pl_path = dir.join("playlists.json");
    for (name, bytes) in [
        ("empty", b"".as_slice()),
        ("binary", &[0x00u8, 0xFF, 0xFE, 0x80]),
        ("truncated", br#"{"playlists":[{"id":"p""#),
    ] {
        fs::write(&pl_path, bytes).expect("write bad pl");
        assert!(
            PlaylistStore::load(&pl_path).is_err(),
            "playlists {name} must error"
        );
    }

    // 5. NaN/inf in LibraryEntry::upsert sanitize to defaults.
    let mut sanitized = LibraryIndex::default();
    let entry: LibraryEntry = serde_json::from_str(
        r#"{"id":"x","title":"X","kind":"video","source_path":"x.mp4","volume":-999.0,"speed":-5.0,"sharpness":50.0}"#,
    )
    .expect("parse entry");
    sanitized.upsert(entry);
    assert_eq!(sanitized.entries[0].volume, 0.0);
    assert_eq!(sanitized.entries[0].speed, 0.5);
    assert_eq!(sanitized.entries[0].sharpness, 1.0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn qa_r10_bug_057_load_config_and_library_leave_extreme_values_unclamped() {
    let dir = temp_dir("extremes");

    let cfg_path = dir.join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[performance]\nmax_fps = 9999\n[display]\ncrossfade_ms = {}\n",
            u32::MAX
        ),
    )
    .expect("write cfg");
    let cfg = load_config(&cfg_path).expect("load cfg");
    save_config(&cfg_path, &cfg).expect("save cfg");

    let lib_path = dir.join("library.json");
    fs::write(
        &lib_path,
        r#"{"entries":[{"id":"e1","title":"E1","kind":"video","source_path":"a.mp4","volume":-999.0,"speed":0.0,"sharpness":50.0}]}"#,
    )
    .expect("write lib");
    let lib = LibraryIndex::load(&lib_path).expect("load lib");
    let e = &lib.entries[0];

    let _ = fs::remove_dir_all(&dir);
    assert!(
        cfg.performance.max_fps <= 240
            && cfg.display.crossfade_ms <= 5000
            && e.volume >= 0.0
            && e.speed >= 0.5
            && e.sharpness <= 1.0,
        "unclamped values: max_fps={} crossfade_ms={} volume={} speed={} sharpness={}",
        cfg.performance.max_fps,
        cfg.display.crossfade_ms,
        e.volume,
        e.speed,
        e.sharpness
    );
}
