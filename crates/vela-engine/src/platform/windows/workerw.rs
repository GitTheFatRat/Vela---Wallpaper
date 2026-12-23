//! Win32 desktop attachment (`WorkerW`) and monitor enumeration backend.
//!
//! All `unsafe` Win32 FFI calls are isolated in this module with explicit `// SAFETY:` notes.

use crate::platform::desktop::{
    select_workerw_from_snapshot, AttachedWindowGuard, ChildWindowEntry, DesktopBackend,
    DesktopError, DesktopTarget, MonitorInfo, Rect, TopLevelSnapshot,
};

/// Reads local `(minute_of_day, weekday_sun0)` from a single clock snapshot.
#[cfg(windows)]
pub fn local_clock_minute_and_weekday() -> (u16, u8) {
    imp::local_clock_minute_and_weekday()
}

#[cfg(not(windows))]
pub fn local_clock_minute_and_weekday() -> (u16, u8) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let minute = ((secs / 60) % 1440) as u16;
    let weekday = (((secs / 86_400) + 4) % 7) as u8;
    (minute, weekday)
}

#[cfg(windows)]
pub fn primary_monitor_refresh_hz() -> u32 {
    imp::primary_monitor_refresh_hz()
}

#[cfg(not(windows))]
pub fn primary_monitor_refresh_hz() -> u32 {
    60
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Win32DesktopBackend;

impl Win32DesktopBackend {
    pub fn new() -> Self {
        Self
    }

    #[cfg(windows)]
    pub fn client_origin_screen(&self, hwnd: usize) -> Result<(i32, i32), DesktopError> {
        imp::get_client_origin_screen(hwnd)
    }

    #[cfg(windows)]
    pub fn prepare_child_window(&self, child_hwnd: usize) -> Result<(), DesktopError> {
        imp::configure_child_window_style(child_hwnd)
    }

    #[cfg(windows)]
    pub fn position_child_window(&self, child_hwnd: usize, rect: Rect) -> Result<(), DesktopError> {
        imp::position_child_window(child_hwnd, rect)
    }

    #[cfg(windows)]
    pub fn is_window_valid(&self, hwnd: usize) -> bool {
        imp::is_window_valid(hwnd)
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, RECT,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW,
        ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFOEXW,
    };
    use windows_sys::Win32::UI::HiDpi::{
        GetDpiForMonitor, SetProcessDpiAwarenessContext,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetParent,
        GetWindowLongPtrW, IsWindow, SendMessageTimeoutW, SetParent, SetWindowLongPtrW,
        SetWindowPos, GWL_EXSTYLE, GWL_STYLE, HWND_BOTTOM, SMTO_NORMAL, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WS_BORDER,
        WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_DLGFRAME, WS_EX_APPWINDOW,
        WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_NOACTIVATE, WS_EX_STATICEDGE,
        WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
        WS_THICKFRAME, WS_VISIBLE,
    };

    use super::*;

    const WM_SPAWN_WORKERW: u32 = 0x052C;
    const MONITORINFOF_PRIMARY: u32 = 1;
    const DEFAULT_DPI: f32 = 96.0;

    fn utf16_null_terminated(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        // SAFETY: `hwnd` comes from Win32 enumeration; `buf` is valid writable UTF-16 memory.
        #[allow(unsafe_code)]
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    fn wide_slice_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn enum_monitor_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: Caller passes a valid mutable pointer to `Vec<MonitorInfo>` via `lparam`
        // for the synchronous duration of `EnumDisplayMonitors`.
        let monitors = unsafe { &mut *(lparam as *mut Vec<MonitorInfo>) };

        let mut info = MONITORINFOEXW {
            monitorInfo: windows_sys::Win32::Graphics::Gdi::MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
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
            },
            szDevice: [0u16; 32],
        };

        // SAFETY: `info.monitorInfo.cbSize` is set to the exact size of `MONITORINFOEXW`.
        let ok = unsafe {
            GetMonitorInfoW(
                hmonitor,
                (&mut info as *mut MONITORINFOEXW)
                    .cast::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>(),
            )
        };
        if ok == 0 {
            return 1;
        }

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        // SAFETY: `hmonitor` is valid for this callback; `dpi_x` and `dpi_y` are stack locals.
        let dpi_hr =
            unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        let dpi_scale = if dpi_hr == 0 && dpi_x > 0 {
            dpi_x as f32 / DEFAULT_DPI
        } else {
            1.0
        };

        let rc = info.monitorInfo.rcMonitor;
        let work = info.monitorInfo.rcWork;
        monitors.push(MonitorInfo {
            device_name: wide_slice_to_string(&info.szDevice),
            x: rc.left,
            y: rc.top,
            width: rc.right.saturating_sub(rc.left),
            height: rc.bottom.saturating_sub(rc.top),
            work_rect: Rect {
                x: work.left,
                y: work.top,
                width: work.right.saturating_sub(work.left),
                height: work.bottom.saturating_sub(work.top),
            },
            is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
            dpi_scale,
        });

        1
    }

    struct DirectChildrenCtx {
        parent: HWND,
        children: Vec<ChildWindowEntry>,
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn enum_direct_children_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: Caller passes a valid mutable `DirectChildrenCtx` pointer via `lparam`.
        let ctx = unsafe { &mut *(lparam as *mut DirectChildrenCtx) };
        // SAFETY: `hwnd` is a valid enumerated child handle.
        let parent = unsafe { GetParent(hwnd) };
        if parent == ctx.parent {
            ctx.children.push(ChildWindowEntry {
                hwnd: hwnd as usize,
                class_name: window_class_name(hwnd),
            });
        }
        1
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn enum_top_level_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: Caller passes a valid mutable `Vec<TopLevelSnapshot>` pointer via `lparam`.
        let list = unsafe { &mut *(lparam as *mut Vec<TopLevelSnapshot>) };
        let class_name = window_class_name(hwnd);
        if class_name != "Progman" && class_name != "WorkerW" {
            return 1;
        }

        let defview_class = utf16_null_terminated("SHELLDLL_DefView");
        // SAFETY: `hwnd` is valid and `defview_class` is null-terminated UTF-16.
        let defview = unsafe { FindWindowExW(hwnd, null_mut(), defview_class.as_ptr(), null()) };
        let defview_hwnd = (!defview.is_null()).then_some(defview as usize);

        let mut direct_children = Vec::new();
        if class_name == "Progman" {
            let mut ctx = DirectChildrenCtx {
                parent: hwnd,
                children: Vec::new(),
            };
            // SAFETY: `hwnd` and `&mut ctx` remain valid during synchronous enumeration.
            unsafe {
                EnumChildWindows(
                    hwnd,
                    Some(enum_direct_children_proc),
                    (&mut ctx as *mut DirectChildrenCtx) as LPARAM,
                );
            }
            direct_children = ctx.children;
        }

        list.push(TopLevelSnapshot {
            hwnd: hwnd as usize,
            class_name,
            defview_hwnd,
            direct_children,
        });
        1
    }

    pub fn local_clock_minute_and_weekday() -> (u16, u8) {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        // SAFETY: `SYSTEMTIME` is a plain Win32 POD struct populated by `GetLocalTime`.
        #[allow(unsafe_code)]
        let st: SYSTEMTIME = unsafe {
            let mut st = std::mem::zeroed();
            GetLocalTime(&mut st);
            st
        };
        let minute = st.wHour.saturating_mul(60).saturating_add(st.wMinute) % 1440;
        let weekday = (st.wDayOfWeek as u8).min(6);
        (minute, weekday)
    }

    pub fn primary_monitor_refresh_hz() -> u32 {
        // SAFETY: `DEVMODEW` is a plain Win32 POD struct; `dmSize` initialized before calling `EnumDisplaySettingsW`.
        #[allow(unsafe_code)]
        unsafe {
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
                && mode.dmDisplayFrequency > 1
            {
                return mode.dmDisplayFrequency;
            }
        }
        60
    }

    pub fn enable_dpi_awareness() -> Result<bool, DesktopError> {
        // SAFETY: Sets process-level DPI awareness mode using the standard Win32 constant.
        #[allow(unsafe_code)]
        let ok =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if ok != 0 {
            return Ok(true);
        }

        // SAFETY: Queries thread-local last Win32 error code immediately after failure.
        #[allow(unsafe_code)]
        let code = unsafe { GetLastError() };
        if code == ERROR_ACCESS_DENIED {
            return Ok(false);
        }

        Err(DesktopError::Win32 {
            api: "SetProcessDpiAwarenessContext",
            code,
        })
    }

    pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>, DesktopError> {
        let mut monitors = Vec::new();
        // SAFETY: `monitors` stays alive on the stack during synchronous `EnumDisplayMonitors`.
        #[allow(unsafe_code)]
        let ok = unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(enum_monitor_proc),
                (&mut monitors as *mut Vec<MonitorInfo>) as LPARAM,
            )
        };
        if ok == 0 {
            // SAFETY: Reads thread-local last error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(DesktopError::Win32 {
                api: "EnumDisplayMonitors",
                code,
            });
        }
        Ok(monitors)
    }

    pub fn resolve_target() -> Result<DesktopTarget, DesktopError> {
        let progman_class = utf16_null_terminated("Progman");
        // SAFETY: `progman_class` is null-terminated UTF-16.
        #[allow(unsafe_code)]
        let progman = unsafe { FindWindowW(progman_class.as_ptr(), null()) };
        if progman.is_null() {
            return Err(DesktopError::ProgmanNotFound);
        }

        // Request Explorer to create/split the WorkerW layer behind desktop icons.
        let mut result: usize = 0;
        // SAFETY: Sends documented-pattern WorkerW spawn message with 1s timeout; `result` is valid.
        #[allow(unsafe_code)]
        let _ = unsafe {
            SendMessageTimeoutW(
                progman,
                WM_SPAWN_WORKERW,
                0x0D,
                0x01,
                SMTO_NORMAL,
                1000,
                &mut result,
            )
        };

        let mut snapshots = Vec::<TopLevelSnapshot>::new();
        // SAFETY: `snapshots` stays valid for the synchronous `EnumWindows` traversal.
        #[allow(unsafe_code)]
        let ok = unsafe {
            EnumWindows(
                Some(enum_top_level_proc),
                (&mut snapshots as *mut Vec<TopLevelSnapshot>) as LPARAM,
            )
        };
        if ok == 0 {
            // SAFETY: Reads thread-local last error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(DesktopError::Win32 {
                api: "EnumWindows",
                code,
            });
        }

        select_workerw_from_snapshot(&snapshots)
    }

    fn reparent_child(child_hwnd: usize, parent_hwnd: usize) -> Result<(), DesktopError> {
        if child_hwnd == 0 {
            return Err(DesktopError::InvalidWindowHandle);
        }
        let child = child_hwnd as *mut c_void;
        let parent = parent_hwnd as *mut c_void;
        // SAFETY: Only called on caller-owned `child_hwnd`; never destroys Explorer windows.
        #[allow(unsafe_code)]
        let _prev = unsafe { SetParent(child, parent) };
        Ok(())
    }

    /// Returns the virtual-screen coordinates of client origin `(0, 0)` for `hwnd`.
    pub fn get_client_origin_screen(hwnd: usize) -> Result<(i32, i32), DesktopError> {
        if hwnd == 0 {
            return Err(DesktopError::InvalidWindowHandle);
        }
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: `origin` is a valid stack `POINT` and `hwnd` is a live resolved window handle.
        #[allow(unsafe_code)]
        let ok = unsafe { ClientToScreen(hwnd as HWND, &mut origin) };
        if ok == 0 {
            // SAFETY: Reads thread-local error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(DesktopError::Win32 {
                api: "ClientToScreen",
                code,
            });
        }
        Ok((origin.x, origin.y))
    }

    /// Converts an app-owned window into a borderless, non-activating `WS_CHILD` window.
    pub fn configure_child_window_style(child_hwnd: usize) -> Result<(), DesktopError> {
        if child_hwnd == 0 {
            return Err(DesktopError::InvalidWindowHandle);
        }
        let hwnd = child_hwnd as HWND;

        // SAFETY: Reads current window style bits on a caller-owned HWND.
        #[allow(unsafe_code)]
        let mut style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        style &= !(WS_CAPTION
            | WS_THICKFRAME
            | WS_MINIMIZEBOX
            | WS_MAXIMIZEBOX
            | WS_SYSMENU
            | WS_POPUP
            | WS_BORDER
            | WS_DLGFRAME);
        style |= WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

        // SAFETY: Updates style bits on the caller-owned HWND.
        #[allow(unsafe_code)]
        let _ = unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize) };

        // SAFETY: Reads current extended style bits on a caller-owned HWND.
        #[allow(unsafe_code)]
        let mut ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        ex_style &= !(WS_EX_APPWINDOW
            | WS_EX_WINDOWEDGE
            | WS_EX_DLGMODALFRAME
            | WS_EX_CLIENTEDGE
            | WS_EX_STATICEDGE);
        ex_style |= WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

        // SAFETY: Updates extended style bits on the caller-owned HWND.
        #[allow(unsafe_code)]
        let _ = unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style as isize) };

        // SAFETY: Flushes style changes without activating, moving, resizing, or reordering.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE,
            )
        };
        if ok == 0 {
            // SAFETY: Reads thread-local error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(DesktopError::Win32 {
                api: "SetWindowPos(style)",
                code,
            });
        }
        Ok(())
    }

    /// Positions a child wallpaper window in `WorkerW` client coordinates without taking focus.
    pub fn position_child_window(child_hwnd: usize, rect: Rect) -> Result<(), DesktopError> {
        if child_hwnd == 0 {
            return Err(DesktopError::InvalidWindowHandle);
        }
        // SAFETY: Positions caller-owned child window inside `WorkerW` without activating it.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SetWindowPos(
                child_hwnd as HWND,
                HWND_BOTTOM,
                rect.x,
                rect.y,
                rect.width.max(1),
                rect.height.max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            )
        };
        if ok == 0 {
            // SAFETY: Reads thread-local error immediately after failed Win32 call.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            return Err(DesktopError::Win32 {
                api: "SetWindowPos(position)",
                code,
            });
        }
        Ok(())
    }

    pub fn attach_window(
        child_hwnd: usize,
        target: &DesktopTarget,
    ) -> Result<AttachedWindowGuard, DesktopError> {
        if child_hwnd == 0
            || child_hwnd == target.progman
            || child_hwnd == target.defview_host
            || child_hwnd == target.defview
            || child_hwnd == target.workerw
        {
            return Err(DesktopError::InvalidWindowHandle);
        }

        // SAFETY: Queries the previous parent of the caller-owned child window handle.
        #[allow(unsafe_code)]
        let previous_parent = unsafe { GetParent(child_hwnd as HWND) } as usize;
        reparent_child(child_hwnd, target.workerw)?;
        Ok(AttachedWindowGuard::new(
            child_hwnd,
            previous_parent,
            reparent_child,
        ))
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "explicit detach helper; guard handles drop")
    )]
    pub fn detach_window(child_hwnd: usize) -> Result<(), DesktopError> {
        reparent_child(child_hwnd, 0)
    }

    /// Returns true if `hwnd` is non-zero and currently refers to an existing Win32 window.
    pub fn is_window_valid(hwnd: usize) -> bool {
        if hwnd == 0 {
            return false;
        }
        // SAFETY: `IsWindow` accepts any handle value and safely reports whether it is valid.
        #[allow(unsafe_code)]
        let valid = unsafe { IsWindow(hwnd as HWND) };
        valid != 0
    }
}

