//! Dynamic Windows 10 taskbar transparency via `SetWindowCompositionAttribute`.
//!
//! Uses `ACCENT_POLICY` (`WCA_ACCENT_POLICY = 19`) on `Shell_TrayWnd` and all
//! `Shell_SecondaryTrayWnd` handles, with safe `ACCENT_DISABLED` restoration on exit.

use vela_core::config::{
    build_taskbar_accent_policy, resolve_monitor_taskbar_style, TaskbarConfig,
};

/// Computes safe `ACCENT_POLICY.AccentFlags` without Win10 border-draw bits (`0x20|0x40|0x80|0x100`).
///
/// Returns `0` only for `Off` (`0`) and `0x02` for every active style including `Clear` at `0%`.
pub fn accent_flags_for_policy(state: u32, _abgr: u32) -> u32 {
    match state {
        0 => 0,
        _ => 0x02,
    }
}

/// Normalizes `GradientColor` for `ACCENT_POLICY` on Windows 10.
///
/// Windows 10 22H2 (build 19045.2965) DWM quirk: `ACCENT_ENABLE_TRANSPARENTGRADIENT` (`2`) with
/// an all-zero `GradientColor` (`0x00000000`, i.e. `#000000` at `0%` opacity) falls back to the
/// system accent color instead of transparent, whereas `0x00FFFFFF` (alpha = `0x00`) renders
/// cleanly transparent. Preserves all colors whenever `opacity > 0%` or `state != 2`.
pub fn normalize_accent_gradient_color(state: u32, abgr: u32) -> u32 {
    if state == 2 && abgr == 0x0000_0000 {
        0x00FF_FFFF
    } else {
        abgr
    }
}

/// Pure classifier determining whether a top-level window should force `opaque_when_maximized`.
///
/// Rejects hidden, DWM-cloaked (other Virtual Desktop / suspended UWP), minimized (`WS_MAXIMIZE`
/// stays set on Win10 after minimize), tool windows, and shell/Start/Action Center overlays.
pub fn is_maximizer_candidate(
    visible: bool,
    cloaked: bool,
    iconic: bool,
    ex_style: u32,
    class: &str,
    is_zoomed: bool,
    covers_monitor: bool,
) -> bool {
    const WS_EX_TOOLWINDOW_BIT: u32 = 0x0000_0080;
    visible
        && !cloaked
        && !iconic
        && (ex_style & WS_EX_TOOLWINDOW_BIT) == 0
        && !crate::platform::desktop::is_shell_overlay_class(class)
        && (is_zoomed || covers_monitor)
}

