#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use vela_core::config::{load_config, save_config, Config};
use vela_core::library::{export_package_dir, LibraryEntry, LibraryIndex};
use vela_core::package::{parse_manifest_toml, PackageKind};
use vela_core::playlist::{Playlist, PlaylistStore, RotationInterval, MAX_ROTATION_MINUTES};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("sl_r01_{label}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("mkdir temp");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    #[allow(clippy::permissions_set_readonly_false)]
    fn drop(&mut self) {
        // Clear read-only flags before cleanup on Windows.
        if let Ok(rd) = fs::read_dir(&self.0) {
            for ent in rd.flatten() {
                if let Ok(meta) = ent.metadata() {
                    let mut perm = meta.permissions();
                    if perm.readonly() {
                        perm.set_readonly(false);
                        let _ = fs::set_permissions(ent.path(), perm);
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn sl_r01_utf8_bom_accepted_across_config_library_playlists_and_manifest() {
    let dir = TempDir::new("bom");

    let cfg_path = dir.path().join("config.toml");
    fs::write(
        &cfg_path,
        "\u{FEFF}[audio]\r\nmaster_volume = 0.25\n[performance]\r\nmax_fps = 120\n",
    )
    .unwrap();
    let cfg = load_config(&cfg_path).expect("config with UTF-8 BOM should load");
    assert_eq!(cfg.audio.master_volume, 0.25);
    assert_eq!(cfg.performance.max_fps, 120);

    let lib_path = dir.path().join("library.json");
    fs::write(&lib_path, "\u{FEFF}{\"entries\":[]}").unwrap();
    let lib = LibraryIndex::load(&lib_path).expect("library with UTF-8 BOM should load");
    assert!(lib.entries.is_empty());

    let pl_path = dir.path().join("playlists.json");
    fs::write(&pl_path, "\u{FEFF}{\"playlists\":[],\"assignments\":[]}").unwrap();
    let pl = PlaylistStore::load(&pl_path).expect("playlists with UTF-8 BOM should load");
    assert!(pl.playlists.is_empty());

    let manifest_bom =
        "\u{FEFF}id = \"demo_1\"\ntitle = \"Cảnh đẹp\"\nkind = \"video\"\nentry = \"clip.mp4\"\n";
    let parsed =
        parse_manifest_toml(manifest_bom.as_bytes()).expect("manifest with UTF-8 BOM should parse");
    assert_eq!(parsed.id, "demo_1");
    assert_eq!(parsed.title, "Cảnh đẹp");
}

#[test]
fn sl_r01_playlist_save_clamps_custom_interval_symmetrically_with_load() {
    let dir = TempDir::new("pl_sym");
    let pl_path = dir.path().join("playlists.json");
    let store = PlaylistStore {
        playlists: vec![
            Playlist {
                id: "p-zero".to_string(),
                name: "Zero".to_string(),
                entry_ids: vec![],
                interval: RotationInterval::Custom(0),
                shuffle: false,
                schedules: vec![],
            },
            Playlist {
                id: "p-huge".to_string(),
                name: "Huge".to_string(),
                entry_ids: vec![],
                interval: RotationInterval::Custom(999_999),
                shuffle: false,
                schedules: vec![],
            },
        ],
        assignments: vec![],
    };
    store.save(&pl_path).unwrap();
    let raw = fs::read_to_string(&pl_path).unwrap();
    assert!(
        !raw.contains("999999") && !raw.contains("\"minutes\": 0"),
        "save must clamp Custom interval symmetrically with load: {raw}"
    );
    let reloaded = PlaylistStore::load(&pl_path).unwrap();
    assert_eq!(reloaded.playlists[0].interval, RotationInterval::Custom(1));
    assert_eq!(
        reloaded.playlists[1].interval,
        RotationInterval::Custom(MAX_ROTATION_MINUTES)
    );
    // Idempotent round-trip
    reloaded.save(&pl_path).unwrap();
    assert_eq!(PlaylistStore::load(&pl_path).unwrap(), reloaded);
}

#[test]
fn sl_r01_export_package_sanitizes_nan_inf_and_zero_fps() {
    let dir = TempDir::new("export_nan");
    let media = dir.path().join("sample.mp4");
    fs::write(&media, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
    let out_dir = dir.path().join("out.vela");
    let entry = LibraryEntry {
        id: "nan_clip".to_string(),
        title: "NaN Test".to_string(),
        author: String::new(),
        kind: PackageKind::Video,
        source_path: media,
        package_dir: None,
        preview_path: None,
        tags: vec![],
        favorite: false,
        volume: f32::NAN,
        speed: f32::INFINITY,
        brightness: f32::NEG_INFINITY,
        contrast: 99.0,
        saturation: -3.0,
        sharpness: f32::NAN,
        fit_mode: vela_core::config::FitMode::Fill,
        default_fps: 0,
        width: None,
        height: None,
        file_size_bytes: None,
        catalog_id: None,
        missing: false,
    };
    export_package_dir(&entry, &out_dir).expect("export must sanitize NaN/Inf/0fps cleanly");
    let manifest_bytes = fs::read(out_dir.join("manifest.toml")).unwrap();
    let manifest = parse_manifest_toml(&manifest_bytes).unwrap();
    assert_eq!(manifest.default_volume, 0.0);
    assert_eq!(manifest.default_speed, 1.0);
    assert_eq!(manifest.default_brightness, 0.0);
    assert_eq!(manifest.default_contrast, 1.5);
    assert_eq!(manifest.default_saturation, 0.0);
    assert_eq!(manifest.default_sharpness, 0.0);
    assert_eq!(manifest.default_fps, 60);
}

#[test]
fn sl_r01_dirty_toml_and_json_extremes_never_panic() {
    let dir = TempDir::new("dirty");
    let cfg_path = dir.path().join("config.toml");
    let mut split_vn = b"[general]\nupdate_repo = \"".to_vec();
    let vn = "đẹp".as_bytes();
    split_vn.extend_from_slice(&vn[..1]); // cut mid-codepoint

    for (name, bytes) in [
        ("ws_only", b"   \r\n\t  ".as_slice()),
        ("null_bytes", b"\x00\x00\x00\x00"),
        ("single_brace", b"{"),
        (
            "dup_key",
            b"[audio]\nmaster_volume = 0.2\nmaster_volume = 0.8\n",
        ),
        ("wrong_type_fps", b"[performance]\nmax_fps = \"60\"\n"),
        ("wrong_type_bool", b"[audio]\nmuted = \"yes\"\n"),
        ("neg_opacity", b"[taskbar]\nopacity = -999999\n"),
        ("split_utf8", split_vn.as_slice()),
    ] {
        fs::write(&cfg_path, bytes).unwrap();
        let res = load_config(&cfg_path);
        if name == "ws_only" {
            assert_eq!(
                res.unwrap(),
                Config::default(),
                "whitespace-only toml yields defaults"
            );
        } else {
            assert!(
                res.is_err(),
                "expected Err for dirty config '{name}', got {res:?}"
            );
        }
    }

    let lib_path = dir.path().join("library.json");
    let mut deep = String::new();
    for _ in 0..100 {
        deep.push('[');
    }
    for _ in 0..100 {
        deep.push(']');
    }
    let big_junk = format!(
        "{{\"entries\":[{}]}}",
        (0..2000).map(|_| "123").collect::<Vec<_>>().join(",")
    );
    for (name, raw) in [
        ("nulls", "\x00\x00\x00".to_string()),
        ("brace", "{".to_string()),
        ("overflow_num", "{\"entries\":[{\"id\":\"a\",\"title\":\"b\",\"kind\":\"video\",\"source_path\":\"x\",\"file_size_bytes\":999999999999999999999}]}".to_string()),
        ("deep_nest", deep),
        ("big_junk_arr", big_junk),
    ] {
        fs::write(&lib_path, raw.as_bytes()).unwrap();
        assert!(
            LibraryIndex::load(&lib_path).is_err(),
            "expected Err for dirty library '{name}'"
        );
    }

    // Extreme floats (1e308 -> Inf, 1e-320 -> 0.0, -0.0 -> +0.0) sanitize cleanly on load.
    fs::write(
        &lib_path,
        r#"{"entries":[{"id":"a","title":"b","kind":"video","source_path":"x","volume":1e308,"speed":1e-320,"brightness":-0.0,"default_fps":0}]}"#,
    )
    .unwrap();
    let extreme = LibraryIndex::load(&lib_path).unwrap();
    assert_eq!(extreme.entries[0].volume, 0.0);
    assert_eq!(extreme.entries[0].volume.to_bits(), 0.0f32.to_bits());
    assert_eq!(extreme.entries[0].speed, 0.5);
    assert_eq!(extreme.entries[0].brightness.to_bits(), 0.0f32.to_bits());
    assert_eq!(extreme.entries[0].default_fps, 60);

    // Negative zero normalization & idempotent round-trip on config.
    let mut cfg = Config::default();
    cfg.audio.master_volume = -0.0;
    save_config(&cfg_path, &cfg).unwrap();
    let reloaded = load_config(&cfg_path).unwrap();
    assert_eq!(reloaded.audio.master_volume.to_bits(), 0.0f32.to_bits());
}

#[test]
fn sl_r01_readonly_target_preserves_original_and_leaves_no_tmp() {
    let dir = TempDir::new("readonly");
    let cfg_path = dir.path().join("config.toml");
    let lib_path = dir.path().join("library.json");
    let pl_path = dir.path().join("playlists.json");
    save_config(&cfg_path, &Config::default()).unwrap();
    LibraryIndex::default().save(&lib_path).unwrap();
    PlaylistStore::default().save(&pl_path).unwrap();
    let orig_cfg = fs::read_to_string(&cfg_path).unwrap();
    let orig_lib = fs::read_to_string(&lib_path).unwrap();
    let orig_pl = fs::read_to_string(&pl_path).unwrap();

    for p in [&cfg_path, &lib_path, &pl_path] {
        let mut perm = fs::metadata(p).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(p, perm).unwrap();
    }

    let mut cfg2 = Config::default();
    cfg2.audio.master_volume = 0.9;
    assert!(save_config(&cfg_path, &cfg2).is_err());
    assert!(LibraryIndex::default().save(&lib_path).is_err());
    assert!(PlaylistStore::default().save(&pl_path).is_err());

    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);
    assert_eq!(fs::read_to_string(&lib_path).unwrap(), orig_lib);
    assert_eq!(fs::read_to_string(&pl_path).unwrap(), orig_pl);

    let leftover_tmp: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .collect();
    assert!(
        leftover_tmp.is_empty(),
        "leftover tmp files: {leftover_tmp:?}"
    );
}

#[test]
fn sl_r01_concurrent_saves_do_not_collide_on_tmp_or_corrupt_files() {
    let dir = TempDir::new("concurrent");
    let lib_path = Arc::new(dir.path().join("library.json"));
    let pl_path = Arc::new(dir.path().join("playlists.json"));

    let mut handles = Vec::new();
    for t in 0..4 {
        let lp = Arc::clone(&lib_path);
        let pp = Arc::clone(&pl_path);
        handles.push(thread::spawn(move || {
            for i in 0..25 {
                let mut lib = LibraryIndex::default();
                lib.upsert(LibraryEntry {
                    id: format!("e-{t}-{i}"),
                    title: format!("T {t} {i}"),
                    author: String::new(),
                    kind: PackageKind::Video,
                    source_path: PathBuf::from("a.mp4"),
                    package_dir: None,
                    preview_path: None,
                    tags: vec![],
                    favorite: false,
                    volume: 0.5,
                    speed: 1.0,
                    brightness: 0.0,
                    contrast: 1.0,
                    saturation: 1.0,
                    sharpness: 0.0,
                    fit_mode: vela_core::config::FitMode::Fill,
                    default_fps: 60,
                    width: None,
                    height: None,
                    file_size_bytes: None,
                    catalog_id: None,
                    missing: false,
                });
                let _ = lib.save(&lp);

                let pl = PlaylistStore {
                    playlists: vec![Playlist {
                        id: format!("p-{t}-{i}"),
                        name: "P".to_string(),
                        entry_ids: vec![],
                        interval: RotationInterval::Every1h,
                        shuffle: false,
                        schedules: vec![],
                    }],
                    assignments: vec![],
                };
                let _ = pl.save(&pp);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // Resulting files must always be valid JSON, and zero .tmp leftovers remain.
    assert!(LibraryIndex::load(&lib_path).is_ok());
    assert!(PlaylistStore::load(&pl_path).is_ok());
    let leftover_tmp: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .collect();
    assert!(
        leftover_tmp.is_empty(),
        "leftover tmp files: {leftover_tmp:?}"
    );
}
