//! Pure Win32 System Tray icon and popup menu running on a blocking `GetMessageW` thread.
//!
//! Uses a hidden unowned top-level `WS_POPUP` / `WS_EX_TOOLWINDOW` window (NOT `HWND_MESSAGE`)
//! so Explorer `TaskbarCreated` broadcasts arrive and automatically re-register the tray icon.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use vela_core::config::Language;
use vela_core::i18n::Catalog;
use vela_core::ipc::EngineState;

use crate::daemon::DaemonCmd;
use crate::shell::TrayAction;

pub const TRAY_CMD_OPEN_UI: u32 = 1001;
pub const TRAY_CMD_TOGGLE_PAUSE: u32 = 1002;
pub const TRAY_CMD_NEXT_WALLPAPER: u32 = 1003;
pub const TRAY_CMD_RESTORE_WALLPAPER: u32 = 1004;
pub const TRAY_CMD_QUIT: u32 = 1005;

/// Maps a tray menu action to its Win32 popup command ID.
#[cfg(test)]
pub fn tray_menu_command_id(action: TrayAction) -> u32 {
    match action {
        TrayAction::OpenUi => TRAY_CMD_OPEN_UI,
        TrayAction::TogglePause => TRAY_CMD_TOGGLE_PAUSE,
        TrayAction::NextWallpaper => TRAY_CMD_NEXT_WALLPAPER,
        TrayAction::RestoreWindowsWallpaper => TRAY_CMD_RESTORE_WALLPAPER,
        TrayAction::Quit => TRAY_CMD_QUIT,
        TrayAction::ToggleMute => 1006,
    }
}

