use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::FitMode;
use crate::error::VelaError;
use crate::package::{
    validate_package_dir, validate_relative_asset_path, PackageKind, PackageManifest,
    MANIFEST_FILE_NAME,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub author: String,
    pub kind: PackageKind,
    pub source_path: PathBuf,
    #[serde(default)]
    pub package_dir: Option<PathBuf>,
    #[serde(default)]
    pub preview_path: Option<PathBuf>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default = "default_one")]
    pub speed: f32,
    #[serde(default)]
    pub brightness: f32,
    #[serde(default = "default_one")]
    pub contrast: f32,
    #[serde(default = "default_one")]
    pub saturation: f32,
    #[serde(default)]
    pub sharpness: f32,
    #[serde(default)]
    pub fit_mode: FitMode,
    #[serde(default = "default_fps")]
    pub default_fps: u32,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub file_size_bytes: Option<u64>,
    #[serde(default)]
    pub catalog_id: Option<String>,
    #[serde(default)]
    pub missing: bool,
}

fn default_volume() -> f32 {
    0.0
}

fn default_one() -> f32 {
    1.0
}

fn default_fps() -> u32 {
    60
}

#[derive(Debug, Clone)]
pub struct CatalogMediaImport {
    pub catalog_id: String,
    pub title: String,
    pub source_path: PathBuf,
    pub preview_path: Option<PathBuf>,
    pub fps: u32,
    pub dimensions: Option<(u32, u32)>,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryIndex {
    pub entries: Vec<LibraryEntry>,
}

fn sanitize_entry_fields(entry: &mut LibraryEntry) {
    let clamp = |v: f32, lo: f32, hi: f32, def: f32| {
        let out = if v.is_finite() { v.clamp(lo, hi) } else { def };
        if out == 0.0 {
            0.0
        } else {
            out
        }
    };
    entry.volume = clamp(entry.volume, 0.0, 1.0, 0.0);
    entry.speed = clamp(entry.speed, 0.5, 2.0, 1.0);
    entry.brightness = clamp(entry.brightness, -0.5, 0.5, 0.0);
    entry.contrast = clamp(entry.contrast, 0.5, 1.5, 1.0);
    entry.saturation = clamp(entry.saturation, 0.0, 2.0, 1.0);
    entry.sharpness = clamp(entry.sharpness, 0.0, 1.0, 0.0);
    if entry.default_fps == 0 {
        entry.default_fps = default_fps();
    }
    if entry.width == Some(0) || entry.height == Some(0) {
        entry.width = None;
        entry.height = None;
    }
    if entry.file_size_bytes == Some(0) {
        entry.file_size_bytes = None;
    }

    let mut seen_tags = std::collections::HashSet::new();
    let mut clean_tags = Vec::with_capacity(entry.tags.len());
    for raw in entry.tags.drain(..) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen_tags.insert(trimmed.to_lowercase()) {
            clean_tags.push(trimmed.to_string());
        }
    }
    entry.tags = clean_tags;
}

/// Validates non-empty file size and basic magic/header bytes matching the declared media kind.
pub fn validate_media_file_header(path: &Path, kind: PackageKind) -> Result<(), VelaError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    validate_media_file_header_for_ext(path, kind, &ext)
}

