//! Public Win32 queries for Anti-Cheat-safe Resource Guard observations.
//!
//! Only calls documented Windows APIs (`GlobalMemoryStatusEx`, `SHQueryUserNotificationState`,
//! `GetForegroundWindow`, `QueryFullProcessImageNameW`). Never hooks or injects into processes.

#[cfg(windows)]
mod imp {
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
        IsZoomed,
    };

    struct OwnedProcessHandle(HANDLE);

    impl Drop for OwnedProcessHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases process handle returned by `OpenProcess`.
                #[allow(unsafe_code)]
                let _ = unsafe { CloseHandle(self.0) };
                self.0 = null_mut();
            }
        }
    }

    /// Queries total physical system memory in MiB.
    pub fn query_system_memory_mb() -> Option<u64> {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            dwMemoryLoad: 0,
            ullTotalPhys: 0,
            ullAvailPhys: 0,
            ullTotalPageFile: 0,
            ullAvailPageFile: 0,
            ullTotalVirtual: 0,
            ullAvailVirtual: 0,
            ullAvailExtendedVirtual: 0,
        };
        // SAFETY: `status.dwLength` is initialized to the exact size of `MEMORYSTATUSEX`.
        #[allow(unsafe_code)]
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok == 0 {
            return None;
        }
        Some(status.ullTotalPhys / (1024 * 1024))
    }

    /// Returns true if Windows reports a fullscreen or D3D fullscreen application active.
    pub fn is_fullscreen_active() -> bool {
        let mut state = 0i32;
        // SAFETY: Passes valid mutable pointer to stack enum value.
        #[allow(unsafe_code)]
        let hr = unsafe { SHQueryUserNotificationState(&mut state) };
        if hr != 0 {
            return false;
        }
        state == QUNS_BUSY || state == QUNS_RUNNING_D3D_FULL_SCREEN
    }

    /// Returns the executable path of the current foreground window process if accessible.
    pub fn get_foreground_process_name() -> Option<String> {
        // SAFETY: Reads current foreground HWND via public Win32 API.
        #[allow(unsafe_code)]
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }

        let mut pid: u32 = 0;
        // SAFETY: `hwnd` is non-null; writes PID into stack `pid`.
        #[allow(unsafe_code)]
        let _ = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return None;
        }

        // SAFETY: Requests limited query permission only; handle closed by `OwnedProcessHandle`.
        #[allow(unsafe_code)]
        let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw_handle.is_null() {
            return None;
        }
        let handle = OwnedProcessHandle(raw_handle);

        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `handle.0` is live; `buf` is writable UTF-16 memory of length `len`.
        #[allow(unsafe_code)]
        let ok = unsafe { QueryFullProcessImageNameW(handle.0, 0, buf.as_mut_ptr(), &mut len) };
        if ok == 0 || len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn is_window_cloaked(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
        let mut cloaked: u32 = 0;
        // SAFETY: Queries standard `DWMWA_CLOAKED` attribute into a 4-byte stack `u32`.
        #[allow(unsafe_code)]
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        hr == 0 && cloaked != 0
    }

    /// Returns true if a non-shell foreground window is maximized or covers the monitor work area.
    pub fn is_desktop_occluded() -> bool {
        // SAFETY: Reads current foreground HWND via public Win32 API.
        #[allow(unsafe_code)]
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return false;
        }
        // SAFETY: Queries minimized state of the foreground window.
        #[allow(unsafe_code)]
        if unsafe { IsIconic(hwnd) } != 0 || is_window_cloaked(hwnd) {
            return false;
        }
        let mut class_buf = [0u16; 64];
        // SAFETY: `class_buf` is valid writable UTF-16 memory.
        #[allow(unsafe_code)]
        let clen = unsafe { GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32) };
        if clen > 0 {
            let cls = String::from_utf16_lossy(&class_buf[..clen as usize]);
            if crate::platform::desktop::is_shell_overlay_class(cls.as_str()) {
                return false;
            }
        }
        // SAFETY: Queries maximized state of the foreground window.
        #[allow(unsafe_code)]
        if unsafe { IsZoomed(hwnd) } != 0 {
            return true;
        }
        let mut win_rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `win_rect` is a valid stack `RECT`.
        #[allow(unsafe_code)]
        if unsafe { GetWindowRect(hwnd, &mut win_rect) } == 0 {
            return false;
        }
        // SAFETY: Returns the monitor nearest to `hwnd`.
        #[allow(unsafe_code)]
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if monitor.is_null() {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dwFlags: 0,
        };
        // SAFETY: `info.cbSize` is initialized to the exact size of `MONITORINFO`.
        #[allow(unsafe_code)]
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return false;
        }
        let work = info.rcWork;
        let overlap_w = (win_rect
            .right
            .min(work.right)
            .saturating_sub(win_rect.left.max(work.left)))
        .max(0) as i64;
        let overlap_h = (win_rect
            .bottom
            .min(work.bottom)
            .saturating_sub(win_rect.top.max(work.top)))
        .max(0) as i64;
        let work_area = (work.right.saturating_sub(work.left).max(1) as i64)
            * (work.bottom.saturating_sub(work.top).max(1) as i64);
        overlap_w * overlap_h >= (work_area * 95) / 100
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use imp::{
    get_foreground_process_name, is_desktop_occluded, is_fullscreen_active, query_system_memory_mb,
};

#[cfg(not(windows))]
pub fn is_desktop_occluded() -> bool {
    false
}

#[cfg(not(windows))]
pub fn query_system_memory_mb() -> Option<u64> {
    None
}

#[cfg(not(windows))]
pub fn is_fullscreen_active() -> bool {
    false
}

#[cfg(not(windows))]
pub fn get_foreground_process_name() -> Option<String> {
    None
}
