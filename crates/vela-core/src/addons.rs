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
pub const REALESRGAN_RELEASE_API: &str =
    "https://api.github.com/repos/xinntao/Real-ESRGAN/releases?per_page=20";
pub const HTTP_USER_AGENT: &str = "Vela";
pub const MAX_ADDON_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_REALESRGAN_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_GITHUB_JSON_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_HTTP_REDIRECTS: usize = 5;
pub const MAX_ZIP_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_ZIP_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_ZIP_COMPRESSION_RATIO: u64 = 100;
pub const MAX_ZIP_ENTRIES: usize = 4096;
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
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
}

pub(crate) fn extract_url_authority(https_url: &str) -> Option<&str> {
    let rest = https_url.get(8..)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (h, _) = after_bracket.split_once(']')?;
        h
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then_some(host)
}

/// Validates a strict `https://` URL without control chars, whitespace, empty host, or userinfo.
pub fn validate_https_url(raw: &str) -> Result<String, VelaError> {
    let trimmed = raw.trim();
    let is_https = trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
    let bad_chars = trimmed
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7F || b == b'\\');
    if !is_https || bad_chars || extract_url_authority(trimmed).is_none() {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "download URL must be a valid https:// URL without userinfo, got '{trimmed}'"
            ),
        });
    }
    Ok(trimmed.to_string())
}

/// Validates a GitHub release `html_url` strictly against `https://` and `github.com` hostnames.
pub fn validate_github_html_url(raw: &str) -> Result<String, VelaError> {
    let clean = validate_https_url(raw)?;
    let host = extract_url_authority(&clean)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if host != "github.com" && !host.ends_with(".github.com") {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("release html_url host '{host}' is not github.com"),
        });
    }
    Ok(clean)
}

/// Validates an `https://` URL strictly against GitHub Release asset hosts.
pub fn validate_github_release_asset_url(raw: &str) -> Result<String, VelaError> {
    let clean = validate_https_url(raw)?;
    let host = extract_url_authority(&clean)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let allowed = matches!(
        host.as_str(),
        "github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
    ) || host.ends_with(".github.com");
    if !allowed {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("release asset URL host '{host}' is not allowed"),
        });
    }
    Ok(clean)
}

/// Resolves a redirect `Location` against the current `https://` URL while rejecting downgrades.
pub fn resolve_https_redirect(current_url: &str, location: &str) -> Result<String, VelaError> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: "redirect response missing Location target".to_string(),
        });
    }
    if loc.starts_with('/') && !loc.starts_with("//") {
        let base = validate_https_url(current_url)?;
        let rest = &base[8..];
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        return validate_https_url(&format!("https://{authority}{loc}"));
    }
    validate_https_url(loc)
}

