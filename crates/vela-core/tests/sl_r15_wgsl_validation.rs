#![allow(clippy::expect_used)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use vela_core::error::VelaError;
use vela_core::library::LibraryIndex;
use vela_core::package::{
    read_and_validate_wgsl_file, validate_package_dir, validate_wgsl_bytes, MANIFEST_FILE_NAME,
    MAX_WGSL_BYTES,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_sl_r15_{tag}_{}_{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const VALID_SHADER: &str = r#"
@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4<f32>(p[i], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(0.2, 0.4, 0.6, 1.0);
}
"#;

#[test]
fn sl_r15_wgsl_validation_parity_across_library_and_package() {
    let tmp = TempDir::new("wgsl_parity");
    let mut lib = LibraryIndex::default();

    let bad_cases: [(&str, Vec<u8>); 7] = [
        ("empty.wgsl", Vec::new()),
        ("non_utf8.wgsl", vec![0xFF, 0xFE, 0xFD]),
        ("nul_byte.wgsl", format!("{VALID_SHADER}\0").into_bytes()),
        ("fake_fn.wgsl", b"fn not_a_shader() {}".to_vec()),
        (
            "compute_only.wgsl",
            b"@compute @workgroup_size(1) fn cs_main() {}".to_vec(),
        ),
        (
            "missing_fs.wgsl",
            b"@vertex fn vs_main() -> @builtin(position) vec4<f32> { return vec4(0.0); }".to_vec(),
        ),
        (
            "missing_vs.wgsl",
            b"@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4(0.0); }".to_vec(),
        ),
    ];

    for (name, bytes) in bad_cases {
        assert!(
            validate_wgsl_bytes(&bytes).is_err(),
            "bytes should fail for {name}"
        );
        let p = tmp.0.join(name);
        fs::write(&p, &bytes).expect("write bad wgsl");
        assert!(
            read_and_validate_wgsl_file(&p).is_err(),
            "read should fail for {name}"
        );
        assert!(
            lib.import_media_file(&p, None).is_err(),
            "import should fail for {name}"
        );

        let pkg_dir = tmp.0.join(format!("pkg_{name}"));
        fs::create_dir_all(&pkg_dir).expect("mkdir pkg");
        fs::write(pkg_dir.join("main.wgsl"), &bytes).expect("write pkg wgsl");
        fs::write(
            pkg_dir.join(MANIFEST_FILE_NAME),
            "id = \"bad-sh\"\ntitle = \"Bad\"\nkind = \"shader\"\nentry = \"main.wgsl\"\n",
        )
        .expect("write manifest");
        assert!(
            validate_package_dir(&pkg_dir).is_err(),
            "package should fail for {name}"
        );
    }

    // Oversized (> 1 MiB) .wgsl rejected consistently across reader, library, and .vela package.
    let huge_path = tmp.0.join("huge.wgsl");
    let mut huge = VALID_SHADER.as_bytes().to_vec();
    huge.resize(MAX_WGSL_BYTES as usize + 1, b' ');
    fs::write(&huge_path, &huge).expect("write huge");
    assert!(matches!(
        read_and_validate_wgsl_file(&huge_path),
        Err(VelaError::PackageFileTooLarge { .. })
    ));
    assert!(lib.import_media_file(&huge_path, None).is_err());

    let huge_pkg = tmp.0.join("pkg_huge");
    fs::create_dir_all(&huge_pkg).expect("mkdir huge pkg");
    fs::write(huge_pkg.join("main.wgsl"), &huge).expect("write huge pkg wgsl");
    fs::write(
        huge_pkg.join(MANIFEST_FILE_NAME),
        "id = \"huge-sh\"\ntitle = \"Huge\"\nkind = \"shader\"\nentry = \"main.wgsl\"\n",
    )
    .expect("write manifest");
    assert!(matches!(
        validate_package_dir(&huge_pkg),
        Err(VelaError::PackageFileTooLarge { .. })
    ));

    // Directory masquerading as .wgsl is rejected.
    let fake_dir = tmp.0.join("dir.wgsl");
    fs::create_dir_all(&fake_dir).expect("mkdir dir.wgsl");
    assert!(read_and_validate_wgsl_file(&fake_dir).is_err());

    // Valid WGSL with UTF-8 BOM is accepted and BOM is stripped across all loaders.
    let bom_path = tmp.0.join("valid_bom.wgsl");
    fs::write(&bom_path, format!("\u{FEFF}{VALID_SHADER}")).expect("write bom");
    let loaded = read_and_validate_wgsl_file(&bom_path).expect("bom valid");
    assert!(!loaded.starts_with('\u{FEFF}'));
    let entry = lib.import_media_file(&bom_path, None).expect("import bom");
    assert!(lib.relink_entry(&entry.id, &bom_path).is_ok());

    let ok_pkg = tmp.0.join("pkg_ok");
    fs::create_dir_all(&ok_pkg).expect("mkdir ok pkg");
    fs::write(ok_pkg.join("main.wgsl"), format!("\u{FEFF}{VALID_SHADER}")).expect("write ok pkg");
    fs::write(
        ok_pkg.join(MANIFEST_FILE_NAME),
        "id = \"ok-sh\"\ntitle = \"Ok\"\nkind = \"shader\"\nentry = \"main.wgsl\"\n",
    )
    .expect("write ok manifest");
    assert!(validate_package_dir(&ok_pkg).is_ok());
}