impl DesktopBackend for Win32DesktopBackend {
    fn enable_dpi_awareness(&self) -> Result<bool, DesktopError> {
        #[cfg(windows)]
        {
            imp::enable_dpi_awareness()
        }
        #[cfg(not(windows))]
        {
            Err(DesktopError::UnsupportedPlatform)
        }
    }

    fn enumerate_monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        #[cfg(windows)]
        {
            imp::enumerate_monitors()
        }
        #[cfg(not(windows))]
        {
            Err(DesktopError::UnsupportedPlatform)
        }
    }

    fn resolve_target(&self) -> Result<DesktopTarget, DesktopError> {
        #[cfg(windows)]
        {
            imp::resolve_target()
        }
        #[cfg(not(windows))]
        {
            Err(DesktopError::UnsupportedPlatform)
        }
    }

    fn attach_window(
        &self,
        child_hwnd: usize,
        target: &DesktopTarget,
    ) -> Result<AttachedWindowGuard, DesktopError> {
        #[cfg(windows)]
        {
            imp::attach_window(child_hwnd, target)
        }
        #[cfg(not(windows))]
        {
            let _ = (child_hwnd, target);
            Err(DesktopError::UnsupportedPlatform)
        }
    }

    fn detach_window(&self, child_hwnd: usize) -> Result<(), DesktopError> {
        #[cfg(windows)]
        {
            imp::detach_window(child_hwnd)
        }
        #[cfg(not(windows))]
        {
            let _ = child_hwnd;
            Err(DesktopError::UnsupportedPlatform)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::desktop::DesktopTopology;

    #[test]
    fn refuses_to_attach_zero_or_explorer_owned_handles() {
        let backend = Win32DesktopBackend::new();
        let target = DesktopTarget {
            progman: 0x1000,
            defview_host: 0x2000,
            defview: 0x3000,
            workerw: 0x4000,
            topology: DesktopTopology::ClassicSiblingWorkerW,
        };

        for forbidden in [0, 0x1000, 0x2000, 0x3000, 0x4000] {
            assert_eq!(
                backend.attach_window(forbidden, &target).err(),
                Some(DesktopError::InvalidWindowHandle)
            );
        }

        assert_eq!(
            backend.detach_window(0),
            Err(DesktopError::InvalidWindowHandle)
        );
    }
}
