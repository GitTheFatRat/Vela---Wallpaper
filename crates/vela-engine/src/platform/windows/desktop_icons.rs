//! Safe show/hide controller for Windows native desktop icons (`SysListView32` `FolderView`).
//!
//! Only touches the `SysListView32` child inside `SHELLDLL_DefView` (supporting both Windows 10
//! sibling `WorkerW` and Windows 11 24H2+ `Progman` child). Never modifies `Progman`,
//! `SHELLDLL_DefView`, or Vela's wallpaper `WorkerW`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopIconAction {
    None,
    Hide(usize),
    Show(usize),
}

/// Tracks whether Vela hid the native `SysListView32` so teardown never re-enables icons that
/// were already hidden by the user in Windows settings.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DesktopIconVisibilityState {
    hidden_by_vela: Option<usize>,
}

impl DesktopIconVisibilityState {
    pub fn apply(
        &mut self,
        want_hide: bool,
        current_hwnd: Option<usize>,
        is_visible: bool,
    ) -> DesktopIconAction {
        if want_hide {
            let Some(hwnd) = current_hwnd.filter(|&h| h != 0) else {
                return DesktopIconAction::None;
            };
            if self.hidden_by_vela == Some(hwnd) {
                return DesktopIconAction::None;
            }
            if is_visible {
                self.hidden_by_vela = Some(hwnd);
                return DesktopIconAction::Hide(hwnd);
            }
            return DesktopIconAction::None;
        }
        if let Some(hwnd) = self.hidden_by_vela.take() {
            return DesktopIconAction::Show(hwnd);
        }
        DesktopIconAction::None
    }

    pub fn restore(&mut self) -> DesktopIconAction {
        self.hidden_by_vela
            .take()
            .map(DesktopIconAction::Show)
            .unwrap_or(DesktopIconAction::None)
    }

    pub fn on_taskbar_created(&mut self) {
        self.hidden_by_vela = None;
    }

    #[cfg(test)]
    pub fn hidden_handle(&self) -> Option<usize> {
        self.hidden_by_vela
    }
}

#[cfg(windows)]
mod imp {
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, FindWindowExW, GetClassNameW, IsWindow, IsWindowVisible, ShowWindow, SW_HIDE,
        SW_SHOW,
    };

    use super::{DesktopIconAction, DesktopIconVisibilityState};

    static ICON_STATE: Mutex<DesktopIconVisibilityState> = Mutex::new(DesktopIconVisibilityState {
        hidden_by_vela: None,
    });
    static WANT_HIDE: AtomicBool = AtomicBool::new(false);

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 64];
        // SAFETY: `hwnd` is a valid enumerated window handle; `buf` is writable UTF-16 memory.
        #[allow(unsafe_code)]
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn find_defview_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: Caller passes a valid mutable `Option<HWND>` pointer for synchronous traversal.
        let found = unsafe { &mut *(lparam as *mut Option<HWND>) };
        let cls = class_name(hwnd);
        if cls != "Progman" && cls != "WorkerW" {
            return 1;
        }
        let defview_cls = utf16_null("SHELLDLL_DefView");
        // SAFETY: `hwnd` is valid and `defview_cls` is null-terminated UTF-16.
        let defview = unsafe { FindWindowExW(hwnd, null_mut(), defview_cls.as_ptr(), null()) };
        if !defview.is_null() {
            *found = Some(defview);
            return 0;
        }
        1
    }

    fn find_desktop_listview_hwnd() -> Option<HWND> {
        let mut defview: Option<HWND> = None;
        // SAFETY: `defview` stays valid across synchronous `EnumWindows`.
        #[allow(unsafe_code)]
        unsafe {
            let _ = EnumWindows(
                Some(find_defview_proc),
                (&mut defview as *mut Option<HWND>) as LPARAM,
            );
        }
        let defview = defview?;
        let lv_cls = utf16_null("SysListView32");
        // SAFETY: `defview` is a live `SHELLDLL_DefView` handle; `lv_cls` is null-terminated.
        #[allow(unsafe_code)]
        let listview = unsafe { FindWindowExW(defview, null_mut(), lv_cls.as_ptr(), null()) };
        (!listview.is_null()).then_some(listview)
    }

    fn execute_action(action: DesktopIconAction) {
        match action {
            DesktopIconAction::None => {}
            DesktopIconAction::Hide(hwnd) => {
                // SAFETY: Only hides `SysListView32` (`FolderView`) when valid and previously visible.
                #[allow(unsafe_code)]
                unsafe {
                    if IsWindow(hwnd as HWND) != 0 {
                        let _ = ShowWindow(hwnd as HWND, SW_HIDE);
                    }
                }
            }
            DesktopIconAction::Show(hwnd) => {
                // SAFETY: Only restores the exact `SysListView32` handle previously hidden by Vela.
                #[allow(unsafe_code)]
                unsafe {
                    if IsWindow(hwnd as HWND) != 0 {
                        let _ = ShowWindow(hwnd as HWND, SW_SHOW);
                    }
                }
            }
        }
    }

    pub fn sync_native_desktop_icons(want_hide: bool) {
        WANT_HIDE.store(want_hide, Ordering::Release);
        let lv = find_desktop_listview_hwnd();
        let is_visible = lv.is_some_and(|hwnd| {
            // SAFETY: Queries visibility of the live `SysListView32` handle.
            #[allow(unsafe_code)]
            let vis = unsafe { IsWindowVisible(hwnd) };
            vis != 0
        });
        let action = ICON_STATE
            .lock()
            .map(|mut st| st.apply(want_hide, lv.map(|h| h as usize), is_visible))
            .unwrap_or(DesktopIconAction::None);
        execute_action(action);
    }

    pub fn restore_native_desktop_icons() {
        WANT_HIDE.store(false, Ordering::Release);
        let action = ICON_STATE
            .lock()
            .map(|mut st| st.restore())
            .unwrap_or(DesktopIconAction::None);
        execute_action(action);
    }

    pub fn on_taskbar_created() {
        if let Ok(mut st) = ICON_STATE.lock() {
            st.on_taskbar_created();
        }
        if WANT_HIDE.load(Ordering::Acquire) {
            sync_native_desktop_icons(true);
        }
    }
}