/// Builds the shared HTTPS-capable `ureq::Agent` configured with `NativeTls`.
pub fn build_http_agent() -> Agent {
    build_http_config().new_agent()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonKind {
    Ffmpeg,
    RifeNcnnVulkan,
    RealEsrgan,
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
        AddonSpec {
            id: "realesrgan".to_string(),
            kind: AddonKind::RealEsrgan,
            version: String::new(),
            release_api_url: REALESRGAN_RELEASE_API.to_string(),
            exe_rel_path: format!("realesrgan-ncnn-vulkan{exe_suffix}"),
            system_exe_name: format!("realesrgan-ncnn-vulkan{exe_suffix}"),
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

fn extract_realesrgan_from_release(
    release: &serde_json::Value,
) -> Result<Option<ResolvedReleaseAsset>, VelaError> {
    let tag_name = release
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("latest")
        .to_string();
    let Some(assets) = release.get("assets").and_then(serde_json::Value::as_array) else {
        return Ok(None);
    };
    let Some(chosen) = assets.iter().find(|a| {
        let name = a
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        name.contains("realesrgan-ncnn-vulkan")
            && name.contains("windows")
            && name.ends_with(".zip")
    }) else {
        return Ok(None);
    };
    let asset_name = chosen
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    let raw_url = chosen
        .get("browser_download_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let download_url = validate_github_release_asset_url(raw_url)?;
    let size_bytes = chosen
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if size_bytes > MAX_REALESRGAN_DOWNLOAD_BYTES {
        return Err(VelaError::PackageFileTooLarge {
            path: PathBuf::from(&asset_name),
            actual_bytes: size_bytes,
            limit_bytes: MAX_REALESRGAN_DOWNLOAD_BYTES,
        });
    }
    let (sha256_hex, checksum_source) = match parse_digest_field(chosen) {
        Some(hex) => (Some(hex), ChecksumSource::AssetDigest),
        None => (None, ChecksumSource::None),
    };
    Ok(Some(ResolvedReleaseAsset {
        tag_name,
        asset_name,
        download_url,
        size_bytes,
        sha256_hex,
        checksum_source,
    }))
}

fn summarize_release_entry(release: &serde_json::Value) -> String {
    let tag = release
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let count = release
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    format!("{tag} ({count} assets)")
}

/// Selects the Windows zip asset for `xinntao/Real-ESRGAN` (`realesrgan-ncnn-vulkan`) from either
/// a single release object or a `/releases` array (skipping drafts and prereleases), with strict
/// GitHub Releases host allowlist and size cap (`<= 128 MiB`).
pub fn resolve_realesrgan_asset_from_release_json(
    json_str: &str,
) -> Result<ResolvedReleaseAsset, VelaError> {
    let root: serde_json::Value =
        serde_json::from_str(json_str).map_err(|source| VelaError::IpcJson { source })?;
    let mut checked = Vec::new();
    match &root {
        serde_json::Value::Array(releases) => {
            for rel in releases {
                let is_draft = rel
                    .get("draft")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let is_pre = rel
                    .get("prerelease")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if is_draft || is_pre {
                    continue;
                }
                if let Some(asset) = extract_realesrgan_from_release(rel)? {
                    return Ok(asset);
                }
                if checked.len() < 8 {
                    checked.push(summarize_release_entry(rel));
                }
            }
        }
        serde_json::Value::Object(_) => {
            if let Some(asset) = extract_realesrgan_from_release(&root)? {
                return Ok(asset);
            }
            checked.push(summarize_release_entry(&root));
        }
        _ => {
            return Err(VelaError::InvalidPackageManifest {
                reason: "GitHub release JSON must be an object or array".to_string(),
            });
        }
    }
    let detail = if checked.is_empty() {
        "no non-draft releases returned".to_string()
    } else {
        checked.join(", ")
    };
    Err(VelaError::InvalidPackageManifest {
        reason: format!("no Windows zip asset found in Real-ESRGAN release (checked: {detail})"),
    })
}

pub(crate) fn format_http_error(url: &str, err: ureq::Error) -> VelaError {
    let reason = match err {
        ureq::Error::StatusCode(403) | ureq::Error::StatusCode(429) => {
            "GitHub API rate limit reached (403/429). Retry later or use Locate.".to_string()
        }
        ureq::Error::StatusCode(404) => {
            format!("GitHub repository or release not found (404): {url}")
        }
        ureq::Error::StatusCode(code @ (500 | 502 | 503 | 504)) => {
            format!("remote server error ({code}) for {url}")
        }
        ureq::Error::StatusCode(204) => format!("unexpected empty response (204) for {url}"),
        other => format!("network error for {url}: {other}"),
    };
    VelaError::InvalidPackageManifest { reason }
}

pub(crate) fn read_bounded_string(
    reader: impl Read,
    max_bytes: u64,
    url: &str,
) -> Result<String, VelaError> {
    let mut buf = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| VelaError::InvalidPackageManifest {
            reason: format!("failed reading response from {url}: {err}"),
        })?;
    if buf.len() as u64 > max_bytes {
        return Err(VelaError::PackageFileTooLarge {
            path: PathBuf::from(url),
            actual_bytes: buf.len() as u64,
            limit_bytes: max_bytes,
        });
    }
    String::from_utf8(buf).map_err(|err| VelaError::InvalidPackageManifest {
        reason: format!("response from {url} is not valid UTF-8: {err}"),
    })
}

pub(crate) fn execute_https_get_with_validator(
    agent: &Agent,
    initial_url: &str,
    accept_header: Option<&str>,
    url_validator: &impl Fn(&str) -> Result<String, VelaError>,
) -> Result<ureq::http::Response<ureq::Body>, VelaError> {
    let mut url = url_validator(initial_url)?;
    for hop in 0..=MAX_HTTP_REDIRECTS {
        let mut req = agent.get(&url);
        if let Some(accept) = accept_header {
            req = req.header("Accept", accept);
        }
        let resp = req.call().map_err(|err| format_http_error(&url, err))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_HTTP_REDIRECTS {
                return Err(VelaError::InvalidPackageManifest {
                    reason: format!("too many redirects (>{MAX_HTTP_REDIRECTS}) for {initial_url}"),
                });
            }
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let resolved = resolve_https_redirect(&url, location)?;
            url = url_validator(&resolved)?;
            continue;
        }
        if resp.get_uri().scheme_str() != Some("https") {
            return Err(VelaError::InvalidPackageManifest {
                reason: "redirect downgraded request away from https://".to_string(),
            });
        }
        if status == 204 || !(200..300).contains(&status) {
            return Err(format_http_error(&url, ureq::Error::StatusCode(status)));
        }
        return Ok(resp);
    }
    Err(VelaError::InvalidPackageManifest {
        reason: format!("redirect loop exceeded limit for {initial_url}"),
    })
}

pub(crate) fn execute_https_get(
    agent: &Agent,
    initial_url: &str,
    accept_header: Option<&str>,
) -> Result<ureq::http::Response<ureq::Body>, VelaError> {
    execute_https_get_with_validator(agent, initial_url, accept_header, &validate_https_url)
}

fn fetch_text_github(agent: &Agent, url: &str) -> Result<String, VelaError> {
    let mut resp = execute_https_get(agent, url, Some("application/vnd.github+json"))?;
    read_bounded_string(resp.body_mut().as_reader(), MAX_GITHUB_JSON_BYTES, url)
}

/// Queries the official GitHub Releases API to resolve the latest Windows x64 asset + checksum.
pub fn resolve_release_live(spec: &AddonSpec) -> Result<ResolvedReleaseAsset, VelaError> {
    let agent = build_http_agent();
    match spec.kind {
        AddonKind::Ffmpeg => {
            let json = fetch_text_github(&agent, &spec.release_api_url)?;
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
        AddonKind::RifeNcnnVulkan => {
            let json = fetch_text_github(&agent, &spec.release_api_url)?;
            resolve_rife_asset_from_release_json(&json)
        }
        AddonKind::RealEsrgan => {
            let mut resp = execute_https_get_with_validator(
                &agent,
                &spec.release_api_url,
                Some("application/vnd.github+json"),
                &validate_github_release_asset_url,
            )?;
            let json = read_bounded_string(
                resp.body_mut().as_reader(),
                MAX_GITHUB_JSON_BYTES,
                &spec.release_api_url,
            )?;
            resolve_realesrgan_asset_from_release_json(&json)
        }
    }
}

pub const MAX_APP_UPDATE_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_APP_CHECKSUM_BYTES: u64 = 64 * 1024;

/// Metadata returned by checking `<owner>/<repo>/releases/latest` on GitHub.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_tag: String,
    pub latest_version: String,
    pub html_url: String,
    pub update_available: bool,
    pub no_releases_yet: bool,
    pub exe_asset_name: Option<String>,
    pub exe_download_url: Option<String>,
    pub exe_size_bytes: u64,
    pub checksum_download_url: Option<String>,
}

impl UpdateCheckResult {
    /// Returns `true` when the release has both a verified `.exe` asset and checksum asset URL.
    pub fn has_verified_binary(&self) -> bool {
        self.update_available
            && self.exe_asset_name.is_some()
            && self.exe_download_url.is_some()
            && self.checksum_download_url.is_some()
    }
}

/// Strictly validates a GitHub repository slug in `owner/repo` form (no URL, scheme, or traversal).
pub fn validate_github_repo_slug(raw: &str) -> Result<String, VelaError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: "repository slug is empty".to_string(),
        });
    }
    if trimmed.contains("://") || trimmed.contains("..") || trimmed.contains('\\') {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("invalid repository slug '{trimmed}'"),
        });
    }
    let mut parts = trimmed.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("repository must use owner/repo format: '{trimmed}'"),
        });
    };
    let is_valid_seg = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.len() <= 100
            && !s.starts_with(['.', '-'])
            && !s.ends_with(['.', '-'])
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !is_valid_seg(owner) || !is_valid_seg(repo) || repo.to_ascii_lowercase().ends_with(".git") {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("invalid characters in repository slug '{trimmed}'"),
        });
    }
    Ok(format!("{owner}/{repo}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Option<String>,
}

fn parse_semver_num(raw: &str) -> Option<u64> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn is_valid_semver_meta(meta: &str) -> bool {
    !meta.is_empty()
        && meta.split('.').all(|seg| {
            !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let stripped = crate::config::strip_utf8_bom(raw.trim());
    let no_prefix = stripped.trim_start_matches(['v', 'V']);
    let (without_build, build) = match no_prefix.split_once('+') {
        Some((main, b)) => (main, Some(b)),
        None => (no_prefix, None),
    };
    if let Some(b) = build {
        if !is_valid_semver_meta(b) {
            return None;
        }
    }
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) if is_valid_semver_meta(pre) => (c, Some(pre.to_string())),
        Some((_, _)) => return None,
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = parse_semver_num(nums.next()?)?;
    let minor = match nums.next() {
        Some(m) => parse_semver_num(m)?,
        None => 0,
    };
    let patch = match nums.next() {
        Some(p) => parse_semver_num(p)?,
        None => 0,
    };
    if nums.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn compare_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(sa), Some(sb)) => {
                if sa == sb {
                    continue;
                }
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn compare_semver(cur: &SemVer, cand: &SemVer) -> std::cmp::Ordering {
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != std::cmp::Ordering::Equal {
        return core_ord;
    }
    match (&cur.prerelease, &cand.prerelease) {
        (None, None) => std::cmp::Ordering::Equal,
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(a), Some(b)) => compare_prerelease(b, a),
    }
}

/// Parses a version string such as `"v1.2.3"` or `"1.2-rc1"` into `(major, minor, patch)`.
pub fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let v = parse_semver(raw)?;
    Some((v.major, v.minor, v.patch))
}

/// Returns `true` when `candidate` is strictly newer than `current` (SemVer 2.0 prerelease aware).
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => compare_semver(&cur, &cand) == std::cmp::Ordering::Greater,
        _ => false,
    }
}

