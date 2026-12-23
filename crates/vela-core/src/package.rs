use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::FitMode;
use crate::error::VelaError;

pub const MANIFEST_FILE_NAME: &str = "manifest.toml";
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
pub const MAX_PREVIEW_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_WGSL_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageKind {
    Video,
    Shader,
    Image,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub author: String,
    pub kind: PackageKind,
    pub entry: String,
    #[serde(default)]
    pub preview: Option<String>,
    #[serde(default = "default_fps")]
    pub default_fps: u32,
    #[serde(default)]
    pub default_fit: FitMode,
    #[serde(default)]
    pub default_volume: f32,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default = "default_one")]
    pub default_speed: f32,
    #[serde(default)]
    pub default_brightness: f32,
    #[serde(default = "default_one")]
    pub default_contrast: f32,
    #[serde(default = "default_one")]
    pub default_saturation: f32,
    #[serde(default)]
    pub default_sharpness: f32,
    #[serde(default = "default_version")]
    pub version: String,
}

fn default_one() -> f32 {
    1.0
}

fn default_fps() -> u32 {
    60
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let trimmed = segment.trim_end_matches([' ', '.']);
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validates a package/library ID so it is safe to use as a single filename stem.
pub fn validate_package_id(raw: &str) -> Result<String, VelaError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: "missing required field 'id'".to_string(),
        });
    }
    if trimmed.len() > 64 {
        return Err(VelaError::InvalidPackageManifest {
            reason: "field 'id' exceeds 64 characters".to_string(),
        });
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(VelaError::InvalidPackageManifest {
            reason: "field 'id' may only contain ASCII letters, digits, '-' or '_'".to_string(),
        });
    }
    if is_windows_reserved_name(trimmed) {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("field 'id' uses reserved Windows device name '{trimmed}'"),
        });
    }
    Ok(trimmed.to_string())
}

fn validate_asset_segment(raw: &str, segment: &str) -> Result<(), VelaError> {
    let reason = if segment.is_empty() {
        Some("empty path segment is not allowed")
    } else if segment == "." || segment == ".." {
        Some("relative dot segments are not allowed")
    } else if segment.contains(':') {
        Some("colon / Windows alternate data streams are not allowed")
    } else if segment.ends_with([' ', '.']) {
        Some("trailing spaces or dots in path segments are not allowed")
    } else if is_windows_reserved_name(segment) {
        Some("Windows reserved device names are not allowed")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: reason.to_string(),
        });
    }
    Ok(())
}

/// Validates a package-relative asset path against traversal, absolute, drive, and UNC forms.
pub fn validate_relative_asset_path(raw: &str) -> Result<PathBuf, VelaError> {
    if raw.contains('\0') {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: "contains null byte".to_string(),
        });
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: "path is empty".to_string(),
        });
    }
    if raw.ends_with([' ', '.']) {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: "trailing spaces or dots in path segments are not allowed".to_string(),
        });
    }

    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: "absolute or UNC paths are not allowed".to_string(),
        });
    }

    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: "Windows drive prefixes are not allowed".to_string(),
        });
    }

    let mut clean = PathBuf::new();
    for segment in trimmed.split(['/', '\\']) {
        validate_asset_segment(raw, segment)?;
        clean.push(segment);
    }

    if clean.as_os_str().is_empty() || clean.is_absolute() {
        return Err(VelaError::InvalidAssetPath {
            path: raw.to_string(),
            reason: "resolved path must be relative and non-empty".to_string(),
        });
    }

    Ok(clean)
}