/// Pure multi-monitor taskbar apply planner; returns `(applied_count, failed_count)`.
pub fn apply_taskbar_config_with_ops(
    cfg: &TaskbarConfig,
    taskbars: &[(usize, usize)],
    maximized_monitors: &std::collections::HashSet<usize>,
    mut apply_fn: impl FnMut(usize, u32, u32, u32) -> bool,
) -> (usize, usize) {
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;
    for &(hwnd, hmon) in taskbars {
        let has_max = cfg.opaque_when_maximized
            && cfg.style != vela_core::config::TaskbarStyle::Off
            && maximized_monitors.contains(&hmon);
        let eff_style = resolve_monitor_taskbar_style(cfg, has_max);
        let (state, raw_abgr) = build_taskbar_accent_policy(eff_style, cfg.tint_color, cfg.opacity);
        let abgr = normalize_accent_gradient_color(state, raw_abgr);
        let flags = accent_flags_for_policy(state, abgr);
        if apply_fn(hwnd, state, flags, abgr) {
            ok_count += 1;
        } else {
            fail_count += 1;
        }
    }
    (ok_count, fail_count)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use vela_core::config::TaskbarStyle;
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleW, GetProcAddress, LoadLibraryW,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, FindWindowExW, GetClassNameW, GetWindowLongW, GetWindowRect, IsIconic,
        IsWindowVisible, IsZoomed, GWL_EXSTYLE, GWL_STYLE, WS_POPUP,
    };

    use super::*;

    const WCA_ACCENT_POLICY: u32 = 19;
    const DWMWA_CLOAKED: u32 = 14;
    const WIN11_MIN_BUILD: u32 = 22000;

    #[repr(C)]
    struct AccentPolicy {
        accent_state: u32,
        accent_flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }

    #[repr(C)]
    struct WindowCompositionAttribData {
        attrib: u32,
        pv_data: *mut c_void,
        cb_data: usize,
    }

    #[repr(C)]
    struct RtlOsVersionInfoW {
        os_version_info_size: u32,
        major_version: u32,
        minor_version: u32,
        build_number: u32,
        platform_id: u32,
        csd_version: [u16; 128],
    }

    type SetWindowCompositionAttributeFn =
        unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;
    type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;
    type DwmGetWindowAttributeFn = unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> i32;

    static CURRENT_CFG: Mutex<Option<TaskbarConfig>> = Mutex::new(None);
    static WARNED_UNAVAILABLE: AtomicBool = AtomicBool::new(false);
    static WARNED_WCA_FAILED: AtomicBool = AtomicBool::new(false);
    static WARNED_WIN11: AtomicBool = AtomicBool::new(false);
    static WARNED_TRANSPARENCY_OFF: AtomicBool = AtomicBool::new(false);

    /// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\EnableTransparency`
    /// in read-only mode (`KEY_READ`). Returns `None` if unavailable or non-DWORD.
    fn read_windows_transparency_enabled() -> Option<bool> {
        let subkey = utf16_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let value_name = utf16_null("EnableTransparency");
        let mut hkey: HKEY = null_mut();
        // SAFETY: Read-only registry lookup of Windows Personalize `EnableTransparency` DWORD.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
                return None;
            }
            let mut value_type: u32 = 0;
            let mut data: u32 = 0;
            let mut data_len: u32 = std::mem::size_of::<u32>() as u32;
            let status = RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                null(),
                &mut value_type,
                (&mut data as *mut u32).cast::<u8>(),
                &mut data_len,
            );
            let _ = RegCloseKey(hkey);
            if status == 0 && value_type == REG_DWORD && data_len >= 4 {
                Some(data != 0)
            } else {
                None
            }
        }
    }

    fn load_dwm_get_attr() -> Option<DwmGetWindowAttributeFn> {
        let dwmapi = utf16_null("dwmapi.dll");
        // SAFETY: Resolves `DwmGetWindowAttribute` from system `dwmapi.dll` (loaded lazily once).
        unsafe {
            let mut module = GetModuleHandleW(dwmapi.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(dwmapi.as_ptr());
            }
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"DwmGetWindowAttribute".as_ptr().cast())?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                DwmGetWindowAttributeFn,
            >(proc))
        }
    }

    fn is_window_cloaked(hwnd: HWND) -> bool {
        let Some(func) = load_dwm_get_attr() else {
            return false;
        };
        let mut cloaked: u32 = 0;
        // SAFETY: Passes valid 4-byte output buffer matching `DWMWA_CLOAKED`.
        let hr = unsafe {
            func(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        hr == 0 && cloaked != 0
    }

    fn is_fullscreen_popup_covering_monitor(hwnd: HWND, hmon: *mut c_void) -> bool {
        // SAFETY: Reads style flags on enumerated top-level window.
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
        if (style & WS_POPUP) == 0 {
            return false;
        }
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: wr,
            rcWork: wr,
            dwFlags: 0,
        };
        // SAFETY: Valid stack structs for `GetWindowRect` and `GetMonitorInfoW`.
        unsafe {
            if GetWindowRect(hwnd, &mut wr) == 0 || GetMonitorInfoW(hmon, &mut mi) == 0 {
                return false;
            }
        }
        let mr = mi.rcMonitor;
        let ow = (wr.right.min(mr.right).saturating_sub(wr.left.max(mr.left))).max(0) as i64;
        let oh = (wr.bottom.min(mr.bottom).saturating_sub(wr.top.max(mr.top))).max(0) as i64;
        let ma = (mr.right.saturating_sub(mr.left).max(1) as i64)
            * (mr.bottom.saturating_sub(mr.top).max(1) as i64);
        ow * oh >= (ma * 99) / 100
    }

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn load_set_wca() -> Option<SetWindowCompositionAttributeFn> {
        let user32 = utf16_null("user32.dll");
        // SAFETY: Looks up already-loaded `user32.dll` and resolves `SetWindowCompositionAttribute`.
        unsafe {
            let module = GetModuleHandleW(user32.as_ptr());
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"SetWindowCompositionAttribute".as_ptr().cast())?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                SetWindowCompositionAttributeFn,
            >(proc))
        }
    }

    fn detect_windows_build() -> Option<u32> {
        let ntdll = utf16_null("ntdll.dll");
        // SAFETY: Dynamically calls `RtlGetVersion` from `ntdll.dll` with initialized struct size.
        unsafe {
            let module = GetModuleHandleW(ntdll.as_ptr());
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"RtlGetVersion".as_ptr().cast())?;
            let func: RtlGetVersionFn =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersionFn>(proc);
            let mut info = RtlOsVersionInfoW {
                os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
                major_version: 0,
                minor_version: 0,
                build_number: 0,
                platform_id: 0,
                csd_version: [0; 128],
            };
            if func(&mut info) == 0 {
                Some(info.build_number)
            } else {
                None
            }
        }
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 64];
        // SAFETY: Writes at most 64 UTF-16 code units into `buf`.
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    fn collect_taskbar_hwnds() -> Vec<HWND> {
        let mut out = Vec::new();
        for name in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            let class = utf16_null(name);
            let mut prev: HWND = null_mut();
            loop {
                // SAFETY: Iterates sibling top-level taskbar windows matching `class`.
                let found = unsafe { FindWindowExW(null_mut(), prev, class.as_ptr(), null()) };
                if found.is_null() {
                    break;
                }
                out.push(found);
                prev = found;
            }
        }
        out
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn enum_maximized_monitors_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to a live `HashSet<usize>` for the duration of `EnumWindows`.
        let monitors = unsafe { &mut *(lparam as *mut HashSet<usize>) };
        // SAFETY: Queries standard visibility and minimized state on enumerated top-level window.
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        if !visible {
            return 1;
        }
        // SAFETY: Checks minimized state (`IsZoomed` stays true on minimized Win10 windows).
        let iconic = unsafe { IsIconic(hwnd) } != 0;
        let cloaked = is_window_cloaked(hwnd);
        // SAFETY: Reads extended window style; skip tool overlays.
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        let class = window_class_name(hwnd);
        // SAFETY: Maps candidate window handle to nearest monitor handle.
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if hmon.is_null() {
            return 1;
        }
        // SAFETY: Checks maximized state or borderless `WS_POPUP` fullscreen covering monitor.
        let is_zoomed = unsafe { IsZoomed(hwnd) } != 0;
        let covers = if !iconic && !cloaked && !is_zoomed {
            is_fullscreen_popup_covering_monitor(hwnd, hmon)
        } else {
            false
        };
        if is_maximizer_candidate(
            visible, cloaked, iconic, ex_style, &class, is_zoomed, covers,
        ) {
            monitors.insert(hmon as usize);
        }
        1
    }

    pub fn maximized_monitors() -> HashSet<usize> {
        let mut set = HashSet::new();
        // SAFETY: Synchronous enumeration keeps `set` alive across all callbacks.
        unsafe {
            let _ = EnumWindows(
                Some(enum_maximized_monitors_proc),
                (&mut set as *mut HashSet<usize>) as LPARAM,
            );
        }
        set
    }

    fn apply_accent_raw(
        func: SetWindowCompositionAttributeFn,
        hwnd: HWND,
        state: u32,
        flags: u32,
        gradient_color: u32,
    ) -> bool {
        let mut policy = AccentPolicy {
            accent_state: state,
            accent_flags: flags,
            gradient_color,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            pv_data: (&mut policy as *mut AccentPolicy).cast::<c_void>(),
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        // SAFETY: `policy` and `data` live for the synchronous `SetWindowCompositionAttribute` call.
        let ok = unsafe { func(hwnd, &mut data) };
        ok != 0
    }

    fn apply_config_internal(cfg: &TaskbarConfig) {
        if cfg.style != TaskbarStyle::Off && !WARNED_WIN11.load(Ordering::Relaxed) {
            if let Some(build) = detect_windows_build() {
                if build >= WIN11_MIN_BUILD && !WARNED_WIN11.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        build,
                        "taskbar transparency targets Windows 10; Windows 11 may ignore accent policy"
                    );
                }
            }
        }
        if cfg.style != TaskbarStyle::Off
            && !WARNED_TRANSPARENCY_OFF.load(Ordering::Relaxed)
            && read_windows_transparency_enabled() == Some(false)
            && !WARNED_TRANSPARENCY_OFF.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                "Windows EnableTransparency is 0; taskbar transparency may require Transparency effects enabled"
            );
        }
        crate::platform::windows::taskbar_layout::apply_taskbar_layout(cfg);
        let Some(func) = load_set_wca() else {
            if !WARNED_UNAVAILABLE.swap(true, Ordering::Relaxed) {
                tracing::warn!("SetWindowCompositionAttribute unavailable on this Windows build");
            }
            return;
        };
        let max_mons = if cfg.opaque_when_maximized && cfg.style != TaskbarStyle::Off {
            maximized_monitors()
        } else {
            HashSet::new()
        };
        let taskbars: Vec<(usize, usize)> = collect_taskbar_hwnds()
            .into_iter()
            .map(|hwnd| {
                // SAFETY: Maps live taskbar handle to its monitor handle.
                let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                (hwnd as usize, hmon as usize)
            })
            .collect();
        let (ok_count, fail_count) =
            apply_taskbar_config_with_ops(cfg, &taskbars, &max_mons, |hwnd, state, flags, abgr| {
                apply_accent_raw(func, hwnd as HWND, state, flags, abgr)
            });
        if fail_count > 0 && !WARNED_WCA_FAILED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                fail_count,
                "SetWindowCompositionAttribute returned false for taskbar window"
            );
        } else if fail_count == 0 && ok_count > 0 {
            WARNED_WCA_FAILED.store(false, Ordering::Relaxed);
        }
    }

    /// Returns whether the stored taskbar config requires the keep-alive timer.
    pub fn is_taskbar_effect_active() -> bool {
        CURRENT_CFG
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(TaskbarConfig::is_active))
            .unwrap_or(false)
    }

    /// Re-applies the active taskbar config silently (invoked from `WM_TIMER` and `TaskbarCreated`).
    pub fn reapply_taskbar_accent() {
        let snapshot = CURRENT_CFG.lock().ok().and_then(|g| g.clone());
        if let Some(cfg) = snapshot {
            if cfg.is_active() {
                apply_config_internal(&cfg);
            }
        }
    }

    /// Restores every primary and secondary taskbar window to default Windows rendering and layout.
    pub fn restore_all_taskbars() {
        let off = TaskbarConfig::default();
        apply_config_internal(&off);
        crate::platform::windows::taskbar_layout::restore_taskbar_layout();
    }

    /// Stores the new config, applies immediately, and signals the tray window to toggle its keep-alive timer.
    pub fn sync_taskbar_config(cfg: &TaskbarConfig) {
        let mut normalized = cfg.clone();
        normalized.opacity = normalized.opacity.min(100);
        if let Ok(mut slot) = CURRENT_CFG.lock() {
            *slot = Some(normalized.clone());
        }
        apply_config_internal(&normalized);
        crate::platform::windows::tray::post_taskbar_sync_message();
    }

    /// RAII guard ensuring taskbars return to default `ACCENT_DISABLED` when `vela-engine` exits.
    pub struct TaskbarGuard;

    impl TaskbarGuard {
        pub fn new(initial: &TaskbarConfig) -> Self {
            sync_taskbar_config(initial);
            Self
        }
    }

    impl Drop for TaskbarGuard {
        fn drop(&mut self) {
            if let Ok(mut slot) = CURRENT_CFG.lock() {
                *slot = Some(TaskbarConfig::default());
            }
            restore_all_taskbars();
        }
    }

    #[cfg(test)]
    pub(super) fn probe_taskbar_abi_readonly() -> (usize, usize, u32, Option<u32>, bool) {
        let policy_size = std::mem::size_of::<AccentPolicy>();
        let data_size = std::mem::size_of::<WindowCompositionAttribData>();
        let build = detect_windows_build();
        let has_set_wca = load_set_wca().is_some();
        (
            policy_size,
            data_size,
            WCA_ACCENT_POLICY,
            build,
            has_set_wca,
        )
    }
}