/// Parses a GitHub Releases API JSON payload and compares `tag_name` against `current_version`.
pub fn parse_latest_release_update_json(
    json_str: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, VelaError> {
    let root: serde_json::Value =
        serde_json::from_str(json_str).map_err(|source| VelaError::IpcJson { source })?;
    let latest_tag = root
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "GitHub release JSON missing tag_name".to_string(),
        })?
        .to_string();
    if parse_semver(&latest_tag).is_none() {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("invalid release version tag '{latest_tag}'"),
        });
    }
    let is_prerelease = root
        .get("prerelease")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || parse_semver(&latest_tag).is_some_and(|v| v.prerelease.is_some());
    let html_url = match root.get("html_url").and_then(serde_json::Value::as_str) {
        Some(url) if !url.trim().is_empty() => validate_github_html_url(url.trim())?,
        _ => String::new(),
    };
    let latest_version = latest_tag.trim_start_matches(['v', 'V']).to_string();
    let update_available = !is_prerelease && is_newer_version(current_version, &latest_tag);
    let assets = root
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (exe_opt, checksum_url) = if update_available {
        select_update_release_assets(assets)
    } else {
        (None, None)
    };
    let (exe_asset_name, exe_download_url, exe_size_bytes) = match exe_opt {
        Some((name, url, size)) => (Some(name), Some(url), size),
        None => (None, None, 0),
    };
    Ok(UpdateCheckResult {
        current_version: current_version.trim_start_matches(['v', 'V']).to_string(),
        latest_tag,
        latest_version,
        html_url,
        update_available,
        no_releases_yet: false,
        exe_asset_name,
        exe_download_url,
        exe_size_bytes,
        checksum_download_url: checksum_url,
    })
}

fn select_update_release_assets(
    assets: &[serde_json::Value],
) -> (Option<(String, String, u64)>, Option<String>) {
    let mut preferred_exe: Option<(String, String, u64)> = None;
    let mut fallback_exe: Option<(String, String, u64)> = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(raw_url) = asset
            .get("browser_download_url")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let size = asset
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if size == 0 || size > MAX_APP_UPDATE_BYTES {
            continue;
        }
        let Ok(url) = validate_github_release_asset_url(raw_url) else {
            continue;
        };
        let lower = name.trim().to_ascii_lowercase();
        if lower == "vela.exe" {
            preferred_exe = Some((name.trim().to_string(), url, size));
        } else if lower == "vela-ui.exe" && fallback_exe.is_none() {
            fallback_exe = Some((name.trim().to_string(), url, size));
        }
    }
    let chosen_exe = preferred_exe.or(fallback_exe);
    let checksum_url = chosen_exe
        .as_ref()
        .and_then(|(exe_name, _, _)| find_update_checksum_url(assets, exe_name));
    (chosen_exe, checksum_url)
}

fn find_update_checksum_url(assets: &[serde_json::Value], exe_name: &str) -> Option<String> {
    let exact_name = format!("{}.sha256", exe_name.to_ascii_lowercase());
    let mut fallback_sums: Option<String> = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(raw_url) = asset
            .get("browser_download_url")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let size = asset
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if size > MAX_APP_CHECKSUM_BYTES {
            continue;
        }
        let Ok(url) = validate_github_release_asset_url(raw_url) else {
            continue;
        };
        let lower = name.trim().to_ascii_lowercase();
        if lower == exact_name || lower == "vela.exe.sha256" {
            return Some(url);
        }
        if matches!(lower.as_str(), "sha256sums.txt" | "sha256sums") && fallback_sums.is_none() {
            fallback_sums = Some(url);
        }
    }
    fallback_sums
}

/// Extracts a 64-char lowercase SHA-256 hex digest from either a single-line `.sha256` file or
/// a multi-line `SHA256SUMS.txt` manifest matching `exe_name`.
pub fn parse_update_checksum_sha256(text: &str, exe_name: &str) -> Option<String> {
    let target = exe_name.trim().to_ascii_lowercase();
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    for raw_line in stripped.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(name_token) = parts.next() else {
            return Some(hash.to_ascii_lowercase());
        };
        let clean_name = name_token
            .trim_start_matches('*')
            .trim_start_matches("./")
            .to_ascii_lowercase();
        if clean_name == target {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Verifies the file starts with Windows PE magic bytes `MZ`.
pub fn verify_pe_magic(path: &Path) -> Result<(), VelaError> {
    let mut file = File::open(path).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut magic = [0u8; 2];
    let n = file.read(&mut magic).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if n < 2 || magic != *b"MZ" {
        return Err(VelaError::InvalidPackageManifest {
            reason: "downloaded update binary is missing PE MZ header".to_string(),
        });
    }
    Ok(())
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut out = path.as_os_str().to_os_string();
    out.push(suffix);
    PathBuf::from(out)
}

/// Best-effort cleanup of `<exe>.old` and `<exe>.update.part` left by prior updates.
pub fn cleanup_update_leftovers(exe_path: &Path) {
    for suffix in [".old", ".update.part"] {
        let candidate = sibling_with_suffix(exe_path, suffix);
        let _ = fs::remove_file(candidate);
    }
}

/// Atomically swaps `current_exe` -> `<exe>.old` and `update_exe` -> `current_exe` with rollback.
pub fn swap_exe_with_update(current_exe: &Path, update_exe: &Path) -> Result<PathBuf, VelaError> {
    if !update_exe.is_file() {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("staged update binary missing: {}", update_exe.display()),
        });
    }
    let old_exe = sibling_with_suffix(current_exe, ".old");
    if old_exe.exists() {
        fs::remove_file(&old_exe).map_err(|source| VelaError::Io {
            path: old_exe.clone(),
            source,
        })?;
    }
    fs::rename(current_exe, &old_exe).map_err(|source| VelaError::Io {
        path: current_exe.to_path_buf(),
        source,
    })?;
    if let Err(source) = fs::rename(update_exe, current_exe) {
        let _ = fs::rename(&old_exe, current_exe);
        return Err(VelaError::Io {
            path: current_exe.to_path_buf(),
            source,
        });
    }
    Ok(old_exe)
}

