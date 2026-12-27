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
pub const TRAY_CMD_TOGGLE_MUTE: u32 = 1006;
pub const TASKBAR_CREATED_DEBOUNCE_MS: u64 = 250;

/// Encodes UTF-8 text into a fixed-size null-terminated UTF-16 buffer without splitting surrogate pairs.
pub fn encode_utf16_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    if N <= 1 {
        return out;
    }
    let limit = N - 1;
    let mut pos = 0usize;
    for ch in text.chars() {
        let needed = ch.len_utf16();
        if pos + needed > limit {
            break;
        }
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        out[pos..pos + encoded.len()].copy_from_slice(encoded);
        pos += encoded.len();
    }
    out
}

/// Decides `(retry_icon, reapply_accent)` for a `TaskbarCreated` burst while retrying failed icons.
pub fn plan_taskbar_created_action(
    icon_ok: bool,
    last_ms: Option<u64>,
    now_ms: u64,
    debounce_ms: u64,
) -> (bool, bool) {
    let outside_window = last_ms.is_none_or(|prev| now_ms.saturating_sub(prev) >= debounce_ms);
    (!icon_ok || outside_window, outside_window)
}

/// Maps a tray menu action to its Win32 popup command ID.
#[cfg(test)]
pub fn tray_menu_command_id(action: TrayAction) -> u32 {
    match action {
        TrayAction::OpenUi => TRAY_CMD_OPEN_UI,
        TrayAction::TogglePause => TRAY_CMD_TOGGLE_PAUSE,
        TrayAction::NextWallpaper => TRAY_CMD_NEXT_WALLPAPER,
        TrayAction::RestoreWindowsWallpaper => TRAY_CMD_RESTORE_WALLPAPER,
        TrayAction::Quit => TRAY_CMD_QUIT,
        TrayAction::ToggleMute => TRAY_CMD_TOGGLE_MUTE,
    }
}

