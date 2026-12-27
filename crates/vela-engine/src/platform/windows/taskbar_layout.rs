//! Dynamic Windows 10 taskbar icon centering (via MSAA `IAccessible`) and reversible
//! element hiding (`ShowWindow`), without DLL injection or Registry modifications.

use std::collections::HashMap;

use vela_core::config::TaskbarConfig;

pub const ROLE_PUSHBUTTON: u32 = 43;
pub const ROLE_BUTTON_DROPDOWN: u32 = 56;
pub const ROLE_BUTTON_MENU: u32 = 57;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskbarElement {
    StartButton,
    Search,
    TaskView,
    TrayIcons,
    Clock,
    ActionCenter,
    ShowDesktop,
}

impl TaskbarElement {
    pub fn should_hide(self, cfg: &TaskbarConfig) -> bool {
        match self {
            Self::StartButton => cfg.hide_start_button,
            Self::Search => cfg.hide_search,
            Self::TaskView => cfg.hide_task_view,
            Self::TrayIcons => cfg.hide_tray_icons,
            Self::Clock => cfg.hide_clock,
            Self::ActionCenter => cfg.hide_action_center,
            Self::ShowDesktop => cfg.hide_show_desktop,
        }
    }
}

/// Returns `true` for real taskbar button roles with non-empty bounds.
/// Filters out hidden `0x0` window duplicates and the trailing `ROLE_SYSTEM_WHITESPACE` (59) slot.
pub fn is_taskbar_icon_role(role: u32, width: i32, height: i32) -> bool {
    width > 0
        && height > 0
        && matches!(
            role,
            ROLE_PUSHBUTTON | ROLE_BUTTON_DROPDOWN | ROLE_BUTTON_MENU
        )
}

/// Computes target `MSTaskListWClass` X offset relative to its parent (`MSTaskSwWClass`/`WorkerW`).
///
/// Rect tuples are `(left, top, right, bottom)` in screen pixels. Returns `None` for vertical
/// taskbars, degenerate bounds, or when no valid icon buttons exist.
pub fn compute_centered_tasklist_x(
    tray_rect: (i32, i32, i32, i32),
    sw_rect: (i32, i32, i32, i32),
    list_rect: (i32, i32, i32, i32),
    icon_span: Option<(i32, i32)>,
) -> Option<i32> {
    let tray_w = tray_rect.2.saturating_sub(tray_rect.0);
    let tray_h = tray_rect.3.saturating_sub(tray_rect.1);
    if tray_w <= 0 || tray_h <= 0 || tray_h > tray_w {
        return None;
    }
    let sw_w = sw_rect.2.saturating_sub(sw_rect.0);
    if sw_w <= 0 {
        return None;
    }
    let (min_l, max_r) = icon_span?;
    let content_w = max_r.saturating_sub(min_l);
    if content_w <= 0 {
        return None;
    }
    let internal_left_pad = min_l.saturating_sub(list_rect.0).max(0);
    let raw_x = tray_rect
        .0
        .saturating_add((tray_w - content_w) / 2)
        .saturating_sub(sw_rect.0)
        .saturating_sub(internal_left_pad);
    let max_x = sw_w
        .saturating_sub(content_w)
        .saturating_sub(internal_left_pad)
        .max(0);
    Some(raw_x.clamp(0, max_x))
}

/// Avoids jitter by skipping `SetWindowPos` when the offset is within 1 px of target.
pub fn needs_reposition(current_rel_x: i32, target_x: i32) -> bool {
    current_rel_x.saturating_sub(target_x).abs() > 1
}

/// Classifies direct `TrayButton` children under `Shell_TrayWnd` as Search or Task View.
pub fn classify_tray_button(
    text: &str,
    index: usize,
    has_search_before: bool,
) -> Option<TaskbarElement> {
    let lower = text.trim().to_lowercase();
    if lower.contains("search") || lower.contains("tìm") {
        return Some(TaskbarElement::Search);
    }
    if lower.contains("task view") || lower.contains("xem tác vụ") {
        return Some(TaskbarElement::TaskView);
    }
    if index == 0 && !has_search_before {
        Some(TaskbarElement::Search)
    } else if index == 1 || has_search_before {
        Some(TaskbarElement::TaskView)
    } else {
        None
    }
}

