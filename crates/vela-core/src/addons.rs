use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::config::Config as HttpConfig;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::{Agent, ResponseExt};

use crate::error::VelaError;
use crate::package::validate_relative_asset_path;

pub const FFMPEG_RELEASE_API: &str =
    "https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/latest";
pub const RIFE_RELEASE_API: &str =
    "https://api.github.com/repos/nihui/rife-ncnn-vulkan/releases/latest";
pub const HTTP_USER_AGENT: &str = "Vela";
pub const MAX_ADDON_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_ZIP_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_ZIP_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_ZIP_COMPRESSION_RATIO: u64 = 100;
const ZIP_RATIO_CHECK_MIN_BYTES: u64 = 1024 * 1024;

static DOWNLOAD_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Builds the shared `ureq` configuration explicitly using `TlsProvider::NativeTls`.
///
/// `ureq 3` defaults to `Rustls` even when only `native-tls` is enabled, which panics on HTTPS.
pub fn build_http_config() -> HttpConfig {
    let tls_config = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .build();
    Agent::config_builder()
        .tls_config(tls_config)
        .user_agent(HTTP_USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(600)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
}

fn validate_https_url(raw: &str) -> Result<String, VelaError> {
    let trimmed = raw.trim();
    let is_https = trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
    if !is_https || trimmed.len() <= 8 {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("download URL must be non-empty https:// URL, got '{trimmed}'"),
        });
    }
    Ok(trimmed.to_string())
}

/// Builds the shared HTTPS-capable `ureq::Agent` configured with `NativeTls`.
pub fn build_http_agent() -> Agent {
    build_http_config().new_agent()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonKind {
    Ffmpeg,
    RifeNcnnVulkan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksumSource {
    AssetDigest,
    ChecksumsFile,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedReleaseAsset {
    pub tag_name: String,
    pub asset_name: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub sha256_hex: Option<String>,
    pub checksum_source: ChecksumSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonSpec {
    pub id: String,
    pub kind: AddonKind,
    pub version: String,
    pub release_api_url: String,
    pub exe_rel_path: String,
    pub system_exe_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddonStatus {
    InstalledLocal {
        path: PathBuf,
        detail: String,
    },
    InstalledSystem {
        path: PathBuf,
    },
    NeedsConsent {
        asset_name: String,
        size_bytes: u64,
        download_url: String,
        tag_name: String,
    },
    Missing,
    Error {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum AddonProgress {
    Checking {
        id: String,
    },
    Downloading {
        id: String,
        percent: f32,
    },
    Verifying {
        id: String,
    },
    Extracting {
        id: String,
    },
    SkippedExisting {
        id: String,
        path: PathBuf,
    },
    Completed {
        id: String,
        path: PathBuf,
    },
    NeedsConsent {
        id: String,
        asset_name: String,
        size_bytes: u64,
        download_url: String,
        tag_name: String,
    },
    Failed {
        id: String,
        reason: String,
    },
    Cancelled,
}

/// Default runtime addon specs pointing to official GitHub Release APIs (zero hardcoded hashes).
///
/// `rife-ncnn-vulkan` bundles `rife-v*` model folders inside its official Windows archive,
/// so models are detected directly inside the `rife-ncnn-vulkan` directory.
pub fn default_runtime_specs() -> Vec<AddonSpec> {
    let exe_suffix = if cfg!(windows) { ".exe" } else { "" };
    vec![
        AddonSpec {
            id: "ffmpeg".to_string(),
            kind: AddonKind::Ffmpeg,
            version: String::new(),
            release_api_url: FFMPEG_RELEASE_API.to_string(),
            exe_rel_path: format!("bin/ffmpeg{exe_suffix}"),
            system_exe_name: format!("ffmpeg{exe_suffix}"),
        },
        AddonSpec {
            id: "rife-ncnn-vulkan".to_string(),
            kind: AddonKind::RifeNcnnVulkan,
            version: String::new(),
            release_api_url: RIFE_RELEASE_API.to_string(),
            exe_rel_path: format!("rife-ncnn-vulkan{exe_suffix}"),
            system_exe_name: format!("rife-ncnn-vulkan{exe_suffix}"),
        },
    ]
}

/// Computes lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    finalize_sha256(hasher)
}

/// Computes lowercase hex SHA-256 digest by streaming a file in 64 KiB chunks.
pub fn sha256_file_hex(path: &Path) -> Result<String, VelaError> {
    let mut file = File::open(path).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|source| VelaError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(finalize_sha256(hasher))
}

fn finalize_sha256(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Parses a `checksums.sha256` file and returns the 64-char hex digest matching `asset_name`.
pub fn parse_checksums_sha256(text: &str, asset_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == asset_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn parse_digest_field(asset: &serde_json::Value) -> Option<String> {
    let raw = asset.get("digest")?.as_str()?.trim();
    let hex = raw.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn pick_ffmpeg_asset(assets: &[serde_json::Value]) -> Result<&serde_json::Value, VelaError> {
    assets
        .iter()
        .find(|a| {
            let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
            name.starts_with("ffmpeg-n")
                && name.contains("win64-gpl-shared")
                && name.ends_with(".zip")
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
                name == "ffmpeg-master-latest-win64-gpl-shared.zip"
            })
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
                name.contains("win64-gpl") && name.ends_with(".zip")
            })
        })
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "no Windows x64 FFmpeg zip asset found in release".to_string(),
        })
}

/// Selects the best Windows x64 FFmpeg release asset and resolves its real SHA-256 checksum.
pub fn resolve_ffmpeg_asset_from_release_json(
    json_str: &str,
    checksums_text: Option<&str>,
) -> Result<(ResolvedReleaseAsset, Option<String>), VelaError> {
    let root: serde_json::Value =
        serde_json::from_str(json_str).map_err(|source| VelaError::IpcJson { source })?;
    let tag_name = root
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("latest")
        .to_string();
    let assets = root
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "GitHub release JSON missing assets array".to_string(),
        })?;

    let checksums_url = assets
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some("checksums.sha256"))
        .and_then(|a| a.get("browser_download_url").and_then(|u| u.as_str()))
        .map(str::to_string);
    let chosen = pick_ffmpeg_asset(assets)?;

    let asset_name = chosen
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let raw_url = chosen
        .get("browser_download_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let download_url = validate_https_url(raw_url)?;
    let size_bytes = chosen
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);

    let (sha256_hex, checksum_source) = if let Some(hex) = parse_digest_field(chosen) {
        (Some(hex), ChecksumSource::AssetDigest)
    } else if let Some(hex) = checksums_text.and_then(|t| parse_checksums_sha256(t, &asset_name)) {
        (Some(hex), ChecksumSource::ChecksumsFile)
    } else {
        (None, ChecksumSource::None)
    };

    Ok((
        ResolvedReleaseAsset {
            tag_name,
            asset_name,
            download_url,
            size_bytes,
            sha256_hex,
            checksum_source,
        },
        checksums_url,
    ))
}