/// Parses and validates a `.vela` `manifest.toml` payload within size and schema bounds.
pub fn parse_manifest_toml(bytes: &[u8]) -> Result<PackageManifest, VelaError> {
    let actual = bytes.len() as u64;
    if actual > MAX_MANIFEST_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: PathBuf::from(MANIFEST_FILE_NAME),
            actual_bytes: actual,
            limit_bytes: MAX_MANIFEST_BYTES,
        });
    }

    let text = std::str::from_utf8(bytes).map_err(|err| VelaError::InvalidPackageManifest {
        reason: format!("manifest is not valid UTF-8: {err}"),
    })?;

    let mut manifest: PackageManifest = toml::from_str(crate::config::strip_utf8_bom(text))
        .map_err(|source| VelaError::PackageManifestParse {
            source: Box::new(source),
        })?;

    manifest.id = validate_package_id(&manifest.id)?;
    manifest.title = manifest.title.trim().to_string();
    manifest.entry = manifest.entry.trim().to_string();

    if manifest.title.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: "missing required field 'title'".to_string(),
        });
    }
    if manifest.entry.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: "missing required field 'entry'".to_string(),
        });
    }

    if !manifest.default_volume.is_finite() || !(0.0..=1.0).contains(&manifest.default_volume) {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "default_volume must be within 0.0..=1.0, got {}",
                manifest.default_volume
            ),
        });
    }
    if manifest.default_volume == 0.0 {
        manifest.default_volume = 0.0;
    }
    if manifest.default_fps == 0 {
        manifest.default_fps = default_fps();
    }
    let clamp_f32 = |v: f32, lo: f32, hi: f32, def: f32| {
        let out = if v.is_finite() { v.clamp(lo, hi) } else { def };
        if out == 0.0 {
            0.0
        } else {
            out
        }
    };
    manifest.default_speed = clamp_f32(manifest.default_speed, 0.5, 2.0, 1.0);
    manifest.default_brightness = clamp_f32(manifest.default_brightness, -0.5, 0.5, 0.0);
    manifest.default_contrast = clamp_f32(manifest.default_contrast, 0.5, 1.5, 1.0);
    manifest.default_saturation = clamp_f32(manifest.default_saturation, 0.0, 2.0, 1.0);
    manifest.default_sharpness = clamp_f32(manifest.default_sharpness, 0.0, 1.0, 0.0);

    let _ = validate_relative_asset_path(&manifest.entry)?;
    if let Some(preview) = manifest.preview.take() {
        let trimmed = preview.trim();
        if !trimmed.is_empty() {
            let _ = validate_relative_asset_path(trimmed)?;
            manifest.preview = Some(trimmed.to_string());
        }
    }

    Ok(manifest)
}

/// Validates raw `.wgsl` bytes (size, UTF-8, no NUL, BOM strip, required entry points).
pub fn validate_wgsl_bytes(bytes: &[u8]) -> Result<String, VelaError> {
    let actual = bytes.len() as u64;
    if actual == 0 {
        return Err(VelaError::InvalidPackageManifest {
            reason: "WGSL shader file is empty".to_string(),
        });
    }
    if actual > MAX_WGSL_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: PathBuf::from("shader.wgsl"),
            actual_bytes: actual,
            limit_bytes: MAX_WGSL_BYTES,
        });
    }
    if bytes.contains(&0) {
        return Err(VelaError::InvalidPackageManifest {
            reason: "WGSL shader contains NUL bytes".to_string(),
        });
    }
    let text = std::str::from_utf8(bytes).map_err(|err| VelaError::InvalidPackageManifest {
        reason: format!("WGSL shader is not valid UTF-8: {err}"),
    })?;
    let stripped = crate::config::strip_utf8_bom(text);
    if stripped.trim().is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: "WGSL shader contains no code".to_string(),
        });
    }
    if !stripped.contains("@vertex")
        || !stripped.contains("@fragment")
        || !stripped.contains("vs_main")
        || !stripped.contains("fs_main")
    {
        return Err(VelaError::InvalidPackageManifest {
            reason: "WGSL shader must declare @vertex vs_main and @fragment fs_main".to_string(),
        });
    }
    Ok(stripped.to_string())
}