/// Queries GitHub Releases API over HTTPS (`NativeTls`) for the configured `owner/repo` slug.
pub fn check_github_updates_live(
    repo_slug: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, VelaError> {
    let clean_slug = validate_github_repo_slug(repo_slug)?;
    let url = format!("https://api.github.com/repos/{clean_slug}/releases/latest");
    let agent = build_http_agent();
    let json = match fetch_text_github(&agent, &url) {
        Ok(text) => text,
        Err(VelaError::InvalidPackageManifest { ref reason }) if reason.contains("(404)") => {
            return Ok(UpdateCheckResult {
                current_version: current_version.trim_start_matches(['v', 'V']).to_string(),
                no_releases_yet: true,
                ..UpdateCheckResult::default()
            });
        }
        Err(err) => return Err(err),
    };
    parse_latest_release_update_json(&json, current_version)
}

/// Finalizes a downloaded `.update.part` binary: size, PE `MZ` magic, exact SHA-256, and atomic rename.
pub fn finalize_app_update_part(
    part_path: &Path,
    final_path: &Path,
    written: u64,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(), VelaError> {
    if written == 0 || written > MAX_APP_UPDATE_BYTES {
        let _ = fs::remove_file(part_path);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("update size {written} must be within 1..={MAX_APP_UPDATE_BYTES}"),
        });
    }
    if expected_size > 0 && written != expected_size {
        let _ = fs::remove_file(part_path);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("update size mismatch: got {written} expected {expected_size}"),
        });
    }
    if let Err(err) = verify_pe_magic(part_path) {
        let _ = fs::remove_file(part_path);
        return Err(err);
    }
    let actual_sha = match sha256_file_hex(part_path) {
        Ok(hex) => hex,
        Err(err) => {
            let _ = fs::remove_file(part_path);
            return Err(err);
        }
    };
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(part_path);
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("update sha256 mismatch: got {actual_sha} expected {expected_sha256}"),
        });
    }
    fs::rename(part_path, final_path).map_err(|source| {
        let _ = fs::remove_file(part_path);
        VelaError::Io {
            path: final_path.to_path_buf(),
            source,
        }
    })
}