/// Maps a Win32 popup command ID back to a `TrayAction`.
pub fn tray_action_from_command_id(id: u32) -> Option<TrayAction> {
    match id {
        TRAY_CMD_OPEN_UI => Some(TrayAction::OpenUi),
        TRAY_CMD_TOGGLE_PAUSE => Some(TrayAction::TogglePause),
        TRAY_CMD_NEXT_WALLPAPER => Some(TrayAction::NextWallpaper),
        TRAY_CMD_TOGGLE_MUTE => Some(TrayAction::ToggleMute),
        TRAY_CMD_RESTORE_WALLPAPER => Some(TrayAction::RestoreWindowsWallpaper),
        TRAY_CMD_QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

/// Returns localized `(command_id, label)` entries for the tray context menu.
pub fn tray_menu_entries(language: Language, paused: bool, muted: bool) -> Vec<(u32, String)> {
    let Ok(catalog) =
        Catalog::load_default(language).or_else(|_| Catalog::load_default(Language::En))
    else {
        return vec![
            (TRAY_CMD_OPEN_UI, "Open Vela".to_string()),
            (
                TRAY_CMD_TOGGLE_PAUSE,
                if paused { "Resume" } else { "Pause" }.to_string(),
            ),
            (TRAY_CMD_NEXT_WALLPAPER, "Next wallpaper".to_string()),
            (
                TRAY_CMD_TOGGLE_MUTE,
                if muted { "Unmute" } else { "Mute" }.to_string(),
            ),
            (
                TRAY_CMD_RESTORE_WALLPAPER,
                "Restore Windows wallpaper".to_string(),
            ),
            (TRAY_CMD_QUIT, "Quit".to_string()),
        ];
    };
    let pause_key = if paused { "tray.resume" } else { "tray.pause" };
    let mute_key = if muted { "tray.unmute" } else { "tray.mute" };
    vec![
        (TRAY_CMD_OPEN_UI, catalog.t("tray.open_ui").to_string()),
        (TRAY_CMD_TOGGLE_PAUSE, catalog.t(pause_key).to_string()),
        (TRAY_CMD_NEXT_WALLPAPER, catalog.t("tray.next").to_string()),
        (TRAY_CMD_TOGGLE_MUTE, catalog.t(mute_key).to_string()),
        (
            TRAY_CMD_RESTORE_WALLPAPER,
            catalog.t("tray.restore_wallpaper").to_string(),
        ),
        (TRAY_CMD_QUIT, catalog.t("tray.quit").to_string()),
    ]
}

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;
    use std::thread::{self, JoinHandle};
    use std::time::{SystemTime, UNIX_EPOCH};

    use vela_core::hotkeys::{parse_hotkey, HOTKEY_DRAWER, HOTKEY_MUTE, HOTKEY_NEXT, HOTKEY_PAUSE};
    use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    };
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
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
    const TRAY_RELOAD_HOTKEYS_MSG: u32 = WM_APP + 44;
    const TIMER_TASKBAR_ACCENT_ID: usize = 77;
    const TIMER_TASKBAR_ACCENT_MS: u32 = 350;
    const TRAY_ICON_UID: u32 = 1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const WM_DISPLAYCHANGE: u32 = 0x007E;
    const WM_HOTKEY: u32 = 0x0312;
    const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
    const WTS_SESSION_LOCK: usize = 7;
    const WTS_SESSION_UNLOCK: usize = 8;
    const HOTKEY_ID_PAUSE: i32 = 2001;
    const HOTKEY_ID_NEXT: i32 = 2002;
    const HOTKEY_ID_MUTE: i32 = 2003;
    const HOTKEY_ID_DRAWER: i32 = 2004;
    const HOTKEY_BIT_PAUSE: u8 = 1 << 0;
    const HOTKEY_BIT_NEXT: u8 = 1 << 1;
    const HOTKEY_BIT_MUTE: u8 = 1 << 2;
    const HOTKEY_BIT_DRAWER: u8 = 1 << 3;

    pub(crate) fn hotkey_bit_for_id(id: i32) -> u8 {
        match id {
            HOTKEY_ID_PAUSE => HOTKEY_BIT_PAUSE,
            HOTKEY_ID_NEXT => HOTKEY_BIT_NEXT,
            HOTKEY_ID_MUTE => HOTKEY_BIT_MUTE,
            HOTKEY_ID_DRAWER => HOTKEY_BIT_DRAWER,
            _ => 0,
        }
    }

    pub fn resolve_hotkey_action(wparam_id: i32, registered_mask: u8) -> Option<TrayAction> {
        let bit = hotkey_bit_for_id(wparam_id);
        if bit == 0 || (registered_mask & bit) == 0 {
            return None;
        }
        match wparam_id {
            HOTKEY_ID_PAUSE => Some(TrayAction::TogglePause),
            HOTKEY_ID_NEXT => Some(TrayAction::NextWallpaper),
            HOTKEY_ID_MUTE => Some(TrayAction::ToggleMute),
            _ => None,
        }
    }

    pub fn sync_hotkeys_with_ops(
        map: &BTreeMap<String, String>,
        mut unregister_fn: impl FnMut(i32),
        mut register_fn: impl FnMut(i32, vela_core::hotkeys::HotkeyBinding) -> Result<(), String>,
    ) -> (u8, Vec<(&'static str, String)>) {
        for id in [
            HOTKEY_ID_PAUSE,
            HOTKEY_ID_NEXT,
            HOTKEY_ID_MUTE,
            HOTKEY_ID_DRAWER,
        ] {
            unregister_fn(id);
        }
        let mut mask = 0u8;
        let mut seen = Vec::new();
        let mut errors = Vec::new();
        for (action, id) in [
            (HOTKEY_PAUSE, HOTKEY_ID_PAUSE),
            (HOTKEY_NEXT, HOTKEY_ID_NEXT),
            (HOTKEY_MUTE, HOTKEY_ID_MUTE),
            (HOTKEY_DRAWER, HOTKEY_ID_DRAWER),
        ] {
            let Some(raw) = map.get(action) else {
                continue;
            };
            match parse_hotkey(raw) {
                Ok(Some(binding)) => {
                    if seen.contains(&binding) {
                        errors.push((action, format!("duplicate hotkey '{raw}'")));
                        continue;
                    }
                    if let Err(err) = register_fn(id, binding) {
                        errors.push((action, format!("'{raw}': {err}")));
                    } else {
                        seen.push(binding);
                        mask |= hotkey_bit_for_id(id);
                    }
                }
                Ok(None) => {}
                Err(err) => errors.push((action, format!("'{raw}': {err}"))),
            }
        }
        (mask, errors)
    }

    struct TrayContext {
        cmd_tx: Sender<DaemonCmd>,
        shared: Arc<Mutex<EngineState>>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
    }

    static TRAY_LANG: AtomicU8 = AtomicU8::new(0); // 0 = En, 1 = Vi
    static TRAY_PORTABLE: AtomicBool = AtomicBool::new(false);
    static TRAY_TASKBAR_MSG: AtomicU32 = AtomicU32::new(0);
    static TRAY_HWND: AtomicUsize = AtomicUsize::new(0);
    static TRAY_CTX: StdMutex<Option<TrayContext>> = StdMutex::new(None);
    static TRAY_HOTKEYS: StdMutex<BTreeMap<String, String>> = StdMutex::new(BTreeMap::new());
    static REGISTERED_HOTKEY_MASK: AtomicU8 = AtomicU8::new(0);
    static WTS_REGISTERED: AtomicBool = AtomicBool::new(false);
    static TRAY_SHUTDOWN: AtomicBool = AtomicBool::new(false);
    static TRAY_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
    static TRAY_ICON_ADDED: AtomicBool = AtomicBool::new(false);
    static LAST_TASKBAR_CREATED_MS: AtomicU64 = AtomicU64::new(0);
    static HAS_TASKBAR_CREATED: AtomicBool = AtomicBool::new(false);
    static DISPLAY_CHANGED: AtomicBool = AtomicBool::new(false);

    static DRAWER_HOTKEY: StdMutex<Option<String>> = StdMutex::new(None);

    /// Returns the live hidden tray HWND (0 if not created yet).
    pub fn tray_window_handle() -> usize {
        TRAY_HWND.load(Ordering::Acquire)
    }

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
        if TRAY_PORTABLE.load(Ordering::Relaxed) {
            cmd.arg("--portable");
        }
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
        let tip: [u16; 128] = encode_utf16_fixed("Vela");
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

    fn now_epoch_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn add_tray_icon(hwnd: HWND) -> bool {
        let data = make_notify_data(hwnd);
        // SAFETY: `data.cbSize` matches `NOTIFYICONDATAW` size and `hwnd` is live.
        #[allow(unsafe_code)]
        let mut ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0;
        if !ok {
            // Update in place if Explorer still holds our icon ID after a spurious broadcast.
            // SAFETY: `data.cbSize` matches `NOTIFYICONDATAW` size and `hwnd` is live.
            #[allow(unsafe_code)]
            let modified = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0;
            ok = modified;
        }
        TRAY_ICON_ADDED.store(ok, Ordering::Release);
        ok
    }

    fn delete_tray_icon(hwnd: HWND) {
        if !TRAY_ICON_ADDED.swap(false, Ordering::AcqRel) {
            return;
        }
        let data = make_notify_data(hwnd);
        // SAFETY: `data.cbSize` matches `NOTIFYICONDATAW` size.
        #[allow(unsafe_code)]
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    fn cleanup_tray_hwnd(hwnd: HWND, restore_taskbar: bool) {
        // SAFETY: Cancels keep-alive timer owned by this tray window (no-op if already killed).
        #[allow(unsafe_code)]
        let _ = unsafe { KillTimer(hwnd, TIMER_TASKBAR_ACCENT_ID) };
        unregister_all_hotkeys(hwnd);
        if WTS_REGISTERED.swap(false, Ordering::AcqRel) {
            // SAFETY: Matches successful `WTSRegisterSessionNotification` on this HWND.
            #[allow(unsafe_code)]
            let _ = unsafe { WTSUnRegisterSessionNotification(hwnd) };
        }
        if restore_taskbar {
            crate::platform::windows::taskbar_accent::restore_all_taskbars();
        }
        crate::platform::windows::desktop_drawer::destroy_desktop_drawer();
        delete_tray_icon(hwnd);
    }

    /// Holds `shared` mutex across `cmd_tx.send` (matching IPC `send_cmd_locked`) to prevent
    /// FIFO inversion and revert clobbering between Tray/Hotkey toggles and IPC requests.
    pub fn dispatch_tray_toggle_locked<F, G, R>(
        shared: &Mutex<EngineState>,
        cmd_tx: &Sender<DaemonCmd>,
        flip: F,
        make_cmd: G,
        revert: R,
    ) -> bool
    where
        F: FnOnce(&mut EngineState) -> bool,
        G: FnOnce(bool) -> DaemonCmd,
        R: FnOnce(&mut EngineState, bool),
    {
        let Ok(mut st) = shared.lock() else {
            return false;
        };
        let next = flip(&mut st);
        if cmd_tx.send(make_cmd(next)).is_err() {
            revert(&mut st, !next);
            return false;
        }
        true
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
                if !dispatch_tray_toggle_locked(
                    &ctx.shared,
                    &ctx.cmd_tx,
                    |st| {
                        st.paused = !st.paused;
                        st.paused
                    },
                    DaemonCmd::SetPaused,
                    |st, prev| st.paused = prev,
                ) {
                    return;
                }
            }
            TrayAction::NextWallpaper => {
                if ctx.cmd_tx.send(DaemonCmd::NextWallpaper).is_err() {
                    return;
                }
            }
            TrayAction::RestoreWindowsWallpaper => {
                if let Ok(mut st) = ctx.shared.lock() {
                    let prev = std::mem::take(&mut st.active_wallpapers);
                    if ctx.cmd_tx.send(DaemonCmd::RestoreDefaultWallpaper).is_err() {
                        st.active_wallpapers = prev;
                        return;
                    }
                } else {
                    return;
                }
            }
            TrayAction::Quit => {
                TRAY_SHUTDOWN.store(true, Ordering::Relaxed);
                let _ = ctx.cmd_tx.send(DaemonCmd::Shutdown);
            }
            TrayAction::ToggleMute => {
                if !dispatch_tray_toggle_locked(
                    &ctx.shared,
                    &ctx.cmd_tx,
                    |st| {
                        st.muted = !st.muted;
                        st.muted
                    },
                    DaemonCmd::SetMuted,
                    |st, prev| st.muted = prev,
                ) {
                    return;
                }
            }
            TrayAction::OpenUi => {}
        }
        (ctx.wake_fn)();
    }

    fn unregister_all_hotkeys(hwnd: HWND) {
        REGISTERED_HOTKEY_MASK.store(0, Ordering::Release);
        for id in [
            HOTKEY_ID_PAUSE,
            HOTKEY_ID_NEXT,
            HOTKEY_ID_MUTE,
            HOTKEY_ID_DRAWER,
        ] {
            crate::platform::windows::shell_win32::unregister_hotkey(hwnd as usize, id);
        }
    }

    fn sync_hotkeys_on_hwnd(hwnd: HWND) {
        let mut map = TRAY_HOTKEYS.lock().map(|m| m.clone()).unwrap_or_default();
        if let Ok(drawer_hk) = DRAWER_HOTKEY.lock() {
            if let Some(ref hk) = *drawer_hk {
                map.insert(HOTKEY_DRAWER.to_string(), hk.clone());
            } else {
                map.remove(HOTKEY_DRAWER);
            }
        }
        let (mask, errors) = sync_hotkeys_with_ops(
            &map,
            |id| crate::platform::windows::shell_win32::unregister_hotkey(hwnd as usize, id),
            |id, binding| {
                crate::platform::windows::shell_win32::register_hotkey(hwnd as usize, id, binding)
            },
        );
        REGISTERED_HOTKEY_MASK.store(mask, Ordering::Release);
        for (action, reason) in errors {
            tracing::warn!(
                action,
                reason = %reason,
                "global hotkey registration skipped or failed (may be in use by another app)"
            );
        }
    }

    /// Updates configured global hotkeys and requests the tray thread to re-register them.
    pub fn update_tray_hotkeys(hotkeys: &BTreeMap<String, String>) {
        if let Ok(mut slot) = TRAY_HOTKEYS.lock() {
            *slot = hotkeys.clone();
        }
        let hwnd = TRAY_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: Posts custom reload message to live hidden tray window.
            #[allow(unsafe_code)]
            let _ = unsafe { PostMessageW(hwnd as HWND, TRAY_RELOAD_HOTKEYS_MSG, 0, 0) };
        }
    }

    /// Updates the optional Desktop Drawer global hotkey (registered only when enabled).
    pub fn update_drawer_hotkey(hotkey: Option<String>) {
        if let Ok(mut slot) = DRAWER_HOTKEY.lock() {
            *slot = hotkey;
        }
        let hwnd = TRAY_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: Posts custom reload message to live hidden tray window.
            #[allow(unsafe_code)]
            let _ = unsafe { PostMessageW(hwnd as HWND, TRAY_RELOAD_HOTKEYS_MSG, 0, 0) };
        }
    }

    /// Sets whether tray-launched `vela-ui` should receive `--portable`.
    pub fn set_tray_portable(portable: bool) {
        TRAY_PORTABLE.store(portable, Ordering::Relaxed);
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
        let (paused, muted) = {
            let guard = TRAY_CTX.lock().ok();
            match guard.as_ref().and_then(|g| g.as_ref()) {
                Some(ctx) => ctx
                    .shared
                    .lock()
                    .map(|s| (s.paused, s.muted))
                    .unwrap_or((false, false)),
                None => (false, false),
            }
        };
        // SAFETY: Creates a temporary Win32 popup menu destroyed before returning.
        #[allow(unsafe_code)]
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        for (id, label) in tray_menu_entries(language, paused, muted) {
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
    fn handle_taskbar_created(hwnd: HWND) {
        let now_ms = now_epoch_ms();
        let last_ms = HAS_TASKBAR_CREATED
            .load(Ordering::Acquire)
            .then(|| LAST_TASKBAR_CREATED_MS.load(Ordering::Acquire));
        let icon_ok = TRAY_ICON_ADDED.load(Ordering::Acquire);
        let (retry_icon, reapply_accent) =
            plan_taskbar_created_action(icon_ok, last_ms, now_ms, TASKBAR_CREATED_DEBOUNCE_MS);
        if retry_icon {
            let _ = add_tray_icon(hwnd);
        }
        if reapply_accent {
            LAST_TASKBAR_CREATED_MS.store(now_ms, Ordering::Release);
            HAS_TASKBAR_CREATED.store(true, Ordering::Release);
            crate::platform::windows::taskbar_layout::on_taskbar_created();
            crate::platform::windows::taskbar_accent::reapply_taskbar_accent();
            crate::platform::windows::desktop_drawer::on_taskbar_created();
        }
    }

    fn register_tray_session(hwnd: HWND) {
        let _ = add_tray_icon(hwnd);
        // SAFETY: Registers this live tray window for current-session lock/unlock notifications.
        #[allow(unsafe_code)]
        let wts_ok = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) };
        if wts_ok == 0 {
            // SAFETY: Reads last error immediately after failed `WTSRegisterSessionNotification`.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            tracing::warn!(
                error = code,
                "WTSRegisterSessionNotification failed; Win+L lock pause unavailable"
            );
        }
        WTS_REGISTERED.store(wts_ok != 0, Ordering::Release);
        sync_hotkeys_on_hwnd(hwnd);
        if crate::platform::windows::taskbar_accent::is_taskbar_effect_active()
            || crate::platform::windows::desktop_drawer::is_edge_handle_timer_needed()
        {
            // SAFETY: Starts keep-alive timer on the tray window for taskbar or drawer edge handle.
            #[allow(unsafe_code)]
            let _ =
                unsafe { SetTimer(hwnd, TIMER_TASKBAR_ACCENT_ID, TIMER_TASKBAR_ACCENT_MS, None) };
        }
    }

    fn handle_wts_session_change(wparam: WPARAM) {
        if wparam == WTS_SESSION_LOCK || wparam == WTS_SESSION_UNLOCK {
            let locked = wparam == WTS_SESSION_LOCK;
            if let Ok(guard) = TRAY_CTX.lock() {
                if let Some(ref ctx) = *guard {
                    let _ = ctx.cmd_tx.send(DaemonCmd::SessionLocked(locked));
                    (ctx.wake_fn)();
                }
            }
        }
    }

    fn run_tray_message_pump() {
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
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn tray_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let tb_msg = TRAY_TASKBAR_MSG.load(Ordering::Acquire);
        if tb_msg != 0 && msg == tb_msg {
            handle_taskbar_created(hwnd);
            return 0;
        }
        if crate::platform::windows::desktop_drawer::handle_drawer_wnd_message(msg, wparam) {
            let need_timer = crate::platform::windows::taskbar_accent::is_taskbar_effect_active()
                || crate::platform::windows::desktop_drawer::is_edge_handle_timer_needed();
            if need_timer {
                let _ = unsafe {
                    SetTimer(hwnd, TIMER_TASKBAR_ACCENT_ID, TIMER_TASKBAR_ACCENT_MS, None)
                };
            } else {
                let _ = unsafe { KillTimer(hwnd, TIMER_TASKBAR_ACCENT_ID) };
            }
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
                    if !crate::platform::windows::desktop_drawer::is_edge_handle_timer_needed() {
                        let _ = unsafe { KillTimer(hwnd, TIMER_TASKBAR_ACCENT_ID) };
                    }
                    crate::platform::windows::taskbar_accent::restore_all_taskbars();
                }
                0
            }
            WM_TIMER if wparam == TIMER_TASKBAR_ACCENT_ID => {
                crate::platform::windows::taskbar_accent::reapply_taskbar_accent();
                crate::platform::windows::desktop_drawer::refresh_edge_handle_visibility();
                0
            }
            WM_DISPLAYCHANGE => {
                DISPLAY_CHANGED.store(true, Ordering::Release);
                crate::platform::windows::desktop_drawer::on_display_change();
                if let Ok(guard) = TRAY_CTX.lock() {
                    if let Some(ref ctx) = *guard {
                        (ctx.wake_fn)();
                    }
                }
                0
            }
            TRAY_RELOAD_HOTKEYS_MSG => {
                sync_hotkeys_on_hwnd(hwnd);
                0
            }
            WM_HOTKEY => {
                let mask = REGISTERED_HOTKEY_MASK.load(Ordering::Acquire);
                if wparam as i32 == HOTKEY_ID_DRAWER && (mask & HOTKEY_BIT_DRAWER) != 0 {
                    crate::platform::windows::desktop_drawer::toggle_drawer_on_thread();
                } else if let Some(act) = resolve_hotkey_action(wparam as i32, mask) {
                    dispatch_tray_action(act);
                }
                0
            }
            WM_WTSSESSION_CHANGE => {
                handle_wts_session_change(wparam);
                0
            }
            WM_CLOSE => {
                cleanup_tray_hwnd(hwnd, true);
                let _ = unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                cleanup_tray_hwnd(hwnd, false);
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
        TRAY_TASKBAR_MSG.store(tb_msg, Ordering::Release);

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
        if TRAY_STOP_REQUESTED.load(Ordering::Acquire) {
            // SAFETY: Drop raced ahead of window creation; destroy immediately without registering resources.
            #[allow(unsafe_code)]
            let _ = unsafe { DestroyWindow(hwnd) };
            TRAY_HWND.store(0, Ordering::Release);
            // SAFETY: Unregisters class owned by this thread once window is destroyed.
            #[allow(unsafe_code)]
            let _ = unsafe { UnregisterClassW(class_name.as_ptr(), hinstance) };
            return;
        }
        register_tray_session(hwnd);
        run_tray_message_pump();
        cleanup_tray_hwnd(hwnd, false);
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
            TRAY_STOP_REQUESTED.store(false, Ordering::Release);
            TRAY_ICON_ADDED.store(false, Ordering::Release);
            HAS_TASKBAR_CREATED.store(false, Ordering::Release);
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
            TRAY_STOP_REQUESTED.store(true, Ordering::Release);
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
pub use imp::{
    current_tray_language, dispatch_tray_toggle_locked, resolve_hotkey_action,
    sync_hotkeys_with_ops,
};
#[cfg(windows)]
pub use imp::{
    post_taskbar_sync_message, set_tray_language, set_tray_portable, take_display_changed,
    tray_window_handle, update_drawer_hotkey, update_tray_hotkeys, SystemTrayGuard,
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
            TrayAction::ToggleMute,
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
        let en_run = tray_menu_entries(Language::En, false, false);
        let en_pause = tray_menu_entries(Language::En, true, true);
        let vi_run = tray_menu_entries(Language::Vi, false, false);
        assert_eq!(en_run.len(), 6);
        assert_eq!(vi_run.len(), 6);
        assert_eq!(en_run[0].1, "Open Vela");
        assert_eq!(vi_run[0].1, "Mở Vela");
        assert_eq!(en_run[1].1, "Pause");
        assert_eq!(en_pause[1].1, "Resume");
        assert_eq!(en_run[3].1, "Mute");
        assert_eq!(en_pause[3].1, "Unmute");
        let vi_pause = tray_menu_entries(Language::Vi, true, true);
        assert_ne!(vi_run[1].1, vi_pause[1].1);
        assert_ne!(vi_run[3].1, vi_pause[3].1);
        set_tray_language(Language::Vi);
        assert_eq!(current_tray_language(), Language::Vi);
        set_tray_language(Language::En);
        assert_eq!(current_tray_language(), Language::En);
        for (_, label) in en_run.into_iter().chain(vi_run).chain(vi_pause) {
            assert!(!label.is_empty());
            assert!(!label.contains('!'));
        }
    }

    #[cfg(windows)]
    #[test]
    fn sl_r10_hotkey_sync_conflict_remap_and_stale_wm_hotkey_guard() {
        use std::collections::BTreeMap;
        use vela_core::hotkeys::{HOTKEY_MUTE, HOTKEY_NEXT, HOTKEY_PAUSE};

        let mut map = BTreeMap::new();
        map.insert(HOTKEY_PAUSE.to_string(), "Ctrl+Alt+P".to_string());
        map.insert(HOTKEY_NEXT.to_string(), "Ctrl+Alt+Right".to_string());
        map.insert(HOTKEY_MUTE.to_string(), "Ctrl+Alt+M".to_string());

        // Simulate OS conflict (1409) on pause only: next and mute must still register.
        let mut unreg = Vec::new();
        let (mask, errs) = sync_hotkeys_with_ops(
            &map,
            |id| unreg.push(id),
            |id, _| {
                if id == 2001 {
                    Err("ERROR_HOTKEY_ALREADY_REGISTERED (1409)".to_string())
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(unreg, vec![2001, 2002, 2003, 2004]);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].0, HOTKEY_PAUSE);
        assert_eq!(resolve_hotkey_action(2001, mask), None);
        assert_eq!(
            resolve_hotkey_action(2002, mask),
            Some(TrayAction::NextWallpaper)
        );
        assert_eq!(
            resolve_hotkey_action(2003, mask),
            Some(TrayAction::ToggleMute)
        );
        assert_eq!(resolve_hotkey_action(9999, mask), None);

        // Disable all -> stale WM_HOTKEY for previously registered IDs must be ignored.
        let empty = BTreeMap::new();
        let mut unreg2 = Vec::new();
        let (mask_empty, errs_empty) =
            sync_hotkeys_with_ops(&empty, |id| unreg2.push(id), |_, _| Ok(()));
        assert_eq!(unreg2, vec![2001, 2002, 2003, 2004]);
        assert_eq!(mask_empty, 0);
        assert!(errs_empty.is_empty());
        assert_eq!(resolve_hotkey_action(2002, mask_empty), None);

        // Duplicate binding across aliases keeps first and reports second cleanly.
        let mut dup = BTreeMap::new();
        dup.insert(HOTKEY_PAUSE.to_string(), "Control+Alt+P".to_string());
        dup.insert(HOTKEY_NEXT.to_string(), "ctrl+alt+p".to_string());
        let (mask_dup, errs_dup) = sync_hotkeys_with_ops(&dup, |_| {}, |_, _| Ok(()));
        assert_eq!(
            resolve_hotkey_action(2001, mask_dup),
            Some(TrayAction::TogglePause)
        );
        assert_eq!(resolve_hotkey_action(2002, mask_dup), None);
        assert_eq!(errs_dup.len(), 1);
        assert_eq!(errs_dup[0].0, HOTKEY_NEXT);
    }

    #[cfg(windows)]
    #[test]
    fn sl_r11_tray_toggle_locked_prevents_fifo_inversion_and_revert_clobber() {
        use std::sync::mpsc;

        let shared = Arc::new(Mutex::new(EngineState::default()));
        let (tx, rx) = mpsc::channel();
        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = Arc::clone(&shared);
            let t = tx.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..50 {
                    assert!(dispatch_tray_toggle_locked(
                        &s,
                        &t,
                        |st| {
                            st.paused = !st.paused;
                            st.paused
                        },
                        DaemonCmd::SetPaused,
                        |st, prev| st.paused = prev,
                    ));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // Final queued command must match shared.paused exactly (FIFO invariant).
        let mut last_paused = false;
        let mut count = 0usize;
        while let Ok(cmd) = rx.try_recv() {
            if let DaemonCmd::SetPaused(p) = cmd {
                last_paused = p;
                count += 1;
            }
        }
        assert_eq!(count, 400);
        assert_eq!(shared.lock().unwrap().paused, last_paused);

        // Closed receiver reverts cleanly without clobbering unrelated state.
        let (dead_tx, dead_rx) = mpsc::channel();
        drop(dead_rx);
        let prev = shared.lock().unwrap().paused;
        assert!(!dispatch_tray_toggle_locked(
            &shared,
            &dead_tx,
            |st| {
                st.paused = !st.paused;
                st.paused
            },
            DaemonCmd::SetPaused,
            |st, p| st.paused = p,
        ));
        assert_eq!(shared.lock().unwrap().paused, prev);
    }

    #[test]
    fn sl_r16_taskbar_created_burst_utf16_and_language_spam() {
        // 1. 10x TaskbarCreated burst when icon succeeded on first event: debounces duplicates cleanly.
        assert_eq!(
            plan_taskbar_created_action(false, None, 1_000, TASKBAR_CREATED_DEBOUNCE_MS),
            (true, true)
        );
        for i in 1..10u64 {
            assert_eq!(
                plan_taskbar_created_action(
                    true,
                    Some(1_000),
                    1_000 + i * 10,
                    TASKBAR_CREATED_DEBOUNCE_MS
                ),
                (false, false)
            );
        }
        // After debounce window passes, next TaskbarCreated re-adds icon and reapplies accent.
        assert_eq!(
            plan_taskbar_created_action(true, Some(1_000), 1_250, TASKBAR_CREATED_DEBOUNCE_MS),
            (true, true)
        );
        // When icon add failed (Explorer still starting), retries icon while debouncing accent storm.
        assert_eq!(
            plan_taskbar_created_action(false, Some(1_000), 1_050, TASKBAR_CREATED_DEBOUNCE_MS),
            (true, false)
        );

        // 2. Fixed UTF-16 encoding always null-terminates and never splits non-BMP surrogate pairs.
        let s_with_surrogate = "A\u{1F600}B";
        let fit4: [u16; 4] = encode_utf16_fixed(s_with_surrogate);
        // Limit is 3 code units: 'A' (1) + U+1F600 (2) = 3, 'B' dropped, trailing 0 intact.
        assert_eq!(fit4[0], b'A' as u16);
        assert!(0xD800 <= fit4[1] && fit4[1] <= 0xDBFF);
        assert!(0xDC00 <= fit4[2] && fit4[2] <= 0xDFFF);
        assert_eq!(fit4[3], 0);
        let fit3: [u16; 3] = encode_utf16_fixed(s_with_surrogate);
        // Limit is 2 code units: 'A' (1), U+1F600 needs 2 -> stopped cleanly without dangling high surrogate.
        assert_eq!(fit3, [b'A' as u16, 0, 0]);
        let fit1: [u16; 1] = encode_utf16_fixed("Vela");
        assert_eq!(fit1, [0]);
        let vi_tip: [u16; 16] = encode_utf16_fixed("Hình nền động Việt Nam");
        assert_eq!(vi_tip[15], 0);

        // 3. 20x EN <-> VI language spam never mixes languages or leaves empty/'!' labels.
        #[cfg(windows)]
        {
            for i in 0..20 {
                let lang = if i % 2 == 0 {
                    Language::Vi
                } else {
                    Language::En
                };
                set_tray_language(lang);
                let active = current_tray_language();
                assert_eq!(active, lang);
                let paused = (i / 2) % 2 == 0;
                let muted = (i / 3) % 2 == 0;
                let entries = tray_menu_entries(active, paused, muted);
                assert_eq!(entries.len(), 6);
                if lang == Language::En {
                    assert_eq!(entries[0].1, "Open Vela");
                    assert_eq!(entries[1].1, if paused { "Resume" } else { "Pause" });
                    assert_eq!(entries[3].1, if muted { "Unmute" } else { "Mute" });
                } else {
                    assert_eq!(entries[0].1, "Mở Vela");
                    assert_eq!(
                        entries[1].1,
                        if paused {
                            "Tiếp tục"
                        } else {
                            "Tạm dừng"
                        }
                    );
                    assert_eq!(
                        entries[3].1,
                        if muted {
                            "Bật tiếng"
                        } else {
                            "Tắt tiếng"
                        }
                    );
                }
                for (_, label) in entries {
                    assert!(!label.is_empty());
                    assert!(!label.contains('!'));
                }
            }
            set_tray_language(Language::En);
        }
    }

    #[cfg(windows)]
    #[test]
    fn round4_drawer_hotkey_unregistered_when_disabled() {
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            vela_core::hotkeys::HOTKEY_DRAWER.to_string(),
            "Ctrl+Alt+D".to_string(),
        );
        let mut unreg = Vec::new();
        let mut reg = Vec::new();
        let (mask_on, errs_on) = sync_hotkeys_with_ops(
            &map,
            |id| unreg.push(id),
            |id, _| {
                reg.push(id);
                Ok(())
            },
        );
        assert!(errs_on.is_empty());
        assert_eq!(reg, vec![2004]);
        assert_ne!(mask_on & (1 << 3), 0);

        map.clear();
        unreg.clear();
        reg.clear();
        let (mask_off, errs_off) = sync_hotkeys_with_ops(
            &map,
            |id| unreg.push(id),
            |id, _| {
                reg.push(id);
                Ok(())
            },
        );
        assert!(errs_off.is_empty());
        assert!(unreg.contains(&2004));
        assert!(reg.is_empty());
        assert_eq!(mask_off & (1 << 3), 0);
    }
}
