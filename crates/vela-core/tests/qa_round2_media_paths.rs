#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use vela_core::addons::{
    build_ffprobe_fps_args, build_thumbnail_ffmpeg_args, parse_video_dimensions_from_stderr,
};
use vela_core::library::{export_package_dir, LibraryIndex};
use vela_core::package::{parse_manifest_toml, validate_package_dir};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct IsolatedRoot(PathBuf);

impl IsolatedRoot {
    fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("vela_qa_r2_{label}_{}_{n}", std::process::id()));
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

const VN_DIR: &str = "Hình nền động (4K) — mới nhất [2026]";
const VN_FILE: &str = "bình minh & 100% #1 'test'.mp4";
const VALID_MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom";

#[test]
fn qa_r2_vietnamese_special_path_import_args_and_export_round_trip() {
    let root = IsolatedRoot::new("vn_paths");
    let media_dir = root.0.join(VN_DIR);
    fs::create_dir_all(&media_dir).expect("mkdir vn dir");
    let media = media_dir.join(VN_FILE);
    fs::write(&media, VALID_MP4).expect("write vn media");

    let mut lib = LibraryIndex::default();
    let entry = lib
        .import_media_file(&media, None)
        .expect("import Vietnamese path");
    assert_eq!(entry.source_path, media);
    assert_eq!(entry.title, "bình minh & 100% #1 'test'");

    // Thumbnail and ffprobe argv must preserve exact Unicode/special characters as single argv entries.
    let thumb_out = root
        .0
        .join("cache")
        .join("previews")
        .join(format!("{}.jpg", entry.id));
    let thumb_args = build_thumbnail_ffmpeg_args(&media, &thumb_out, 1, 640);
    let i_pos = thumb_args.iter().position(|a| a == "-i").expect("has -i");
    assert_eq!(thumb_args[i_pos + 1], media.to_string_lossy());
    assert_eq!(
        thumb_args.last().map(String::as_str),
        Some(thumb_out.to_string_lossy().as_ref())
    );

    let probe_args = build_ffprobe_fps_args(&media);
    assert_eq!(
        probe_args.last().map(String::as_str),
        Some(media.to_string_lossy().as_ref())
    );

    // Export .vela directory keeps Vietnamese filename intact and validates cleanly.
    let export_dir = root.0.join("exported.vela");
    let out = export_package_dir(&entry, &export_dir).expect("export vn .vela");
    assert!(out.join(VN_FILE).is_file());
    let manifest = validate_package_dir(&out).expect("validate exported vn .vela");
    assert_eq!(manifest.entry, VN_FILE);
}

#[test]
fn qa_r2_two_distinct_wall_mp4_files_get_distinct_ids() {
    let root = IsolatedRoot::new("same_basename");
    let d1 = root.0.join("dir_a");
    let d2 = root.0.join("dir_b");
    fs::create_dir_all(&d1).expect("mkdir d1");
    fs::create_dir_all(&d2).expect("mkdir d2");
    let f1 = d1.join("wall.mp4");
    let f2 = d2.join("wall.mp4");
    fs::write(&f1, VALID_MP4).expect("write f1");
    fs::write(&f2, VALID_MP4).expect("write f2");

    let mut lib = LibraryIndex::default();
    let e1 = lib.import_media_file(&f1, None).expect("import f1");
    let e2 = lib.import_media_file(&f2, None).expect("import f2");
    assert_ne!(e1.id, e2.id);
    assert_eq!(lib.entries.len(), 2);
}

#[test]
fn qa_r2_missing_remove_never_deletes_user_original_file() {
    let root = IsolatedRoot::new("lifecycle");
    let orig = root.0.join("user_video.mp4");
    let renamed = root.0.join("user_video_moved.mp4");
    fs::write(&orig, VALID_MP4).expect("write orig");

    let mut lib = LibraryIndex::default();
    let entry = lib.import_media_file(&orig, None).expect("import orig");
    fs::rename(&orig, &renamed).expect("rename orig");
    assert_eq!(lib.refresh_missing_flags(), 1);
    assert!(lib.get(&entry.id).expect("exists").missing);

    // Relink to renamed file itself, then remove from library.
    lib.relink_entry(&entry.id, &renamed)
        .expect("relink renamed");
    assert!(!lib.get(&entry.id).expect("exists").missing);
    assert!(lib.remove(&entry.id));
    assert!(renamed.is_file());
    assert_eq!(fs::read(&renamed).expect("read"), VALID_MP4);
}

#[test]
fn qa_r2_parse_video_dimensions_ignores_sub_16px_video() {
    // Documents behavior for 1x1 synthetic clip metadata from ffmpeg stderr.
    let stderr = "  Stream #0:0: Video: h264, yuv420p, 1x1 [SAR 1:1 DAR 1:1], 25 fps";
    assert_eq!(parse_video_dimensions_from_stderr(stderr), None);
}

