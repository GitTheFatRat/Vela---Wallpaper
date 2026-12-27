#![allow(clippy::expect_used)]

use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use vela_core::addons::{extract_zip_safely_strip_root, remove_addon, AddonKind, AddonSpec};
use vela_core::config::{load_config, FitMode};
use vela_core::library::{export_package_dir, LibraryEntry, LibraryIndex};
use vela_core::package::{
    parse_manifest_toml, validate_package_dir, validate_relative_asset_path, PackageKind,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct IsolatedRoot(PathBuf);

impl IsolatedRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("vela_qa_r3_{label}_{}_{n}", std::process::id()));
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

fn make_zip(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        for (name, data, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(*method);
            zw.start_file(*name, opts).expect("start zip file");
            zw.write_all(data).expect("write zip data");
        }
        zw.finish().expect("finish zip");
    }
    buf.into_inner()
}

#[test]
fn qa_r3_library_stress_550_entries_load_save_filter_and_edge_strings() {
    let root = IsolatedRoot::new("stress");
    let index_path = root.0.join("library.json");
    let mut lib = LibraryIndex::default();

    let long_title = "X".repeat(120);
    let mut hundred_tags = vec!["   ".to_string(), "dup".to_string(), "DUP".to_string()];
    for i in 0..97 {
        hundred_tags.push(format!("tag-{i}"));
    }

    for i in 0..550usize {
        lib.upsert(LibraryEntry {
            id: format!("wall-{i:04}"),
            title: if i == 0 {
                long_title.clone()
            } else {
                format!("Scene {i} regex [a](b)*\\? bình minh")
            },
            author: String::new(),
            kind: PackageKind::Video,
            source_path: root.0.join(format!("w{i}.mp4")),
            package_dir: None,
            preview_path: None,
            tags: if i == 0 {
                hundred_tags.clone()
            } else {
                vec!["night".to_string(), "calm".to_string()]
            },
            favorite: i % 10 == 0,
            volume: 0.25,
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
        });
    }

    let t_save = Instant::now();
    lib.save(&index_path).expect("save 550 entries");
    let save_ms = t_save.elapsed().as_secs_f64() * 1000.0;

    let t_load = Instant::now();
    let reloaded = LibraryIndex::load(&index_path).expect("load 550 entries");
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(reloaded.entries.len(), 550);

    let t_filter = Instant::now();
    let r_regex = reloaded.filter_entries("[a](b)*\\?", None, false);
    assert_eq!(r_regex.len(), 549);
    let r_long = reloaded.filter_entries(&"q".repeat(5000), None, false);
    assert!(r_long.is_empty());
    let r_blank_tag = reloaded.filter_entries("", Some("   "), false);
    assert_eq!(r_blank_tag.len(), 550);
    let filter_ms = t_filter.elapsed().as_secs_f64() * 1000.0;

    println!(
        "QA_R3_BENCH: entries=550 save_ms={save_ms:.2} load_ms={load_ms:.2} filter_ms={filter_ms:.2}"
    );
}

#[test]
fn qa_r3_library_and_config_corrupt_json_toml_return_err_not_silent_empty() {
    let root = IsolatedRoot::new("corrupt_state");
    let lib_path = root.0.join("library.json");
    let partial_bad = br#"{"entries":[{"id":"ok","title":"Ok","kind":"video","source_path":"a.mp4"},{"id":"bad","title":"MissingKind"}]}"#;
    fs::write(&lib_path, partial_bad).expect("write bad library.json");
    assert!(LibraryIndex::load(&lib_path).is_err());

    let cfg_path = root.0.join("config.toml");
    fs::write(&cfg_path, "[display]\nfit_mode = \"invalid_mode").expect("write broken config");
    assert!(load_config(&cfg_path).is_err());
}

#[test]
fn qa_r3_package_dir_blocks_empty_missing_corrupt_traversal_and_unc() {
    let root = IsolatedRoot::new("pkg_bad");
    // Empty dir
    let empty_dir = root.0.join("empty.vela");
    fs::create_dir_all(&empty_dir).expect("mkdir empty");
    assert!(validate_package_dir(&empty_dir).is_err());

    // Corrupt / truncated manifest.toml
    let bad_dir = root.0.join("bad.vela");
    fs::create_dir_all(&bad_dir).expect("mkdir bad");
    fs::write(bad_dir.join("manifest.toml"), "id = \"x\"\ntitle = ").expect("write bad toml");
    assert!(validate_package_dir(&bad_dir).is_err());

    // Traversal, absolute, and UNC entry paths must be rejected.
    for evil in [
        r"..\..\Windows\System32\cmd.exe",
        r"C:\Windows\System32\cmd.exe",
        r"\\server\share\evil.mp4",
        "../../evil.mp4",
    ] {
        assert!(
            validate_relative_asset_path(evil).is_err(),
            "must reject {evil}"
        );
        let m = format!("id = \"x\"\ntitle = \"X\"\nkind = \"video\"\nentry = {evil:?}\n");
        assert!(
            parse_manifest_toml(m.as_bytes()).is_err(),
            "manifest must reject {evil}"
        );
    }
}

