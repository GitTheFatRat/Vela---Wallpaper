use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vela_core::addons::{extract_zip_safely_strip_root, MAX_ZIP_ENTRIES};
use vela_core::library::{export_package_dir, LibraryIndex};
use vela_core::package::{validate_package_dir, validate_relative_asset_path, MANIFEST_FILE_NAME};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

static SEQ: AtomicU64 = AtomicU64::new(0);

const MIN_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";
const MIN_MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2mp41";

fn temp_root(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("vela_sl_r06_{label}_{}_{n}", std::process::id()))
}

fn write_valid_pkg(dir: &PathBuf, id: &str, title: &str, asset: &str, bytes: &[u8]) {
    let _ = fs::create_dir_all(dir);
    let _ = fs::write(dir.join(asset), bytes);
    let manifest =
        format!("id = \"{id}\"\ntitle = \"{title}\"\nkind = \"image\"\nentry = \"{asset}\"\n");
    let _ = fs::write(dir.join(MANIFEST_FILE_NAME), manifest);
}

#[test]
fn sl_r06_import_dedup_case_dotdot_and_duplicate_vela_id() {
    let root = temp_root("dedup");
    let _ = fs::remove_dir_all(&root);
    let media_dir = root.join("Thư mục [2026] & 100% 'Test'");
    let sub_dir = media_dir.join("sub");
    fs::create_dir_all(&sub_dir).unwrap();
    let png = media_dir.join("Wall.PNG");
    fs::write(&png, MIN_PNG).unwrap();
    let mp4 = media_dir.join("Clip.MP4");
    fs::write(&mp4, MIN_MP4).unwrap();

    // Read-only source imports cleanly with uppercase extensions.
    let mut ro = fs::metadata(&png).unwrap().permissions();
    ro.set_readonly(true);
    fs::set_permissions(&png, ro).unwrap();

    let mut lib = LibraryIndex::default();
    let e1 = lib.import_media_file(&png, None).unwrap();
    lib.get_mut(&e1.id).unwrap().favorite = true;
    lib.get_mut(&e1.id).unwrap().sharpness = 0.7;

    let lower = PathBuf::from(png.to_string_lossy().to_lowercase());
    let dotdot = sub_dir.join("..").join("Wall.PNG");
    assert_eq!(lib.import_media_file(&png, None).unwrap().id, e1.id);
    assert_eq!(lib.import_media_file(&lower, None).unwrap().id, e1.id);
    assert_eq!(lib.import_media_file(&dotdot, None).unwrap().id, e1.id);
    assert_eq!(lib.entries.len(), 1);
    assert!(lib.get(&e1.id).unwrap().favorite);
    assert_eq!(lib.get(&e1.id).unwrap().sharpness, 0.7);
    assert!(lib.import_media_file(&mp4, None).is_ok());

    // Re-importing same .vela dir preserves tweaks; distinct .vela sharing id gets unique slug.
    let pkg1 = root.join("pack_one.vela");
    let pkg2 = root.join("pack_two.vela");
    write_valid_pkg(&pkg1, "shared-id", "First Pack", "bg.png", MIN_PNG);
    write_valid_pkg(&pkg2, "shared-id", "Second Pack", "bg.png", MIN_PNG);

    let p1 = lib.import_package_dir(&pkg1).unwrap();
    assert_eq!(p1.id, "shared-id");
    lib.get_mut(&p1.id).unwrap().tags = vec!["keep-me".to_string()];
    let p1_again = lib.import_package_dir(&pkg1).unwrap();
    assert_eq!(p1_again.id, "shared-id");
    assert_eq!(lib.get("shared-id").unwrap().tags, vec!["keep-me"]);

    let p2 = lib.import_package_dir(&pkg2).unwrap();
    assert_ne!(p2.id, "shared-id");
    assert!(lib.get("shared-id").is_some());
    assert!(lib.get(&p2.id).is_some());

    #[allow(clippy::permissions_set_readonly_false)]
    {
        let mut rw = fs::metadata(&png).unwrap().permissions();
        rw.set_readonly(false);
        let _ = fs::set_permissions(&png, rw);
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sl_r06_missing_source_export_self_overwrite_and_empty_dest_guard() {
    let root = temp_root("export");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let src = root.join("orig.png");
    fs::write(&src, MIN_PNG).unwrap();

    let mut lib = LibraryIndex::default();
    let entry = lib.import_media_file(&src, None).unwrap();

    // Exporting back onto the source file's own folder must fail cleanly without altering src.
    assert!(export_package_dir(&entry, &root).is_err());
    assert_eq!(fs::read(&src).unwrap(), MIN_PNG);

    // Deleting source marks missing and export fails without creating empty dest_dir.
    fs::remove_file(&src).unwrap();
    assert_eq!(lib.refresh_missing_flags(), 1);
    let gone_entry = lib.get(&entry.id).unwrap();
    assert!(gone_entry.missing);
    let missing_dest = root.join("should_not_exist.vela");
    assert!(export_package_dir(gone_entry, &missing_dest).is_err());
    assert!(!missing_dest.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sl_r06_package_security_ads_trailing_dot_zero_byte_fake_pe_and_zip_bomb() {
    let root = temp_root("sec");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    // Path traversal, ADS colon, trailing dot/space, reserved Windows names.
    for bad in [
        "assets/bg.mp4:hidden",
        "file::$DATA",
        "assets./bg.mp4",
        "bg.mp4 ",
        "../evil.mp4",
        r"C:\Windows\win.ini",
        r"\\srv\share\a.mp4",
        "CON.mp4",
    ] {
        assert!(
            validate_relative_asset_path(bad).is_err(),
            "expected invalid asset path rejected: {bad:?}"
        );
    }

    // 0-byte entry inside .vela package must be rejected.
    let zero_pkg = root.join("zero.vela");
    write_valid_pkg(&zero_pkg, "zero-pkg", "Zero", "bg.png", b"");
    assert!(validate_package_dir(&zero_pkg).is_err());

    // Loose media: directory, 0-byte, fake PE, invalid UTF-8 .wgsl.
    let mut lib = LibraryIndex::default();
    assert!(lib.import_media_file(&zero_pkg, None).is_err());
    let zero_mp4 = root.join("empty.mp4");
    fs::write(&zero_mp4, b"").unwrap();
    assert!(lib.import_media_file(&zero_mp4, None).is_err());
    let fake_mp4 = root.join("fake.mp4");
    fs::write(&fake_mp4, b"MZ\x90\x00not_a_real_video").unwrap();
    assert!(lib.import_media_file(&fake_mp4, None).is_err());
    let fake_png = root.join("fake.png");
    fs::write(&fake_png, b"MZ\x90\x00not_a_png").unwrap();
    assert!(lib.import_media_file(&fake_png, None).is_err());
    let bad_wgsl = root.join("bin.wgsl");
    fs::write(&bad_wgsl, [0xFF, 0xFE, 0x00, 0x01]).unwrap();
    assert!(lib.import_media_file(&bad_wgsl, None).is_err());

    // Zip with ADS entry and zip with MAX_ZIP_ENTRIES + 1 tiny entries must be rejected.
    let build_zip = |names: &[String]| -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            for name in names {
                zw.start_file(name, opts).unwrap();
                let _ = zw.write_all(b"");
            }
            zw.finish().unwrap();
        }
        cursor.into_inner()
    };
    let out_dir = root.join("unzip");
    let ads_zip = build_zip(&["sub/ok.txt:stream".to_string()]);
    assert!(extract_zip_safely_strip_root(&ads_zip, &out_dir, false).is_err());
    let slip_zip = build_zip(&["../escape.txt".to_string()]);
    assert!(extract_zip_safely_strip_root(&slip_zip, &out_dir, false).is_err());
    let bomb_names: Vec<String> = (0..=MAX_ZIP_ENTRIES).map(|i| format!("f{i}.txt")).collect();
    let bomb_zip = build_zip(&bomb_names);
    assert!(extract_zip_safely_strip_root(&bomb_zip, &out_dir, false).is_err());

    let _ = fs::remove_dir_all(&root);
}