#[test]
fn qa_r2_bug_010_import_accepts_zero_byte_and_txt_renamed_to_media() {
    let root = IsolatedRoot::new("junk_import");
    let mut lib = LibraryIndex::default();
    for name in ["fake.mp4", "fake.png", "fake.gif", "fake.wgsl", "empty.mp4"] {
        let p = root.0.join(name);
        let content: &[u8] = if name == "empty.mp4" {
            b""
        } else {
            b"plain text disguised as media"
        };
        fs::write(&p, content).expect("write junk");
        let res = lib.import_media_file(&p, None);
        assert!(
            res.is_err(),
            "expected junk/0-byte file {name} to be rejected on import, got {res:?}"
        );
    }
}

#[test]
fn qa_r2_bug_011_importing_same_file_three_times_creates_duplicates() {
    let root = IsolatedRoot::new("dup_import");
    let file = root.0.join("repeat.mp4");
    fs::write(&file, VALID_MP4).expect("write");

    let mut lib = LibraryIndex::default();
    let _ = lib.import_media_file(&file, None).expect("1");
    let _ = lib.import_media_file(&file, None).expect("2");
    let _ = lib.import_media_file(&file, None).expect("3");
    assert_eq!(
        lib.entries.len(),
        1,
        "expected deduplicating identical source_path, got {} entries: {:?}",
        lib.entries.len(),
        lib.entries.iter().map(|e| &e.id).collect::<Vec<_>>()
    );
}

#[test]
fn qa_r2_bug_012_relink_accepts_unsupported_and_corrupt_files() {
    let root = IsolatedRoot::new("relink_junk");
    let orig = root.0.join("clip.mp4");
    fs::write(&orig, VALID_MP4).expect("write orig");

    let mut lib = LibraryIndex::default();
    let mut entry = lib.import_media_file(&orig, None).expect("import orig");
    entry.preview_path = Some(root.0.join("old_preview.jpg"));
    lib.upsert(entry.clone());
    fs::remove_file(&orig).expect("remove orig");
    assert_eq!(lib.refresh_missing_flags(), 1);

    let txt = root.0.join("notes.txt");
    fs::write(&txt, b"not a video").expect("write txt");
    let res = lib.relink_entry(&entry.id, &txt);
    assert!(
        res.is_err(),
        "expected relink_entry to reject .txt file, got {res:?} and missing={}",
        lib.get(&entry.id).expect("entry").missing
    );

    let fake_mp4 = root.0.join("fake.mp4");
    fs::write(&fake_mp4, b"plain text pretending to be mp4").expect("write fake mp4");
    assert!(lib.relink_entry(&entry.id, &fake_mp4).is_err());

    let valid_new = root.0.join("valid_new.mp4");
    fs::write(&valid_new, VALID_MP4).expect("write valid new");
    lib.relink_entry(&entry.id, &valid_new)
        .expect("relink valid");
    assert!(lib.get(&entry.id).expect("entry").preview_path.is_none());
}

#[test]
fn qa_r2_bug_013_manifest_id_allows_path_traversal_and_percent() {
    let toml_bytes = br#"
id = "../../escape_100%"
title = "Test"
kind = "video"
entry = "wall.mp4"
"#;
    let res = parse_manifest_toml(toml_bytes);
    assert!(
        res.is_err(),
        "expected manifest id with traversal/percent to be rejected, got {res:?}"
    );
}

#[test]
fn qa_r2_bug_014_search_filter_fails_vietnamese_uppercase_match() {
    let root = IsolatedRoot::new("vn_search");
    let file = root.0.join("Hình Nền Đêm.mp4");
    fs::write(&file, VALID_MP4).expect("write");
    let mut lib = LibraryIndex::default();
    let mut entry = lib.import_media_file(&file, None).expect("import");
    entry.tags = vec!["ĐÊM".to_string()];
    lib.upsert(entry);

    let found_title = lib.filter_entries("hình nền đêm", None, false);
    assert_eq!(
        found_title.len(),
        1,
        "expected case-insensitive Vietnamese title search to match, got {} results",
        found_title.len()
    );
    let found_tag = lib.filter_entries("", Some("đêm"), false);
    assert_eq!(
        found_tag.len(),
        1,
        "expected case-insensitive Vietnamese tag search to match, got {} results",
        found_tag.len()
    );
}

#[test]
fn qa_r2_bug_015_thumbnail_args_missing_nostdin_and_percent_risk() {
    let src = Path::new(r"C:\tmp\bình minh & 100% #1 'test'.mp4");
    let out = Path::new(r"C:\tmp\100%out.jpg");
    let args = build_thumbnail_ffmpeg_args(src, out, 1, 640);
    assert!(
        args.iter().any(|a| a == "-nostdin"),
        "expected -nostdin in thumbnail ffmpeg args: {args:?}"
    );
    assert!(
        args.windows(2).any(|w| w[0] == "-update" && w[1] == "1"),
        "expected -update 1 in thumbnail ffmpeg args: {args:?}"
    );
    assert_eq!(
        args.last().map(String::as_str),
        Some(r"C:\tmp\100%out.jpg"),
        "expected raw %%-preserving output path with -update 1: {args:?}"
    );
}