/// Tracks only HWNDs that Vela itself hid from a previously visible state, ensuring controls
/// originally hidden by Windows are never forced visible on toggle-off or shutdown.
#[derive(Default)]
pub struct HiddenTracker {
    entries: HashMap<usize, TaskbarElement>,
}

impl HiddenTracker {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn contains(&self, hwnd: usize) -> bool {
        self.entries.contains_key(&hwnd)
    }

    pub fn prune_dead(&mut self, is_window_valid: impl Fn(usize) -> bool) {
        self.entries.retain(|&hwnd, _| is_window_valid(hwnd));
    }

    pub fn sync_target(
        &mut self,
        hwnd: usize,
        elem: TaskbarElement,
        hide: bool,
        is_visible: impl FnOnce(usize) -> bool,
        mut set_show: impl FnMut(usize, bool),
    ) {
        if hide {
            if is_visible(hwnd) {
                set_show(hwnd, false);
                self.entries.insert(hwnd, elem);
            }
        } else if self.entries.remove(&hwnd).is_some() {
            set_show(hwnd, true);
        }
    }

    pub fn restore_unwanted(
        &mut self,
        cfg: &TaskbarConfig,
        is_window_valid: impl Fn(usize) -> bool,
        mut set_show: impl FnMut(usize, bool),
    ) {
        let to_restore: Vec<usize> = self
            .entries
            .iter()
            .filter(|(_, elem)| !elem.should_hide(cfg))
            .map(|(&hwnd, _)| hwnd)
            .collect();
        for hwnd in to_restore {
            self.entries.remove(&hwnd);
            if is_window_valid(hwnd) {
                set_show(hwnd, true);
            }
        }
    }