#[cfg(windows)]
pub use imp::{
    is_taskbar_effect_active, maximized_monitors, reapply_taskbar_accent, restore_all_taskbars,
    sync_taskbar_config, TaskbarGuard,
};

#[cfg(not(windows))]
pub fn is_taskbar_effect_active() -> bool {
    false
}

#[cfg(not(windows))]
pub fn reapply_taskbar_accent() {}

#[cfg(not(windows))]
pub fn restore_all_taskbars() {}

#[cfg(not(windows))]
pub fn sync_taskbar_config(_cfg: &TaskbarConfig) {}

#[cfg(not(windows))]
pub struct TaskbarGuard;

#[cfg(not(windows))]
impl TaskbarGuard {
    pub fn new(_initial: &TaskbarConfig) -> Self {
        Self
    }
}

#[cfg(all(test, windows))]
mod truth_r5_taskbar_tests {
    use super::imp::*;

    #[test]
    fn truth_r5_abi_layout_and_readonly_win32_export_check() {
        let (policy_size, data_size, wca_id, build, has_set_wca) = probe_taskbar_abi_readonly();
        println!(
            "TASKBAR_ABI: AccentPolicy={policy_size}B WindowCompositionAttribData={data_size}B WCA_ACCENT_POLICY={wca_id} win_build={build:?} SetWindowCompositionAttribute_exported={has_set_wca}"
        );
        assert_eq!(policy_size, 16);
        assert_eq!(data_size, 24);
        assert_eq!(wca_id, 19);
        assert!(
            has_set_wca,
            "expected user32.dll!SetWindowCompositionAttribute export on Windows 10"
        );
    }
}