/// Selects the Windows zip asset for `nihui/rife-ncnn-vulkan` and reads `digest` if provided.
pub fn resolve_rife_asset_from_release_json(
    json_str: &str,
) -> Result<ResolvedReleaseAsset, VelaError> {
    let root: serde_json::Value =
        serde_json::from_str(json_str).map_err(|source| VelaError::IpcJson { source })?;
    let tag_name = root
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("latest")
        .to_string();
    let assets = root
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "GitHub release JSON missing assets array".to_string(),
        })?;

    let chosen = assets
        .iter()
        .find(|a| {
            let name = a
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            name.contains("rife-ncnn-vulkan") && name.contains("windows") && name.ends_with(".zip")
        })
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "no Windows zip asset found in rife-ncnn-vulkan release".to_string(),
        })?;

    let asset_name = chosen
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let raw_url = chosen
        .get("browser_download_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let download_url = validate_https_url(raw_url)?;
    let size_bytes = chosen
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);

    let (sha256_hex, checksum_source) = match parse_digest_field(chosen) {
        Some(hex) => (Some(hex), ChecksumSource::AssetDigest),
        None => (None, ChecksumSource::None),
    };

    Ok(ResolvedReleaseAsset {
        tag_name,
        asset_name,
        download_url,
        size_bytes,
        sha256_hex,
        checksum_source,
    })
}

fn format_http_error(url: &str, err: ureq::Error) -> VelaError {
    let reason = match err {
        ureq::Error::StatusCode(403) | ureq::Error::StatusCode(429) => {
            "GitHub API rate limit reached (403/429). Retry later or use Locate.".to_string()
        }
        other => format!("network error for {url}: {other}"),
    };
    VelaError::InvalidPackageManifest { reason }
}

fn fetch_text_github(agent: &Agent, url: &str) -> Result<String, VelaError> {
    let mut resp = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| format_http_error(url, err))?;
    resp.body_mut()
        .read_to_string()
        .map_err(|err| VelaError::InvalidPackageManifest {
            reason: format!("failed reading response from {url}: {err}"),
        })
}