#[test]
fn qa_r3_zip_slip_and_truncated_archive_are_rejected_and_staging_cleaned() {
    let root = IsolatedRoot::new("zip_sec");
    let staging = root.0.join(".staging-test");
    let evil_zip = make_zip(&[
        ("pkg/ok.txt", b"ok", CompressionMethod::Stored),
        ("pkg/../../evil.txt", b"pwned", CompressionMethod::Stored),
    ]);
    assert!(extract_zip_safely_strip_root(&evil_zip, &staging, true).is_err());
    assert!(!root.0.join("evil.txt").exists());
    assert!(!root.0.join("../evil.txt").exists());

    let evil_backslash = make_zip(&[(r"..\evil.exe", b"mz", CompressionMethod::Stored)]);
    assert!(extract_zip_safely_strip_root(&evil_backslash, &staging, false).is_err());
    assert!(!root.0.join("evil.exe").exists());

    let truncated = &evil_zip[..evil_zip.len() / 2];
    assert!(extract_zip_safely_strip_root(truncated, &staging, true).is_err());

    // Verify addon removal refuses traversal IDs as well.
    let bad_spec = AddonSpec {
        id: "../../outside".to_string(),
        kind: AddonKind::Ffmpeg,
        version: "0.0.0".to_string(),
        release_api_url: String::new(),
        exe_rel_path: "x.exe".to_string(),
        system_exe_name: "x.exe".to_string(),
    };
    assert!(remove_addon(&root.0.join("tools"), &bad_spec).is_err());
}

#[test]
fn qa_r3_bug_013_depth_check_export_and_remove_do_not_escape() {
    let root = IsolatedRoot::new("bug013_depth");
    let src = root.0.join("video.mp4");
    fs::write(&src, b"vid").expect("write src");
    let pkg_dir = root.0.join("evil.vela");
    fs::create_dir_all(&pkg_dir).expect("mkdir pkg");
    fs::write(pkg_dir.join("video.mp4"), b"vid").expect("write pkg video");
    fs::write(
        pkg_dir.join("manifest.toml"),
        "id = \"../../outside_escape\"\ntitle = \"Evil\"\nkind = \"video\"\nentry = \"video.mp4\"\n",
    )
    .expect("write manifest");

    let mut lib = LibraryIndex::default();
    assert!(
        lib.import_package_dir(&pkg_dir).is_err(),
        "QA-BUG-013 fixed: traversal manifest id must be rejected on import"
    );

    // Valid package id imports, exports inside dest, and remove never deletes original source.
    fs::write(
        pkg_dir.join("manifest.toml"),
        "id = \"safe-pkg_01\"\ntitle = \"Safe\"\nkind = \"video\"\nentry = \"video.mp4\"\n",
    )
    .expect("write safe manifest");
    let entry = lib.import_package_dir(&pkg_dir).expect("safe import");
    let export_out = root.0.join("exported");
    let exported = export_package_dir(&entry, &export_out).expect("export");
    assert!(exported.starts_with(&export_out));
    assert!(lib.remove(&entry.id));
    assert!(src.is_file());
}

#[test]
fn qa_r3_bug_019_validate_relative_asset_path_allows_windows_reserved_names() {
    for reserved in ["CON", "NUL", "AUX", "PRN", "COM1", "LPT1.mp4", "con.png"] {
        let res = validate_relative_asset_path(reserved);
        assert!(
            res.is_err(),
            "expected Windows reserved device name '{reserved}' to be rejected, got {res:?}"
        );
    }
}

#[test]
fn qa_r3_bug_020_zip_extraction_has_no_decompression_size_limit_zip_bomb() {
    let root = IsolatedRoot::new("zip_bomb");
    let staging = root.0.join(".staging-bomb");
    // 25 MiB of zeros compresses to ~25 KiB (ratio ~1000:1) — demonstrates missing max_bytes cap.
    // A real 100 KiB zip bomb would expand to >100 MiB..10 GiB and exhaust disk.
    let payload = vec![0u8; 25 * 1024 * 1024];
    let bomb = make_zip(&[("pkg/zeros.bin", &payload, CompressionMethod::Deflated)]);
    assert!(
        bomb.len() < 100 * 1024,
        "zip should be tiny (<100 KiB), got {}",
        bomb.len()
    );
    let res = extract_zip_safely_strip_root(&bomb, &staging, true);
    assert!(
        res.is_err(),
        "expected zip decompression limit to reject 1000:1 / 25 MiB entry (zip len {} B), got Ok",
        bomb.len()
    );
}

#[test]
fn qa_r3_bug_021_library_upsert_does_not_dedup_or_strip_blank_tags() {
    let root = IsolatedRoot::new("tags_dup");
    let mut lib = LibraryIndex::default();
    lib.upsert(LibraryEntry {
        id: "t1".to_string(),
        title: "Tags".to_string(),
        author: String::new(),
        kind: PackageKind::Image,
        source_path: root.0.join("a.png"),
        package_dir: None,
        preview_path: None,
        tags: vec!["   ".to_string(), "night".to_string(), "NIGHT".to_string()],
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
    });
    let tags = &lib.get("t1").expect("entry").tags;
    assert_eq!(
        tags.len(),
        1,
        "expected blank and case-duplicate tags normalized to 1, got {tags:?}"
    );
}