/// Maps a Win32 popup command ID back to a `TrayAction`.
pub fn tray_action_from_command_id(id: u32) -> Option<TrayAction> {
    match id {
        TRAY_CMD_OPEN_UI => Some(TrayAction::OpenUi),
        TRAY_CMD_TOGGLE_PAUSE => Some(TrayAction::TogglePause),
        TRAY_CMD_NEXT_WALLPAPER => Some(TrayAction::NextWallpaper),
        TRAY_CMD_RESTORE_WALLPAPER => Some(TrayAction::RestoreWindowsWallpaper),
        TRAY_CMD_QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

/// Returns localized `(command_id, label)` entries for the tray context menu.
pub fn tray_menu_entries(language: Language, paused: bool) -> Vec<(u32, String)> {
    let catalog = Catalog::load_default(language)
        .or_else(|_| Catalog::load_default(Language::En))
        .unwrap_or_else(|_| unreachable!());
    let pause_key = if paused { "tray.resume" } else { "tray.pause" };
    vec![
        (TRAY_CMD_OPEN_UI, catalog.t("tray.open_ui").to_string()),
        (TRAY_CMD_TOGGLE_PAUSE, catalog.t(pause_key).to_string()),
        (TRAY_CMD_NEXT_WALLPAPER, catalog.t("tray.next").to_string()),
        (
            TRAY_CMD_RESTORE_WALLPAPER,
            catalog.t("tray.restore_wallpaper").to_string(),
        ),
        (TRAY_CMD_QUIT, catalog.t("tray.quit").to_string()),
    ]
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;
    use std::thread::{self, JoinHandle};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetMessageW, KillTimer, LoadIconW, PostMessageW,
        PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
        TrackPopupMenu, TranslateMessage, UnregisterClassW, IDI_APPLICATION, MF_SEPARATOR,
        MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL,
        WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    use super::*;

    const TRAY_CLASS_NAME: &str = "VelaSystemTrayWindow";
    const TRAY_CALLBACK_MSG: u32 = WM_APP + 42;
    const TRAY_SYNC_TASKBAR_MSG: u32 = WM_APP + 43;
    const TIMER_TASKBAR_ACCENT_ID: usize = 77;
    const TIMER_TASKBAR_ACCENT_MS: u32 = 350;
    const TRAY_ICON_UID: u32 = 1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const WM_DISPLAYCHANGE: u32 = 0x007E;

    struct TrayContext {
        cmd_tx: Sender<DaemonCmd>,
        shared: Arc<Mutex<EngineState>>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
    }

    static TRAY_LANG: AtomicU8 = AtomicU8::new(0); // 0 = En, 1 = Vi
    static TRAY_TASKBAR_MSG: AtomicU32 = AtomicU32::new(0);
    static TRAY_HWND: AtomicUsize = AtomicUsize::new(0);
    static TRAY_CTX: StdMutex<Option<TrayContext>> = StdMutex::new(None);
    static TRAY_SHUTDOWN: AtomicBool = AtomicBool::new(false);
    static DISPLAY_CHANGED: AtomicBool = AtomicBool::new(false);

    /// Returns true once when Explorer/Windows reported `WM_DISPLAYCHANGE` (monitor hotplug/resize).
    pub fn take_display_changed() -> bool {
        DISPLAY_CHANGED.swap(false, Ordering::AcqRel)
    }

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn spawn_vela_ui() {
        let exe_path = if crate::self_hosts_ui() {
            std::env::current_exe()
                .ok()
                .unwrap_or_else(|| "Vela.exe".into())
        } else {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .map(|dir| dir.join("vela-ui.exe"))
                .unwrap_or_else(|| "vela-ui.exe".into())
        };
        let mut cmd = Command::new(exe_path);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.spawn();
    }

    fn make_notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
        // SAFETY: Zero-initializing the anonymous union in `NOTIFYICONDATAW` is valid for Win32.
        #[allow(unsafe_code)]
        let anonymous = unsafe { std::mem::zeroed() };
        // SAFETY: Standard Win32 stock icon handle; does not need destruction.
        #[allow(unsafe_code)]
        let icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
        let mut tip = [0u16; 128];
        for (i, ch) in "Vela".encode_utf16().take(tip.len() - 1).enumerate() {
            tip[i] = ch;
        }
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY_CALLBACK_MSG,
            hIcon: icon,
            szTip: tip,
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
        }
    }

    fn add_tray_icon(hwnd: HWND) {
        let data = make_notify_data(hwnd);
        // SAFETY: `data.cbSize` matches `NOTIFYICONDATAW` size and `hwnd` is live.
        #[allow(unsafe_code)]
        let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
    }

    fn delete_tray_icon(hwnd: HWND) {
        let data = make_notify_data(hwnd);
        // SAFETY: `data.cbSize` matches `NOTIFYICONDATAW` size.
        #[allow(unsafe_code)]
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    fn dispatch_tray_action(action: TrayAction) {
        if action == TrayAction::OpenUi {
            spawn_vela_ui();
            return;
        }
        let guard = TRAY_CTX.lock().ok();
        let Some(ctx) = guard.as_ref().and_then(|g| g.as_ref()) else {
            return;
        };
        match action {
            TrayAction::TogglePause => {
                let next_paused = if let Ok(mut st) = ctx.shared.lock() {
                    st.paused = !st.paused;
                    st.paused
                } else {
                    true
                };
                let _ = ctx.cmd_tx.send(DaemonCmd::SetPaused(next_paused));
            }
            TrayAction::NextWallpaper => {
                let _ = ctx.cmd_tx.send(DaemonCmd::NextWallpaper);
            }
            TrayAction::RestoreWindowsWallpaper => {
                if let Ok(mut st) = ctx.shared.lock() {
                    st.active_wallpapers.clear();
                }
                let _ = ctx.cmd_tx.send(DaemonCmd::RestoreDefaultWallpaper);
            }
            TrayAction::Quit => {
                TRAY_SHUTDOWN.store(true, Ordering::Relaxed);
                let _ = ctx.cmd_tx.send(DaemonCmd::Shutdown);
            }
            TrayAction::OpenUi | TrayAction::ToggleMute => {}
        }
        (ctx.wake_fn)();
    }

    /// Dynamically updates the tray popup menu language without restarting `vela-engine`.
    pub fn set_tray_language(language: Language) {
        let code = match language {
            Language::En => 0,
            Language::Vi => 1,
        };
        TRAY_LANG.store(code, Ordering::Relaxed);
    }

    /// Reads the currently active tray popup menu language.
    pub fn current_tray_language() -> Language {
        if TRAY_LANG.load(Ordering::Relaxed) == 1 {
            Language::Vi
        } else {
            Language::En
        }
    }

    fn show_context_menu(hwnd: HWND) {
        let language = current_tray_language();
        let paused = {
            let guard = TRAY_CTX.lock().ok();
            match guard.as_ref().and_then(|g| g.as_ref()) {
                Some(ctx) => ctx.shared.lock().map(|s| s.paused).unwrap_or(false),
                None => false,
            }
        };
        // SAFETY: Creates a temporary Win32 popup menu destroyed before returning.
        #[allow(unsafe_code)]
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        for (id, label) in tray_menu_entries(language, paused) {
            if id == TRAY_CMD_QUIT {
                // SAFETY: Appends menu separator to live `menu`.
                #[allow(unsafe_code)]
                let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, null()) };
            }
            let wide = utf16_null(&label);
            // SAFETY: `wide` is null-terminated UTF-16 valid during `AppendMenuW`.
            #[allow(unsafe_code)]
            let _ = unsafe { AppendMenuW(menu, MF_STRING, id as usize, wide.as_ptr()) };
        }
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: Writes cursor position into valid stack `pt`.
        #[allow(unsafe_code)]
        let _ = unsafe { GetCursorPos(&mut pt) };
        // SAFETY: Required by Win32 so clicking outside closes the tray menu cleanly.
        #[allow(unsafe_code)]
        let _ = unsafe { SetForegroundWindow(hwnd) };
        // SAFETY: Shows modal popup menu and returns selected command ID directly.
        #[allow(unsafe_code)]
        let chosen = unsafe {
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                hwnd,
                null(),
            )
        };
        // SAFETY: Releases menu resource created above.
        #[allow(unsafe_code)]
        let _ = unsafe { DestroyMenu(menu) };
        // SAFETY: Completes the tray menu focus cycle per Win32 docs.
        #[allow(unsafe_code)]
        let _ = unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };

        if let Some(action) = tray_action_from_command_id(chosen as u32) {
            dispatch_tray_action(action);
        }
    }

    /// Signals the tray tool window thread to start or stop the taskbar keep-alive timer.
    pub fn post_taskbar_sync_message() {
        let hwnd = TRAY_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: Posts custom app message to the live hidden tray window.
            #[allow(unsafe_code)]
            let _ = unsafe { PostMessageW(hwnd as HWND, TRAY_SYNC_TASKBAR_MSG, 0, 0) };
        }
    }

    // SAFETY: Standard Win32 window procedure registered for the hidden tray tool window.
    #[allow(unsafe_code)]
    unsafe extern "system" fn tray_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let tb_msg = TRAY_TASKBAR_MSG.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            add_tray_icon(hwnd);
            crate::platform::windows::taskbar_accent::reapply_taskbar_accent();
            return 0;
        }
        match msg {
            TRAY_CALLBACK_MSG => {
                let evt = (lparam as u32) & 0xFFFF;
                if evt == WM_LBUTTONDBLCLK {
                    spawn_vela_ui();
                } else if evt == WM_RBUTTONUP || evt == WM_CONTEXTMENU {
                    show_context_menu(hwnd);
                }
                0
            }
            TRAY_SYNC_TASKBAR_MSG => {
                if crate::platform::windows::taskbar_accent::is_taskbar_effect_active() {
                    let _ = unsafe {
                        SetTimer(hwnd, TIMER_TASKBAR_ACCENT_ID, TIMER_TASKBAR_ACCENT_MS, None)
                    };
                    crate::platform::windows::taskbar_accent::reapply_taskbar_accent();
                } else {
                    let _ = unsafe { KillTimer(hwnd, TIMER_TASKBAR_ACCENT_ID) };
                    crate::platform::windows::taskbar_accent::restore_all_taskbars();
                }
                0
            }
            WM_TIMER if wparam == TIMER_TASKBAR_ACCENT_ID => {
                crate::platform::windows::taskbar_accent::reapply_taskbar_accent();
                0
            }
            WM_DISPLAYCHANGE => {
                DISPLAY_CHANGED.store(true, Ordering::Release);
                if let Ok(guard) = TRAY_CTX.lock() {
                    if let Some(ref ctx) = *guard {
                        (ctx.wake_fn)();
                    }
                }
                0
            }
            WM_CLOSE => {
                let _ = unsafe { KillTimer(hwnd, TIMER_TASKBAR_ACCENT_ID) };
                crate::platform::windows::taskbar_accent::restore_all_taskbars();
                delete_tray_icon(hwnd);
                let _ = unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                let _ = unsafe { KillTimer(hwnd, TIMER_TASKBAR_ACCENT_ID) };
                delete_tray_icon(hwnd);
                unsafe { PostQuitMessage(0) };
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn run_tray_loop(hinstance_val: usize) {
        let hinstance = hinstance_val as *mut core::ffi::c_void;
        let tb_name = utf16_null("TaskbarCreated");
        // SAFETY: Null-terminated UTF-16 string.
        #[allow(unsafe_code)]
        let tb_msg = unsafe { RegisterWindowMessageW(tb_name.as_ptr()) };
        TRAY_TASKBAR_MSG.store(tb_msg, Ordering::Relaxed);

        let class_name = utf16_null(TRAY_CLASS_NAME);
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(tray_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        // SAFETY: `wc` and `class_name` remain alive during registration.
        #[allow(unsafe_code)]
        let _ = unsafe { RegisterClassW(&wc) };

        let title = utf16_null("VelaTray");
        // SAFETY: Hidden unowned top-level `WS_POPUP` tool window receives `TaskbarCreated`.
        #[allow(unsafe_code)]
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                hinstance,
                null(),
            )
        };
        if hwnd.is_null() {
            return;
        }
        TRAY_HWND.store(hwnd as usize, Ordering::Release);
        add_tray_icon(hwnd);
        if crate::platform::windows::taskbar_accent::is_taskbar_effect_active() {
            // SAFETY: Starts keep-alive timer on the tray window if taskbar effect was enabled before launch.
            #[allow(unsafe_code)]
            let _ =
                unsafe { SetTimer(hwnd, TIMER_TASKBAR_ACCENT_ID, TIMER_TASKBAR_ACCENT_MS, None) };
        }

        // SAFETY: `MSG` is a plain Win32 POD struct initialized by `GetMessageW`.
        #[allow(unsafe_code)]
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: Blocking wait on thread message queue (~0% CPU while idle).
            #[allow(unsafe_code)]
            let res = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if res <= 0 {
                break;
            }
            // SAFETY: Dispatches message retrieved from `GetMessageW`.
            #[allow(unsafe_code)]
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        delete_tray_icon(hwnd);
        TRAY_HWND.store(0, Ordering::Release);
        // SAFETY: Unregisters class owned by this thread once window is destroyed.
        #[allow(unsafe_code)]
        let _ = unsafe { UnregisterClassW(class_name.as_ptr(), hinstance) };
    }

    pub struct SystemTrayGuard {
        thread: Option<JoinHandle<()>>,
    }

    impl SystemTrayGuard {
        pub fn spawn(
            cmd_tx: Sender<DaemonCmd>,
            shared: Arc<Mutex<EngineState>>,
            language: Language,
            wake_fn: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            TRAY_SHUTDOWN.store(false, Ordering::Relaxed);
            set_tray_language(language);
            if let Ok(mut slot) = TRAY_CTX.lock() {
                *slot = Some(TrayContext {
                    cmd_tx,
                    shared,
                    wake_fn,
                });
            }
            // SAFETY: Null returns the current executable module handle.
            #[allow(unsafe_code)]
            let hinstance = unsafe { GetModuleHandleW(null()) } as usize;
            let handle = thread::spawn(move || run_tray_loop(hinstance));
            Self {
                thread: Some(handle),
            }
        }
    }

    impl Drop for SystemTrayGuard {
        fn drop(&mut self) {
            let hwnd = TRAY_HWND.load(Ordering::Acquire);
            if hwnd != 0 {
                // SAFETY: Signals tray thread window to remove icon, destroy itself, and quit loop.
                #[allow(unsafe_code)]
                let _ = unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            if let Ok(mut slot) = TRAY_CTX.lock() {
                *slot = None;
            }
        }
    }
}

#[cfg(all(windows, test))]
pub use imp::current_tray_language;
#[cfg(windows)]
pub use imp::{
    post_taskbar_sync_message, set_tray_language, take_display_changed, SystemTrayGuard,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_tray_command_ids_round_trip() {
        for action in [
            TrayAction::OpenUi,
            TrayAction::TogglePause,
            TrayAction::NextWallpaper,
            TrayAction::RestoreWindowsWallpaper,
            TrayAction::Quit,
        ] {
            let id = tray_menu_command_id(action);
            assert_eq!(tray_action_from_command_id(id), Some(action));
        }
        assert_eq!(tray_action_from_command_id(9999), None);
    }

    #[test]
    fn builds_localized_en_and_vi_tray_menu_labels() {
        let en_run = tray_menu_entries(Language::En, false);
        let en_pause = tray_menu_entries(Language::En, true);
        let vi_run = tray_menu_entries(Language::Vi, false);
        assert_eq!(en_run.len(), 5);
        assert_eq!(vi_run.len(), 5);
        assert_eq!(en_run[0].1, "Open Vela");
        assert_eq!(vi_run[0].1, "Mở Vela");
        assert_eq!(en_run[1].1, "Pause");
        assert_eq!(en_pause[1].1, "Resume");
        for (_, label) in en_run.into_iter().chain(vi_run) {
            assert!(!label.is_empty());
            assert!(!label.contains('!'));
        }
    }
}