/// Queries the official GitHub Releases API to resolve the latest Windows x64 asset + checksum.
pub fn resolve_release_live(spec: &AddonSpec) -> Result<ResolvedReleaseAsset, VelaError> {
    let agent = build_http_agent();
    let json = fetch_text_github(&agent, &spec.release_api_url)?;
    match spec.kind {
        AddonKind::Ffmpeg => {
            let (mut asset, checksums_url) = resolve_ffmpeg_asset_from_release_json(&json, None)?;
            if asset.sha256_hex.is_none() {
                if let Some(url) = checksums_url {
                    if let Ok(checksums_text) = fetch_text_github(&agent, &url) {
                        if let Some(hex) =
                            parse_checksums_sha256(&checksums_text, &asset.asset_name)
                        {
                            asset.sha256_hex = Some(hex);
                            asset.checksum_source = ChecksumSource::ChecksumsFile;
                        }
                    }
                }
            }
            Ok(asset)
        }
        AddonKind::RifeNcnnVulkan => resolve_rife_asset_from_release_json(&json),
    }
}

/// Streams an `https://` URL to `<dest_path>.part`, verifies size bounds, and atomically commits.
pub fn download_url_to_file_with_progress(
    url: &str,
    dest_path: &Path,
    expected_size: u64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(f32),
) -> Result<u64, VelaError> {
    let safe_url = validate_https_url(url)?;
    let agent = build_http_agent();
    let mut resp = agent
        .get(&safe_url)
        .call()
        .map_err(|err| format_http_error(&safe_url, err))?;
    if resp.get_uri().scheme_str() != Some("https") {
        return Err(VelaError::InvalidPackageManifest {
            reason: "redirect downgraded download away from https://".to_string(),
        });
    }
    let content_length = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if expected_size > 0 && content_length > 0 && content_length != expected_size {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "content-length mismatch: server={content_length} expected={expected_size}"
            ),
        });
    }
    let required_size = if expected_size > 0 {
        expected_size
    } else {
        content_length
    };
    if required_size > MAX_ADDON_DOWNLOAD_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: dest_path.to_path_buf(),
            actual_bytes: required_size,
            limit_bytes: MAX_ADDON_DOWNLOAD_BYTES,
        });
    }
    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| VelaError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }
    let part_path = dest_path.with_extension("part");
    let written = stream_body_to_part(
        resp.body_mut().as_reader(),
        &part_path,
        required_size,
        cancel,
        &mut on_progress,
    )?;
    commit_downloaded_part(&part_path, dest_path, written, required_size)?;
    Ok(written)
}

fn stream_body_to_part(
    mut reader: impl Read,
    part_path: &Path,
    required_size: u64,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(f32),
) -> Result<u64, VelaError> {
    let mut file = File::create(part_path).map_err(|source| VelaError::Io {
        path: part_path.to_path_buf(),
        source,
    })?;
    let mut written = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(part_path);
            return Err(VelaError::InvalidPackageManifest {
                reason: "download cancelled".to_string(),
            });
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(err) => {
                drop(file);
                let _ = fs::remove_file(part_path);
                return Err(VelaError::InvalidPackageManifest {
                    reason: format!("download interrupted: {err}"),
                });
            }
        };
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > MAX_ADDON_DOWNLOAD_BYTES {
            drop(file);
            let _ = fs::remove_file(part_path);
            return Err(VelaError::PackageFileTooLarge {
                path: part_path.to_path_buf(),
                actual_bytes: written,
                limit_bytes: MAX_ADDON_DOWNLOAD_BYTES,
            });
        }
        if let Err(source) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(part_path);
            return Err(VelaError::Io {
                path: part_path.to_path_buf(),
                source,
            });
        }
        if required_size > 0 {
            on_progress(((written as f32 / required_size as f32) * 100.0).clamp(0.0, 100.0));
        }
    }
    if let Err(source) = file.sync_all() {
        drop(file);
        let _ = fs::remove_file(part_path);
        return Err(VelaError::Io {
            path: part_path.to_path_buf(),
            source,
        });
    }
    Ok(written)
}

fn commit_downloaded_part(
    part_path: &Path,
    dest_path: &Path,
    written: u64,
    required_size: u64,
) -> Result<(), VelaError> {
    if written == 0 || (required_size > 0 && written != required_size) {
        let _ = fs::remove_file(part_path);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "download truncated or size mismatch: got {written} of {required_size} bytes"
            ),
        });
    }
    fs::rename(part_path, dest_path).map_err(|source| {
        let _ = fs::remove_file(part_path);
        VelaError::Io {
            path: dest_path.to_path_buf(),
            source,
        }
    })
}

/// Downloads an `https://` URL into memory via a bounded temp `.part` file with size validation.
pub fn download_url_with_progress(
    url: &str,
    expected_size: u64,
    cancel: &AtomicBool,
    on_progress: impl FnMut(f32),
) -> Result<Vec<u8>, VelaError> {
    let seq = DOWNLOAD_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dest = std::env::temp_dir().join(format!("vela_dl_{}_{seq}.bin", std::process::id()));
    let res =
        download_url_to_file_with_progress(url, &tmp_dest, expected_size, cancel, on_progress)
            .and_then(|_| {
                fs::read(&tmp_dest).map_err(|source| VelaError::Io {
                    path: tmp_dest.clone(),
                    source,
                })
            });
    let _ = fs::remove_file(&tmp_dest);
    let _ = fs::remove_file(tmp_dest.with_extension("part"));
    res
}