#[cfg(test)]
mod policy_tests {
    use super::{accent_flags_for_policy, normalize_accent_gradient_color};

    #[test]
    fn accent_flags_uses_0x02_for_all_active_styles_including_clear_zero_opacity() {
        assert_eq!(accent_flags_for_policy(0, 0x0000_0000), 0);
        assert_eq!(accent_flags_for_policy(2, 0x0000_0000), 0x02);
        assert_eq!(accent_flags_for_policy(2, 0x00FF_FFFF), 0x02);
        assert_eq!(accent_flags_for_policy(2, 0x0040_20FF), 0x02);
        assert_eq!(accent_flags_for_policy(2, 0x8000_0000), 0x02);
        assert_eq!(accent_flags_for_policy(3, 0x8040_20FF), 0x02);
        assert_eq!(accent_flags_for_policy(4, 0x0140_20FF), 0x02);
    }

    #[test]
    fn normalize_gradient_color_avoids_all_zero_only_for_clear_zero_opacity() {
        assert_eq!(normalize_accent_gradient_color(2, 0x0000_0000), 0x00FF_FFFF);
        assert_eq!(normalize_accent_gradient_color(2, 0x00FF_FFFF), 0x00FF_FFFF);
        assert_eq!(normalize_accent_gradient_color(2, 0x0040_20FF), 0x0040_20FF);
        assert_eq!(normalize_accent_gradient_color(2, 0x0300_0000), 0x0300_0000);
        assert_eq!(normalize_accent_gradient_color(2, 0x8000_0000), 0x8000_0000);
        assert_eq!(normalize_accent_gradient_color(3, 0x0000_0000), 0x0000_0000);
        assert_eq!(normalize_accent_gradient_color(0, 0x0000_0000), 0x0000_0000);
    }