/// Validates non-empty file size and magic/header bytes against an explicit lowercase extension
/// (useful when verifying staged `.part` files before atomic rename).
pub(crate) fn validate_media_file_header_for_ext(
    path: &Path,
    kind: PackageKind,
    ext: &str,
) -> Result<(), VelaError> {
    use std::io::Read;
    let meta = fs::metadata(path).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.len() == 0 {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!("media file is empty (0 bytes): {}", path.display()),
        });
    }
    let mut header = [0u8; 64];
    let mut file = File::open(path).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let n = file.read(&mut header).map_err(|source| VelaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let slice = &header[..n];
    let ext_lower = ext.to_ascii_lowercase();
    let valid = match (kind, ext_lower.as_str()) {
        (PackageKind::Video, "mp4" | "mov") => {
            slice.len() >= 8
                && matches!(
                    &slice[4..8],
                    b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip"
                )
        }
        (PackageKind::Video, "mkv" | "webm") => slice.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        (PackageKind::Image, "png") => slice.starts_with(b"\x89PNG\r\n\x1a\n"),
        (PackageKind::Image, "jpg" | "jpeg") => slice.starts_with(&[0xFF, 0xD8, 0xFF]),
        (PackageKind::Image, "gif") => slice.starts_with(b"GIF87a") || slice.starts_with(b"GIF89a"),
        (PackageKind::Image, "webp") => {
            slice.len() >= 12 && slice.starts_with(b"RIFF") && &slice[8..12] == b"WEBP"
        }
        (PackageKind::Shader, "wgsl") => {
            crate::package::read_and_validate_wgsl_file(path)?;
            true
        }
        _ => false,
    };
    if !valid {
        return Err(VelaError::InvalidPackageManifest {
            reason: format!(
                "file header does not match '.{ext_lower}' format: {}",
                path.display()
            ),
        });
    }
    Ok(())
}

