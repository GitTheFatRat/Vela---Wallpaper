//! Thin compile-safe Win32 wrappers for System Tray, global hotkeys, and Run autostart.
//!
//! Never invoked during automated tests or while the user is gaming.

use std::path::Path;

use crate::shell::{
    build_startup_command, HotkeyBinding, StartupManager, STARTUP_RUN_KEY, STARTUP_VALUE_NAME,
};

#[derive(Debug, Default)]
pub struct Win32StartupManager;

#[cfg(windows)]
mod imp {
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{GetLastError, HWND};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};

    use super::*;

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn register_hotkey(hwnd: usize, id: i32, binding: HotkeyBinding) -> Result<(), String> {
        let win32_mods = vela_core::hotkeys::win32_register_modifiers(binding.modifiers);
        // SAFETY: Registers a hotkey bound to a caller-owned HWND with `MOD_NOREPEAT`.
        #[allow(unsafe_code)]
        let ok = unsafe { RegisterHotKey(hwnd as HWND, id, win32_mods, binding.virtual_key) };
        if ok == 0 {
            // SAFETY: Reads error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(format!("RegisterHotKey failed: {code} (0x{code:08X})"));
        }
        Ok(())
    }

    pub fn unregister_hotkey(hwnd: usize, id: i32) {
        // SAFETY: Releases a hotkey previously registered for `hwnd` and `id`.
        #[allow(unsafe_code)]
        let _ = unsafe { UnregisterHotKey(hwnd as HWND, id) };
    }

    pub fn remove_tray_icon(hwnd: usize, uid: u32) {
        // SAFETY: Zero-initializing the anonymous union in `NOTIFYICONDATAW` is valid for `NIM_DELETE`.
        #[allow(unsafe_code)]
        let anonymous = unsafe { std::mem::zeroed() };
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd as HWND,
            uID: uid,
            uFlags: 0,
            uCallbackMessage: 0,
            hIcon: null_mut(),
            szTip: [0; 128],
            dwState: 0,
            dwStateMask: 0,
            szInfo: [0; 256],
            Anonymous: anonymous,
            szInfoTitle: [0; 64],
            dwInfoFlags: 0,
            guidItem: windows_sys::core::GUID {
                data1: 0,
                data2: 0,
                data3: 0,
                data4: [0; 8],
            },
            hBalloonIcon: null_mut(),
        };
        // SAFETY: `data.cbSize` matches `NOTIFYICONDATAW` size.
        #[allow(unsafe_code)]
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    pub fn set_autostart(
        exe_path: &Path,
        portable_mode: bool,
        enabled: bool,
    ) -> Result<(), String> {
        let key_path = utf16_null(STARTUP_RUN_KEY);
        let value_name = utf16_null(STARTUP_VALUE_NAME);
        let mut hkey: HKEY = null_mut();

        // SAFETY: Opens `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` for write.
        #[allow(unsafe_code)]
        let open_status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_path.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open_status != 0 {
            return Err(format!("RegOpenKeyExW failed: {open_status}"));
        }

        let res = if enabled {
            let mut raw_cmd = build_startup_command(exe_path, portable_mode);
            if crate::self_hosts_ui() {
                raw_cmd.push_str(" --daemon");
            }
            let cmd = utf16_null(&raw_cmd);
            let byte_len = (cmd.len() * std::mem::size_of::<u16>()) as u32;
            // SAFETY: Writes null-terminated UTF-16 `REG_SZ` string to open registry key.
            #[allow(unsafe_code)]
            let status = unsafe {
                RegSetValueExW(
                    hkey,
                    value_name.as_ptr(),
                    0,
                    REG_SZ,
                    cmd.as_ptr().cast(),
                    byte_len,
                )
            };
            if status == 0 {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed: {status}"))
            }
        } else {
            // SAFETY: Deletes `Vela` value from open registry key.
            #[allow(unsafe_code)]
            let status = unsafe { RegDeleteValueW(hkey, value_name.as_ptr()) };
            // ERROR_FILE_NOT_FOUND (2) is fine when disabling an absent entry.
            if status == 0 || status == 2 {
                Ok(())
            } else {
                Err(format!("RegDeleteValueW failed: {status}"))
            }
        };

        // SAFETY: Closes registry handle opened by `RegOpenKeyExW`.
        #[allow(unsafe_code)]
        let _ = unsafe { RegCloseKey(hkey) };
        res
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use imp::{register_hotkey, remove_tray_icon, unregister_hotkey};

impl StartupManager for Win32StartupManager {
    fn set_enabled(
        &mut self,
        exe_path: &Path,
        portable_mode: bool,
        enabled: bool,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            imp::set_autostart(exe_path, portable_mode, enabled)
        }
        #[cfg(not(windows))]
        {
            let _ = (exe_path, portable_mode, enabled);
            Err("autostart is only supported on Windows".to_string())
        }
    }
}
