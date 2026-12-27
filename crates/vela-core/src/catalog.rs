use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::addons::{
    build_http_agent, execute_https_get_with_validator, extract_url_authority, read_bounded_string,
    resolve_https_redirect, sha256_file_hex, stream_body_to_part, validate_github_repo_slug,
    validate_https_url, MAX_HTTP_REDIRECTS,
};
use crate::config::{atomic_write_bytes, strip_utf8_bom, Language};
use crate::error::VelaError;
use crate::library::validate_media_file_header_for_ext;
use crate::package::{validate_package_id, PackageKind};

pub const CATALOG_SCHEMA_VERSION: u32 = 1;
pub const MAX_CATALOG_JSON_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_CATALOG_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_CATALOG_PREVIEW_VIDEO_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_CATALOG_VIDEO_BYTES: u64 = 512 * 1024 * 1024;

pub const CATALOG_DIR_NAME: &str = "catalog";
pub const CATALOG_CACHE_FILE_NAME: &str = "catalog_cache.json";
pub const CATALOG_PREVIEWS_DIR_NAME: &str = "previews";
pub const CATALOG_MEDIA_DIR_NAME: &str = "media";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPaths {
    pub root_dir: PathBuf,
    pub cache_file: PathBuf,
    pub previews_dir: PathBuf,
    pub media_dir: PathBuf,
}

impl CatalogPaths {
    pub fn from_base_dir(base_dir: &Path) -> Self {
        let root_dir = base_dir.join(CATALOG_DIR_NAME);
        Self {
            cache_file: root_dir.join(CATALOG_CACHE_FILE_NAME),
            previews_dir: root_dir.join(CATALOG_PREVIEWS_DIR_NAME),
            media_dir: root_dir.join(CATALOG_MEDIA_DIR_NAME),
            root_dir,
        }
    }

    pub fn preview_path_for(&self, item: &CatalogItem) -> PathBuf {
        let ext = preview_ext_from_url(&item.preview_url);
        self.previews_dir.join(format!("{}.{ext}", item.id))
    }

    pub fn preview_video_path_for(&self, item: &CatalogItem) -> PathBuf {
        let ext = preview_video_ext_from_url(item.preview_video_url.as_deref().unwrap_or(""));
        self.previews_dir.join(format!("{}.preview.{ext}", item.id))
    }

    pub fn media_path_for(&self, id: &str) -> PathBuf {
        self.media_dir.join(format!("{id}.mp4"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogManifest {
    pub schema_version: u32,
    pub items: Vec<CatalogItem>,
}

impl Default for CatalogManifest {
    fn default() -> Self {
        Self {
            schema_version: CATALOG_SCHEMA_VERSION,
            items: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogItem {
    pub id: String,
    pub title_en: String,
    pub title_vi: String,
    pub kind: PackageKind,
    pub resolution: String,
    pub fps: u32,
    pub duration_sec: f32,
    pub has_audio: bool,
    pub size_bytes: u64,
    pub sha256: String,
    pub download_url: String,
    pub preview_url: String,
    pub preview_video_url: Option<String>,
    pub preview_video_bytes: Option<u64>,
    pub tags: Vec<String>,
    pub license: String,
}

impl Default for CatalogItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            title_en: String::new(),
            title_vi: String::new(),
            kind: PackageKind::Video,
            resolution: String::new(),
            fps: 60,
            duration_sec: 0.0,
            has_audio: false,
            size_bytes: 0,
            sha256: String::new(),
            download_url: String::new(),
            preview_url: String::new(),
            preview_video_url: None,
            preview_video_bytes: None,
            tags: Vec::new(),
            license: String::new(),
        }
    }
}

impl CatalogItem {
    pub fn localized_title(&self, language: Language) -> &str {
        match language {
            Language::En => {
                if self.title_en.is_empty() {
                    &self.title_vi
                } else {
                    &self.title_en
                }
            }
            Language::Vi => {
                if self.title_vi.is_empty() {
                    &self.title_en
                } else {
                    &self.title_vi
                }
            }
        }
    }
}

/// Validates `catalog_repo` using the same strict `owner/repo` rules as `update_repo`.
pub fn validate_catalog_repo(raw: &str) -> Result<String, VelaError> {
    validate_github_repo_slug(raw)
}

/// Returns the canonical GitHub Releases `catalog.json` URL for `owner/repo`.
pub fn catalog_manifest_url(repo_slug: &str) -> Result<String, VelaError> {
    let clean = validate_catalog_repo(repo_slug)?;
    validate_catalog_url(&format!(
        "https://github.com/{clean}/releases/latest/download/catalog.json"
    ))
}

/// Returns the fallback `raw.githubusercontent.com` `main/catalog.json` URL for `owner/repo`.
pub fn catalog_manifest_raw_url(repo_slug: &str) -> Result<String, VelaError> {
    let clean = validate_catalog_repo(repo_slug)?;
    validate_catalog_url(&format!(
        "https://raw.githubusercontent.com/{clean}/main/catalog.json"
    ))
}

/// Validates an `https://` URL strictly against the GitHub Releases asset host allowlist.
pub fn validate_catalog_url(raw: &str) -> Result<String, VelaError> {
    let clean = validate_https_url(raw)?;
    let host = extract_url_authority(&clean)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let allowed = matches!(
        host.as_str(),
        "github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "raw.githubusercontent.com"
    ) || host.ends_with(".github.com");
    if !allowed {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("catalog URL host '{host}' is not allowed"),
        });
    }
    Ok(clean)
}

/// Validates a redirect hop against `MAX_HTTP_REDIRECTS` and `validate_catalog_url`.
pub fn resolve_catalog_redirect_hop(
    current_url: &str,
    location: &str,
    hop: usize,
) -> Result<String, VelaError> {
    if hop >= MAX_HTTP_REDIRECTS {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("too many redirects (>{MAX_HTTP_REDIRECTS}) for catalog request"),
        });
    }
    let resolved = resolve_https_redirect(current_url, location)?;
    validate_catalog_url(&resolved)
}