#[cfg(windows)]
pub use imp::{on_taskbar_created, restore_native_desktop_icons, sync_native_desktop_icons};

#[cfg(not(windows))]
pub fn sync_native_desktop_icons(_want_hide: bool) {}
#[cfg(not(windows))]
pub fn restore_native_desktop_icons() {}
#[cfg(not(windows))]
pub fn on_taskbar_created() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_shows_icons_that_were_originally_hidden() {
        let mut st = DesktopIconVisibilityState::default();
        assert_eq!(
            st.apply(true, Some(0x1012A), false),
            DesktopIconAction::None
        );
        assert_eq!(st.hidden_handle(), None);
        assert_eq!(
            st.apply(false, Some(0x1012A), false),
            DesktopIconAction::None
        );
        assert_eq!(st.restore(), DesktopIconAction::None);
    }

    #[test]
    fn hides_visible_icons_and_restores_only_same_handle() {
        let mut st = DesktopIconVisibilityState::default();
        assert_eq!(
            st.apply(true, Some(0x1012A), true),
            DesktopIconAction::Hide(0x1012A)
        );
        assert_eq!(st.hidden_handle(), Some(0x1012A));
        // Repeated hide on the same handle is a no-op.
        assert_eq!(
            st.apply(true, Some(0x1012A), false),
            DesktopIconAction::None
        );
        // Disable restores the exact handle Vela hid.
        assert_eq!(
            st.apply(false, Some(0x1012A), false),
            DesktopIconAction::Show(0x1012A)
        );
        assert_eq!(st.hidden_handle(), None);
        // Second restore is a no-op.
        assert_eq!(st.restore(), DesktopIconAction::None);
    }

    #[test]
    fn taskbar_created_clears_stale_handle_before_reapplying() {
        let mut st = DesktopIconVisibilityState::default();
        assert_eq!(
            st.apply(true, Some(100), true),
            DesktopIconAction::Hide(100)
        );
        st.on_taskbar_created();
        assert_eq!(st.hidden_handle(), None);
        assert_eq!(
            st.apply(true, Some(200), true),
            DesktopIconAction::Hide(200)
        );
        assert_eq!(st.restore(), DesktopIconAction::Show(200));
    }
}