/// Downloads and verifies `<exe_dir>/Vela.exe.update` using HTTPS + GitHub host allowlist + SHA-256.
pub fn download_and_verify_app_update(
    exe_path: &Path,
    update: &UpdateCheckResult,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, VelaError> {
    let (Some(ref exe_name), Some(ref exe_url), Some(ref checksum_url)) = (
        &update.exe_asset_name,
        &update.exe_download_url,
        &update.checksum_download_url,
    ) else {
        return Err(VelaError::InvalidPackageManifest {
            reason: "release is missing executable or checksum asset".to_string(),
        });
    };
    let agent = build_http_agent();
    let mut sum_resp = execute_https_get_with_validator(
        &agent,
        checksum_url,
        None,
        &validate_github_release_asset_url,
    )?;
    let sum_text = read_bounded_string(
        sum_resp.body_mut().as_reader(),
        MAX_APP_CHECKSUM_BYTES,
        checksum_url,
    )?;
    let expected_sha = parse_update_checksum_sha256(&sum_text, exe_name).ok_or_else(|| {
        VelaError::InvalidPackageManifest {
            reason: format!("checksum file missing valid SHA-256 for '{exe_name}'"),
        }
    })?;
    let part_path = sibling_with_suffix(exe_path, ".update.part");
    let final_path = sibling_with_suffix(exe_path, ".update");
    let mut exe_resp = execute_https_get_with_validator(
        &agent,
        exe_url,
        None,
        &validate_github_release_asset_url,
    )?;
    let written = stream_body_to_part(
        exe_resp.body_mut().as_reader(),
        &part_path,
        update.exe_size_bytes,
        MAX_APP_UPDATE_BYTES,
        cancel,
        &mut on_progress,
    )?;
    finalize_app_update_part(
        &part_path,
        &final_path,
        written,
        update.exe_size_bytes,
        &expected_sha,
    )?;
    Ok(final_path)
}

/// Streams an `https://` URL with custom host validator and size limit to `<dest_path>.part`.
pub fn download_url_to_file_bounded_with_progress(
    url: &str,
    dest_path: &Path,
    expected_size: u64,
    max_bytes: u64,
    url_validator: &impl Fn(&str) -> Result<String, VelaError>,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(f32),
) -> Result<u64, VelaError> {
    let agent = build_http_agent();
    let mut resp = execute_https_get_with_validator(&agent, url, None, url_validator)?;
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
    if required_size > max_bytes {
        return Err(VelaError::PackageFileTooLarge {
            path: dest_path.to_path_buf(),
            actual_bytes: required_size,
            limit_bytes: max_bytes,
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
        max_bytes,
        cancel,
        &mut |bytes, total| {
            if total > 0 {
                on_progress(((bytes as f32 / total as f32) * 100.0).clamp(0.0, 100.0));
            }
        },
    )?;
    commit_downloaded_part(&part_path, dest_path, written, required_size)?;
    Ok(written)
}

/// Streams an `https://` URL to `<dest_path>.part`, verifies size bounds, and atomically commits.
pub fn download_url_to_file_with_progress(
    url: &str,
    dest_path: &Path,
    expected_size: u64,
    cancel: &AtomicBool,
    on_progress: impl FnMut(f32),
) -> Result<u64, VelaError> {
    download_url_to_file_bounded_with_progress(
        url,
        dest_path,
        expected_size,
        MAX_ADDON_DOWNLOAD_BYTES,
        &validate_https_url,
        cancel,
        on_progress,
    )
}

pub(crate) fn stream_body_to_part(
    mut reader: impl Read,
    part_path: &Path,
    required_size: u64,
    max_bytes: u64,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(u64, u64),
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
        let exceeds_expected = required_size > 0 && written > required_size;
        if written > max_bytes || exceeds_expected {
            drop(file);
            let _ = fs::remove_file(part_path);
            let limit_bytes = if exceeds_expected {
                required_size
            } else {
                max_bytes
            };
            return Err(VelaError::PackageFileTooLarge {
                path: part_path.to_path_buf(),
                actual_bytes: written,
                limit_bytes,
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
        on_progress(written, required_size);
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

pub(crate) fn commit_downloaded_part(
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
///
/// Passes `-update 1` with the raw output path so `image2` writes literally even when
/// directories or filenames contain `%` (FFmpeg 8.1 does not unescape `%%` in single-frame paths).
pub fn build_thumbnail_ffmpeg_args(
    source: &Path,
    output: &Path,
    seek_secs: u32,
    max_width: u32,
) -> Vec<String> {
    let scale = format!("scale=min({}\\,iw):-2", max_width.max(64));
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
        "-update".to_string(),
        "1".to_string(),
        "-vf".to_string(),
        scale,
        "-q:v".to_string(),
        "4".to_string(),
        output.to_string_lossy().into_owned(),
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

/// Builds safe argv for probing video dimensions and frame rate with `ffprobe`.
pub fn build_ffprobe_video_meta_args(source: &Path) -> Vec<String> {
    vec![
        "-v".to_string(),
        "error".to_string(),
        "-select_streams".to_string(),
        "v:0".to_string(),
        "-show_entries".to_string(),
        "stream=width,height,r_frame_rate,avg_frame_rate".to_string(),
        "-of".to_string(),
        "default=noprint_wrappers=1:nokey=0".to_string(),
        source.to_string_lossy().into_owned(),
    ]
}

/// Parses `key=value` output from `build_ffprobe_video_meta_args` into `(width, height, fps)`.
pub fn parse_ffprobe_video_meta(stdout: &str) -> (Option<u32>, Option<u32>, Option<u32>) {
    let mut width = None;
    let mut height = None;
    let mut r_fps = None;
    let mut avg_fps = None;
    for line in stdout.lines() {
        let Some((k, v)) = line.trim().split_once('=') else {
            continue;
        };
        match k.trim() {
            "width" => {
                width = v
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0 && n <= 16384);
            }
            "height" => {
                height = v
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0 && n <= 16384);
            }
            "r_frame_rate" if r_fps.is_none() => {
                r_fps = parse_fps_rational(v);
            }
            "avg_frame_rate" if avg_fps.is_none() => {
                avg_fps = parse_fps_rational(v);
            }
            _ => {}
        }
    }
    let dims_ok = matches!((width, height), (Some(w), Some(h)) if w > 0 && h > 0);
    if !dims_ok {
        width = None;
        height = None;
    }
    (width, height, avg_fps.or(r_fps))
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

/// Validates that `base_dir/models` contains at least one non-empty `.param`/`.bin` model pair.
pub fn validate_realesrgan_models_dir(base_dir: &Path) -> Result<Vec<String>, VelaError> {
    let models_dir = base_dir.join("models");
    let entries = fs::read_dir(&models_dir).map_err(|_| VelaError::InvalidPackageManifest {
        reason: format!(
            "missing Real-ESRGAN models directory: {}",
            models_dir.display()
        ),
    })?;
    let mut params = std::collections::HashSet::new();
    let mut bins = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        if let (Some(stem), Some(ext)) = (stem, ext) {
            if ext == "param" {
                params.insert(stem);
            } else if ext == "bin" {
                bins.insert(stem);
            }
        }
    }
    let mut available: Vec<String> = params.intersection(&bins).cloned().collect();
    available.sort();
    if available.is_empty() {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "Real-ESRGAN models directory has no valid .param/.bin pair: {}",
                models_dir.display()
            ),
        });
    }
    Ok(available)
}

/// Resolves `realesrgan-ncnn-vulkan` from `addons_dir` (or `PATH` outside portable mode) when
/// accompanied by a valid `models/` folder.
pub fn resolve_realesrgan_exe_for_mode(addons_dir: &Path, portable: bool) -> Option<PathBuf> {
    let spec = default_runtime_specs()
        .into_iter()
        .find(|s| s.kind == AddonKind::RealEsrgan)?;
    if let Some(local) = local_addon_path(addons_dir, &spec) {
        if let Some(parent) = local.parent() {
            if validate_realesrgan_models_dir(parent).is_ok() {
                return Some(local);
            }
        }
    }
    let found = find_system_binary_with_mode(&spec.system_exe_name, portable)?;
    let parent = found.parent()?;
    validate_realesrgan_models_dir(parent).ok()?;
    Some(found)
}

/// Detects addon status, skipping host `PATH` / install-dir scans when `portable` is `true`.
pub fn detect_addon_status_for_mode(
    addons_dir: &Path,
    spec: &AddonSpec,
    portable: bool,
) -> AddonStatus {
    if let Some(local) = local_addon_path(addons_dir, spec) {
        if spec.kind == AddonKind::RealEsrgan {
            let fallback = addons_dir.join(&spec.id);
            let base = local.parent().unwrap_or(&fallback);
            return match validate_realesrgan_models_dir(base) {
                Ok(models) => AddonStatus::InstalledLocal {
                    path: local,
                    detail: format!("tools/, {} models", models.len()),
                },
                Err(err) => AddonStatus::Error {
                    reason: err.to_string(),
                },
            };
        }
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
        if spec.kind == AddonKind::RealEsrgan {
            let valid_models = found
                .parent()
                .is_some_and(|p| validate_realesrgan_models_dir(p).is_ok());
            if !valid_models {
                return AddonStatus::Error {
                    reason: "missing valid models/ directory next to executable".to_string(),
                };
            }
        }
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

fn resolve_safe_zip_target(
    raw_name: &str,
    is_symlink: bool,
    unix_mode: Option<u32>,
    root: &Path,
    strip_root: bool,
) -> Result<Option<(PathBuf, PathBuf)>, VelaError> {
    let is_unix_symlink = unix_mode.is_some_and(|mode| (mode & 0o170_000) == 0o120_000);
    if is_symlink || is_unix_symlink {
        return Err(VelaError::InvalidAssetPath {
            path: raw_name.to_string(),
            reason: "symbolic links are not allowed inside archives".to_string(),
        });
    }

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
    let out_path = root.join(&rel);
    if !out_path.starts_with(root) {
        return Err(VelaError::InvalidAssetPath {
            path: raw_name.to_string(),
            reason: "resolved zip path escapes destination root".to_string(),
        });
    }
    Ok(Some((rel, out_path)))
}

fn extract_one_zip_entry<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    idx: usize,
    root: &Path,
    strip_root: bool,
    remaining_total: u64,
    seen_paths: &mut std::collections::HashSet<String>,
) -> Result<Option<(PathBuf, u64)>, VelaError> {
    let raw_name = entry
        .name()
        .map_err(|err| VelaError::InvalidPackageManifest {
            reason: format!("invalid zip entry name #{idx}: {err}"),
        })?
        .into_owned();

    let Some((rel, out_path)) = resolve_safe_zip_target(
        &raw_name,
        entry.is_symlink(),
        entry.unix_mode(),
        root,
        strip_root,
    )?
    else {
        return Ok(None);
    };
    if entry.is_dir() {
        fs::create_dir_all(&out_path).map_err(|source| VelaError::Io {
            path: out_path,
            source,
        })?;
        return Ok(None);
    }

    let norm_key = rel
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if !seen_paths.insert(norm_key) {
        return Err(VelaError::InvalidAssetPath {
            path: raw_name,
            reason: "duplicate zip entry path would overwrite earlier file".to_string(),
        });
    }

    let entry_limit = MAX_ZIP_ENTRY_BYTES.min(remaining_total);
    if entry.size() > entry_limit {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "zip entry '{raw_name}' declared size {} exceeds safety limit {entry_limit}",
                entry.size()
            ),
        });
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|source| VelaError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let tmp = out_path.with_extension("tmp");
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

fn archive_has_common_root_dir<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> bool {
    let mut common_root: Option<String> = None;
    for idx in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(idx) else {
            return false;
        };
        let raw = entry.name().unwrap_or_default();
        let clean = raw.trim_end_matches(['/', '\\']).replace('\\', "/");
        if clean.is_empty() {
            continue;
        }
        let Some((first, _)) = clean.split_once('/') else {
            if !entry.is_dir() {
                return false;
            }
            match &common_root {
                Some(existing) if !existing.eq_ignore_ascii_case(&clean) => return false,
                Some(_) => {}
                None => common_root = Some(clean),
            }
            continue;
        };
        match &common_root {
            Some(existing) if !existing.eq_ignore_ascii_case(first) => return false,
            Some(_) => {}
            None => common_root = Some(first.to_string()),
        }
    }
    common_root.is_some()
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
    let mut seen_paths = std::collections::HashSet::new();
    let mut total_written = 0u64;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "zip archive contains {} entries (limit {MAX_ZIP_ENTRIES})",
                archive.len()
            ),
        });
    }
    let effective_strip = strip_root && archive_has_common_root_dir(&mut archive);
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|err| VelaError::InvalidPackageManifest {
                reason: format!("failed reading zip entry #{idx}: {err}"),
            })?;
        let remaining = MAX_ZIP_TOTAL_BYTES.saturating_sub(total_written);
        match extract_one_zip_entry(
            &mut entry,
            idx,
            &root,
            effective_strip,
            remaining,
            &mut seen_paths,
        ) {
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

    #[test]
    fn validates_github_repo_slug_and_parses_update_release_json() {
        assert_eq!(
            validate_github_repo_slug("  GitTheFatRat/Vela---Wallpaper  ").unwrap(),
            "GitTheFatRat/Vela---Wallpaper"
        );
        for bad in [
            "",
            "owner",
            "https://github.com/owner/repo",
            "owner/repo/extra",
            "owner/repo/",
            "../repo",
            "-owner/repo",
            "owner/repo.",
            "owner/repo.git",
            "owner/repo with space",
        ] {
            assert!(
                validate_github_repo_slug(bad).is_err(),
                "expected err for {bad}"
            );
        }

        assert_eq!(parse_semver_tuple("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver_tuple("1.1"), Some((1, 1, 0)));
        assert!(is_newer_version("1.0.0", "v1.1.0"));
        assert!(!is_newer_version("1.1.0", "v1.1.0"));
        assert!(!is_newer_version("1.2.0", "v1.1.9"));
        assert!(is_newer_version("1.2.0-alpha", "1.2.0"));
        assert!(!is_newer_version("1.2.0", "1.2.0-alpha"));
        assert!(is_newer_version("1.2.0-alpha.1", "1.2.0-alpha.2"));
        assert!(is_newer_version("1.2.0-alpha", "1.2.0-beta"));

        let err_404 = format_http_error(
            "https://api.github.com/repos/a/b/releases/latest",
            ureq::Error::StatusCode(404),
        );
        assert!(err_404.to_string().contains("404"));

        let json = r#"{
            "tag_name": "v1.1.0",
            "html_url": "https://github.com/example/vela/releases/tag/v1.1.0"
        }"#;
        let newer = parse_latest_release_update_json(json, "1.0.0").unwrap();
        assert!(newer.update_available);
        assert_eq!(newer.latest_tag, "v1.1.0");
        assert_eq!(newer.latest_version, "1.1.0");

        let pre_json = r#"{
            "tag_name": "v2.0.0-alpha",
            "html_url": "https://github.com/example/vela/releases/tag/v2.0.0-alpha"
        }"#;
        let pre = parse_latest_release_update_json(pre_json, "1.0.0").unwrap();
        assert!(!pre.update_available);

        let bad_tag = r#"{"tag_name": "not-a-semver"}"#;
        assert!(parse_latest_release_update_json(bad_tag, "1.0.0").is_err());

        let same = parse_latest_release_update_json(json, "1.1.0").unwrap();
        assert!(!same.update_available);

        let insecure = r#"{
            "tag_name": "v2.0.0",
            "html_url": "http://example.com/releases/v2.0.0"
        }"#;
        assert!(parse_latest_release_update_json(insecure, "1.0.0").is_err());
    }

    #[test]
    fn v11_r5_http_rate_limit_timeout_and_corrupt_release_json() {
        let e403 = format_http_error("https://api.github.com/x", ureq::Error::StatusCode(403));
        assert!(e403.to_string().contains("403/429"));
        let e429 = format_http_error("https://api.github.com/x", ureq::Error::StatusCode(429));
        assert!(e429.to_string().contains("403/429"));
        let e404 = format_http_error("https://api.github.com/x", ureq::Error::StatusCode(404));
        assert!(e404.to_string().contains("404"));
        let eto = format_http_error(
            "https://api.github.com/x",
            ureq::Error::Timeout(ureq::Timeout::Global),
        );
        assert!(eto.to_string().contains("network error"));

        assert!(parse_latest_release_update_json("", "1.0.0").is_err());
        assert!(parse_latest_release_update_json("{bad json", "1.0.0").is_err());
        assert!(parse_latest_release_update_json(r#"{"name":"no tag"}"#, "1.0.0").is_err());
        assert!(parse_latest_release_update_json(r#"{"tag_name":"   "}"#, "1.0.0").is_err());
    }

    #[test]
    fn sl_r18_http_redirect_semver_and_zip_adversarial() {
        // 1. Strict HTTPS URL, github.com html_url, redirect downgrade, and config checks.
        let cfg = build_http_config();
        assert_eq!(cfg.max_redirects(), 0);
        assert!(!cfg.http_status_as_error());
        for bad_url in [
            "",
            "http://github.com/a/b",
            "file:///C:/Windows/win.ini",
            "ftp://example.com/a.zip",
            "javascript:alert(1)",
            "data:text/plain,hi",
            "ms-settings:windowsupdate",
            "https://user:pass@github.com/a/b",
            "https://",
            "https:///path",
            "https://?x=1",
            "https://github.com/a b",
            "https://github.com/a\\b",
        ] {
            assert!(
                validate_https_url(bad_url).is_err(),
                "expected err for {bad_url:?}"
            );
        }
        assert!(validate_github_html_url("https://github.com/o/r/releases/tag/v1").is_ok());
        assert!(validate_github_html_url("https://api.github.com/repos/o/r").is_ok());
        for bad_html in [
            "https://evil.example/releases/v1",
            "https://notgithub.com/o/r",
            "http://github.com/o/r",
            "https://user:pass@github.com/o/r",
        ] {
            assert!(
                validate_github_html_url(bad_html).is_err(),
                "bad html {bad_html}"
            );
        }
        assert_eq!(
            resolve_https_redirect("https://github.com/a/b", "/c/d").unwrap(),
            "https://github.com/c/d"
        );
        for bad_loc in [
            "",
            "http://github.com/downgrade",
            "//evil.example/proto-rel",
            "file:///C:/evil",
            "https://u:p@github.com/x",
        ] {
            assert!(
                resolve_https_redirect("https://github.com/a", bad_loc).is_err(),
                "bad redirect {bad_loc:?}"
            );
        }

        // 2. HTTP status codes, bounded string reader, truncated/oversized stream_body_to_part.
        for code in [204, 403, 429, 404, 500, 502, 503] {
            let msg = format_http_error("https://api.github.com/t", ureq::Error::StatusCode(code))
                .to_string();
            assert!(msg.contains(&code.to_string()), "missing {code} in {msg}");
        }
        let oversized_json = "x".repeat(128);
        assert!(matches!(
            read_bounded_string(Cursor::new(oversized_json.as_bytes()), 64, "https://x"),
            Err(VelaError::PackageFileTooLarge { .. })
        ));
        let dir = temp_dir("sl_r18");
        let part = dir.join("dl.part");
        let dest = dir.join("dl.bin");
        let cancel = AtomicBool::new(false);
        // Oversized chunked/lying body aborted immediately and .part removed.
        let res_over = stream_body_to_part(
            Cursor::new(vec![b'a'; 200]),
            &part,
            100,
            MAX_ADDON_DOWNLOAD_BYTES,
            &cancel,
            &mut |_, _| {},
        );
        assert!(matches!(
            res_over,
            Err(VelaError::PackageFileTooLarge { .. })
        ));
        assert!(!part.exists());
        // Truncated body rejected and .part deleted.
        let written = stream_body_to_part(
            Cursor::new(vec![b'b'; 50]),
            &part,
            100,
            MAX_ADDON_DOWNLOAD_BYTES,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap();
        assert!(commit_downloaded_part(&part, &dest, written, 100).is_err());
        assert!(!part.exists() && !dest.exists());
        // Loopback 127.0.0.1 HTTP server rejected cleanly by execute_https_get.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let agent = build_http_agent();
        assert!(execute_https_get(&agent, &format!("http://127.0.0.1:{port}/x"), None).is_err());
        drop(srv);

        // 3. SemVer & repo slug edge cases.
        assert_eq!(
            parse_semver_tuple("\u{FEFF}v1.2.3+build.5"),
            Some((1, 2, 3))
        );
        assert_eq!(
            parse_semver_tuple(&format!("{}.0.0", u64::MAX)),
            Some((u64::MAX, 0, 0))
        );
        for bad_ver in [
            "",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3+",
            "1.2.3-",
            "999999999999999999999.0.0",
            "1.2.3.4",
        ] {
            assert_eq!(
                parse_semver_tuple(bad_ver),
                None,
                "expected None for {bad_ver:?}"
            );
        }
        for bad_slug in [
            "../a",
            "a/b?x=1",
            "a/b#c",
            "a/b c",
            "https://github.com/a/b",
            "a/b\u{200B}",
        ] {
            assert!(
                validate_github_repo_slug(bad_slug).is_err(),
                "bad slug {bad_slug:?}"
            );
        }

        // 4. Zip security: symlink, duplicate overwrite (case-insensitive), ADS, reserved names, corrupt/empty.
        assert!(extract_zip_safely_strip_root(&[], &dir.join("empty"), false).is_err());
        assert!(
            extract_zip_safely_strip_root(b"PK\x03\x04corrupt", &dir.join("bad"), false).is_err()
        );

        let mut sym_buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut sym_buf);
            zw.add_symlink("link", "/etc/passwd", SimpleFileOptions::default())
                .unwrap();
            zw.finish().unwrap();
        }
        assert!(
            extract_zip_safely_strip_root(&sym_buf.into_inner(), &dir.join("sym"), false).is_err()
        );

        let mut dup_buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut dup_buf);
            let opts = SimpleFileOptions::default();
            zw.start_file("bin/tool.exe", opts).unwrap();
            zw.write_all(b"first").unwrap();
            zw.start_file("bin/TOOL.EXE", opts).unwrap();
            zw.write_all(b"evil").unwrap();
            zw.finish().unwrap();
        }
        assert!(
            extract_zip_safely_strip_root(&dup_buf.into_inner(), &dir.join("dup"), false).is_err()
        );

        for bad_name in [
            "a\\..\\b.txt",
            "/abs/evil.exe",
            "C:\\evil.exe",
            "file:stream",
            "CON",
            "NUL.txt",
            "COM1.exe",
            "LPT1.bin",
            "trailing ",
            "trailing.",
        ] {
            let mut zbuf = Cursor::new(Vec::new());
            {
                let mut zw = ZipWriter::new(&mut zbuf);
                zw.start_file(bad_name, SimpleFileOptions::default())
                    .unwrap();
                zw.write_all(b"x").unwrap();
                zw.finish().unwrap();
            }
            assert!(
                extract_zip_safely_strip_root(&zbuf.into_inner(), &dir.join("bad_entry"), false)
                    .is_err(),
                "expected zip entry rejected: {bad_name:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upscale_realesrgan_spec_release_allowlist_size_and_models_validation() {
        let specs = default_runtime_specs();
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[2].kind, AddonKind::RealEsrgan);
        assert_eq!(specs[2].id, "realesrgan");
        assert!(specs[2].release_api_url.contains("/releases?per_page="));

        // Single release object without Windows zip (like v0.3.0 /releases/latest) reports details.
        let latest_empty = r#"{"tag_name": "v0.3.0", "assets": []}"#;
        let err = resolve_realesrgan_asset_from_release_json(latest_empty)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("v0.3.0") && err.contains("0 assets"),
            "unexpected error: {err}"
        );

        // Releases array skips v0.3.0 (0 assets), draft, and prerelease, picking stable v0.2.5.0.
        let array_json = r#"[
            {"tag_name": "v0.3.0", "draft": false, "prerelease": false, "assets": []},
            {"tag_name": "v0.2.6.0-rc1", "draft": false, "prerelease": true, "assets": [{
                "name": "realesrgan-ncnn-vulkan-rc-windows.zip",
                "browser_download_url": "https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.6.0-rc1/realesrgan-ncnn-vulkan-rc-windows.zip",
                "size": 45000000
            }]},
            {"tag_name": "v0.2.5.1-draft", "draft": true, "prerelease": false, "assets": [{
                "name": "realesrgan-ncnn-vulkan-draft-windows.zip",
                "browser_download_url": "https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.1-draft/realesrgan-ncnn-vulkan-draft-windows.zip",
                "size": 45000000
            }]},
            {"tag_name": "v0.2.5.0", "draft": false, "prerelease": false, "assets": [
                {"name": "realesrgan-ncnn-vulkan-20220424-ubuntu.zip", "browser_download_url": "https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesrgan-ncnn-vulkan-20220424-ubuntu.zip", "size": 46931474},
                {"name": "RealESRGAN-ncnn-vulkan-20220424-Windows.zip", "browser_download_url": "https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesrgan-ncnn-vulkan-20220424-windows.zip", "size": 45474481}
            ]}
        ]"#;
        let from_array = resolve_realesrgan_asset_from_release_json(array_json).unwrap();
        assert_eq!(from_array.tag_name, "v0.2.5.0");
        assert_eq!(from_array.size_bytes, 45_474_481);
        assert_eq!(from_array.checksum_source, ChecksumSource::None);
        assert!(from_array
            .download_url
            .ends_with("/realesrgan-ncnn-vulkan-20220424-windows.zip"));

        let ok_json = r#"{
            "tag_name": "v0.2.5.0",
            "assets": [{
                "name": "realesrgan-ncnn-vulkan-20220424-windows.zip",
                "browser_download_url": "https://github.com/xinntao/Real-ESRGAN/releases/download/v0.2.5.0/realesrgan-ncnn-vulkan-20220424-windows.zip",
                "size": 45474481,
                "digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }]
        }"#;
        let resolved = resolve_realesrgan_asset_from_release_json(ok_json).unwrap();
        assert_eq!(resolved.size_bytes, 45_474_481);
        assert_eq!(resolved.checksum_source, ChecksumSource::AssetDigest);

        // Reject > 128 MiB asset.
        let too_big = ok_json.replace("45474481", &(MAX_REALESRGAN_DOWNLOAD_BYTES + 1).to_string());
        assert!(resolve_realesrgan_asset_from_release_json(&too_big).is_err());

        // Reject non-allowlisted host and http:// downgrade.
        let evil_host = ok_json.replace("https://github.com/", "https://evil.example/");
        assert!(resolve_realesrgan_asset_from_release_json(&evil_host).is_err());
        let raw_host = ok_json.replace("https://github.com/", "https://raw.githubusercontent.com/");
        assert!(resolve_realesrgan_asset_from_release_json(&raw_host).is_err());
        let downgrade = ok_json.replace("https://github.com/", "http://github.com/");
        assert!(resolve_realesrgan_asset_from_release_json(&downgrade).is_err());
        assert!(resolve_https_redirect("https://github.com/a", "http://github.com/b").is_err());

        // Empty array reports descriptive error.
        assert!(resolve_realesrgan_asset_from_release_json("[]")
            .unwrap_err()
            .to_string()
            .contains("no non-draft releases returned"));

        // Flat Real-ESRGAN zip (no top-level wrapper folder) preserves models/ folder.
        let dir = temp_dir("realesrgan_flat");
        let mut zbuf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut zbuf);
            let opts = SimpleFileOptions::default();
            zw.start_file("realesrgan-ncnn-vulkan.exe", opts).unwrap();
            zw.write_all(b"exe").unwrap();
            zw.start_file("models/realesr-animevideov3-x2.param", opts)
                .unwrap();
            zw.write_all(b"param").unwrap();
            zw.start_file("models/realesr-animevideov3-x2.bin", opts)
                .unwrap();
            zw.write_all(b"bin").unwrap();
            zw.finish().unwrap();
        }
        let dest = dir.join("flat");
        extract_zip_safely_strip_root(&zbuf.into_inner(), &dest, true).unwrap();
        assert!(dest.join("realesrgan-ncnn-vulkan.exe").is_file());
        let models = validate_realesrgan_models_dir(&dest).unwrap();
        assert_eq!(models, vec!["realesr-animevideov3-x2".to_string()]);

        // Missing or empty models/ fails validation.
        let empty = dir.join("no_models");
        fs::create_dir_all(&empty).unwrap();
        assert!(validate_realesrgan_models_dir(&empty).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_updater_checksum_pe_swap_rollback_and_cleanup_work() {
        let dir = temp_dir("self_updater");
        let sha_good = "a".repeat(64);
        assert_eq!(
            parse_update_checksum_sha256(&sha_good, "Vela.exe"),
            Some(sha_good.clone())
        );
        let sums = format!(
            "# comment\n{}  other.exe\n{} *./Vela.exe\n",
            "b".repeat(64),
            sha_good.to_ascii_uppercase()
        );
        assert_eq!(
            parse_update_checksum_sha256(&sums, "Vela.exe"),
            Some(sha_good.clone())
        );
        assert_eq!(parse_update_checksum_sha256("not-a-hash", "Vela.exe"), None);

        let release_json = r#"{
                "tag_name": "v9.9.9",
                "html_url": "https://github.com/GitTheFatRat/Vela---Wallpaper/releases/tag/v9.9.9",
                "prerelease": false,
                "assets": [
                    {"name":"Vela.exe","size":100,"browser_download_url":"https://github.com/GitTheFatRat/Vela---Wallpaper/releases/download/v9.9.9/Vela.exe"},
                    {"name":"Vela.exe.sha256","size":75,"browser_download_url":"https://github.com/GitTheFatRat/Vela---Wallpaper/releases/download/v9.9.9/Vela.exe.sha256"}
                ]
            }"#;
        let parsed = parse_latest_release_update_json(release_json, "0.1.0").unwrap();
        assert!(parsed.has_verified_binary());
        assert_eq!(parsed.exe_asset_name.as_deref(), Some("Vela.exe"));

        // Reject missing MZ magic and bad SHA-256.
        let part = dir.join("Vela.exe.update.part");
        let final_upd = dir.join("Vela.exe.update");
        fs::write(&part, b"NOPE_PE").unwrap();
        assert!(finalize_app_update_part(&part, &final_upd, 7, 7, &sha_good).is_err());
        assert!(!part.exists());

        let pe_bytes = b"MZfake-pe-payload";
        let real_sha = sha256_hex(pe_bytes);
        fs::write(&part, pe_bytes).unwrap();
        assert!(finalize_app_update_part(
            &part,
            &final_upd,
            pe_bytes.len() as u64,
            pe_bytes.len() as u64,
            &"c".repeat(64)
        )
        .is_err());
        assert!(!part.exists());

        fs::write(&part, pe_bytes).unwrap();
        finalize_app_update_part(
            &part,
            &final_upd,
            pe_bytes.len() as u64,
            pe_bytes.len() as u64,
            &real_sha,
        )
        .unwrap();
        assert!(final_upd.is_file());

        // Swap + cleanup `.old` and `.update.part`.
        let cur = dir.join("Vela.exe");
        fs::write(&cur, b"MZold").unwrap();
        let old = swap_exe_with_update(&cur, &final_upd).unwrap();
        assert!(old.is_file());
        assert_eq!(fs::read(&cur).unwrap(), pe_bytes);

        // Failed swap (missing staged update) rolls back `.old` -> `current_exe`.
        let missing = dir.join("does_not_exist.update");
        assert!(swap_exe_with_update(&cur, &missing).is_err());
        assert_eq!(fs::read(&cur).unwrap(), pe_bytes);

        fs::write(dir.join("Vela.exe.update.part"), b"tmp").unwrap();
        cleanup_update_leftovers(&cur);
        assert!(!old.exists());
        assert!(!dir.join("Vela.exe.update.part").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