/// Validates a 64-character hexadecimal SHA-256 string and returns it lowercased.
pub fn validate_sha256_hex(raw: &str) -> Result<String, VelaError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(VelaError::InvalidPackageManifest {
            reason: "catalog item 'sha256' must be exactly 64 hexadecimal characters".to_string(),
        });
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Chooses a safe preview image extension from `url` without trusting arbitrary path segments.
pub fn preview_ext_from_url(url: &str) -> &'static str {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let ext = without_query
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "png",
        "webp" => "webp",
        "gif" => "gif",
        "jpg" | "jpeg" => "jpg",
        _ => "jpg",
    }
}

/// Chooses a safe animated preview extension from `url` (`webp`, `gif`, `mp4`, `webm`; defaults to `webp`).
pub fn preview_video_ext_from_url(url: &str) -> &'static str {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let ext = without_query
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "webp" => "webp",
        "gif" => "gif",
        "mp4" => "mp4",
        "webm" => "webm",
        _ => "webp",
    }
}

fn preview_video_package_kind(ext: &str) -> PackageKind {
    match ext {
        "mp4" | "webm" => PackageKind::Video,
        _ => PackageKind::Image,
    }
}

/// Parses `"WIDTHxHEIGHT"` resolution strings into positive pixel dimensions.
pub fn parse_resolution(raw: &str) -> Option<(u32, u32)> {
    let (w_str, h_str) = raw.trim().split_once(['x', 'X'])?;
    let w = w_str.trim().parse::<u32>().ok()?;
    let h = h_str.trim().parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn normalize_catalog_tags(raw_tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tags = Vec::new();
    for raw in raw_tags {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            tags.push(trimmed.to_string());
        }
    }
    tags
}

/// Validates and normalizes a single `CatalogItem`.
pub fn validate_catalog_item(item: &CatalogItem) -> Result<CatalogItem, VelaError> {
    if item.id != item.id.trim() || item.id.ends_with([' ', '.']) {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "catalog item id '{:?}' has invalid whitespace or dot",
                item.id
            ),
        });
    }
    let id = validate_package_id(&item.id)?;
    if item.kind != PackageKind::Video {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("catalog item '{id}' has unsupported kind {:?}", item.kind),
        });
    }
    if item.size_bytes == 0 || item.size_bytes > MAX_CATALOG_VIDEO_BYTES {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "catalog item '{id}' size_bytes {} must be within 1..={MAX_CATALOG_VIDEO_BYTES}",
                item.size_bytes
            ),
        });
    }
    let sha256 = validate_sha256_hex(&item.sha256)?;
    let download_url = validate_catalog_url(&item.download_url)?;
    let preview_url = validate_catalog_url(&item.preview_url)?;
    let preview_video_url = item
        .preview_video_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_catalog_url)
        .transpose()?;
    if let Some(bytes) = item.preview_video_bytes {
        if bytes == 0 || bytes > MAX_CATALOG_PREVIEW_VIDEO_BYTES {
            return Err(VelaError::InvalidPackageManifest {
                reason: format!(
                    "catalog item '{id}' preview_video_bytes {bytes} exceeds {MAX_CATALOG_PREVIEW_VIDEO_BYTES}"
                ),
            });
        }
    }
    let mut title_en = item.title_en.trim().to_string();
    let mut title_vi = item.title_vi.trim().to_string();
    if title_en.is_empty() && title_vi.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("catalog item '{id}' requires title_en or title_vi"),
        });
    }
    if title_en.is_empty() {
        title_en = title_vi.clone();
    }
    if title_vi.is_empty() {
        title_vi = title_en.clone();
    }
    let duration_sec = if item.duration_sec.is_finite() && item.duration_sec >= 0.0 {
        item.duration_sec
    } else {
        0.0
    };
    Ok(CatalogItem {
        id,
        title_en,
        title_vi,
        kind: item.kind,
        resolution: item.resolution.trim().to_string(),
        fps: if item.fps == 0 { 60 } else { item.fps.min(240) },
        duration_sec,
        has_audio: item.has_audio,
        size_bytes: item.size_bytes,
        sha256,
        download_url,
        preview_url,
        preview_video_url,
        preview_video_bytes: item.preview_video_bytes,
        tags: normalize_catalog_tags(&item.tags),
        license: item.license.trim().to_string(),
    })
}

