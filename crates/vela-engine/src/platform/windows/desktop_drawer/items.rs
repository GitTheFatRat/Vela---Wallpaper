//! Desktop item scanning, deduplication, Vietnamese Unicode filtering, and bounded icon cache.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const RECYCLE_BIN_SHELL_TARGET: &str = "shell:RecycleBinFolder";
pub const MAX_ICON_CACHE_ENTRIES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerItemKind {
    RecycleBin,
    Folder,
    Shortcut,
    File,
}

impl DrawerItemKind {
    fn sort_rank(self) -> u8 {
        match self {
            Self::RecycleBin => 0,
            Self::Folder => 1,
            Self::Shortcut | Self::File => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDesktopEntry {
    pub file_name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub mtime_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawerItem {
    pub label: String,
    pub launch_target: String,
    pub target_path: Option<PathBuf>,
    pub kind: DrawerItemKind,
    pub mtime_secs: u64,
}

#[derive(Debug, Clone)]
pub struct CachedIcon {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Bounded in-memory BGRA icon cache keyed by `(launch_target, mtime_secs)`.
#[derive(Debug, Default)]
pub struct IconCache {
    map: HashMap<(String, u64), CachedIcon>,
    order: Vec<(String, u64)>,
}

impl IconCache {
    pub fn get(&self, key: &str, mtime_secs: u64) -> Option<&CachedIcon> {
        self.map.get(&(key.to_string(), mtime_secs))
    }

    pub fn insert(&mut self, key: String, mtime_secs: u64, icon: CachedIcon) {
        let k = (key, mtime_secs);
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.map.entry(k.clone()) {
            e.insert(icon);
            return;
        }
        if self.order.len() >= MAX_ICON_CACHE_ENTRIES {
            let oldest = self.order.remove(0);
            self.map.remove(&oldest);
        }
        self.order.push(k.clone());
        self.map.insert(k, icon);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// Strips `.lnk` / `.url` suffixes (case-insensitive) for files while preserving folder names.
pub fn display_label_from_filename(file_name: &str, is_dir: bool) -> String {
    if is_dir {
        return file_name.to_string();
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        let keep = file_name.len().saturating_sub(4);
        if file_name.is_char_boundary(keep) && keep > 0 {
            return file_name[..keep].to_string();
        }
    }
    file_name.to_string()
}

fn classify_entry(entry: &RawDesktopEntry) -> DrawerItemKind {
    if entry.is_dir {
        return DrawerItemKind::Folder;
    }
    let lower = entry.file_name.to_ascii_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        DrawerItemKind::Shortcut
    } else {
        DrawerItemKind::File
    }
}

/// Builds deduplicated, sorted Desktop Drawer items (User entries win over Public entries).
pub fn build_drawer_items(
    user_entries: &[RawDesktopEntry],
    public_entries: &[RawDesktopEntry],
    include_recycle_bin: bool,
    recycle_bin_label: &str,
) -> Vec<DrawerItem> {
    let mut items = Vec::new();
    let mut seen_labels = HashSet::new();
    if include_recycle_bin {
        items.push(DrawerItem {
            label: recycle_bin_label.to_string(),
            launch_target: RECYCLE_BIN_SHELL_TARGET.to_string(),
            target_path: None,
            kind: DrawerItemKind::RecycleBin,
            mtime_secs: 0,
        });
    }
    for source in [user_entries, public_entries] {
        for entry in source {
            if entry.file_name.eq_ignore_ascii_case("desktop.ini") || entry.file_name.is_empty() {
                continue;
            }
            let label = display_label_from_filename(&entry.file_name, entry.is_dir);
            let dedup_key = label.to_lowercase();
            if !seen_labels.insert(dedup_key) {
                continue;
            }
            items.push(DrawerItem {
                label,
                launch_target: entry.path.to_string_lossy().into_owned(),
                target_path: Some(entry.path.clone()),
                kind: classify_entry(entry),
                mtime_secs: entry.mtime_secs,
            });
        }
    }
    items.sort_by(|a, b| match a.kind.sort_rank().cmp(&b.kind.sort_rank()) {
        Ordering::Equal => a.label.to_lowercase().cmp(&b.label.to_lowercase()),
        ord => ord,
    });
    items
}

/// Filters drawer items using Unicode case-insensitive substring matching (supports Vietnamese).
pub fn filter_drawer_items(items: &[DrawerItem], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return (0..items.len()).collect();
    }
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.label.to_lowercase().contains(&needle))
        .map(|(idx, _)| idx)
        .collect()
}

#[cfg(windows)]
pub mod win32 {
    use std::ffi::c_void;
    use std::fs;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::time::UNIX_EPOCH;

    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    };
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_PublicDesktop, SHGetFileInfoW, SHGetKnownFolderPath,
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    use super::{
        build_drawer_items, CachedIcon, DrawerItem, RawDesktopEntry, RECYCLE_BIN_SHELL_TARGET,
    };

    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

    /// RAII guard for COM-allocated memory returned by `SHGetKnownFolderPath`.
    pub struct OwnedCoTaskMem(pub *mut u16);

    impl Drop for OwnedCoTaskMem {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Frees pointer allocated by `SHGetKnownFolderPath` via `CoTaskMemFree`.
                #[allow(unsafe_code)]
                unsafe {
                    CoTaskMemFree(self.0.cast::<c_void>());
                }
                self.0 = null_mut();
            }
        }
    }

    pub struct OwnedIcon(pub HICON);

    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Destroys `HICON` returned by `SHGetFileInfoW`.
                #[allow(unsafe_code)]
                let _ = unsafe { DestroyIcon(self.0) };
                self.0 = null_mut();
            }
        }
    }

    pub struct OwnedBitmap(pub HBITMAP);

    impl Drop for OwnedBitmap {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Deletes GDI bitmap returned by `GetIconInfo` or `CreateCompatibleBitmap`.
                #[allow(unsafe_code)]
                let _ = unsafe { DeleteObject(self.0.cast::<c_void>()) };
                self.0 = null_mut();
            }
        }
    }

    pub struct OwnedMemDc(pub HDC);

    impl Drop for OwnedMemDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Deletes memory DC created with `CreateCompatibleDC`.
                #[allow(unsafe_code)]
                let _ = unsafe { DeleteDC(self.0) };
                self.0 = null_mut();
            }
        }
    }

    pub struct OwnedScreenDc {
        pub hwnd: HWND,
        pub hdc: HDC,
    }

    impl Drop for OwnedScreenDc {
        fn drop(&mut self) {
            if !self.hdc.is_null() {
                // SAFETY: Releases DC acquired from `GetDC(self.hwnd)`.
                #[allow(unsafe_code)]
                let _ = unsafe { ReleaseDC(self.hwnd, self.hdc) };
                self.hdc = null_mut();
            }
        }
    }

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn known_folder_path(folder_id: *const GUID) -> Option<PathBuf> {
        let mut raw_ptr: *mut u16 = null_mut();
        // SAFETY: `folder_id` points to a static `FOLDERID_*` GUID; `raw_ptr` is freed by `OwnedCoTaskMem`.
        #[allow(unsafe_code)]
        let hr = unsafe { SHGetKnownFolderPath(folder_id, 0, null_mut(), &mut raw_ptr) };
        if hr != 0 || raw_ptr.is_null() {
            return None;
        }
        let guard = OwnedCoTaskMem(raw_ptr);
        let mut len = 0usize;
        // SAFETY: `SHGetKnownFolderPath` returns a null-terminated UTF-16 path string.
        #[allow(unsafe_code)]
        unsafe {
            while len < 32768 && *guard.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(guard.0, len);
            Some(PathBuf::from(String::from_utf16_lossy(slice)))
        }
    }

    fn scan_dir(dir: &PathBuf) -> Vec<RawDesktopEntry> {
        let Ok(read_dir) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in read_dir.flatten() {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            let mtime_secs = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.push(RawDesktopEntry {
                file_name,
                path,
                is_dir,
                mtime_secs,
            });
        }
        out
    }

    pub fn scan_desktop_items(include_recycle_bin: bool, recycle_label: &str) -> Vec<DrawerItem> {
        let user_entries = known_folder_path(&FOLDERID_Desktop)
            .map(|p| scan_dir(&p))
            .unwrap_or_default();
        let public_entries = known_folder_path(&FOLDERID_PublicDesktop)
            .map(|p| scan_dir(&p))
            .unwrap_or_default();
        build_drawer_items(
            &user_entries,
            &public_entries,
            include_recycle_bin,
            recycle_label,
        )
    }

    /// Extracts a 32-bit BGRA icon buffer via `SHGetFileInfoW`, freeing `HICON` and GDI objects via RAII.
    pub fn extract_item_icon_bgra(target: &str, is_dir: bool) -> Option<CachedIcon> {
        let wide = utf16_null(target);
        // SAFETY: Zero-initialized `SHFILEINFOW` is valid for `SHGetFileInfoW`.
        #[allow(unsafe_code)]
        let mut sfi: SHFILEINFOW = unsafe { std::mem::zeroed() };
        let is_shell = target == RECYCLE_BIN_SHELL_TARGET;
        let attrs = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        let flags = if is_shell {
            SHGFI_ICON | SHGFI_LARGEICON
        } else {
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES
        };
        // SAFETY: `wide` is null-terminated; `sfi` size matches `SHFILEINFOW`.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                if is_shell { 0 } else { attrs },
                &mut sfi,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                flags,
            )
        };
        if ok == 0 || sfi.hIcon.is_null() {
            // Re-try without USEFILEATTRIBUTES for real `.lnk` icons.
            if !is_shell {
                return extract_real_path_icon_bgra(&wide);
            }
            return None;
        }
        if !is_shell {
            // Prefer real file icon over generic extension icon.
            let _fallback = OwnedIcon(sfi.hIcon);
            if let Some(real) = extract_real_path_icon_bgra(&wide) {
                return Some(real);
            }
            return icon_to_bgra(_fallback.0);
        }
        let icon = OwnedIcon(sfi.hIcon);
        icon_to_bgra(icon.0)
    }

    fn extract_real_path_icon_bgra(wide: &[u16]) -> Option<CachedIcon> {
        // SAFETY: Zero-initialized `SHFILEINFOW` is valid.
        #[allow(unsafe_code)]
        let mut sfi: SHFILEINFOW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is null-terminated UTF-16 valid during `SHGetFileInfoW`.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                0,
                &mut sfi,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if ok == 0 || sfi.hIcon.is_null() {
            return None;
        }
        let icon = OwnedIcon(sfi.hIcon);
        icon_to_bgra(icon.0)
    }

    fn make_top_down_bgra_bmi(size: u32) -> BITMAPINFO {
        BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            // SAFETY: Zero-initialized `RGBQUAD` placeholder for 32-bit `BI_RGB` DIB header.
            #[allow(unsafe_code)]
            bmiColors: [unsafe { std::mem::zeroed() }],
        }
    }

    fn ensure_alpha_opaque(bgra: &mut [u8]) {
        // Fill alpha=255 if icon had zero alpha across every pixel (legacy BMP icons).
        if bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
    }

    pub fn icon_to_bgra(hicon: HICON) -> Option<CachedIcon> {
        let mut info = ICONINFO {
            fIcon: 0,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: null_mut(),
            hbmColor: null_mut(),
        };
        // SAFETY: `hicon` is valid; both returned bitmaps are immediately wrapped in `OwnedBitmap`.
        #[allow(unsafe_code)]
        let ok = unsafe { GetIconInfo(hicon, &mut info) };
        if ok == 0 {
            return None;
        }
        let color_bmp = OwnedBitmap(info.hbmColor);
        let _mask_bmp = OwnedBitmap(info.hbmMask);
        if color_bmp.0.is_null() {
            return None;
        }
        let size = 32u32;
        let screen = OwnedScreenDc {
            hwnd: null_mut(),
            // SAFETY: Acquires screen DC released by `OwnedScreenDc`.
            #[allow(unsafe_code)]
            hdc: unsafe { GetDC(null_mut()) },
        };
        if screen.hdc.is_null() {
            return None;
        }
        // SAFETY: Creates compatible memory DC freed by `OwnedMemDc`.
        #[allow(unsafe_code)]
        let mem = OwnedMemDc(unsafe { CreateCompatibleDC(screen.hdc) });
        if mem.0.is_null() {
            return None;
        }
        let mut bmi = make_top_down_bgra_bmi(size);
        let mut bgra = vec![0u8; (size * size * 4) as usize];
        // SAFETY: `bgra` buffer size exactly matches `size * size * 4` bytes for 32-bit `BI_RGB`.
        #[allow(unsafe_code)]
        let lines = unsafe {
            GetDIBits(
                mem.0,
                color_bmp.0,
                0,
                size,
                bgra.as_mut_ptr().cast::<c_void>(),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 {
            return None;
        }
        ensure_alpha_opaque(&mut bgra);
        let _ = null::<u8>();
        Some(CachedIcon {
            width: size,
            height: size,
            bgra,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &str, dir: &str, is_dir: bool) -> RawDesktopEntry {
        RawDesktopEntry {
            file_name: name.to_string(),
            path: PathBuf::from(format!("{dir}\\{name}")),
            is_dir,
            mtime_secs: 100,
        }
    }

    #[test]
    fn filters_desktop_ini_strips_lnk_url_dedups_and_sorts() {
        let user = vec![
            raw("desktop.ini", "C:\\U", false),
            raw("Zed.lnk", "C:\\U", false),
            raw("Projects", "C:\\U", true),
            raw("Docs.url", "C:\\U", false),
        ];
        let public = vec![
            raw("DESKTOP.INI", "C:\\P", false),
            raw("zed.lnk", "C:\\P", false),
            raw("Alpha.lnk", "C:\\P", false),
        ];
        let items = build_drawer_items(&user, &public, true, "Thùng rác");
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["Thùng rác", "Projects", "Alpha", "Docs", "Zed"]
        );
        // Dedup prefers User entry over Public entry.
        let zed = items.iter().find(|i| i.label == "Zed").unwrap();
        assert!(zed.launch_target.starts_with("C:\\U\\"));
        assert_eq!(display_label_from_filename("Game.LNK", false), "Game");
        assert_eq!(
            display_label_from_filename("My.url.dir", true),
            "My.url.dir"
        );
    }

    #[test]
    fn filters_vietnamese_unicode_case_insensitively() {
        let items = build_drawer_items(
            &[
                raw("Thư mục ảnh", "C:\\U", true),
                raw("Cài đặt Vela.lnk", "C:\\U", false),
                raw("Notes.txt", "C:\\U", false),
            ],
            &[],
            true,
            "Thùng rác",
        );
        let m1 = filter_drawer_items(&items, "THƯ MỤC");
        assert_eq!(m1.len(), 1);
        assert_eq!(items[m1[0]].label, "Thư mục ảnh");
        let m2 = filter_drawer_items(&items, "rác");
        assert_eq!(m2.len(), 1);
        assert_eq!(items[m2[0]].kind, DrawerItemKind::RecycleBin);
        assert_eq!(filter_drawer_items(&items, "").len(), 4);
    }

    #[test]
    fn icon_cache_enforces_entry_cap() {
        let mut cache = IconCache::default();
        for i in 0..(MAX_ICON_CACHE_ENTRIES + 5) {
            cache.insert(
                format!("item_{i}"),
                1,
                CachedIcon {
                    width: 1,
                    height: 1,
                    bgra: vec![0, 0, 0, 255],
                },
            );
        }
        assert_eq!(cache.len(), MAX_ICON_CACHE_ENTRIES);
        assert!(cache.get("item_0", 1).is_none());
        assert!(cache
            .get(&format!("item_{}", MAX_ICON_CACHE_ENTRIES + 4), 1)
            .is_some());
    }
}