/// Reads and validates a `.wgsl` file from disk within `MAX_WGSL_BYTES` (TOCTOU-safe read cap).
pub fn read_and_validate_wgsl_file(path: &Path) -> Result<String, VelaError> {
    let meta = fs::metadata(path).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.is_file() {
        return Err(VelaError::InvalidPackageAsset {
            path: path.to_path_buf(),
        });
    }
    if meta.len() > MAX_WGSL_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: path.to_path_buf(),
            actual_bytes: meta.len(),
            limit_bytes: MAX_WGSL_BYTES,
        });
    }
    let f = File::open(path).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_WGSL_BYTES as usize));
    f.take(MAX_WGSL_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|source| VelaError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    validate_wgsl_bytes(&buf).map_err(|err| match err {
        VelaError::PackageFileTooLarge {
            actual_bytes,
            limit_bytes,
            ..
        } => VelaError::PackageFileTooLarge {
            path: path.to_path_buf(),
            actual_bytes,
            limit_bytes,
        },
        other => other,
    })
}

/// Validates an unpacked `.vela` package directory including symlink escape checks.
pub fn validate_package_dir(dir: &Path) -> Result<PackageManifest, VelaError> {
    let canonical_root = fs::canonicalize(dir).map_err(|source| VelaError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    let manifest_path = dir.join(MANIFEST_FILE_NAME);
    let manifest_meta = fs::metadata(&manifest_path).map_err(|source| VelaError::Io {
        path: manifest_path.clone(),
        source,
    })?;
    if manifest_meta.len() > MAX_MANIFEST_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: manifest_path,
            actual_bytes: manifest_meta.len(),
            limit_bytes: MAX_MANIFEST_BYTES,
        });
    }

    let manifest_bytes = fs::read(&manifest_path).map_err(|source| VelaError::Io {
        path: manifest_path,
        source,
    })?;
    let manifest = parse_manifest_toml(&manifest_bytes)?;

    let entry_rel = validate_relative_asset_path(&manifest.entry)?;
    let entry_max = (manifest.kind == PackageKind::Shader).then_some(MAX_WGSL_BYTES);
    let entry_abs = verify_contained_file(&canonical_root, &entry_rel, entry_max)?;
    if manifest.kind == PackageKind::Shader {
        let _ = read_and_validate_wgsl_file(&entry_abs)?;
    }

    if let Some(ref preview) = manifest.preview {
        let preview_rel = validate_relative_asset_path(preview)?;
        let _ = verify_contained_file(&canonical_root, &preview_rel, Some(MAX_PREVIEW_BYTES))?;
    }

    Ok(manifest)
}