    #[test]
    fn sl_r16_taskbar_accent_bounds_abgr_multimon_and_minimized_dwm() {
        use std::collections::HashSet;
        use vela_core::config::{build_taskbar_accent_policy, TaskbarConfig, TaskbarStyle};

        use super::{apply_taskbar_config_with_ops, is_maximizer_candidate};

        // 1. All styles & opacity boundaries (0, 1, 50, 100, >100) + R<->B ABGR check.
        let cfg_zero = TaskbarConfig {
            style: TaskbarStyle::Clear,
            tint_color: [0, 0, 0],
            opacity: 0,
            opaque_when_maximized: true,
            ..TaskbarConfig::default()
        };
        let mut captured = Vec::new();
        let max_mon1: HashSet<usize> = [101usize].into_iter().collect();
        let (ok, fail) = apply_taskbar_config_with_ops(
            &cfg_zero,
            &[(1, 101), (2, 202)],
            &max_mon1,
            |hwnd, state, flags, abgr| {
                captured.push((hwnd, state, flags, abgr));
                true
            },
        );
        assert_eq!((ok, fail), (2, 0));
        // Monitor 1 maximized -> Off; Monitor 2 clear -> Clear #000000@0% => 0x00FF_FFFF + flags=0x02.
        assert_eq!(captured[0], (1, 0, 0, 0));
        assert_eq!(captured[1], (2, 2, 0x02, 0x00FF_FFFF));
        // Config itself remains untouched ([0, 0, 0], opacity 0).
        assert_eq!(cfg_zero.tint_color, [0, 0, 0]);
        assert_eq!(cfg_zero.opacity, 0);

        // #000000@1% -> alpha 3 (0x0300_0000), NOT rewritten to 0x00FF_FFFF.
        let (st1, abgr1) = build_taskbar_accent_policy(TaskbarStyle::Clear, [0, 0, 0], 1);
        assert_eq!((st1, abgr1), (2, 0x0300_0000));
        assert_eq!(
            super::normalize_accent_gradient_color(st1, abgr1),
            0x0300_0000
        );
        let (st30, abgr30) = build_taskbar_accent_policy(TaskbarStyle::Clear, [0, 0, 0], 30);
        assert_eq!(st30, 2);
        assert_eq!(abgr30 & 0x00FF_FFFF, 0);
        assert!(abgr30 >> 24 >= 75);
        // Orange-red [255, 64, 16] packs as ABGR 0xAABBGGRR (R=0xFF low byte, B=0x10 byte 2).
        let (stb, abgr_rgb) = build_taskbar_accent_policy(TaskbarStyle::Blur, [255, 64, 16], 100);
        assert_eq!((stb, abgr_rgb), (3, 0xFF10_40FF));
        let (stb_over, abgr_over) =
            build_taskbar_accent_policy(TaskbarStyle::Blur, [255, 64, 16], 250);
        assert_eq!((stb_over, abgr_over), (3, 0xFF10_40FF));
        let (sta0, abgr_a0) = build_taskbar_accent_policy(TaskbarStyle::Acrylic, [1, 1, 1], 0);
        assert_eq!((sta0, abgr_a0), (4, 0x0101_0101));
        assert_eq!(
            build_taskbar_accent_policy(TaskbarStyle::Clear, [255, 255, 255], 50).1 & 0x00FF_FFFF,
            0x00FF_FFFF
        );

        // 2. Explorer unavailable (empty HWNDs) and SetWindowCompositionAttribute failure return cleanly.
        assert_eq!(
            apply_taskbar_config_with_ops(&cfg_zero, &[], &max_mon1, |_, _, _, _| true),
            (0, 0)
        );
        assert_eq!(
            apply_taskbar_config_with_ops(
                &cfg_zero,
                &[(1, 101), (2, 202)],
                &max_mon1,
                |_, _, _, _| false
            ),
            (0, 2)
        );

        // 3. Restoring Off sets (0, 0, 0) on every taskbar window symmetrically.
        let mut restored = Vec::new();
        let off = TaskbarConfig::default();
        let _ =
            apply_taskbar_config_with_ops(&off, &[(1, 101), (2, 202)], &max_mon1, |h, s, f, a| {
                restored.push((h, s, f, a));
                true
            });
        assert_eq!(restored, vec![(1, 0, 0, 0), (2, 0, 0, 0)]);

        // 4. DWM / UWP cloaked / minimized (iconic+zoomed) / Start Menu / Action Center filters.
        assert!(is_maximizer_candidate(
            true,
            false,
            false,
            0,
            "Chrome_WidgetWin_1",
            true,
            false
        ));
        assert!(is_maximizer_candidate(
            true,
            false,
            false,
            0,
            "ApplicationFrameWindow",
            true,
            false
        ));
        assert!(is_maximizer_candidate(
            true, false, false, 0, "GameWnd", false, true
        ));
        // Minimized maximized window on Win10 still has IsZoomed == true -> MUST be rejected.
        assert!(!is_maximizer_candidate(
            true,
            false,
            true,
            0,
            "Chrome_WidgetWin_1",
            true,
            true
        ));
        // Cloaked UWP / other virtual desktop window -> MUST be rejected.
        assert!(!is_maximizer_candidate(
            true,
            true,
            false,
            0,
            "ApplicationFrameWindow",
            true,
            true
        ));
        // Hidden or WS_EX_TOOLWINDOW -> MUST be rejected.
        assert!(!is_maximizer_candidate(
            false,
            false,
            false,
            0,
            "Chrome_WidgetWin_1",
            true,
            true
        ));
        assert!(!is_maximizer_candidate(
            true,
            false,
            false,
            0x80,
            "OverlayWnd",
            true,
            true
        ));
        // Shell/Start/Action Center/Alt+Tab overlays -> MUST be rejected.
        for shell_cls in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
            "Shell_InputSwitchTopLevelWindow",
            "ForegroundStaging",
            "MultitaskingViewFrame",
            "NotifyIconOverflowWindow",
        ] {
            assert!(
                !is_maximizer_candidate(true, false, false, 0, shell_cls, true, true),
                "expected shell class rejected: {shell_cls}"
            );
        }
    }
}
