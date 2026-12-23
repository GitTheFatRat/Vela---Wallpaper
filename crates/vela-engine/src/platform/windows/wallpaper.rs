//! Windows static wallpaper backup/restore and frame export helpers.
//!
//! Uses `SystemParametersInfoW` (`SPI_GETDESKWALLPAPER` / `SPI_SETDESKWALLPAPER`).
//! Never invoked during automated tests (tests use a mock `SystemWallpaperBackend`).

use std::fs;
use std::path::Path;

use image::{ImageFormat, RgbaImage};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WallpaperError {
    #[error("Win32 API '{api}' failed with error code {code} (0x{code:08X})")]
    Win32 { api: &'static str, code: u32 },

    #[error("I/O error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to encode wallpaper frame PNG: {0}")]
    ImageEncode(String),

    #[cfg(not(windows))]
    #[error("system wallpaper API is not supported on this platform")]
    UnsupportedPlatform,
}

pub trait SystemWallpaperBackend {
    fn get_current_wallpaper(&self) -> Result<String, WallpaperError>;
    fn set_wallpaper(&mut self, path: &str) -> Result<(), WallpaperError>;
}

/// Saves an RGBA frame as a PNG file (used to sync 1 live frame as the Windows static wallpaper).
pub fn save_rgba_frame_png(
    path: &Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), WallpaperError> {
    let img = RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| WallpaperError::ImageEncode("invalid RGBA buffer length".to_string()))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| WallpaperError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
    }
    img.save_with_format(path, ImageFormat::Png)
        .map_err(|err| WallpaperError::ImageEncode(err.to_string()))
}

/// Saves the current Windows static wallpaper path once (no-op if `backup_file` already exists).
pub fn backup_original_wallpaper_once(
    backend: &dyn SystemWallpaperBackend,
    backup_file: &Path,
) -> Result<(), WallpaperError> {
    if backup_file.exists() {
        return Ok(());
    }
    let original = backend.get_current_wallpaper()?;
    if let Some(parent) = backup_file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| WallpaperError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
    }
    fs::write(backup_file, original).map_err(|source| WallpaperError::Io {
        path: backup_file.display().to_string(),
        source,
    })
}

/// Backs up the current Windows wallpaper path once before applying a synced frame.
pub fn backup_and_apply_wallpaper(
    backend: &mut dyn SystemWallpaperBackend,
    backup_file: &Path,
    new_wallpaper_path: &Path,
) -> Result<(), WallpaperError> {
    if !backup_file.exists() {
        let original = backend.get_current_wallpaper()?;
        if let Some(parent) = backup_file.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| WallpaperError::Io {
                    path: parent.display().to_string(),
                    source,
                })?;
            }
        }
        fs::write(backup_file, original).map_err(|source| WallpaperError::Io {
            path: backup_file.display().to_string(),
            source,
        })?;
    }
    backend.set_wallpaper(&new_wallpaper_path.to_string_lossy())
}

/// Restores the original Windows wallpaper path saved by `backup_and_apply_wallpaper`.
pub fn restore_original_wallpaper(
    backend: &mut dyn SystemWallpaperBackend,
    backup_file: &Path,
) -> Result<(), WallpaperError> {
    let original = fs::read_to_string(backup_file).map_err(|source| WallpaperError::Io {
        path: backup_file.display().to_string(),
        source,
    })?;
    backend.set_wallpaper(original.trim())
}

#[derive(Debug, Default)]
pub struct Win32WallpaperBackend;

#[cfg(windows)]
impl SystemWallpaperBackend for Win32WallpaperBackend {
    fn get_current_wallpaper(&self) -> Result<String, WallpaperError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETDESKWALLPAPER,
        };

        let mut buf = [0u16; 1024];
        // SAFETY: `buf` is writable UTF-16 memory of length `buf.len()`.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETDESKWALLPAPER,
                buf.len() as u32,
                buf.as_mut_ptr().cast(),
                0,
            )
        };
        if ok == 0 {
            // SAFETY: Reads error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(WallpaperError::Win32 {
                api: "SystemParametersInfoW(SPI_GETDESKWALLPAPER)",
                code,
            });
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..end]))
    }

    fn set_wallpaper(&mut self, path: &str) -> Result<(), WallpaperError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER,
        };

        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated UTF-16 and stays alive for this synchronous call.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                wide.as_ptr().cast_mut().cast(),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            )
        };
        if ok == 0 {
            // SAFETY: Reads error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(WallpaperError::Win32 {
                api: "SystemParametersInfoW(SPI_SETDESKWALLPAPER)",
                code,
            });
        }
        Ok(())
    }
}

#[cfg(not(windows))]
impl SystemWallpaperBackend for Win32WallpaperBackend {
    fn get_current_wallpaper(&self) -> Result<String, WallpaperError> {
        Err(WallpaperError::UnsupportedPlatform)
    }

    fn set_wallpaper(&mut self, _path: &str) -> Result<(), WallpaperError> {
        Err(WallpaperError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct MockWallpaper {
        current: String,
    }

    impl SystemWallpaperBackend for MockWallpaper {
        fn get_current_wallpaper(&self) -> Result<String, WallpaperError> {
            Ok(self.current.clone())
        }

        fn set_wallpaper(&mut self, path: &str) -> Result<(), WallpaperError> {
            self.current = path.to_string();
            Ok(())
        }
    }

    #[test]
    fn backs_up_applies_and_restores_wallpaper_with_mock() {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("vela_wp_test_{}_{seq}", std::process::id()));
        let backup = dir.join("orig.txt");
        let synced = dir.join("frame.png");

        let mut mock = MockWallpaper {
            current: r"C:\Windows\Web\Wallpaper\original.jpg".to_string(),
        };
        save_rgba_frame_png(&synced, 2, 2, &[10, 20, 30, 255].repeat(4)).unwrap();
        assert!(synced.is_file());

        backup_and_apply_wallpaper(&mut mock, &backup, &synced).unwrap();
        assert_eq!(mock.current, synced.to_string_lossy());

        restore_original_wallpaper(&mut mock, &backup).unwrap();
        assert_eq!(mock.current, r"C:\Windows\Web\Wallpaper\original.jpg");

        let _ = fs::remove_dir_all(&dir);
    }
}