    pub fn restore_all(
        &mut self,
        is_window_valid: impl Fn(usize) -> bool,
        mut set_show: impl FnMut(usize, bool),
    ) {
        let hwnds: Vec<usize> = self.entries.drain().map(|(h, _)| h).collect();
        for hwnd in hwnds {
            if is_window_valid(hwnd) {
                set_show(hwnd, true);
            }
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::{Mutex, OnceLock};

    use vela_core::config::TaskbarConfig;
    use windows::core::Interface;
    use windows::Win32::Foundation::HWND as WinRsHwnd;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::Variant::{VARIANT, VT_I4};
    use windows::Win32::UI::Accessibility::{
        AccessibleChildren, AccessibleObjectFromWindow, IAccessible,
    };
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, FindWindowExW, GetClassNameW, GetParent, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, IsWindow, IsWindowVisible, SetWindowPos, ShowWindow,
        OBJID_CLIENT, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW,
    };

    use super::*;

    const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106u32 as i32;
    const MAX_MSAA_CHILDREN: i32 = 256;

    fn tracker() -> &'static Mutex<HiddenTracker> {
        static TRACKER: OnceLock<Mutex<HiddenTracker>> = OnceLock::new();
        TRACKER.get_or_init(|| Mutex::new(HiddenTracker::new()))
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn enter_sta() -> Option<Self> {
            // SAFETY: Initializes STA COM for MSAA on the calling thread; tolerates already-MTA threads.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.0;
            if hr == 0 || hr == 1 {
                Some(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE_HR {
                Some(Self {
                    should_uninit: false,
                })
            } else {
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Paired strictly with `S_OK`/`S_FALSE` from `CoInitializeEx`.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn variant_as_i32(var: &VARIANT) -> Option<i32> {
        // SAFETY: Reads discriminant `vt` before accessing matching union arm `lVal`.
        unsafe {
            let inner = &*var.Anonymous.Anonymous;
            if inner.vt == VT_I4 {
                Some(inner.Anonymous.lVal)
            } else {
                None
            }
        }
    }

    fn measure_tasklist_icon_span(tasklist_hwnd: HWND) -> Option<(i32, i32)> {
        let _com = ComGuard::enter_sta()?;
        let mut raw_ptr: *mut c_void = null_mut();
        let target = WinRsHwnd(tasklist_hwnd);
        // SAFETY: Queries standard `OBJID_CLIENT` `IAccessible` for live `MSTaskListWClass`.
        let hr = unsafe {
            AccessibleObjectFromWindow(target, OBJID_CLIENT as u32, &IAccessible::IID, &mut raw_ptr)
        };
        if hr.is_err() || raw_ptr.is_null() {
            return None;
        }
        // SAFETY: `AccessibleObjectFromWindow` returned an owning `IAccessible` ref on success.
        let acc = unsafe { IAccessible::from_raw(raw_ptr) };
        // SAFETY: Standard MSAA child count query on live `IAccessible`.
        let count = unsafe { acc.accChildCount().ok()? }.clamp(0, MAX_MSAA_CHILDREN);
        if count <= 0 {
            return None;
        }
        let mut children = vec![VARIANT::default(); count as usize];
        let mut obtained: i32 = 0;
        // SAFETY: `children` is initialized with `count` default `VARIANT` slots.
        if unsafe { AccessibleChildren(&acc, 0, &mut children, &mut obtained) }.is_err() {
            return None;
        }
        let mut span: Option<(i32, i32)> = None;
        let len = (obtained.max(0) as usize).min(children.len());
        for child in &children[..len] {
            let Some(role_i32) =
                // SAFETY: Valid child `VARIANT` returned by `AccessibleChildren`.
                unsafe { acc.get_accRole(child).ok() }.and_then(|v| variant_as_i32(&v))
            else {
                continue;
            };
            let (mut x, mut y, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
            // SAFETY: Valid output pointers and child `VARIANT` for `accLocation`.
            if unsafe { acc.accLocation(&mut x, &mut y, &mut w, &mut h, child) }.is_err() {
                continue;
            }
            if is_taskbar_icon_role(role_i32 as u32, w, h) {
                let right = x.saturating_add(w);
                span = Some(match span {
                    Some((min_l, max_r)) => (min_l.min(x), max_r.max(right)),
                    None => (x, right),
                });
            }
        }
        span
    }

    fn is_hwnd_valid(hwnd: usize) -> bool {
        if hwnd == 0 {
            return false;
        }
        // SAFETY: Read-only window validity check.
        unsafe { IsWindow(hwnd as HWND) != 0 }
    }

    fn is_hwnd_visible(hwnd: usize) -> bool {
        // SAFETY: Read-only visibility query on live window.
        unsafe { IsWindowVisible(hwnd as HWND) != 0 }
    }

    fn set_hwnd_show(hwnd: usize, show: bool) {
        let cmd = if show { SW_SHOW } else { SW_HIDE };
        // SAFETY: Applies reversible visibility toggle on Explorer taskbar control.
        unsafe {
            let _ = ShowWindow(hwnd as HWND, cmd);
        }
    }

    fn window_class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 96];
        // SAFETY: Writes at most `buf.len()` UTF-16 code units into `buf`.
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    fn window_text(hwnd: HWND) -> String {
        // SAFETY: Queries title length before allocating buffer.
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize).min(256) + 1];
        // SAFETY: Reads at most `buf.len()` UTF-16 units into `buf`.
        let got = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if got <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..got as usize])
        }
    }

    fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: Valid stack `RECT` pointer.
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            None
        } else {
            Some((r.left, r.top, r.right, r.bottom))
        }
    }

    struct DirectChildCtx {
        parent: HWND,
        out: Vec<HWND>,
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn enum_direct_children_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to stack-allocated `DirectChildCtx` during `EnumChildWindows`.
        let ctx = unsafe { &mut *(lparam as *mut DirectChildCtx) };
        // SAFETY: Checks direct parent to avoid confusing nested `TrayButton` controls.
        if unsafe { GetParent(hwnd) } == ctx.parent {
            ctx.out.push(hwnd);
        }
        1
    }

    fn direct_children(parent: HWND) -> Vec<HWND> {
        let mut ctx = DirectChildCtx {
            parent,
            out: Vec::new(),
        };
        // SAFETY: Synchronous enumeration keeps `ctx` alive across callbacks.
        unsafe {
            let _ = EnumChildWindows(
                parent,
                Some(enum_direct_children_proc),
                (&mut ctx as *mut DirectChildCtx) as LPARAM,
            );
        }
        ctx.out
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn find_descendant_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to stack-allocated `(&str, &mut HWND)` tuple.
        let state = unsafe { &mut *(lparam as *mut (&str, HWND)) };
        if window_class_name(hwnd) == state.0 {
            state.1 = hwnd;
            return 0;
        }
        1
    }

    fn find_descendant_by_class(root: HWND, class_name: &str) -> Option<HWND> {
        let mut state: (&str, HWND) = (class_name, null_mut());
        // SAFETY: Synchronous enumeration keeps `state` alive across callbacks.
        unsafe {
            let _ = EnumChildWindows(
                root,
                Some(find_descendant_proc),
                (&mut state as *mut (&str, HWND)) as LPARAM,
            );
        }
        (!state.1.is_null()).then_some(state.1)
    }

    fn collect_taskbar_hwnds() -> Vec<(HWND, bool)> {
        let mut out = Vec::new();
        for (name, is_primary) in [("Shell_TrayWnd", true), ("Shell_SecondaryTrayWnd", false)] {
            let class = utf16_null(name);
            let mut prev: HWND = null_mut();
            loop {
                // SAFETY: Walks sibling top-level taskbar windows matching `class`.
                let found = unsafe { FindWindowExW(null_mut(), prev, class.as_ptr(), null()) };
                if found.is_null() {
                    break;
                }
                out.push((found, is_primary));
                prev = found;
            }
        }
        out
    }

    fn set_tasklist_x(tasklist: HWND, target_x: i32) {
        // SAFETY: Moves `MSTaskListWClass` horizontally without resizing or activating.
        unsafe {
            let _ = SetWindowPos(
                tasklist,
                null_mut(),
                target_x,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn sync_center_for_tray(tray: HWND, center: bool) {
        let Some(tasklist) = find_descendant_by_class(tray, "MSTaskListWClass") else {
            return;
        };
        // SAFETY: Reads live parent container (`MSTaskSwWClass` or secondary `WorkerW`).
        let sw = unsafe { GetParent(tasklist) };
        if sw.is_null() {
            return;
        }
        let (Some(tray_r), Some(sw_r), Some(list_r)) =
            (window_rect(tray), window_rect(sw), window_rect(tasklist))
        else {
            return;
        };
        let current_rel_x = list_r.0.saturating_sub(sw_r.0);
        if !center {
            if needs_reposition(current_rel_x, 0) || current_rel_x != 0 {
                set_tasklist_x(tasklist, 0);
            }
            return;
        }
        let span = measure_tasklist_icon_span(tasklist);
        if let Some(target_x) = compute_centered_tasklist_x(tray_r, sw_r, list_r, span) {
            if needs_reposition(current_rel_x, target_x) {
                set_tasklist_x(tasklist, target_x);
            }
        }
    }

    fn sync_notify_area(notify: HWND, cfg: &TaskbarConfig, tracker: &mut HiddenTracker) {
        for child in direct_children(notify) {
            let cls = window_class_name(child);
            let elem = match cls.as_str() {
                "Button" | "SysPager" | "ToolbarWindow32" => Some(TaskbarElement::TrayIcons),
                "TrayClockWClass" => Some(TaskbarElement::Clock),
                "TrayButton" => Some(TaskbarElement::ActionCenter),
                "TrayShowDesktopButtonWClass" => Some(TaskbarElement::ShowDesktop),
                _ => None,
            };
            if let Some(elem) = elem {
                tracker.sync_target(
                    child as usize,
                    elem,
                    elem.should_hide(cfg),
                    is_hwnd_visible,
                    set_hwnd_show,
                );
            }
        }
    }

    fn sync_visibility_for_tray(
        tray: HWND,
        is_primary: bool,
        cfg: &TaskbarConfig,
        tracker: &mut HiddenTracker,
    ) {
        let mut tray_btn_idx = 0usize;
        let mut seen_search = false;
        for child in direct_children(tray) {
            let cls = window_class_name(child);
            match cls.as_str() {
                "Start" => {
                    tracker.sync_target(
                        child as usize,
                        TaskbarElement::StartButton,
                        cfg.hide_start_button,
                        is_hwnd_visible,
                        set_hwnd_show,
                    );
                }
                "TrayDummySearchControl" if is_primary => {
                    tracker.sync_target(
                        child as usize,
                        TaskbarElement::Search,
                        cfg.hide_search,
                        is_hwnd_visible,
                        set_hwnd_show,
                    );
                }
                "TrayButton" if is_primary => {
                    let text = window_text(child);
                    if let Some(elem) = classify_tray_button(&text, tray_btn_idx, seen_search) {
                        if elem == TaskbarElement::Search {
                            seen_search = true;
                        }
                        tracker.sync_target(
                            child as usize,
                            elem,
                            elem.should_hide(cfg),
                            is_hwnd_visible,
                            set_hwnd_show,
                        );
                    }
                    tray_btn_idx += 1;
                }
                "TrayNotifyWnd" if is_primary => {
                    sync_notify_area(child, cfg, tracker);
                }
                _ => {}
            }
        }
    }

    /// Applies centering and reversible element hiding across all live taskbar windows.
    pub fn apply_taskbar_layout(cfg: &TaskbarConfig) {
        let taskbars = collect_taskbar_hwnds();
        if let Ok(mut guard) = tracker().lock() {
            guard.prune_dead(is_hwnd_valid);
            guard.restore_unwanted(cfg, is_hwnd_valid, set_hwnd_show);
            for &(tray, is_primary) in &taskbars {
                sync_visibility_for_tray(tray, is_primary, cfg, &mut guard);
            }
        }
        for (tray, _) in taskbars {
            sync_center_for_tray(tray, cfg.center_icons);
        }
    }

    /// Restores every taskbar element hidden by Vela and resets all tasklists to X=0.
    pub fn restore_taskbar_layout() {
        if let Ok(mut guard) = tracker().lock() {
            guard.prune_dead(is_hwnd_valid);
            guard.restore_all(is_hwnd_valid, set_hwnd_show);
        }
        for (tray, _) in collect_taskbar_hwnds() {
            sync_center_for_tray(tray, false);
        }
    }

    /// Evicts stale Explorer HWNDs after `TaskbarCreated` before re-applying layout.
    pub fn on_taskbar_created() {
        if let Ok(mut guard) = tracker().lock() {
            guard.prune_dead(is_hwnd_valid);
        }
    }
}

#[cfg(windows)]
pub use imp::{apply_taskbar_layout, on_taskbar_created, restore_taskbar_layout};

#[cfg(not(windows))]
pub fn apply_taskbar_layout(_cfg: &TaskbarConfig) {}

#[cfg(not(windows))]
pub fn restore_taskbar_layout() {}

#[cfg(not(windows))]
pub fn on_taskbar_created() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_real_win10_metrics_clamps_bounds_and_skips_vertical() {
        // Real Win10 1920x1080 probe: sw=96..1707, pad=3 (min_l=99, list=96), icon_w=441 (max_r=540).
        let tray = (0, 1040, 1920, 1080);
        let sw = (96, 1040, 1707, 1080);
        let list_initial = (96, 1040, 1707, 1080);
        let target = compute_centered_tasklist_x(tray, sw, list_initial, Some((99, 540)));
        assert_eq!(target, Some(640));

        // Idempotent after shifting MSTaskListWClass by +640: no jitter / no SetWindowPos.
        let list_shifted = (96 + 640, 1040, 1707 + 640, 1080);
        let shifted_target =
            compute_centered_tasklist_x(tray, sw, list_shifted, Some((99 + 640, 540 + 640)));
        assert_eq!(shifted_target, Some(640));
        assert!(!needs_reposition(640, 640));
        assert!(!needs_reposition(639, 640));
        assert!(needs_reposition(638, 640));

        // Too many open icons wider than sw -> clamped safely to 0 (left-aligned, no overlap).
        let wide_target = compute_centered_tasklist_x(tray, sw, list_initial, Some((99, 1750)));
        assert_eq!(wide_target, Some(0));

        // Narrow right edge near TrayNotifyWnd -> clamped to max_x = sw_w - content_w - pad.
        let right_sw = (96, 1040, 800, 1080);
        let clamped_right =
            compute_centered_tasklist_x(tray, right_sw, list_initial, Some((99, 540)));
        assert_eq!(clamped_right, Some(704 - 441 - 3));

        // Vertical taskbar (height > width) and empty icon span are skipped.
        assert_eq!(
            compute_centered_tasklist_x(
                (0, 0, 62, 1080),
                (0, 48, 62, 900),
                (0, 48, 62, 900),
                Some((0, 44))
            ),
            None
        );
        assert_eq!(
            compute_centered_tasklist_x(tray, sw, list_initial, None),
            None
        );
    }

    #[test]
    fn filters_msaa_roles_and_classifies_en_vi_tray_buttons() {
        assert!(is_taskbar_icon_role(43, 49, 40));
        assert!(is_taskbar_icon_role(56, 49, 40));
        assert!(is_taskbar_icon_role(57, 49, 40));
        assert!(!is_taskbar_icon_role(59, 49, 40)); // trailing whitespace slot
        assert!(!is_taskbar_icon_role(43, 0, 0)); // hidden duplicate

        assert_eq!(
            classify_tray_button("Type here to search", 0, false),
            Some(TaskbarElement::Search)
        );
        assert_eq!(
            classify_tray_button("Nhập vào đây để tìm kiếm", 0, false),
            Some(TaskbarElement::Search)
        );
        assert_eq!(
            classify_tray_button("Task View", 1, true),
            Some(TaskbarElement::TaskView)
        );
        assert_eq!(
            classify_tray_button("Xem tác vụ", 0, false),
            Some(TaskbarElement::TaskView)
        );
        assert_eq!(
            classify_tray_button("", 0, false),
            Some(TaskbarElement::Search)
        );
        assert_eq!(
            classify_tray_button("", 1, true),
            Some(TaskbarElement::TaskView)
        );
    }

    #[test]
    fn hidden_tracker_never_shows_originally_hidden_controls() {
        let mut tracker = HiddenTracker::new();
        let mut calls = Vec::new();

        // Visible Start button gets hidden and tracked.
        tracker.sync_target(
            101,
            TaskbarElement::StartButton,
            true,
            |_| true,
            |h, s| calls.push((h, s)),
        );
        // Originally hidden control (e.g. TrayDummySearchControl) must NEVER be tracked or shown.
        tracker.sync_target(
            202,
            TaskbarElement::Search,
            true,
            |_| false,
            |h, s| calls.push((h, s)),
        );
        assert_eq!(calls, vec![(101, false)]);
        assert!(tracker.contains(101));
        assert!(!tracker.contains(202));

        // Toggling Search off must NOT call SW_SHOW on 202.
        tracker.sync_target(
            202,
            TaskbarElement::Search,
            false,
            |_| false,
            |h, s| calls.push((h, s)),
        );
        assert_eq!(calls, vec![(101, false)]);

        // Dead HWND is pruned cleanly; live tracked HWND is restored on restore_all.
        tracker.sync_target(
            303,
            TaskbarElement::Clock,
            true,
            |_| true,
            |h, s| calls.push((h, s)),
        );
        tracker.prune_dead(|h| h != 303);
        assert_eq!(tracker.len(), 1);

        let mut restored = Vec::new();
        tracker.restore_all(|_| true, |h, s| restored.push((h, s)));
        assert_eq!(restored, vec![(101, true)]);
        assert_eq!(tracker.len(), 0);
    }
}