impl LibraryIndex {
    /// Loads `library.json`; returns an empty index if the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self, VelaError> {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(VelaError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let mut index: Self = serde_json::from_str(crate::config::strip_utf8_bom(&raw))
            .map_err(|source| VelaError::IpcJson { source })?;
        for entry in &mut index.entries {
            sanitize_entry_fields(entry);
        }
        Ok(index)
    }

    /// Atomically saves the library index via a sibling temp file, `sync_all`, and `rename`.
    pub fn save(&self, path: &Path) -> Result<(), VelaError> {
        let mut sanitized = self.clone();
        for entry in &mut sanitized.entries {
            sanitize_entry_fields(entry);
        }
        let bytes = serde_json::to_vec_pretty(&sanitized)
            .map_err(|source| VelaError::IpcJson { source })?;
        crate::config::atomic_write_bytes(path, &bytes)
    }

    /// Inserts or replaces an entry sharing the same `id`.
    pub fn upsert(&mut self, mut entry: LibraryEntry) {
        sanitize_entry_fields(&mut entry);
        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == entry.id) {
            *existing = entry;
        } else {
            self.entries.push(entry);
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        self.entries.len() != before
    }

    pub fn get(&self, id: &str) -> Option<&LibraryEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut LibraryEntry> {
        self.entries.iter_mut().find(|entry| entry.id == id)
    }

    /// Finds a library entry linked to `catalog_id`.
    pub fn find_by_catalog_id(&self, catalog_id: &str) -> Option<&LibraryEntry> {
        self.entries
            .iter()
            .find(|entry| entry.catalog_id.as_deref() == Some(catalog_id))
    }

    /// Registers or refreshes a verified remote catalog video entry, deduplicating by
    /// canonical `source_path` or `catalog_id`.
    pub fn upsert_catalog_media_entry(
        &mut self,
        import: CatalogMediaImport,
    ) -> Result<LibraryEntry, VelaError> {
        validate_media_file_header(&import.source_path, PackageKind::Video)?;
        let clean_cat = crate::package::validate_package_id(&import.catalog_id)?;
        let file_size_bytes = probe_file_size_bytes(&import.source_path);
        let canon =
            fs::canonicalize(&import.source_path).unwrap_or_else(|_| import.source_path.clone());
        let existing_idx = self.entries.iter().position(|e| {
            e.catalog_id.as_deref() == Some(clean_cat.as_str())
                || fs::canonicalize(&e.source_path).unwrap_or_else(|_| e.source_path.clone())
                    == canon
        });
        if let Some(idx) = existing_idx {
            let entry = &mut self.entries[idx];
            entry.catalog_id = Some(clean_cat);
            entry.source_path = import.source_path;
            entry.kind = PackageKind::Video;
            if import.preview_path.is_some() {
                entry.preview_path = import.preview_path;
            }
            if let Some((w, h)) = import.dimensions {
                if w > 0 && h > 0 {
                    entry.width = Some(w);
                    entry.height = Some(h);
                }
            }
            if import.fps > 0 {
                entry.default_fps = import.fps;
            }
            entry.file_size_bytes = file_size_bytes;
            entry.missing = false;
            sanitize_entry_fields(entry);
            return Ok(entry.clone());
        }
        let existing_ids: Vec<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
        let id = if existing_ids.contains(&clean_cat.as_str()) {
            generate_unique_slug(&clean_cat, &existing_ids)
        } else {
            clean_cat.clone()
        };
        let (width, height) = import
            .dimensions
            .filter(|&(w, h)| w > 0 && h > 0)
            .map_or((None, None), |(w, h)| (Some(w), Some(h)));
        let entry = LibraryEntry {
            id,
            title: import.title,
            author: String::new(),
            kind: PackageKind::Video,
            source_path: import.source_path,
            package_dir: None,
            preview_path: import.preview_path,
            tags: import.tags,
            favorite: false,
            volume: 0.0,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: crate::config::FitMode::Fill,
            default_fps: if import.fps > 0 {
                import.fps
            } else {
                default_fps()
            },
            width,
            height,
            file_size_bytes,
            catalog_id: Some(clean_cat),
            missing: false,
        };
        self.upsert(entry.clone());
        Ok(entry)
    }

    /// Validates an unpacked `.vela` directory and adds/updates it in the library index.
    pub fn import_package_dir(&mut self, dir: &Path) -> Result<LibraryEntry, VelaError> {
        let manifest = validate_package_dir(dir)?;
        let entry_rel = validate_relative_asset_path(&manifest.entry)?;
        let preview_path = match manifest.preview {
            Some(ref p) => Some(dir.join(validate_relative_asset_path(p)?)),
            None => None,
        };

        let source_path = dir.join(entry_rel);
        let canon = fs::canonicalize(&source_path).unwrap_or_else(|_| source_path.clone());
        if let Some(existing) = self.entries.iter().find(|e| {
            fs::canonicalize(&e.source_path).unwrap_or_else(|_| e.source_path.clone()) == canon
        }) {
            return Ok(existing.clone());
        }
        let existing_ids: Vec<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
        let id = if existing_ids.contains(&manifest.id.as_str()) {
            generate_unique_slug(&manifest.id, &existing_ids)
        } else {
            manifest.id
        };
        let file_size_bytes = probe_file_size_bytes(&source_path);
        let entry = LibraryEntry {
            id,
            title: manifest.title,
            author: manifest.author,
            kind: manifest.kind,
            source_path,
            package_dir: Some(dir.to_path_buf()),
            preview_path,
            tags: manifest.tags,
            favorite: manifest.favorite,
            volume: manifest.default_volume,
            speed: manifest.default_speed,
            brightness: manifest.default_brightness,
            contrast: manifest.default_contrast,
            saturation: manifest.default_saturation,
            sharpness: manifest.default_sharpness,
            fit_mode: manifest.default_fit,
            default_fps: manifest.default_fps,
            width: None,
            height: None,
            file_size_bytes,
            catalog_id: None,
            missing: false,
        };
        self.upsert(entry.clone());
        Ok(entry)
    }

    /// Imports a loose media file (`mp4/mkv/webm/mov`, `png/jpg/jpeg/gif/webp`, or `wgsl`).
    pub fn import_media_file(
        &mut self,
        source_path: &Path,
        preview_path: Option<PathBuf>,
    ) -> Result<LibraryEntry, VelaError> {
        if !source_path.is_file() {
            return Err(VelaError::InvalidPackageAsset {
                path: source_path.to_path_buf(),
            });
        }
        let kind =
            detect_package_kind(source_path).ok_or_else(|| VelaError::InvalidPackageManifest {
                reason: format!("unsupported media extension: {}", source_path.display()),
            })?;
        validate_media_file_header(source_path, kind)?;
        let canon = fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
        if let Some(existing) = self.entries.iter().find(|e| {
            fs::canonicalize(&e.source_path).unwrap_or_else(|_| e.source_path.clone()) == canon
        }) {
            return Ok(existing.clone());
        }
        let stem = source_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "wallpaper".to_string());
        let existing_ids: Vec<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
        let id = generate_unique_slug(&stem, &existing_ids);

        let file_size_bytes = probe_file_size_bytes(source_path);
        let entry = LibraryEntry {
            id,
            title: stem,
            author: String::new(),
            kind,
            source_path: source_path.to_path_buf(),
            package_dir: None,
            preview_path,
            tags: Vec::new(),
            favorite: false,
            volume: 0.0,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: crate::config::FitMode::Fill,
            default_fps: 60,
            width: None,
            height: None,
            file_size_bytes,
            catalog_id: None,
            missing: false,
        };
        self.upsert(entry.clone());
        Ok(entry)
    }

    /// Relinks a missing entry to a new validated media file on disk, clearing stale preview.
    pub fn relink_entry(&mut self, id: &str, new_path: &Path) -> Result<(), VelaError> {
        if !new_path.is_file() {
            return Err(VelaError::InvalidPackageAsset {
                path: new_path.to_path_buf(),
            });
        }
        let kind =
            detect_package_kind(new_path).ok_or_else(|| VelaError::InvalidPackageManifest {
                reason: format!("unsupported media extension: {}", new_path.display()),
            })?;
        validate_media_file_header(new_path, kind)?;
        let entry = self
            .get_mut(id)
            .ok_or_else(|| VelaError::InvalidPackageManifest {
                reason: format!("library entry '{id}' not found"),
            })?;
        entry.source_path = new_path.to_path_buf();
        entry.kind = kind;
        entry.preview_path = None;
        entry.width = None;
        entry.height = None;
        entry.file_size_bytes = probe_file_size_bytes(new_path);
        entry.missing = false;
        Ok(())
    }

    /// Filters entries by Unicode case-insensitive substring query, optional tag, and favorites flag.
    pub fn filter_entries(
        &self,
        query: &str,
        tag: Option<&str>,
        favorites_only: bool,
    ) -> Vec<&LibraryEntry> {
        let q = query.trim().to_lowercase();
        let tag_filter = tag.map(|t| t.trim().to_lowercase());

        self.entries
            .iter()
            .filter(|entry| {
                if favorites_only && !entry.favorite {
                    return false;
                }
                if let Some(ref wanted_tag) = tag_filter {
                    if !wanted_tag.is_empty()
                        && !entry.tags.iter().any(|t| t.to_lowercase() == *wanted_tag)
                    {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let in_title = entry.title.to_lowercase().contains(&q);
                    let in_id = entry.id.to_lowercase().contains(&q);
                    let in_tags = entry.tags.iter().any(|t| t.to_lowercase().contains(&q));
                    if !in_title && !in_id && !in_tags {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    /// Updates `missing` flags based on whether each entry's `source_path` still exists on disk.
    pub fn refresh_missing_flags(&mut self) -> usize {
        let mut missing_count = 0;
        for entry in &mut self.entries {
            entry.missing = !entry.source_path.is_file();
            if entry.missing {
                missing_count += 1;
            }
        }
        missing_count
    }

    /// Populates `file_size_bytes` via lightweight metadata reads for legacy entries missing it.
    pub fn backfill_missing_file_sizes(&mut self) -> usize {
        let mut updated = 0;
        for entry in &mut self.entries {
            if !entry.missing && entry.file_size_bytes.is_none() {
                if let Some(bytes) = probe_file_size_bytes(&entry.source_path) {
                    entry.file_size_bytes = Some(bytes);
                    updated += 1;
                }
            }
        }
        updated
    }
}

fn probe_file_size_bytes(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().map(|m| m.len()).filter(|&n| n > 0)
}

/// Formats a non-zero byte count using compact binary units (`B`, `KB`, `MB`, `GB`).
pub fn format_file_size(bytes: u64) -> Option<String> {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes == 0 {
        return None;
    }
    let b = bytes as f64;
    if b >= GIB {
        Some(format!("{:.1} GB", b / GIB))
    } else if b >= MIB {
        Some(format!("{:.1} MB", b / MIB))
    } else if b >= KIB {
        Some(format!("{:.0} KB", b / KIB))
    } else {
        Some(format!("{bytes} B"))
    }
}

/// Builds the compact metadata line shown below a Library card title (omits missing/`0x0` fields).
pub fn format_entry_meta_line(entry: &LibraryEntry, kind_label: &str) -> String {
    let mut parts = Vec::with_capacity(4);
    if !kind_label.trim().is_empty() {
        parts.push(kind_label.trim().to_string());
    }
    if let (Some(w), Some(h)) = (entry.width, entry.height) {
        if w > 0 && h > 0 {
            parts.push(format!("{w}x{h}"));
        }
    }
    if entry.kind == PackageKind::Video && entry.default_fps > 0 {
        parts.push(format!("{}fps", entry.default_fps));
    }
    if let Some(size_label) = entry.file_size_bytes.and_then(format_file_size) {
        parts.push(size_label);
    }
    parts.join(" · ")
}

/// Detects `PackageKind` from a media file extension.
pub fn detect_package_kind(path: &Path) -> Option<PackageKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "webm" | "mov" => Some(PackageKind::Video),
        "wgsl" => Some(PackageKind::Shader),
        "png" | "jpg" | "jpeg" | "gif" | "webp" => Some(PackageKind::Image),
        _ => None,
    }
}

fn generate_unique_slug(stem: &str, existing: &[&str]) -> String {
    const MAX_BASE_LEN: usize = 56;
    let mut base = String::new();
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
        if base.len() >= MAX_BASE_LEN {
            break;
        }
    }
    let base = base.trim_matches('-');
    let base = if base.is_empty() { "wallpaper" } else { base };
    if !existing.contains(&base) {
        return base.to_string();
    }
    let mut n = 2u32;
    loop {
        let suffix = format!("-{n}");
        let max_prefix = 64usize.saturating_sub(suffix.len());
        let prefix = base[..base.len().min(max_prefix)].trim_end_matches('-');
        let candidate = format!("{prefix}{suffix}");
        if !existing.contains(&candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

fn paths_refer_to_same_file(src: &Path, dst: &Path) -> bool {
    let Ok(cs) = fs::canonicalize(src) else {
        return false;
    };
    let Ok(cd) = fs::canonicalize(dst) else {
        return false;
    };
    cs == cd
}

fn plan_preview_copy(
    entry: &LibraryEntry,
    dest_dir: &Path,
) -> Result<Option<(PathBuf, PathBuf, String)>, VelaError> {
    let Some(ref preview_src) = entry.preview_path else {
        return Ok(None);
    };
    if !preview_src.is_file() {
        return Ok(None);
    }
    let preview_name = preview_src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "preview.png".to_string());
    let rel = validate_relative_asset_path(&preview_name)?;
    let dest_prev = dest_dir.join(&rel);
    if paths_refer_to_same_file(preview_src, &dest_prev) {
        return Err(VelaError::InvalidPackageManifest {
            reason: "cannot export preview onto its own source file".to_string(),
        });
    }
    Ok(Some((preview_src.clone(), dest_prev, preview_name)))
}

/// Exports an entry as a validated `.vela` directory containing `manifest.toml` and its assets.
pub fn export_package_dir(entry: &LibraryEntry, dest_dir: &Path) -> Result<PathBuf, VelaError> {
    if !entry.source_path.is_file() {
        return Err(VelaError::InvalidPackageAsset {
            path: entry.source_path.clone(),
        });
    }
    let entry_file_name = entry
        .source_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| VelaError::InvalidPackageManifest {
            reason: "source_path has no file name".to_string(),
        })?;
    let entry_rel = validate_relative_asset_path(&entry_file_name)?;
    let dest_entry = dest_dir.join(&entry_rel);
    if paths_refer_to_same_file(&entry.source_path, &dest_entry) {
        return Err(VelaError::InvalidPackageManifest {
            reason: "cannot export package onto its own source file".to_string(),
        });
    }
    let preview_copy_plan = plan_preview_copy(entry, dest_dir)?;

    fs::create_dir_all(dest_dir).map_err(|source| VelaError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;
    fs::copy(&entry.source_path, &dest_entry).map_err(|source| VelaError::Io {
        path: entry.source_path.clone(),
        source,
    })?;

    let preview_rel_str = if let Some((preview_src, dest_prev, preview_name)) = preview_copy_plan {
        fs::copy(&preview_src, &dest_prev).map_err(|source| VelaError::Io {
            path: preview_src,
            source,
        })?;
        Some(preview_name)
    } else {
        None
    };

    let mut clean_entry = entry.clone();
    sanitize_entry_fields(&mut clean_entry);
    let manifest = PackageManifest {
        id: clean_entry.id,
        title: clean_entry.title,
        author: clean_entry.author,
        kind: clean_entry.kind,
        entry: entry_file_name,
        preview: preview_rel_str,
        default_fps: clean_entry.default_fps,
        default_fit: clean_entry.fit_mode,
        default_volume: clean_entry.volume,
        tags: clean_entry.tags,
        favorite: clean_entry.favorite,
        default_speed: clean_entry.speed,
        default_brightness: clean_entry.brightness,
        default_contrast: clean_entry.contrast,
        default_saturation: clean_entry.saturation,
        default_sharpness: clean_entry.sharpness,
        version: "1.0.0".to_string(),
    };
    let manifest_toml = toml::to_string_pretty(&manifest)
        .map_err(|source| VelaError::ConfigSerialize { source })?;
    let manifest_path = dest_dir.join(MANIFEST_FILE_NAME);
    crate::config::atomic_write_bytes(&manifest_path, manifest_toml.as_bytes())?;

    let _ = validate_package_dir(dest_dir)?;
    Ok(dest_dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vela_library_test_{label}_{}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn crud_filter_and_atomic_round_trip() {
        let dir = temp_dir("crud");
        let index_path = dir.join("library.json");
        let mut index = LibraryIndex::default();

        index.upsert(LibraryEntry {
            id: "rain-city".to_string(),
            title: "Rainy City".to_string(),
            author: "vela".to_string(),
            kind: PackageKind::Video,
            source_path: dir.join("rain.mp4"),
            package_dir: None,
            preview_path: None,
            tags: vec!["night".to_string(), "rain".to_string()],
            favorite: true,
            volume: 1.8, // clamped to 1.0
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: crate::config::FitMode::Fill,
            default_fps: 60,
            width: None,
            height: None,
            file_size_bytes: None,
            catalog_id: None,
            missing: false,
        });
        index.upsert(LibraryEntry {
            id: "forest".to_string(),
            title: "Quiet Forest".to_string(),
            author: "vela".to_string(),
            kind: PackageKind::Image,
            source_path: dir.join("forest.png"),
            package_dir: None,
            preview_path: None,
            tags: vec!["day".to_string()],
            favorite: false,
            volume: 0.0,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.35,
            fit_mode: FitMode::Fit,
            default_fps: 30,
            width: None,
            height: None,
            file_size_bytes: None,
            catalog_id: None,
            missing: false,
        });

        assert_eq!(index.get("rain-city").unwrap().volume, 1.0);
        assert_eq!(index.filter_entries("rain", None, false).len(), 1);
        assert_eq!(index.filter_entries("", Some("DAY"), false).len(), 1);
        assert_eq!(index.filter_entries("", None, true).len(), 1);

        index.save(&index_path).unwrap();
        let loaded = LibraryIndex::load(&index_path).unwrap();
        assert_eq!(loaded, index);

        let mut loaded = loaded;
        assert!(loaded.remove("forest"));
        assert!(!loaded.remove("nope"));
        assert_eq!(loaded.entries.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_exports_and_detects_missing_files() {
        let root = temp_dir("pkg_io");
        let src_pkg = root.join("src.vela");
        let export_pkg = root.join("exported.vela");
        fs::create_dir_all(&src_pkg).unwrap();
        fs::write(src_pkg.join("bg.png"), b"png-bytes").unwrap();
        fs::write(src_pkg.join("preview.png"), b"prev-bytes").unwrap();
        fs::write(
            src_pkg.join(MANIFEST_FILE_NAME),
            r#"
id = "sample"
title = "Sample"
kind = "image"
entry = "bg.png"
preview = "preview.png"
"#,
        )
        .unwrap();

        let mut index = LibraryIndex::default();
        let entry = index.import_package_dir(&src_pkg).unwrap();
        assert_eq!(index.refresh_missing_flags(), 0);

        export_package_dir(&entry, &export_pkg).unwrap();
        assert!(validate_package_dir(&export_pkg).is_ok());

        fs::remove_file(src_pkg.join("bg.png")).unwrap();
        assert_eq!(index.refresh_missing_flags(), 1);
        assert!(index.get("sample").unwrap().missing);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn imports_loose_media_files_and_relinks_missing_entry() {
        let root = temp_dir("loose");
        let vid = root.join("Rain Night.mp4");
        let replacement = root.join("Rain Fixed.mp4");
        fs::write(&vid, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        fs::write(
            &replacement,
            b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x01isom",
        )
        .unwrap();

        let mut index = LibraryIndex::default();
        let first = index.import_media_file(&vid, None).unwrap();
        assert_eq!(first.kind, PackageKind::Video);
        assert_eq!(first.id, "rain-night");

        let second = index.import_media_file(&vid, None).unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(index.entries.len(), 1);

        fs::remove_file(&vid).unwrap();
        assert_eq!(index.refresh_missing_flags(), 1);

        index.relink_entry(&first.id, &replacement).unwrap();
        assert!(!index.get(&first.id).unwrap().missing);

        let bad = root.join("notes.txt");
        fs::write(&bad, b"txt").unwrap();
        assert!(index.import_media_file(&bad, None).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn old_library_json_without_sharpness_defaults_to_zero() {
        let old_json = r#"{
            "entries": [{
                "id": "legacy",
                "title": "Legacy Clip",
                "kind": "video",
                "source_path": "clip.mp4"
            }]
        }"#;
        let mut parsed: LibraryIndex = serde_json::from_str(old_json).unwrap();
        assert_eq!(parsed.entries[0].sharpness, 0.0);

        parsed.entries[0].sharpness = 0.65;
        let encoded = serde_json::to_string(&parsed).unwrap();
        let reloaded: LibraryIndex = serde_json::from_str(&encoded).unwrap();
        assert!((reloaded.entries[0].sharpness - 0.65).abs() < 1e-4);
    }

    #[test]
    fn long_media_filename_slug_stays_within_64_char_package_id_limit() {
        let long_stem = "YTSave.to_YouTube_Media_Im6RusHotNY_Minecraft-Autumn-Mountains-Cozy-4K-Live-Wallpaper-001-2160p";
        let first = generate_unique_slug(long_stem, &[]);
        assert!(first.len() <= 64, "len={}", first.len());
        assert!(crate::package::validate_package_id(&first).is_ok());

        let second = generate_unique_slug(long_stem, &[first.as_str()]);
        assert!(second.len() <= 64, "len={}", second.len());
        assert_ne!(first, second);
        assert!(crate::package::validate_package_id(&second).is_ok());
    }

    #[test]
    fn formats_entry_meta_line_and_hides_missing_or_zero_fields() {
        let mut entry = LibraryEntry {
            id: "binh-minh-2026".to_string(),
            title: "Bình minh [2026]".to_string(),
            author: String::new(),
            kind: PackageKind::Video,
            source_path: PathBuf::from("Hình nền [2026]/bình minh.mp4"),
            package_dir: None,
            preview_path: None,
            tags: Vec::new(),
            favorite: false,
            volume: 0.0,
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: crate::config::FitMode::Fill,
            default_fps: 60,
            width: Some(3840),
            height: Some(2160),
            file_size_bytes: Some(66_794_291),
            catalog_id: None,
            missing: false,
        };
        assert_eq!(
            format_entry_meta_line(&entry, "Video"),
            "Video · 3840x2160 · 60fps · 63.7 MB"
        );
        entry.width = Some(0);
        entry.height = Some(0);
        entry.file_size_bytes = Some(0);
        assert_eq!(format_entry_meta_line(&entry, "Video"), "Video · 60fps");

        entry.kind = PackageKind::Image;
        entry.width = Some(1920);
        entry.height = Some(1080);
        entry.file_size_bytes = Some(430_080);
        assert_eq!(
            format_entry_meta_line(&entry, "Ảnh"),
            "Ảnh · 1920x1080 · 420 KB"
        );

        let legacy_json = r#"{
            "entries": [{
                "id": "old",
                "title": "Old Clip",
                "kind": "video",
                "source_path": "old.mp4"
            }]
        }"#;
        let parsed: LibraryIndex = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.entries[0].width, None);
        assert_eq!(parsed.entries[0].height, None);
        assert_eq!(parsed.entries[0].file_size_bytes, None);
        assert_eq!(
            format_entry_meta_line(&parsed.entries[0], "Video"),
            "Video · 60fps"
        );
    }

    #[test]
    fn v11_r5_save_sanitizes_nan_inf_and_handles_percent_vn_parent_dir() {
        let root = std::env::temp_dir().join(format!("vela_r5_lib_{}", std::process::id()));
        let vn_dir = root.join("Hình nền %100% [2026] & 'test'");
        fs::create_dir_all(&vn_dir).unwrap();
        let src = vn_dir.join("bình minh %04d & 100% 'clip'.mp4");
        fs::write(&src, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();

        let mut lib = LibraryIndex::default();
        let mut entry = lib.import_media_file(&src, None).unwrap();
        // Mutate directly with non-finite floats to simulate bad caller state.
        entry.volume = f32::NAN;
        entry.speed = f32::INFINITY;
        entry.brightness = f32::NEG_INFINITY;
        entry.contrast = f32::NAN;
        entry.saturation = 999.0;
        entry.sharpness = -5.0;
        lib.entries[0] = entry;

        let idx_path = vn_dir.join("library.json");
        lib.save(&idx_path).unwrap();
        let raw = fs::read_to_string(&idx_path).unwrap();
        for field in [
            "volume",
            "speed",
            "brightness",
            "contrast",
            "saturation",
            "sharpness",
        ] {
            assert!(
                !raw.contains(&format!("\"{field}\": null")),
                "unexpected null for {field} in {raw}"
            );
        }
        let reloaded = LibraryIndex::load(&idx_path).unwrap();
        assert_eq!(reloaded.entries[0].volume, 0.0);
        assert_eq!(reloaded.entries[0].speed, 1.0);
        assert_eq!(reloaded.entries[0].brightness, 0.0);
        assert_eq!(reloaded.entries[0].contrast, 1.0);
        assert_eq!(reloaded.entries[0].saturation, 2.0);
        assert_eq!(reloaded.entries[0].sharpness, 0.0);

        // Verify Config::normalize & PlaybackParams::sanitized under NaN/Inf/extremes.
        let mut cfg = crate::config::Config::default();
        cfg.audio.master_volume = f32::NAN;
        cfg.performance.max_fps = 999;
        cfg.performance.occlusion_fps = 0;
        cfg.taskbar.opacity = 250;
        cfg.normalize();
        assert_eq!(cfg.audio.master_volume, 0.5);
        assert_eq!(cfg.performance.max_fps, 300);
        assert_eq!(cfg.performance.occlusion_fps, 1);
        assert_eq!(cfg.taskbar.opacity, 100);

        let pp = crate::ipc::PlaybackParams {
            speed: f32::NAN,
            brightness: f32::INFINITY,
            contrast: f32::NEG_INFINITY,
            saturation: 999.0,
            sharpness: -1.0,
            fit_mode: crate::config::FitMode::Fill,
        }
        .sanitized();
        assert_eq!(pp.speed, 1.0);
        assert_eq!(pp.brightness, 0.0);
        assert_eq!(pp.contrast, 1.0);
        assert_eq!(pp.saturation, 2.0);
        assert_eq!(pp.sharpness, 0.0);

        // Fuzz empty, corrupt UTF-8, truncated files for config/library/playlists.
        let bad_cfg = root.join("bad_config.toml");
        fs::write(&bad_cfg, [0xFFu8, 0xFE, 0x00, 0x80]).unwrap();
        assert!(crate::config::load_config(&bad_cfg).is_err());
        let bad_lib = root.join("bad_lib.json");
        fs::write(&bad_lib, b"").unwrap();
        assert!(LibraryIndex::load(&bad_lib).is_err());
        fs::write(&bad_lib, b"{\"entries\":[").unwrap();
        assert!(LibraryIndex::load(&bad_lib).is_err());
        let bad_pl = root.join("bad_pl.json");
        fs::write(&bad_pl, b"not json").unwrap();
        assert!(crate::playlist::PlaylistStore::load(&bad_pl).is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