/// Parses and validates a remote catalog JSON string (strips UTF-8 BOM if present).
pub fn parse_catalog_manifest_str(raw: &str) -> Result<CatalogManifest, VelaError> {
    if raw.len() as u64 > MAX_CATALOG_JSON_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: PathBuf::from(CATALOG_CACHE_FILE_NAME),
            actual_bytes: raw.len() as u64,
            limit_bytes: MAX_CATALOG_JSON_BYTES,
        });
    }
    let parsed: CatalogManifest = serde_json::from_str(strip_utf8_bom(raw))
        .map_err(|source| VelaError::IpcJson { source })?;
    if parsed.schema_version != CATALOG_SCHEMA_VERSION {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "unsupported catalog schema_version {} (expected {CATALOG_SCHEMA_VERSION})",
                parsed.schema_version
            ),
        });
    }
    let mut seen_ids = HashSet::new();
    let mut items = Vec::with_capacity(parsed.items.len());
    for raw_item in &parsed.items {
        let valid = validate_catalog_item(raw_item)?;
        if !seen_ids.insert(valid.id.to_ascii_lowercase()) {
            return Err(VelaError::InvalidPackageManifest {
                reason: format!("duplicate catalog item id '{}'", valid.id),
            });
        }
        items.push(valid);
    }
    Ok(CatalogManifest {
        schema_version: CATALOG_SCHEMA_VERSION,
        items,
    })
}

/// Loads `catalog_cache.json` from disk, stripping UTF-8 BOM and validating schema/items.
pub fn load_catalog_cache(path: &Path) -> Result<Option<CatalogManifest>, VelaError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(VelaError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    parse_catalog_manifest_str(&raw).map(Some)
}

/// Atomically writes validated catalog JSON cache to disk.
pub fn save_catalog_cache(path: &Path, manifest: &CatalogManifest) -> Result<(), VelaError> {
    let bytes =
        serde_json::to_vec_pretty(manifest).map_err(|source| VelaError::IpcJson { source })?;
    if bytes.len() as u64 > MAX_CATALOG_JSON_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: path.to_path_buf(),
            actual_bytes: bytes.len() as u64,
            limit_bytes: MAX_CATALOG_JSON_BYTES,
        });
    }
    atomic_write_bytes(path, &bytes)
}

fn is_http_404_error(err: &VelaError) -> bool {
    matches!(
        err,
        VelaError::InvalidPackageManifest { reason } if reason.contains("(404)")
    )
}

fn fetch_manifest_body_with_fallback<F>(
    primary_url: &str,
    fallback_url: &str,
    mut fetch_url: F,
) -> Result<String, VelaError>
where
    F: FnMut(&str) -> Result<String, VelaError>,
{
    match fetch_url(primary_url) {
        Ok(body) => Ok(body),
        Err(err) if is_http_404_error(&err) => fetch_url(fallback_url),
        Err(err) => Err(err),
    }
}

/// Fetches `catalog.json` from GitHub Releases for `repo_slug` (falling back to `raw` on `main`
/// if Releases returns HTTP 404), validates, and caches locally.
pub fn fetch_catalog_manifest_live(
    repo_slug: &str,
    cache_path: &Path,
) -> Result<CatalogManifest, VelaError> {
    let primary_url = catalog_manifest_url(repo_slug)?;
    let fallback_url = catalog_manifest_raw_url(repo_slug)?;
    let agent = build_http_agent();
    let body = fetch_manifest_body_with_fallback(&primary_url, &fallback_url, |url| {
        let mut resp = execute_https_get_with_validator(&agent, url, None, &validate_catalog_url)?;
        read_bounded_string(resp.body_mut().as_reader(), MAX_CATALOG_JSON_BYTES, url)
    })?;
    let manifest = parse_catalog_manifest_str(&body)?;
    save_catalog_cache(cache_path, &manifest)?;
    Ok(manifest)
}