fn verify_contained_file(
    canonical_root: &Path,
    relative_path: &Path,
    max_bytes: Option<u64>,
) -> Result<PathBuf, VelaError> {
    let candidate = canonical_root.join(relative_path);
    let canonical_asset =
        fs::canonicalize(&candidate).map_err(|_| VelaError::InvalidPackageAsset {
            path: candidate.clone(),
        })?;

    if !canonical_asset.starts_with(canonical_root) || !canonical_asset.is_file() {
        return Err(VelaError::InvalidPackageAsset {
            path: canonical_asset,
        });
    }

    let actual_bytes = fs::metadata(&canonical_asset)
        .map_err(|source| VelaError::Io {
            path: canonical_asset.clone(),
            source,
        })?
        .len();
    if actual_bytes == 0 {
        return Err(VelaError::InvalidPackageAsset {
            path: canonical_asset,
        });
    }
    if let Some(limit_bytes) = max_bytes {
        if actual_bytes > limit_bytes {
            return Err(VelaError::PackageFileTooLarge {
                path: canonical_asset,
                actual_bytes,
                limit_bytes,
            });
        }
    }

    Ok(canonical_asset)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "vela_core_pkg_test_{label}_{}_{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn manifest_round_trip() {
        let expected = PackageManifest {
            id: "rain-window".to_string(),
            title: "Rain Window".to_string(),
            author: "vela".to_string(),
            kind: PackageKind::Video,
            entry: "assets/bg.mp4".to_string(),
            preview: Some("preview.png".to_string()),
            default_fps: 60,
            default_fit: FitMode::Fill,
            default_volume: 0.3,
            tags: vec!["rain".to_string()],
            favorite: true,
            default_speed: 1.25,
            default_brightness: 0.1,
            default_contrast: 1.1,
            default_saturation: 1.2,
            default_sharpness: 0.4,
            version: "1.0.0".to_string(),
        };

        let raw = toml::to_string(&expected).unwrap();
        let parsed = parse_manifest_toml(raw.as_bytes()).unwrap();
        assert_eq!(parsed, expected);
    }

    #[test]
    fn manifest_rejects_missing_required_fields_and_bad_volume() {
        let missing_entry = r#"
id = "demo"
title = "Demo"
kind = "image"
"#;
        assert!(parse_manifest_toml(missing_entry.as_bytes()).is_err());

        let blank_title = r#"
id = "demo"
title = "   "
kind = "image"
entry = "bg.png"
"#;
        assert!(matches!(
            parse_manifest_toml(blank_title.as_bytes()),
            Err(VelaError::InvalidPackageManifest { .. })
        ));

        let bad_volume = r#"
id = "demo"
title = "Demo"
kind = "video"
entry = "bg.mp4"
default_volume = 1.5
"#;
        assert!(matches!(
            parse_manifest_toml(bad_volume.as_bytes()),
            Err(VelaError::InvalidPackageManifest { .. })
        ));
    }

    #[test]
    fn manifest_rejects_oversized_payload() {
        let oversized = vec![b'a'; (MAX_MANIFEST_BYTES as usize) + 1];
        assert!(matches!(
            parse_manifest_toml(&oversized),
            Err(VelaError::PackageFileTooLarge { .. })
        ));
    }

    #[test]
    fn validates_relative_paths_and_blocks_traversal() {
        let invalid = [
            "../a",
            "a/../../b",
            "/etc/passwd",
            "C:\\Windows\\win.ini",
            "\\\\srv\\share\\x",
            "foo\0bar.png",
            "",
            "   ",
            ".",
            "assets/./bg.mp4",
        ];
        for bad in invalid {
            assert!(
                validate_relative_asset_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }

        assert!(validate_relative_asset_path("assets/bg.mp4").is_ok());
        assert!(validate_relative_asset_path("shader/main.wgsl").is_ok());
    }

    #[test]
    fn validates_package_dir_happy_missing_entry_and_oversized_preview() {
        let valid_dir = TempDir::new("valid");
        fs::create_dir_all(valid_dir.path().join("assets")).unwrap();
        fs::write(valid_dir.path().join("assets/bg.mp4"), b"video-data").unwrap();
        fs::write(valid_dir.path().join("preview.png"), b"png-data").unwrap();
        fs::write(
            valid_dir.path().join(MANIFEST_FILE_NAME),
            r#"
id = "valid-pack"
title = "Valid Pack"
kind = "video"
entry = "assets/bg.mp4"
preview = "preview.png"
"#,
        )
        .unwrap();
        assert!(validate_package_dir(valid_dir.path()).is_ok());

        let missing_dir = TempDir::new("missing_entry");
        fs::write(
            missing_dir.path().join(MANIFEST_FILE_NAME),
            r#"
id = "missing"
title = "Missing Entry"
kind = "shader"
entry = "shader/main.wgsl"
"#,
        )
        .unwrap();
        assert!(matches!(
            validate_package_dir(missing_dir.path()),
            Err(VelaError::InvalidPackageAsset { .. })
        ));

        let big_preview_dir = TempDir::new("big_preview");
        fs::write(big_preview_dir.path().join("bg.png"), b"img").unwrap();
        let preview_file = fs::File::create(big_preview_dir.path().join("preview.png")).unwrap();
        preview_file.set_len(MAX_PREVIEW_BYTES + 1).unwrap();
        drop(preview_file);
        fs::write(
            big_preview_dir.path().join(MANIFEST_FILE_NAME),
            r#"
id = "big-preview"
title = "Big Preview"
kind = "image"
entry = "bg.png"
preview = "preview.png"
"#,
        )
        .unwrap();
        assert!(matches!(
            validate_package_dir(big_preview_dir.path()),
            Err(VelaError::PackageFileTooLarge { .. })
        ));
    }
}