/// Searches explicit directories for `exe_name`.
pub fn find_in_path_dirs(
    exe_name: &str,
    dirs: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    if exe_name.trim().is_empty() {
        return None;
    }
    for dir in dirs {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Searches `PATH` and common Windows install folders unless `portable` mode is active.
pub fn find_system_binary_with_mode(exe_name: &str, portable: bool) -> Option<PathBuf> {
    if portable {
        return None;
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();

    if cfg!(windows) {
        dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            dirs.push(PathBuf::from(pf).join("ffmpeg").join("bin"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local)
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links"),
            );
        }
    }

    find_in_path_dirs(exe_name, dirs)
}

/// Searches `PATH` and common Windows install folders for an existing binary.
pub fn find_system_binary(exe_name: &str) -> Option<PathBuf> {
    find_system_binary_with_mode(exe_name, false)
}

/// Detects the best bundled `rife*` model folder inside an extracted `rife-ncnn-vulkan` dir.
///
/// Requires `flownet.param` inside the folder to skip wrapper directories, and prefers `rife-v4.6`.
pub fn find_bundled_rife_model_dir(rife_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(rife_dir).ok()?;
    let mut models = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("rife")
            && !lower.contains("windows")
            && path.join("flownet.param").is_file()
        {
            models.push(name);
        }
    }
    if models.is_empty() {
        return None;
    }
    models.sort();
    let (best, _) = crate::boost::select_best_rife_model(&models);
    if models.iter().any(|m| m == &best) {
        Some(best)
    } else {
        models.into_iter().next()
    }
}

/// Resolves `ffmpeg` from `addons_dir`, falling back to host `PATH` only outside portable mode.
pub fn resolve_ffmpeg_exe_for_mode(addons_dir: &Path, portable: bool) -> Option<PathBuf> {
    let spec = default_runtime_specs().into_iter().next()?;
    if let Some(local) = local_addon_path(addons_dir, &spec) {
        return Some(local);
    }
    find_system_binary_with_mode(&spec.system_exe_name, portable)
}

/// Resolves the `ffmpeg` executable from `addons_dir` or `PATH` / common install dirs.
pub fn resolve_ffmpeg_exe(addons_dir: &Path) -> Option<PathBuf> {
    resolve_ffmpeg_exe_for_mode(addons_dir, false)
}

/// Resolves `ffprobe` next to `ffmpeg`, falling back to host `PATH` only outside portable mode.
pub fn resolve_ffprobe_exe_for_mode(addons_dir: &Path, portable: bool) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "ffprobe.exe"
    } else {
        "ffprobe"
    };
    if let Some(ffmpeg) = resolve_ffmpeg_exe_for_mode(addons_dir, portable) {
        if let Some(parent) = ffmpeg.parent() {
            let sibling = parent.join(exe_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    find_system_binary_with_mode(exe_name, portable)
}

/// Resolves the `ffprobe` executable next to `ffmpeg` or from `PATH`.
pub fn resolve_ffprobe_exe(addons_dir: &Path) -> Option<PathBuf> {
    resolve_ffprobe_exe_for_mode(addons_dir, false)
}

/// Parses an FPS string such as `"60000/1001"`, `"30/1"`, or `"29.97"` into a rounded integer.
pub fn parse_fps_rational(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = if let Some((num_s, den_s)) = trimmed.split_once('/') {
        let num: f64 = num_s.trim().parse().ok()?;
        let den: f64 = den_s.trim().parse().ok()?;
        if !den.is_finite() || den <= 0.0 {
            return None;
        }
        num / den
    } else {
        trimmed.parse::<f64>().ok()?
    };
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    Some((val.round() as u32).clamp(1, 480))
}

/// Extracts FPS from `ffmpeg -i` stderr lines such as `..., 30 fps, ...` or `29.97 tbr`.
pub fn parse_ffmpeg_fps_line(stderr: &str) -> Option<u32> {
    for line in stderr.lines() {
        if !line.contains("Video:") {
            continue;
        }
        for token in line.split(',') {
            let t = token.trim();
            if let Some(num) = t.strip_suffix(" fps") {
                if let Some(fps) = parse_fps_rational(num) {
                    return Some(fps);
                }
            }
        }
        for token in line.split(',') {
            let t = token.trim();
            if let Some(num) = t.strip_suffix(" tbr") {
                if let Some(fps) = parse_fps_rational(num) {
                    return Some(fps);
                }
            }
        }
    }
    None
}

/// Extracts `(width, height)` from an `ffmpeg -i` stderr `Video:` line.
pub fn parse_video_dimensions_from_stderr(stderr: &str) -> Option<(u32, u32)> {
    for line in stderr.lines() {
        if !line.contains("Video:") {
            continue;
        }
        for part in line.split(',') {
            for word in part.split_whitespace() {
                if let Some((w_s, h_s)) = word.split_once('x') {
                    if let (Ok(w), Ok(h)) = (w_s.parse::<u32>(), h_s.parse::<u32>()) {
                        if w >= 16 && h >= 16 && w <= 16384 && h <= 16384 {
                            return Some((w, h));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Builds safe argv for extracting a single JPEG thumbnail with `ffmpeg` (no shell string).
pub fn build_thumbnail_ffmpeg_args(
    source: &Path,
    output: &Path,
    seek_secs: u32,
    max_width: u32,
) -> Vec<String> {
    let scale = format!("scale=min({}\\,iw):-2", max_width.max(64));
    let safe_out = output.to_string_lossy().replace('%', "%%");
    vec![
        "-nostdin".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-y".to_string(),
        "-ss".to_string(),
        seek_secs.to_string(),
        "-i".to_string(),
        source.to_string_lossy().into_owned(),
        "-frames:v".to_string(),
        "1".to_string(),
        "-vf".to_string(),
        scale,
        "-q:v".to_string(),
        "4".to_string(),
        safe_out,
    ]
}

/// Builds safe argv for probing video stream frame rate with `ffprobe` (no shell string).
pub fn build_ffprobe_fps_args(source: &Path) -> Vec<String> {
    vec![
        "-v".to_string(),
        "error".to_string(),
        "-select_streams".to_string(),
        "v:0".to_string(),
        "-show_entries".to_string(),
        "stream=r_frame_rate,avg_frame_rate".to_string(),
        "-of".to_string(),
        "default=noprint_wrappers=1:nokey=1".to_string(),
        source.to_string_lossy().into_owned(),
    ]
}

/// Returns the local installed path inside `addons_dir` if present.
pub fn local_addon_path(addons_dir: &Path, spec: &AddonSpec) -> Option<PathBuf> {
    let id = validate_relative_asset_path(&spec.id).ok()?;
    let rel = validate_relative_asset_path(&spec.exe_rel_path).ok()?;
    let direct = addons_dir.join(&id).join(&rel);
    if direct.is_file() {
        return Some(direct);
    }
    // Also support user-located executables placed directly under `addons_dir/<id>/`.
    let file_name = Path::new(&spec.exe_rel_path).file_name()?;
    let flat = addons_dir.join(id).join(file_name);
    flat.is_file().then_some(flat)
}

/// Detects addon status, skipping host `PATH` / install-dir scans when `portable` is `true`.
pub fn detect_addon_status_for_mode(
    addons_dir: &Path,
    spec: &AddonSpec,
    portable: bool,
) -> AddonStatus {
    if let Some(local) = local_addon_path(addons_dir, spec) {
        let detail = if spec.kind == AddonKind::RifeNcnnVulkan {
            let base = addons_dir.join(&spec.id);
            match find_bundled_rife_model_dir(&base) {
                Some(model) => format!("tools/, {model}"),
                None => "tools/, no model folder".to_string(),
            }
        } else {
            "tools/".to_string()
        };
        return AddonStatus::InstalledLocal {
            path: local,
            detail,
        };
    }
    if let Some(found) = find_system_binary_with_mode(&spec.system_exe_name, portable) {
        return AddonStatus::InstalledSystem { path: found };
    }
    AddonStatus::Missing
}

/// Detects whether an addon is installed locally (including bundled RIFE model), on `PATH`, or missing.
pub fn detect_addon_status(addons_dir: &Path, spec: &AddonSpec) -> AddonStatus {
    detect_addon_status_for_mode(addons_dir, spec, false)
}

/// Strips a shared single top-level wrapper folder inside release ZIPs.
pub fn strip_leading_component(raw_path: &str) -> String {
    let normalized = raw_path.replace('\\', "/");
    if let Some((_, rest)) = normalized.split_once('/') {
        rest.to_string()
    } else {
        normalized
    }
}

fn copy_zip_entry_bounded<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    tmp: &Path,
    entry_limit: u64,
) -> Result<u64, VelaError> {
    let compressed = entry.compressed_size().max(1);
    let mut out_file = File::create(tmp).map_err(|source| VelaError::Io {
        path: tmp.to_path_buf(),
        source,
    })?;
    let mut written = 0u64;
    let mut buf = [0u8; 64 * 1024];
    let mut limited = entry.take(entry_limit.saturating_add(1));
    loop {
        let n = match limited.read(&mut buf) {
            Ok(n) => n,
            Err(source) => {
                drop(out_file);
                let _ = fs::remove_file(tmp);
                return Err(VelaError::Io {
                    path: tmp.to_path_buf(),
                    source,
                });
            }
        };
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        let ratio_exceeded = written > ZIP_RATIO_CHECK_MIN_BYTES
            && written > compressed.saturating_mul(MAX_ZIP_COMPRESSION_RATIO);
        if written > entry_limit || ratio_exceeded {
            drop(out_file);
            let _ = fs::remove_file(tmp);
            return Err(VelaError::InvalidPackageManifest {
                reason: format!(
                    "zip entry exceeded safety limit (written={written}, limit={entry_limit}, compressed={compressed})"
                ),
            });
        }
        if let Err(source) = out_file.write_all(&buf[..n]) {
            drop(out_file);
            let _ = fs::remove_file(tmp);
            return Err(VelaError::Io {
                path: tmp.to_path_buf(),
                source,
            });
        }
    }
    if let Err(source) = out_file.sync_all() {
        drop(out_file);
        let _ = fs::remove_file(tmp);
        return Err(VelaError::Io {
            path: tmp.to_path_buf(),
            source,
        });
    }
    Ok(written)
}

fn extract_one_zip_entry<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    idx: usize,
    root: &Path,
    strip_root: bool,
    remaining_total: u64,
) -> Result<Option<(PathBuf, u64)>, VelaError> {
    let raw_name = entry
        .name()
        .map_err(|err| VelaError::InvalidPackageManifest {
            reason: format!("invalid zip entry name #{idx}: {err}"),
        })?
        .into_owned();

    // Always validate the original entry name BEFORE stripping root to block zip-slip.
    let clean_orig = raw_name.trim_end_matches(['/', '\\']);
    if clean_orig.is_empty() {
        return Ok(None);
    }
    let _ = validate_relative_asset_path(clean_orig)?;

    let effective = if strip_root {
        strip_leading_component(clean_orig)
    } else {
        clean_orig.to_string()
    };
    if effective.is_empty() {
        return Ok(None);
    }

    let rel = validate_relative_asset_path(&effective)?;
    let out_path = root.join(rel);
    if !out_path.starts_with(root) {
        return Err(VelaError::InvalidAssetPath {
            path: raw_name,
            reason: "resolved zip path escapes destination root".to_string(),
        });
    }
    if entry.is_dir() {
        fs::create_dir_all(&out_path).map_err(|source| VelaError::Io {
            path: out_path,
            source,
        })?;
        return Ok(None);
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|source| VelaError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let tmp = out_path.with_extension("tmp");
    let entry_limit = MAX_ZIP_ENTRY_BYTES.min(remaining_total);
    let written = copy_zip_entry_bounded(entry, &tmp, entry_limit)?;
    fs::rename(&tmp, &out_path).map_err(|source| {
        let _ = fs::remove_file(&tmp);
        VelaError::Io {
            path: out_path.clone(),
            source,
        }
    })?;
    Ok(Some((out_path, written)))
}

fn extract_archive_safely_strip_root<R: Read + Seek>(
    reader: R,
    dest_dir: &Path,
    strip_root: bool,
) -> Result<Vec<PathBuf>, VelaError> {
    fs::create_dir_all(dest_dir).map_err(|source| VelaError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;
    let root = fs::canonicalize(dest_dir).map_err(|source| VelaError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;

    let mut archive =
        zip::ZipArchive::new(reader).map_err(|err| VelaError::InvalidPackageManifest {
            reason: format!("invalid zip archive: {err}"),
        })?;

    let mut extracted = Vec::new();
    let mut total_written = 0u64;
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|err| VelaError::InvalidPackageManifest {
                reason: format!("failed reading zip entry #{idx}: {err}"),
            })?;
        let remaining = MAX_ZIP_TOTAL_BYTES.saturating_sub(total_written);
        match extract_one_zip_entry(&mut entry, idx, &root, strip_root, remaining) {
            Ok(Some((out_path, written))) => {
                total_written = total_written.saturating_add(written);
                extracted.push(out_path);
            }
            Ok(None) => {}
            Err(err) => {
                for path in &extracted {
                    let _ = fs::remove_file(path);
                }
                return Err(err);
            }
        }
    }

    Ok(extracted)
}

/// Extracts a ZIP archive on disk into `dest_dir` with streaming bomb/zip-slip protection.
pub fn extract_zip_file_safely_strip_root(
    zip_path: &Path,
    dest_dir: &Path,
    strip_root: bool,
) -> Result<Vec<PathBuf>, VelaError> {
    let file = File::open(zip_path).map_err(|source| VelaError::Io {
        path: zip_path.to_path_buf(),
        source,
    })?;
    extract_archive_safely_strip_root(file, dest_dir, strip_root)
}

/// Extracts a ZIP archive into `dest_dir` with optional root stripping and strict zip-slip protection.
pub fn extract_zip_safely_strip_root(
    zip_bytes: &[u8],
    dest_dir: &Path,
    strip_root: bool,
) -> Result<Vec<PathBuf>, VelaError> {
    extract_archive_safely_strip_root(Cursor::new(zip_bytes), dest_dir, strip_root)
}

/// Removes an addon directory safely after checking the addon ID against traversal.
pub fn remove_addon(addons_dir: &Path, spec: &AddonSpec) -> Result<bool, VelaError> {
    let id_rel = validate_relative_asset_path(&spec.id)?;
    let addon_dir = addons_dir.join(id_rel);
    if !addon_dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&addon_dir).map_err(|source| VelaError::Io {
        path: addon_dir,
        source,
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::AtomicU64;

    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vela_addons_live_test_{label}_{}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_btbn_ffmpeg_with_asset_digest_and_checksums_fallback() {
        let digest = "a".repeat(64);
        let json_with_digest = format!(
            r#"{{
                "tag_name": "latest",
                "assets": [
                    {{"name": "checksums.sha256", "browser_download_url": "https://example/checksums.sha256", "size": 500}},
                    {{"name": "ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip", "browser_download_url": "https://example/ff.zip", "size": 91986743, "digest": "sha256:{digest}"}}
                ]
            }}"#
        );
        let (asset, ck_url) =
            resolve_ffmpeg_asset_from_release_json(&json_with_digest, None).unwrap();
        assert_eq!(
            asset.asset_name,
            "ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip"
        );
        assert_eq!(asset.sha256_hex.as_deref(), Some(digest.as_str()));
        assert_eq!(asset.checksum_source, ChecksumSource::AssetDigest);
        assert!(ck_url.is_some());

        let fallback_hash = "b".repeat(64);
        let json_no_digest = r#"{
            "tag_name": "latest",
            "assets": [
                {"name": "ffmpeg-master-latest-win64-gpl-shared.zip", "browser_download_url": "https://example/ff-m.zip", "size": 92578573}
            ]
        }"#;
        let checksums = format!("{fallback_hash}  ffmpeg-master-latest-win64-gpl-shared.zip\n");
        let (asset2, _) =
            resolve_ffmpeg_asset_from_release_json(json_no_digest, Some(&checksums)).unwrap();
        assert_eq!(asset2.sha256_hex.as_deref(), Some(fallback_hash.as_str()));
        assert_eq!(asset2.checksum_source, ChecksumSource::ChecksumsFile);
    }

    #[test]
    fn resolves_rife_release_with_and_without_digest() {
        let json_no_digest = r#"{
            "tag_name": "20221029",
            "assets": [
                {"name": "rife-ncnn-vulkan-20221029-ubuntu.zip", "browser_download_url": "https://example/u.zip", "size": 100},
                {"name": "rife-ncnn-vulkan-20221029-windows.zip", "browser_download_url": "https://example/w.zip", "size": 431540241}
            ]
        }"#;
        let asset = resolve_rife_asset_from_release_json(json_no_digest).unwrap();
        assert_eq!(asset.asset_name, "rife-ncnn-vulkan-20221029-windows.zip");
        assert_eq!(asset.sha256_hex, None);
        assert_eq!(asset.checksum_source, ChecksumSource::None);

        let digest = "c".repeat(64);
        let json_with_digest = format!(
            r#"{{"tag_name":"20260101","assets":[{{"name":"rife-ncnn-vulkan-20260101-windows.zip","browser_download_url":"https://example/w.zip","size":10,"digest":"sha256:{digest}"}}]}}"#
        );
        let asset2 = resolve_rife_asset_from_release_json(&json_with_digest).unwrap();
        assert_eq!(asset2.sha256_hex.as_deref(), Some(digest.as_str()));
        assert_eq!(asset2.checksum_source, ChecksumSource::AssetDigest);
    }

    #[test]
    fn extracts_zip_stripping_root_and_detects_bundled_rife_model() {
        let dir = temp_dir("rife_zip");
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            writer
                .start_file(
                    "rife-ncnn-vulkan-20221029-windows/rife-ncnn-vulkan.exe",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"exe").unwrap();
            writer
                .start_file(
                    "rife-ncnn-vulkan-20221029-windows/rife-v4/flownet.param",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"model").unwrap();
            writer.finish().unwrap();
        }
        extract_zip_safely_strip_root(&buf.into_inner(), &dir, true).unwrap();
        assert!(dir.join("rife-ncnn-vulkan.exe").is_file());
        assert_eq!(
            find_bundled_rife_model_dir(&dir),
            Some("rife-v4".to_string())
        );

        // Verify zip-slip is still rejected even with strip_root = true.
        let mut evil = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut evil);
            writer
                .start_file("wrap/../../evil.exe", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"bad").unwrap();
            writer.finish().unwrap();
        }
        assert!(extract_zip_safely_strip_root(&evil.into_inner(), &dir, true).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_rate_limit_error_clearly() {
        let err = format_http_error(FFMPEG_RELEASE_API, ureq::Error::StatusCode(403));
        assert!(err.to_string().contains("rate limit"));
        let err2 = format_http_error(FFMPEG_RELEASE_API, ureq::Error::StatusCode(429));
        assert!(err2.to_string().contains("rate limit"));
    }

    #[test]
    fn http_agent_config_uses_native_tls_and_vela_user_agent() {
        let cfg = build_http_config();
        assert_eq!(cfg.tls_config().provider(), TlsProvider::NativeTls);
        assert_eq!(cfg.timeouts().connect, Some(Duration::from_secs(15)));
        assert_eq!(cfg.timeouts().recv_response, Some(Duration::from_secs(30)));
        let _agent = build_http_agent();
    }

    #[test]
    #[ignore = "hits live GitHub Releases API (read-only metadata check)"]
    fn live_github_metadata_uses_native_tls_without_panic() {
        for spec in default_runtime_specs() {
            let asset = resolve_release_live(&spec).unwrap();
            println!(
                "LIVE_OK id={} tag={} asset={} size={} checksum_source={:?} has_sha256={}",
                spec.id,
                asset.tag_name,
                asset.asset_name,
                asset.size_bytes,
                asset.checksum_source,
                asset.sha256_hex.is_some()
            );
            assert!(!asset.download_url.is_empty());
        }
    }

    #[test]
    fn parses_fps_and_video_dimensions_and_builds_safe_thumbnail_args() {
        assert_eq!(parse_fps_rational("60000/1001"), Some(60));
        assert_eq!(parse_fps_rational("24000/1001"), Some(24));
        assert_eq!(parse_fps_rational("29.97"), Some(30));
        assert_eq!(parse_fps_rational("0/1"), None);
        assert_eq!(parse_fps_rational("invalid"), None);

        let stderr = "  Stream #0:0(und): Video: h264 (High), yuv420p, 1920x1080 [SAR 1:1 DAR 16:9], 29.97 fps, 29.97 tbr";
        assert_eq!(parse_ffmpeg_fps_line(stderr), Some(30));
        assert_eq!(
            parse_video_dimensions_from_stderr(stderr),
            Some((1920, 1080))
        );

        let thumb_args = build_thumbnail_ffmpeg_args(
            Path::new("C:/my videos/a.mp4"),
            Path::new("C:/cache/a.jpg"),
            1,
            640,
        );
        assert!(thumb_args.contains(&"-frames:v".to_string()));
        assert!(thumb_args.contains(&"scale=min(640\\,iw):-2".to_string()));
        assert!(thumb_args.contains(&"C:/my videos/a.mp4".to_string()));

        let probe_args = build_ffprobe_fps_args(Path::new("clip.mp4"));
        assert!(probe_args.contains(&"stream=r_frame_rate,avg_frame_rate".to_string()));
    }

    #[test]
    fn detects_existing_binary_in_path_dirs() {
        let dir = temp_dir("path");
        let fake_bin = dir.join("ffmpeg.exe");
        fs::write(&fake_bin, b"exe").unwrap();
        assert_eq!(
            find_in_path_dirs("ffmpeg.exe", vec![dir.clone()]),
            Some(fake_bin)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_w4_bug_007_portable_mode_ignores_system_path_binaries() {
        let dir = temp_dir("portable_iso");
        let spec = &default_runtime_specs()[0];
        assert!(find_system_binary_with_mode(&spec.system_exe_name, true).is_none());
        assert_eq!(
            detect_addon_status_for_mode(&dir, spec, true),
            AddonStatus::Missing
        );
        assert!(resolve_ffmpeg_exe_for_mode(&dir, true).is_none());
        assert!(resolve_ffprobe_exe_for_mode(&dir, true).is_none());

        let local_exe = dir.join(&spec.id).join(&spec.exe_rel_path);
        fs::create_dir_all(local_exe.parent().unwrap()).unwrap();
        fs::write(&local_exe, b"local").unwrap();
        assert!(matches!(
            detect_addon_status_for_mode(&dir, spec, true),
            AddonStatus::InstalledLocal { .. }
        ));
        assert_eq!(resolve_ffmpeg_exe_for_mode(&dir, true), Some(local_exe));
        let _ = fs::remove_dir_all(&dir);
    }
}