/// Streams a catalog preview image into `previews/<id>.<ext>.part`, validates header + caller
/// decoder, and atomically renames to `previews/<id>.<ext>`.
pub fn download_catalog_preview_with_validator(
    item: &CatalogItem,
    paths: &CatalogPaths,
    cancel: &AtomicBool,
    decode_check: impl FnOnce(&Path) -> Result<(), VelaError>,
) -> Result<PathBuf, VelaError> {
    let valid = validate_catalog_item(item)?;
    let dest = paths.preview_path_for(&valid);
    let ext = preview_ext_from_url(&valid.preview_url);
    let part = paths.previews_dir.join(format!("{}.{ext}.part", valid.id));
    fs::create_dir_all(&paths.previews_dir).map_err(|source| VelaError::Io {
        path: paths.previews_dir.clone(),
        source,
    })?;
    let agent = build_http_agent();
    let mut resp =
        execute_https_get_with_validator(&agent, &valid.preview_url, None, &validate_catalog_url)?;
    let written = stream_body_to_part(
        resp.body_mut().as_reader(),
        &part,
        0,
        MAX_CATALOG_PREVIEW_BYTES,
        cancel,
        &mut |_, _| {},
    )?;
    finalize_preview_part(&part, &dest, written, decode_check)?;
    Ok(dest)
}

fn finalize_preview_part(
    part: &Path,
    dest: &Path,
    written: u64,
    decode_check: impl FnOnce(&Path) -> Result<(), VelaError>,
) -> Result<(), VelaError> {
    if written == 0 {
        let _ = fs::remove_file(part);
        return Err(VelaError::InvalidPackageManifest {
            reason: "preview image download was empty".to_string(),
        });
    }
    let dest_ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
    if let Err(err) = validate_media_file_header_for_ext(part, PackageKind::Image, dest_ext) {
        let _ = fs::remove_file(part);
        return Err(err);
    }
    if let Err(err) = decode_check(part) {
        let _ = fs::remove_file(part);
        return Err(err);
    }
    fs::rename(part, dest).map_err(|source| {
        let _ = fs::remove_file(part);
        VelaError::Io {
            path: dest.to_path_buf(),
            source,
        }
    })
}

/// Streams `item.preview_video_url` into `previews/<id>.preview.<ext>.part`, checks `<= 16 MiB`,
/// optional exact `preview_video_bytes`, magic header, and caller decoder, then atomically renames.
pub fn download_catalog_preview_video_with_validator(
    item: &CatalogItem,
    paths: &CatalogPaths,
    cancel: &AtomicBool,
    decode_check: impl FnOnce(&Path) -> Result<(), VelaError>,
) -> Result<PathBuf, VelaError> {
    let valid = validate_catalog_item(item)?;
    let Some(ref preview_video_url) = valid.preview_video_url else {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("catalog item '{}' has no preview_video_url", valid.id),
        });
    };
    let ext = preview_video_ext_from_url(preview_video_url);
    let dest = paths.preview_video_path_for(&valid);
    let part = paths
        .previews_dir
        .join(format!("{}.preview.{ext}.part", valid.id));
    fs::create_dir_all(&paths.previews_dir).map_err(|source| VelaError::Io {
        path: paths.previews_dir.clone(),
        source,
    })?;
    let agent = build_http_agent();
    let mut resp =
        execute_https_get_with_validator(&agent, preview_video_url, None, &validate_catalog_url)?;
    let expected = valid.preview_video_bytes.unwrap_or(0);
    let content_length = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if expected > 0 && content_length > 0 && content_length != expected {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "preview video content-length mismatch: server={content_length} expected={expected}"
            ),
        });
    }
    let written = stream_body_to_part(
        resp.body_mut().as_reader(),
        &part,
        expected,
        MAX_CATALOG_PREVIEW_VIDEO_BYTES,
        cancel,
        &mut |_, _| {},
    )?;
    finalize_preview_video_part(
        &part,
        &dest,
        written,
        valid.preview_video_bytes,
        ext,
        decode_check,
    )?;
    Ok(dest)
}

/// Default wrapper around `download_catalog_preview_video_with_validator` without extra decode hook.
pub fn download_catalog_preview_video(
    item: &CatalogItem,
    paths: &CatalogPaths,
    cancel: &AtomicBool,
) -> Result<PathBuf, VelaError> {
    download_catalog_preview_video_with_validator(item, paths, cancel, |_| Ok(()))
}

fn finalize_preview_video_part(
    part: &Path,
    dest: &Path,
    written: u64,
    expected_bytes: Option<u64>,
    ext: &str,
    decode_check: impl FnOnce(&Path) -> Result<(), VelaError>,
) -> Result<(), VelaError> {
    if written == 0 || written > MAX_CATALOG_PREVIEW_VIDEO_BYTES {
        let _ = fs::remove_file(part);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "preview video size {written} must be within 1..={MAX_CATALOG_PREVIEW_VIDEO_BYTES}"
            ),
        });
    }
    if let Some(expected) = expected_bytes {
        if written != expected {
            let _ = fs::remove_file(part);
            return Err(VelaError::InvalidPackageManifest {
                reason: format!("preview video size mismatch: got {written} expected {expected}"),
            });
        }
    }
    let kind = preview_video_package_kind(ext);
    if let Err(err) = validate_media_file_header_for_ext(part, kind, ext) {
        let _ = fs::remove_file(part);
        return Err(err);
    }
    if let Err(err) = decode_check(part) {
        let _ = fs::remove_file(part);
        return Err(err);
    }
    fs::rename(part, dest).map_err(|source| {
        let _ = fs::remove_file(part);
        VelaError::Io {
            path: dest.to_path_buf(),
            source,
        }
    })
}

/// Streams a catalog MP4 to `media/<id>.mp4.part`, checks exact `size_bytes`, SHA-256, and MP4
/// header, then atomically renames to `media/<id>.mp4`.
pub fn download_and_verify_catalog_video_with_progress(
    item: &CatalogItem,
    paths: &CatalogPaths,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, u64, u64),
) -> Result<PathBuf, VelaError> {
    let valid = validate_catalog_item(item)?;
    let dest = paths.media_path_for(&valid.id);
    let part = paths.media_dir.join(format!("{}.mp4.part", valid.id));
    fs::create_dir_all(&paths.media_dir).map_err(|source| VelaError::Io {
        path: paths.media_dir.clone(),
        source,
    })?;
    let agent = build_http_agent();
    let mut resp =
        execute_https_get_with_validator(&agent, &valid.download_url, None, &validate_catalog_url)?;
    let content_length = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if content_length > 0 && content_length != valid.size_bytes {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "content-length mismatch: server={content_length} expected={}",
                valid.size_bytes
            ),
        });
    }
    let written = stream_body_to_part(
        resp.body_mut().as_reader(),
        &part,
        valid.size_bytes,
        MAX_CATALOG_VIDEO_BYTES,
        cancel,
        &mut |bytes, total| on_progress("download", bytes, total),
    )?;
    on_progress("verify", written, valid.size_bytes);
    finalize_video_part(&part, &dest, written, valid.size_bytes, &valid.sha256)?;
    Ok(dest)
}

fn finalize_video_part(
    part: &Path,
    dest: &Path,
    written: u64,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), VelaError> {
    if written != expected_size {
        let _ = fs::remove_file(part);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("download size mismatch: got {written} expected {expected_size}"),
        });
    }
    let actual_sha = match sha256_file_hex(part) {
        Ok(hex) => hex,
        Err(err) => {
            let _ = fs::remove_file(part);
            return Err(err);
        }
    };
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(part);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("sha256 mismatch: got {actual_sha} expected {expected_sha256}"),
        });
    }
    if let Err(err) = validate_media_file_header_for_ext(part, PackageKind::Video, "mp4") {
        let _ = fs::remove_file(part);
        return Err(err);
    }
    fs::rename(part, dest).map_err(|source| {
        let _ = fs::remove_file(part);
        VelaError::Io {
            path: dest.to_path_buf(),
            source,
        }
    })
}

/// Removes leftover `*.part` files inside `catalog/previews` and `catalog/media`.
pub fn cleanup_catalog_part_files(paths: &CatalogPaths) {
    for dir in [&paths.previews_dir, &paths.media_dir] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("part") {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use super::*;
    use crate::addons::sha256_hex;
    use crate::library::LibraryIndex;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_root(label: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_catalog_{label}_{}_{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_item(id: &str, bytes: &[u8]) -> CatalogItem {
        CatalogItem {
            id: id.to_string(),
            title_en: "Rain Loop".to_string(),
            title_vi: "Mưa rơi".to_string(),
            kind: PackageKind::Video,
            resolution: "1920x1080".to_string(),
            fps: 60,
            duration_sec: 12.5,
            has_audio: false,
            size_bytes: bytes.len() as u64,
            sha256: sha256_hex(bytes),
            download_url: "https://github.com/owner/repo/releases/download/v1/rain.mp4".to_string(),
            preview_url: "https://github.com/owner/repo/releases/download/v1/rain.jpg".to_string(),
            preview_video_url: None,
            preview_video_bytes: None,
            tags: vec![
                "rain".to_string(),
                "RAIN".to_string(),
                " night ".to_string(),
            ],
            license: "CC0".to_string(),
        }
    }

    #[test]
    fn catalog_parses_manifest_with_bom_and_rejects_bad_schema_and_dups() {
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom";
        let manifest = CatalogManifest {
            schema_version: 1,
            items: vec![sample_item("rain-loop", mp4)],
        };
        let raw = format!("\u{FEFF}{}", serde_json::to_string(&manifest).unwrap());
        let parsed = parse_catalog_manifest_str(&raw).unwrap();
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.items[0].tags, vec!["rain", "night"]);
        assert_eq!(parsed.items[0].localized_title(Language::Vi), "Mưa rơi");
        assert_eq!(parsed.items[0].localized_title(Language::En), "Rain Loop");

        assert!(parse_catalog_manifest_str(r#"{"schema_version":2,"items":[]}"#).is_err());
        assert!(parse_catalog_manifest_str(r#"{"broken"#).is_err());
        let dup = CatalogManifest {
            schema_version: 1,
            items: vec![sample_item("rain", mp4), sample_item("RAIN", mp4)],
        };
        assert!(parse_catalog_manifest_str(&serde_json::to_string(&dup).unwrap()).is_err());
        assert_eq!(parse_resolution("3840x2160"), Some((3840, 2160)));
        assert_eq!(parse_resolution("0x1080"), None);
    }

    #[test]
    fn catalog_rejects_bad_ids_reserved_names_and_dirty_repos() {
        let mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom";
        for bad_id in [
            "", "../evil", "a/b", "a\\b", "a:b", "trail ", "trail.", "CON", "PRN", "AUX", "NUL",
            "COM1", "LPT9", "NUL.txt",
        ] {
            let item = sample_item(bad_id, mp4);
            assert!(
                validate_catalog_item(&item).is_err(),
                "expected bad id rejected: {bad_id:?}"
            );
        }
        for bad_repo in [
            "",
            "../a",
            "owner/repo?x=1",
            "owner/repo c",
            "https://github.com/owner/repo",
        ] {
            assert!(
                validate_catalog_repo(bad_repo).is_err(),
                "expected bad repo rejected: {bad_repo:?}"
            );
        }
        assert_eq!(
            catalog_manifest_url("GitTheFatRat/Vela-Walls").unwrap(),
            "https://github.com/GitTheFatRat/Vela-Walls/releases/latest/download/catalog.json"
        );
    }

    #[test]
    fn catalog_url_and_redirect_allowlist_and_hop_limit() {
        for ok_url in [
            "https://github.com/o/r/releases/download/v1/a.mp4",
            "https://objects.githubusercontent.com/github-production-release-asset/1/a.mp4",
            "https://release-assets.githubusercontent.com/1/a.mp4",
            "https://raw.githubusercontent.com/o/r/main/catalog.json",
            "https://api.github.com/repos/o/r/releases/latest",
        ] {
            assert!(
                validate_catalog_url(ok_url).is_ok(),
                "should allow {ok_url}"
            );
        }
        for bad_url in [
            "http://github.com/o/r/releases/download/v1/a.mp4",
            "https://evil.example.com/a.mp4",
            "https://user:pass@github.com/a.mp4",
            "https://github.com.evil.test/a.mp4",
            "https://raw.githubusercontent.com\\evil",
        ] {
            assert!(
                validate_catalog_url(bad_url).is_err(),
                "should reject {bad_url}"
            );
        }
        assert!(resolve_catalog_redirect_hop(
            "https://github.com/o/r/releases/download/v1/a.mp4",
            "https://objects.githubusercontent.com/asset/a.mp4",
            0
        )
        .is_ok());
        assert!(resolve_catalog_redirect_hop(
            "https://github.com/o/r/releases/download/v1/a.mp4",
            "http://objects.githubusercontent.com/asset/a.mp4",
            0
        )
        .is_err());
        assert!(resolve_catalog_redirect_hop(
            "https://github.com/o/r/releases/download/v1/a.mp4",
            "https://evil.example.com/a.mp4",
            0
        )
        .is_err());
        assert!(resolve_catalog_redirect_hop(
            "https://github.com/a",
            "https://objects.githubusercontent.com/b",
            MAX_HTTP_REDIRECTS
        )
        .is_err());
        let agent = build_http_agent();
        assert!(execute_https_get_with_validator(
            &agent,
            "http://127.0.0.1:1/test",
            None,
            &validate_catalog_url
        )
        .is_err());
    }

    #[test]
    fn catalog_stream_oversize_cancel_sha_header_preview_and_cache() {
        let root = temp_root("ops");
        let paths = CatalogPaths::from_base_dir(&root);
        fs::create_dir_all(&paths.media_dir).unwrap();
        fs::create_dir_all(&paths.previews_dir).unwrap();

        // Loopback oversize & cancel test via stream_body_to_part.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.write_all(&[0x41u8; 4096]);
        });
        let conn = std::net::TcpStream::connect(addr).unwrap();
        let part_over = paths.media_dir.join("over.mp4.part");
        let cancel = AtomicBool::new(false);
        assert!(
            stream_body_to_part(conn, &part_over, 1024, 1024, &cancel, &mut |_, _| {}).is_err()
        );
        assert!(!part_over.exists());
        srv.join().unwrap();

        let part_cancel = paths.media_dir.join("cancel.mp4.part");
        cancel.store(true, Ordering::Relaxed);
        assert!(stream_body_to_part(
            &b"abcdef"[..],
            &part_cancel,
            6,
            1024,
            &cancel,
            &mut |_, _| {}
        )
        .is_err());
        assert!(!part_cancel.exists());

        // Existing file preserved on SHA-256 mismatch and corrupt MP4 header.
        let valid_mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom";
        let dest_mp4 = paths.media_path_for("demo");
        fs::write(&dest_mp4, b"OLD_GOOD").unwrap();

        let part_bad_sha = paths.media_dir.join("demo.mp4.part");
        fs::write(&part_bad_sha, valid_mp4).unwrap();
        assert!(finalize_video_part(
            &part_bad_sha,
            &dest_mp4,
            valid_mp4.len() as u64,
            valid_mp4.len() as u64,
            &"0".repeat(64)
        )
        .is_err());
        assert!(!part_bad_sha.exists());
        assert_eq!(fs::read(&dest_mp4).unwrap(), b"OLD_GOOD");

        let corrupt_bytes = b"not-an-mp4-header-at-all";
        let part_bad_hdr = paths.media_dir.join("demo.mp4.part");
        fs::write(&part_bad_hdr, corrupt_bytes).unwrap();
        assert!(finalize_video_part(
            &part_bad_hdr,
            &dest_mp4,
            corrupt_bytes.len() as u64,
            corrupt_bytes.len() as u64,
            &sha256_hex(corrupt_bytes)
        )
        .is_err());
        assert!(!part_bad_hdr.exists());
        assert_eq!(fs::read(&dest_mp4).unwrap(), b"OLD_GOOD");

        // Corrupt preview rejected and valid PNG accepted.
        let prev_part = paths.previews_dir.join("demo.png.part");
        let prev_dest = paths.previews_dir.join("demo.png");
        fs::write(&prev_part, b"broken-png").unwrap();
        assert!(finalize_preview_part(&prev_part, &prev_dest, 10, |_| Ok(())).is_err());
        assert!(!prev_part.exists());
        assert!(!prev_dest.exists());

        let png_hdr = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        fs::write(&prev_part, png_hdr).unwrap();
        assert!(
            finalize_preview_part(&prev_part, &prev_dest, png_hdr.len() as u64, |_| Ok(())).is_ok()
        );
        assert!(prev_dest.exists());

        // Offline cache round-trip + library dedup by catalog_id.
        let manifest = CatalogManifest {
            schema_version: 1,
            items: vec![validate_catalog_item(&sample_item("demo", valid_mp4)).unwrap()],
        };
        save_catalog_cache(&paths.cache_file, &manifest).unwrap();
        assert_eq!(
            load_catalog_cache(&paths.cache_file).unwrap(),
            Some(manifest)
        );

        fs::write(&dest_mp4, valid_mp4).unwrap();
        let mut lib = LibraryIndex::default();
        let e1 = lib
            .upsert_catalog_media_entry(crate::library::CatalogMediaImport {
                catalog_id: "demo".to_string(),
                title: "Rain Loop".to_string(),
                source_path: dest_mp4.clone(),
                preview_path: Some(prev_dest.clone()),
                fps: 60,
                dimensions: Some((1920, 1080)),
                tags: vec!["rain".to_string()],
            })
            .unwrap();
        let e2 = lib
            .upsert_catalog_media_entry(crate::library::CatalogMediaImport {
                catalog_id: "demo".to_string(),
                title: "Rain Loop".to_string(),
                source_path: dest_mp4,
                preview_path: Some(prev_dest),
                fps: 60,
                dimensions: Some((1920, 1080)),
                tags: vec!["rain".to_string()],
            })
            .unwrap();
        assert_eq!(e1.id, e2.id);
        assert_eq!(lib.entries.len(), 1);
        assert!(lib.find_by_catalog_id("demo").is_some());

        // Leftover .part cleanup.
        fs::write(paths.media_dir.join("stale.mp4.part"), b"x").unwrap();
        fs::write(paths.previews_dir.join("stale.jpg.part"), b"x").unwrap();
        cleanup_catalog_part_files(&paths);
        assert!(!paths.media_dir.join("stale.mp4.part").exists());
        assert!(!paths.previews_dir.join("stale.jpg.part").exists());
        assert!(paths.media_path_for("demo").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_manifest_urls_and_404_raw_fallback_behave_cleanly() {
        let primary = catalog_manifest_url("GitTheFatRat/video").unwrap();
        let raw = catalog_manifest_raw_url("GitTheFatRat/video").unwrap();
        assert_eq!(
            primary,
            "https://github.com/GitTheFatRat/video/releases/latest/download/catalog.json"
        );
        assert_eq!(
            raw,
            "https://raw.githubusercontent.com/GitTheFatRat/video/main/catalog.json"
        );

        let mut visited = Vec::new();
        let body = fetch_manifest_body_with_fallback(&primary, &raw, |url| {
            visited.push(url.to_string());
            if url == primary {
                Err(VelaError::InvalidPackageManifest {
                    reason: format!("GitHub repository or release not found (404): {url}"),
                })
            } else {
                Ok("{\"schema_version\":1,\"items\":[]}".to_string())
            }
        })
        .unwrap();
        assert_eq!(visited, vec![primary.clone(), raw.clone()]);
        assert_eq!(parse_catalog_manifest_str(&body).unwrap().items.len(), 0);

        // Non-404 errors (e.g. 500) must not mask the failure with fallback.
        let mut visited_500 = Vec::new();
        let err = fetch_manifest_body_with_fallback(&primary, &raw, |url| {
            visited_500.push(url.to_string());
            Err(VelaError::InvalidPackageManifest {
                reason: format!("remote server error (500) for {url}"),
            })
        })
        .unwrap_err();
        assert_eq!(visited_500, vec![primary]);
        assert!(err.to_string().contains("(500)"));
    }

    #[test]
    fn preview_video_ext_paths_size_limit_and_headers_work() {
        assert_eq!(preview_video_ext_from_url("https://a/b.webp?v=1"), "webp");
        assert_eq!(preview_video_ext_from_url("https://a/b.GIF#x"), "gif");
        assert_eq!(preview_video_ext_from_url("https://a/b.mp4"), "mp4");
        assert_eq!(preview_video_ext_from_url("https://a/b.webm"), "webm");
        assert_eq!(preview_video_ext_from_url("https://a/noext"), "webp");

        let root = temp_root("preview_video");
        let paths = CatalogPaths::from_base_dir(&root);
        fs::create_dir_all(&paths.previews_dir).unwrap();
        let mut item = sample_item("demo", b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom");
        item.preview_url = "https://github.com/o/r/releases/download/v1/demo.webp".to_string();
        item.preview_video_url =
            Some("https://github.com/o/r/releases/download/v1/demo.preview.webp".to_string());
        item.preview_video_bytes = Some(12);
        let static_path = paths.preview_path_for(&item);
        let anim_path = paths.preview_video_path_for(&item);
        assert_ne!(static_path, anim_path);
        assert!(anim_path.ends_with("demo.preview.webp"));

        let part = paths.previews_dir.join("demo.preview.webp.part");
        // Reject > 16 MiB.
        fs::write(&part, b"RIFF\x04\x00\x00\x00WEBP").unwrap();
        assert!(finalize_preview_video_part(
            &part,
            &anim_path,
            MAX_CATALOG_PREVIEW_VIDEO_BYTES + 1,
            None,
            "webp",
            |_| Ok(())
        )
        .is_err());
        assert!(!part.exists());

        // Reject bad header.
        fs::write(&part, b"not-a-webp!!").unwrap();
        assert!(
            finalize_preview_video_part(&part, &anim_path, 12, Some(12), "webp", |_| Ok(()))
                .is_err()
        );
        assert!(!part.exists());

        // Reject size mismatch.
        fs::write(&part, b"RIFF\x04\x00\x00\x00WEBP").unwrap();
        assert!(
            finalize_preview_video_part(&part, &anim_path, 12, Some(99), "webp", |_| Ok(()))
                .is_err()
        );
        assert!(!part.exists());

        // Accept valid WEBP header + exact byte count.
        fs::write(&part, b"RIFF\x04\x00\x00\x00WEBP").unwrap();
        assert!(
            finalize_preview_video_part(&part, &anim_path, 12, Some(12), "webp", |_| Ok(()))
                .is_ok()
        );
        assert!(anim_path.is_file());
        assert!(!part.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
