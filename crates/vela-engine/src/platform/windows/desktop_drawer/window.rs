//! Native Win32 Edge Handle and double-buffered Desktop Drawer overlay window.
//!
//! Runs directly on the daemon's Win32 tray thread (~0% CPU idle, 0 extra GPU context).

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use vela_core::config::{DesktopDrawerConfig, Language, UiTheme};
use vela_core::i18n::Catalog;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, RoundRect, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, SetWindowRgn, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_WORDBREAK, FF_SWISS, FW_NORMAL, FW_SEMIBOLD,
    HBRUSH, HDC, HFONT, HGDIOBJ, HRGN, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClientRect, GetCursorPos, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsWindow,
    IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, RegisterClassW, SendMessageW, SetCursor,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, TrackPopupMenuEx, UnregisterClassW, GWLP_WNDPROC, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, LWA_ALPHA, MF_STRING, SWP_NOACTIVATE, SW_HIDE, SW_SHOW, SW_SHOWNA,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFONT,
    WM_TIMER, WNDCLASSW, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use super::items::{
    filter_drawer_items,
    win32::{extract_item_icon_bgra, scan_desktop_items, OwnedBitmap, OwnedMemDc},
    CachedIcon, DrawerItem, DrawerItemKind, IconCache,
};
use super::layout::{
    clamp_scroll, compute_drawer_window_rect, compute_edge_handle_rect, compute_grid_layout,
    hit_test_grid, item_rect, scale_px, should_show_edge_handle, GridLayout, WorkRect,
};
use crate::platform::windows::system_guard::is_fullscreen_active;
use crate::platform::windows::taskbar_accent::maximized_monitors;

const EDGE_CLASS: &str = "VelaDrawerEdgeHandle";
const DRAWER_CLASS: &str = "VelaDrawerOverlay";
const EDIT_CLASS: &str = "EDIT";
const BTN_CLASS: &str = "BUTTON";

const ID_SEARCH_EDIT: isize = 3001;
const ID_REFRESH_BTN: isize = 3002;
const CTX_OPEN: u32 = 4001;
const CTX_OPEN_LOCATION: u32 = 4002;
const CTX_REFRESH: u32 = 4003;

const EM_SETCUEBANNER: u32 = 0x1501;
const ES_AUTOHSCROLL: u32 = 0x0080;
const EN_CHANGE: u32 = 0x0300;
const DWMWCP_ROUND: u32 = 2;
const WHEEL_DELTA_BASE: i32 = 120;
const EDGE_HOVER_MS: u32 = 200;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

pub const DRAWER_ICONS_READY_MSG: u32 = WM_APP + 60;
pub const TIMER_EDGE_HOVER_ID: usize = 88;

const TRAY_SYNC_DRAWER_MSG: u32 = WM_APP + 45;
const TRAY_TOGGLE_DRAWER_MSG: u32 = WM_APP + 46;

struct OwnedFont(HFONT);
impl Drop for OwnedFont {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Deletes font created with `CreateFontW`.
            #[allow(unsafe_code)]
            let _ = unsafe { DeleteObject(self.0.cast::<c_void>()) };
        }
    }
}

struct OwnedBrush(HBRUSH);
impl Drop for OwnedBrush {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Deletes brush created with `CreateSolidBrush`.
            #[allow(unsafe_code)]
            let _ = unsafe { DeleteObject(self.0.cast::<c_void>()) };
        }
    }
}

struct OwnedRgn {
    rgn: HRGN,
    armed: bool,
}
impl Drop for OwnedRgn {
    fn drop(&mut self) {
        if self.armed && !self.rgn.is_null() {
            // SAFETY: Deletes region only if ownership was NOT transferred to `SetWindowRgn`.
            #[allow(unsafe_code)]
            let _ = unsafe { DeleteObject(self.rgn.cast::<c_void>()) };
        }
    }
}

struct OwnedMenu(*mut c_void);
impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Destroys popup menu created by `CreatePopupMenu`.
            #[allow(unsafe_code)]
            let _ = unsafe { DestroyMenu(self.0) };
        }
    }
}

#[derive(Clone, Copy)]
struct DrawerPalette {
    bg: COLORREF,
    header_bg: COLORREF,
    card_hover: COLORREF,
    border: COLORREF,
    text: COLORREF,
    handle: COLORREF,
    placeholder_tile: COLORREF,
}

/// Returns `true` when config sync changed fields that require rescanning desktop items.
pub(crate) fn should_rescan_on_sync(
    prev_include_bin: bool,
    next_include_bin: bool,
    prev_lang: Language,
    next_lang: Language,
) -> bool {
    prev_include_bin != next_include_bin || prev_lang != next_lang
}

/// Guards edge-hover auto-open against disabled drawer, hidden strip, fullscreen, or cursor drift.
pub(crate) fn should_open_drawer_on_hover_timer(
    enabled: bool,
    edge_visible: bool,
    fullscreen_active: bool,
    monitor_maximized: bool,
    cursor_inside: bool,
) -> bool {
    enabled && edge_visible && !fullscreen_active && !monitor_maximized && cursor_inside
}

/// Builds a safe `/select,"<path>"` argument for `explorer.exe`, stripping verbatim `\\?\` and `"`.
pub(crate) fn format_explorer_select_arg(path: &Path) -> String {
    let raw = path.display().to_string();
    let no_verbatim = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let clean = no_verbatim.replace('"', "");
    format!("/select,\"{clean}\"")
}

fn cancel_edge_hover_timer(edge_hwnd: HWND) {
    HOVER_ARMED.store(false, Ordering::Release);
    if !edge_hwnd.is_null() {
        // SAFETY: Cancels pending hover timer on owned edge handle window (no-op if not set).
        #[allow(unsafe_code)]
        let _ = unsafe { KillTimer(edge_hwnd, TIMER_EDGE_HOVER_ID) };
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

fn palette_for(theme: UiTheme) -> DrawerPalette {
    match theme {
        UiTheme::Dark => DrawerPalette {
            bg: rgb(0x14, 0x14, 0x16),
            header_bg: rgb(0x1E, 0x1E, 0x22),
            card_hover: rgb(0x25, 0x25, 0x2A),
            border: rgb(0x2C, 0x2C, 0x32),
            text: rgb(0xED, 0xED, 0xEF),
            handle: rgb(0x6C, 0xA0, 0xFF),
            placeholder_tile: rgb(0x2E, 0x2E, 0x36),
        },
        UiTheme::Light => DrawerPalette {
            bg: rgb(0xF5, 0xF5, 0xF7),
            header_bg: rgb(0xFF, 0xFF, 0xFF),
            card_hover: rgb(0xF0, 0xF0, 0xF3),
            border: rgb(0xDF, 0xDF, 0xE4),
            text: rgb(0x18, 0x18, 0x1B),
            handle: rgb(0x2F, 0x63, 0xE0),
            placeholder_tile: rgb(0xDD, 0xDD, 0xE3),
        },
    }
}

struct DrawerRuntime {
    cfg: DesktopDrawerConfig,
    theme: UiTheme,
    lang: Language,
    items: Vec<DrawerItem>,
    filtered: Vec<usize>,
    icons: IconCache,
    scroll_y: i32,
    hover_idx: Option<usize>,
    query: String,
    menu_open: bool,
    load_gen: u64,
}

impl Default for DrawerRuntime {
    fn default() -> Self {
        Self {
            cfg: DesktopDrawerConfig::default(),
            theme: UiTheme::Dark,
            lang: Language::En,
            items: Vec::new(),
            filtered: Vec::new(),
            icons: IconCache::default(),
            scroll_y: 0,
            hover_idx: None,
            query: String::new(),
            menu_open: false,
            load_gen: 0,
        }
    }
}

static STATE: Mutex<Option<DrawerRuntime>> = Mutex::new(None);
static EDGE_HWND: AtomicUsize = AtomicUsize::new(0);
static DRAWER_HWND: AtomicUsize = AtomicUsize::new(0);
static SEARCH_HWND: AtomicUsize = AtomicUsize::new(0);
static REFRESH_HWND: AtomicUsize = AtomicUsize::new(0);
static ORIG_EDIT_PROC: AtomicUsize = AtomicUsize::new(0);
static DRAWER_HINSTANCE: AtomicUsize = AtomicUsize::new(0);
static CLASSES_REGISTERED: AtomicBool = AtomicBool::new(false);
static DRAWER_THEME: AtomicU8 = AtomicU8::new(0); // 0 = Dark, 1 = Light
static DRAWER_DPI: AtomicU32 = AtomicU32::new(96);
static EDGE_VISIBLE: AtomicBool = AtomicBool::new(false);
static PENDING_ICONS: Mutex<Vec<(u64, String, u64, CachedIcon)>> = Mutex::new(Vec::new());
static HOVER_ARMED: AtomicBool = AtomicBool::new(false);
static LAST_WORK_X: AtomicI32 = AtomicI32::new(0);
static LAST_WORK_Y: AtomicI32 = AtomicI32::new(0);
static EDIT_BG_BRUSH_DARK: AtomicUsize = AtomicUsize::new(0);
static EDIT_BG_BRUSH_LIGHT: AtomicUsize = AtomicUsize::new(0);
static HEADER_FONT: AtomicUsize = AtomicUsize::new(0);

fn cached_edit_bg_brush(theme: UiTheme) -> HBRUSH {
    let (slot, color) = match theme {
        UiTheme::Dark => (&EDIT_BG_BRUSH_DARK, palette_for(UiTheme::Dark).header_bg),
        UiTheme::Light => (&EDIT_BG_BRUSH_LIGHT, palette_for(UiTheme::Light).header_bg),
    };
    let existing = slot.load(Ordering::Acquire);
    if existing != 0 {
        return existing as HBRUSH;
    }
    // SAFETY: Creates persistent cached brush freed in `destroy_desktop_drawer()`.
    #[allow(unsafe_code)]
    let br = unsafe { CreateSolidBrush(color) };
    if !br.is_null() {
        slot.store(br as usize, Ordering::Release);
    }
    br
}

fn utf16_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn localized(lang: Language, key: &str, fallback: &str) -> String {
    Catalog::load_default(lang)
        .or_else(|_| Catalog::load_default(Language::En))
        .map(|c| c.t(key).to_string())
        .unwrap_or_else(|_| fallback.to_string())
}

fn current_theme() -> UiTheme {
    if DRAWER_THEME.load(Ordering::Acquire) == 1 {
        UiTheme::Light
    } else {
        UiTheme::Dark
    }
}

fn with_state<R>(f: impl FnOnce(&mut DrawerRuntime) -> R) -> Option<R> {
    STATE.lock().ok().map(|mut guard| {
        let rt = guard.get_or_insert_with(DrawerRuntime::default);
        f(rt)
    })
}

fn monitor_work_and_dpi(pt: POINT) -> (WorkRect, u32, usize) {
    // SAFETY: Queries monitor nearest to `pt` using Win32 public API.
    #[allow(unsafe_code)]
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        },
        rcWork: RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        },
        dwFlags: 0,
    };
    // SAFETY: `info.cbSize` matches `MONITORINFO`.
    #[allow(unsafe_code)]
    let _ = unsafe { GetMonitorInfoW(hmon, &mut info) };
    let work = WorkRect {
        x: info.rcWork.left,
        y: info.rcWork.top,
        width: info.rcWork.right.saturating_sub(info.rcWork.left).max(1),
        height: info.rcWork.bottom.saturating_sub(info.rcWork.top).max(1),
    };
    let dpi = active_dpi();
    (work, dpi, hmon as usize)
}

fn active_dpi() -> u32 {
    let hwnd = DRAWER_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: Queries DPI for live owned drawer HWND.
        #[allow(unsafe_code)]
        let d = unsafe { GetDpiForWindow(hwnd as HWND) };
        if d >= 96 {
            DRAWER_DPI.store(d, Ordering::Release);
            return d;
        }
    }
    DRAWER_DPI.load(Ordering::Acquire).max(96)
}

fn make_font(dpi: u32, logical_px: i32, bold: bool) -> OwnedFont {
    let face = utf16_null("Segoe UI");
    // SAFETY: Creates standard UI font wrapped immediately in `OwnedFont`.
    #[allow(unsafe_code)]
    let hfont = unsafe {
        CreateFontW(
            -scale_px(logical_px, dpi),
            0,
            0,
            0,
            if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            (DEFAULT_PITCH | FF_SWISS) as u32,
            face.as_ptr(),
        )
    };
    OwnedFont(hfont)
}

fn apply_rounded_and_theme(hwnd: HWND, width: i32, height: i32, dpi: u32, theme: UiTheme) {
    let dark_val: u32 = u32::from(theme == UiTheme::Dark);
    // SAFETY: Optional DWM dark-mode attribute on owned popup HWND (ignored cleanly if unsupported).
    #[allow(unsafe_code)]
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark_val as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    let corner: u32 = DWMWCP_ROUND;
    // SAFETY: Requests rounded corners on Windows 11; ignored cleanly on Windows 10.
    #[allow(unsafe_code)]
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&corner as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    if hr != 0 {
        let radius = scale_px(16, dpi);
        // SAFETY: Creates rounded region for Win10 fallback; ownership transfers on `SetWindowRgn != 0`.
        #[allow(unsafe_code)]
        let mut rgn = OwnedRgn {
            rgn: unsafe { CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius) },
            armed: true,
        };
        if !rgn.rgn.is_null() {
            // SAFETY: Transfers region ownership to Win32 only if `SetWindowRgn` returns non-zero.
            #[allow(unsafe_code)]
            let applied = unsafe { SetWindowRgn(hwnd, rgn.rgn, 1) };
            if applied != 0 {
                rgn.armed = false;
            }
        }
    }
}

fn register_window_classes(hinstance: *mut c_void) {
    if CLASSES_REGISTERED.swap(true, Ordering::AcqRel) {
        return;
    }
    let edge_cls = utf16_null(EDGE_CLASS);
    let drawer_cls = utf16_null(DRAWER_CLASS);
    // SAFETY: Standard system arrow cursor; does not require destruction.
    #[allow(unsafe_code)]
    let cursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    let edge_wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(edge_wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: cursor,
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: edge_cls.as_ptr(),
    };
    let drawer_wc = WNDCLASSW {
        lpfnWndProc: Some(drawer_wndproc),
        lpszClassName: drawer_cls.as_ptr(),
        ..edge_wc
    };
    // SAFETY: Class name buffers stay live across `RegisterClassW`.
    #[allow(unsafe_code)]
    unsafe {
        let _ = RegisterClassW(&edge_wc);
        let _ = RegisterClassW(&drawer_wc);
    }
}

fn ensure_windows_created() {
    let hinstance_val = DRAWER_HINSTANCE.load(Ordering::Acquire);
    let hinstance = if hinstance_val != 0 {
        hinstance_val as *mut c_void
    } else {
        // SAFETY: Queries current module instance handle.
        #[allow(unsafe_code)]
        let h = unsafe { GetModuleHandleW(null()) };
        DRAWER_HINSTANCE.store(h as usize, Ordering::Release);
        h
    };
    register_window_classes(hinstance);
    if EDGE_HWND.load(Ordering::Acquire) == 0 {
        let cls = utf16_null(EDGE_CLASS);
        let title = utf16_null("VelaDrawerEdge");
        // SAFETY: Creates lightweight unowned layered non-activating edge strip window.
        #[allow(unsafe_code)]
        let edge = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED,
                cls.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                7,
                136,
                null_mut(),
                null_mut(),
                hinstance,
                null(),
            )
        };
        if !edge.is_null() {
            // SAFETY: Sets subtle translucent opacity on owned layered handle window.
            #[allow(unsafe_code)]
            let _ = unsafe { SetLayeredWindowAttributes(edge, 0, 115, LWA_ALPHA) };
            EDGE_HWND.store(edge as usize, Ordering::Release);
        }
    }
    if DRAWER_HWND.load(Ordering::Acquire) == 0 {
        create_drawer_overlay(hinstance);
    }
}

fn create_drawer_overlay(hinstance: *mut c_void) {
    let cls = utf16_null(DRAWER_CLASS);
    let title = utf16_null("VelaDrawer");
    // SAFETY: Creates unowned popup overlay window for Desktop Drawer.
    #[allow(unsafe_code)]
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            100,
            100,
            620,
            500,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    DRAWER_HWND.store(hwnd as usize, Ordering::Release);
    create_drawer_child_controls(hwnd, hinstance);
}

fn create_drawer_child_controls(parent: HWND, hinstance: *mut c_void) {
    let edit_cls = utf16_null(EDIT_CLASS);
    let btn_cls = utf16_null(BTN_CLASS);
    let empty = utf16_null("");
    let refresh_txt = utf16_null("↻");
    // SAFETY: Creates child native `EDIT` (full Vietnamese IME support) and refresh button.
    #[allow(unsafe_code)]
    let edit = unsafe {
        CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            empty.as_ptr(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL,
            16,
            14,
            540,
            28,
            parent,
            ID_SEARCH_EDIT as *mut c_void,
            hinstance,
            null(),
        )
    };
    if !edit.is_null() {
        // SAFETY: Subclasses our owned child `EDIT` box to handle `Esc` and `Enter`.
        #[allow(unsafe_code)]
        let prev = unsafe {
            SetWindowLongPtrW(
                edit,
                GWLP_WNDPROC,
                edit_subclass_proc as *const () as usize as isize,
            )
        };
        ORIG_EDIT_PROC.store(prev as usize, Ordering::Release);
        SEARCH_HWND.store(edit as usize, Ordering::Release);
    }
    // SAFETY: Creates owned child refresh button inside drawer header.
    #[allow(unsafe_code)]
    let btn = unsafe {
        CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            refresh_txt.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            568,
            12,
            34,
            30,
            parent,
            ID_REFRESH_BTN as *mut c_void,
            hinstance,
            null(),
        )
    };
    if !btn.is_null() {
        REFRESH_HWND.store(btn as usize, Ordering::Release);
    }
}

fn update_header_controls(hwnd: HWND, width: i32, dpi: u32, lang: Language) {
    let pad = scale_px(16, dpi);
    let btn_w = scale_px(34, dpi);
    let h = scale_px(28, dpi);
    let y = scale_px(15, dpi);
    let gap = scale_px(8, dpi);
    let edit_w = (width - pad * 2 - btn_w - gap).max(scale_px(80, dpi));
    let edit = SEARCH_HWND.load(Ordering::Acquire) as HWND;
    let btn = REFRESH_HWND.load(Ordering::Acquire) as HWND;
    let cue = utf16_null(&localized(
        lang,
        "drawer.search_placeholder",
        "Search desktop...",
    ));
    let font = make_font(dpi, 14, false);
    let font_handle = font.0;
    if !edit.is_null() {
        // SAFETY: Repositions owned child search control and configures cue banner.
        #[allow(unsafe_code)]
        unsafe {
            let _ = SetWindowPos(edit, null_mut(), pad, y, edit_w, h, SWP_NOACTIVATE);
            let _ = SendMessageW(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as LPARAM);
            let _ = SendMessageW(edit, WM_SETFONT, font_handle as WPARAM, 1);
        }
    }
    if !btn.is_null() {
        // SAFETY: Repositions owned child refresh button.
        #[allow(unsafe_code)]
        unsafe {
            let _ = SetWindowPos(
                btn,
                null_mut(),
                width - pad - btn_w,
                y - scale_px(1, dpi),
                btn_w,
                h + scale_px(2, dpi),
                SWP_NOACTIVATE,
            );
            let _ = SendMessageW(btn, WM_SETFONT, font_handle as WPARAM, 1);
        }
    }
    // Keep the HFONT alive for child controls; only swap/delete when CreateFontW succeeded.
    if !font.0.is_null() {
        let new_font = std::mem::ManuallyDrop::new(font).0 as usize;
        let prev_font = HEADER_FONT.swap(new_font, Ordering::AcqRel);
        if prev_font != 0 && prev_font != new_font {
            // SAFETY: Deletes previous header font only after controls switched to `new_font`.
            #[allow(unsafe_code)]
            let _ = unsafe { DeleteObject(prev_font as *mut c_void) };
        }
    }
    let _ = hwnd;
}

fn start_async_item_scan() {
    let Some((gen, include_bin, lang)) = with_state(|rt| {
        rt.load_gen = rt.load_gen.saturating_add(1);
        (rt.load_gen, rt.cfg.include_recycle_bin, rt.lang)
    }) else {
        return;
    };
    let recycle_label = localized(lang, "drawer.recycle_bin", "Recycle Bin");
    let scanned = scan_desktop_items(include_bin, &recycle_label);
    let to_load: Vec<(String, u64, bool)> = scanned
        .iter()
        .map(|i| {
            (
                i.launch_target.clone(),
                i.mtime_secs,
                i.kind == DrawerItemKind::Folder,
            )
        })
        .collect();
    with_state(|rt| {
        if rt.load_gen != gen {
            return;
        }
        rt.items = scanned;
        rt.filtered = filter_drawer_items(&rt.items, &rt.query);
        rt.scroll_y = 0;
        rt.hover_idx = None;
    });
    let drawer_hwnd = DRAWER_HWND.load(Ordering::Acquire);
    if drawer_hwnd != 0 {
        // SAFETY: Invalidates owned drawer window so labels appear immediately.
        #[allow(unsafe_code)]
        let _ = unsafe { InvalidateRect(drawer_hwnd as HWND, null(), 0) };
    }
    let _ = thread::Builder::new()
        .name("vela-drawer-icons".to_string())
        .spawn(move || {
            for (target, mtime, is_dir) in to_load {
                if let Some(icon) = extract_item_icon_bgra(&target, is_dir) {
                    if let Ok(mut pending) = PENDING_ICONS.lock() {
                        pending.push((gen, target, mtime, icon));
                    }
                }
            }
            let hwnd = DRAWER_HWND.load(Ordering::Acquire);
            if hwnd != 0 {
                // SAFETY: Notifies tray thread to flush decoded BGRA icons onto the drawer canvas.
                #[allow(unsafe_code)]
                let _ = unsafe { PostMessageW(hwnd as HWND, DRAWER_ICONS_READY_MSG, 0, 0) };
            }
        });
}

fn flush_pending_icons() {
    let drained = match PENDING_ICONS.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(_) => return,
    };
    if drained.is_empty() {
        return;
    }
    with_state(|rt| {
        for (gen, key, mtime, icon) in drained {
            if gen == rt.load_gen {
                rt.icons.insert(key, mtime, icon);
            }
        }
    });
    let hwnd = DRAWER_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: Repaints owned drawer window with newly decoded icons.
        #[allow(unsafe_code)]
        let _ = unsafe { InvalidateRect(hwnd as HWND, null(), 0) };
    }
}

/// Returns true when the drawer edge handle timer must stay active to track fullscreen/maximized.
pub fn is_edge_handle_timer_needed() -> bool {
    with_state(|rt| rt.cfg.is_edge_handle_active()).unwrap_or(false)
}

/// Evaluates fullscreen/maximized guards and hides or repositions the thin edge handle.
pub fn refresh_edge_handle_visibility() {
    let Some((enabled, show_handle, edge)) =
        with_state(|rt| (rt.cfg.enabled, rt.cfg.show_edge_handle, rt.cfg.edge))
    else {
        return;
    };
    let edge_hwnd = EDGE_HWND.load(Ordering::Acquire) as HWND;
    if !enabled || !show_handle {
        cancel_edge_hover_timer(edge_hwnd);
        if !edge_hwnd.is_null() && EDGE_VISIBLE.swap(false, Ordering::AcqRel) {
            // SAFETY: Hides owned edge handle window when disabled.
            #[allow(unsafe_code)]
            let _ = unsafe { ShowWindow(edge_hwnd, SW_HIDE) };
        }
        return;
    }
    let pt = POINT {
        x: LAST_WORK_X.load(Ordering::Relaxed),
        y: LAST_WORK_Y.load(Ordering::Relaxed),
    };
    let (work, dpi, hmon) = monitor_work_and_dpi(pt);
    let fullscreen = is_fullscreen_active();
    let monitor_max = maximized_monitors().contains(&hmon);
    if !should_show_edge_handle(enabled, show_handle, fullscreen, monitor_max) {
        cancel_edge_hover_timer(edge_hwnd);
        if !edge_hwnd.is_null() && EDGE_VISIBLE.swap(false, Ordering::AcqRel) {
            // SAFETY: Completely hides edge handle while fullscreen/maximized app is active.
            #[allow(unsafe_code)]
            let _ = unsafe { ShowWindow(edge_hwnd, SW_HIDE) };
        }
        return;
    }
    ensure_windows_created();
    let edge_hwnd = EDGE_HWND.load(Ordering::Acquire) as HWND;
    if edge_hwnd.is_null() {
        return;
    }
    let rect = compute_edge_handle_rect(work, edge, dpi);
    // SAFETY: Shows thin non-activating edge strip inside `rcWork` without stealing focus.
    #[allow(unsafe_code)]
    unsafe {
        let _ = SetWindowPos(
            edge_hwnd,
            HWND_TOPMOST,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            SWP_NOACTIVATE,
        );
        let _ = ShowWindow(edge_hwnd, SW_SHOWNA);
        let _ = InvalidateRect(edge_hwnd, null(), 0);
    }
    EDGE_VISIBLE.store(true, Ordering::Release);
}

fn show_drawer_overlay() {
    ensure_windows_created();
    let hwnd = DRAWER_HWND.load(Ordering::Acquire) as HWND;
    if hwnd.is_null() {
        return;
    }
    let Some((edge, theme, lang)) = with_state(|rt| (rt.cfg.edge, rt.theme, rt.lang)) else {
        return;
    };
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: Reads cursor position to open drawer on the active monitor.
    #[allow(unsafe_code)]
    let _ = unsafe { GetCursorPos(&mut pt) };
    let (work, dpi, _) = monitor_work_and_dpi(pt);
    LAST_WORK_X.store(work.x + work.width / 2, Ordering::Relaxed);
    LAST_WORK_Y.store(work.y + work.height / 2, Ordering::Relaxed);
    let rect = compute_drawer_window_rect(work, edge, dpi);
    apply_rounded_and_theme(hwnd, rect.width, rect.height, dpi, theme);
    update_header_controls(hwnd, rect.width, dpi, lang);
    let empty = utf16_null("");
    let edit = SEARCH_HWND.load(Ordering::Acquire) as HWND;
    if !edit.is_null() {
        // SAFETY: Clears search input before displaying drawer.
        #[allow(unsafe_code)]
        let _ = unsafe { SetWindowTextW(edit, empty.as_ptr()) };
    }
    with_state(|rt| {
        rt.query.clear();
        rt.scroll_y = 0;
        rt.hover_idx = None;
    });
    start_async_item_scan();
    // SAFETY: Displays owned drawer popup on top and focuses the search box.
    #[allow(unsafe_code)]
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            0,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if !edit.is_null() {
            let _ = SetFocus(edit);
        }
        let _ = InvalidateRect(hwnd, null(), 0);
    }
}

fn hide_drawer_overlay() {
    let hwnd = DRAWER_HWND.load(Ordering::Acquire) as HWND;
    if !hwnd.is_null() {
        // SAFETY: Hides owned drawer overlay cleanly.
        #[allow(unsafe_code)]
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

pub fn toggle_drawer_on_thread() {
    let enabled = with_state(|rt| rt.cfg.enabled).unwrap_or(false);
    if !enabled {
        hide_drawer_overlay();
        return;
    }
    let hwnd = DRAWER_HWND.load(Ordering::Acquire) as HWND;
    // SAFETY: Queries visibility of owned drawer HWND.
    #[allow(unsafe_code)]
    let visible = !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0;
    if visible {
        hide_drawer_overlay();
    } else {
        show_drawer_overlay();
    }
}

/// Updates config state and asks the tray thread to sync edge handle, theme, and native icons.
pub fn sync_desktop_drawer_config(cfg: &DesktopDrawerConfig, theme: UiTheme, lang: Language) {
    DRAWER_THEME.store(u8::from(theme == UiTheme::Light), Ordering::Release);
    let need_rescan = with_state(|rt| {
        let rescan = should_rescan_on_sync(
            rt.cfg.include_recycle_bin,
            cfg.include_recycle_bin,
            rt.lang,
            lang,
        );
        rt.cfg = cfg.clone();
        rt.theme = theme;
        rt.lang = lang;
        rescan
    })
    .unwrap_or(false);
    crate::platform::windows::desktop_icons::sync_native_desktop_icons(
        cfg.enabled && cfg.hide_native_icons,
    );
    let tray_hwnd = crate::platform::windows::tray::tray_window_handle();
    if tray_hwnd != 0 {
        // SAFETY: Posts sync message onto tray thread so HWND updates stay thread-affine.
        #[allow(unsafe_code)]
        let _ = unsafe {
            PostMessageW(
                tray_hwnd as HWND,
                TRAY_SYNC_DRAWER_MSG,
                usize::from(need_rescan),
                0,
            )
        };
    }
}

fn sync_visible_drawer_appearance() {
    let hwnd = DRAWER_HWND.load(Ordering::Acquire) as HWND;
    if hwnd.is_null() {
        return;
    }
    // SAFETY: Queries visibility of live tray-thread-owned drawer overlay.
    #[allow(unsafe_code)]
    let visible = unsafe { IsWindowVisible(hwnd) } != 0;
    if !visible {
        return;
    }
    let Some((edge, theme, lang)) = with_state(|rt| (rt.cfg.edge, rt.theme, rt.lang)) else {
        return;
    };
    let pt = POINT {
        x: LAST_WORK_X.load(Ordering::Relaxed),
        y: LAST_WORK_Y.load(Ordering::Relaxed),
    };
    let (work, dpi, _) = monitor_work_and_dpi(pt);
    let rect = compute_drawer_window_rect(work, edge, dpi);
    apply_rounded_and_theme(hwnd, rect.width, rect.height, dpi, theme);
    update_header_controls(hwnd, rect.width, dpi, lang);
    let edit = SEARCH_HWND.load(Ordering::Acquire) as HWND;
    // SAFETY: Moves visible drawer to updated edge/DPI and repaints overlay + search control.
    #[allow(unsafe_code)]
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(hwnd, null(), 0);
        if !edit.is_null() {
            let _ = InvalidateRect(edit, null(), 1);
        }
    }
}

/// Handles drawer-specific messages routed from `tray_wndproc`.
pub fn handle_drawer_wnd_message(msg: u32, wparam: WPARAM) -> bool {
    match msg {
        TRAY_SYNC_DRAWER_MSG => {
            let enabled = with_state(|rt| rt.cfg.enabled).unwrap_or(false);
            if !enabled {
                hide_drawer_overlay();
            } else {
                sync_visible_drawer_appearance();
                if wparam != 0 {
                    start_async_item_scan();
                }
            }
            refresh_edge_handle_visibility();
            true
        }
        TRAY_TOGGLE_DRAWER_MSG => {
            toggle_drawer_on_thread();
            true
        }
        _ => false,
    }
}

pub fn on_taskbar_created() {
    crate::platform::windows::desktop_icons::on_taskbar_created();
    refresh_edge_handle_visibility();
}

pub fn on_display_change() {
    sync_visible_drawer_appearance();
    refresh_edge_handle_visibility();
}

/// Destroys drawer windows, unregisters classes, and restores native icons if hidden by Vela.
/// Must be called on the owning Win32 tray thread so `DestroyWindow` and GDI cleanup stay valid.
pub fn destroy_desktop_drawer() {
    crate::platform::windows::desktop_icons::restore_native_desktop_icons();
    cancel_edge_hover_timer(EDGE_HWND.load(Ordering::Acquire) as HWND);
    for slot in [&SEARCH_HWND, &REFRESH_HWND, &DRAWER_HWND, &EDGE_HWND] {
        let h = slot.swap(0, Ordering::AcqRel);
        if h != 0 {
            // SAFETY: Destroys caller-owned window handle on owning tray thread shutdown.
            #[allow(unsafe_code)]
            unsafe {
                if IsWindow(h as HWND) != 0 {
                    let _ = DestroyWindow(h as HWND);
                }
            }
        }
    }
    ORIG_EDIT_PROC.store(0, Ordering::Release);
    EDGE_VISIBLE.store(false, Ordering::Release);
    if let Ok(mut pending) = PENDING_ICONS.lock() {
        pending.clear();
    }
    for slot in [&EDIT_BG_BRUSH_DARK, &EDIT_BG_BRUSH_LIGHT, &HEADER_FONT] {
        let obj = slot.swap(0, Ordering::AcqRel);
        if obj != 0 {
            // SAFETY: Deletes cached brush/font created for drawer controls after window destruction.
            #[allow(unsafe_code)]
            let _ = unsafe { DeleteObject(obj as *mut c_void) };
        }
    }
    if CLASSES_REGISTERED.swap(false, Ordering::AcqRel) {
        let hinstance = DRAWER_HINSTANCE.load(Ordering::Acquire) as *mut c_void;
        for name in [EDGE_CLASS, DRAWER_CLASS] {
            let wide = utf16_null(name);
            // SAFETY: Unregisters classes created by this module after destroying windows.
            #[allow(unsafe_code)]
            let _ = unsafe { UnregisterClassW(wide.as_ptr(), hinstance) };
        }
    }
}

fn launch_item(target: &str) {
    let open = utf16_null("open");
    let wide = utf16_null(target);
    // SAFETY: Launches shell item/shortcut/folder via documented `ShellExecuteW`.
    #[allow(unsafe_code)]
    let _ = unsafe { ShellExecuteW(null_mut(), open.as_ptr(), wide.as_ptr(), null(), null(), 1) };
}

fn reveal_item_in_explorer(path: &Path) {
    let exe = utf16_null("explorer.exe");
    let param = utf16_null(&format_explorer_select_arg(path));
    // SAFETY: Opens Explorer highlighting `path` via documented `ShellExecuteW`.
    #[allow(unsafe_code)]
    let _ = unsafe { ShellExecuteW(null_mut(), null(), exe.as_ptr(), param.as_ptr(), null(), 1) };
}

fn show_item_context_menu(hwnd: HWND, item: DrawerItem) {
    let lang = with_state(|rt| rt.lang).unwrap_or(Language::En);
    // SAFETY: Popup menu is immediately wrapped in `OwnedMenu`.
    #[allow(unsafe_code)]
    let menu = OwnedMenu(unsafe { CreatePopupMenu() });
    if menu.0.is_null() {
        return;
    }
    let open_lbl = utf16_null(&localized(lang, "drawer.ctx_open", "Open"));
    let loc_lbl = utf16_null(&localized(
        lang,
        "drawer.ctx_open_location",
        "Open file location",
    ));
    let ref_lbl = utf16_null(&localized(lang, "drawer.refresh", "Refresh"));
    // SAFETY: Appends menu strings to live `menu`.
    #[allow(unsafe_code)]
    unsafe {
        let _ = AppendMenuW(menu.0, MF_STRING, CTX_OPEN as usize, open_lbl.as_ptr());
        if item.target_path.is_some() {
            let _ = AppendMenuW(
                menu.0,
                MF_STRING,
                CTX_OPEN_LOCATION as usize,
                loc_lbl.as_ptr(),
            );
        }
        let _ = AppendMenuW(menu.0, MF_STRING, CTX_REFRESH as usize, ref_lbl.as_ptr());
    }
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: Writes cursor position into valid stack `pt`.
    #[allow(unsafe_code)]
    let _ = unsafe { GetCursorPos(&mut pt) };
    with_state(|rt| rt.menu_open = true);
    // SAFETY: Ensures clicking outside dismisses the Win32 popup menu cleanly.
    #[allow(unsafe_code)]
    let _ = unsafe { SetForegroundWindow(hwnd) };
    // SAFETY: Displays modal context menu anchored to cursor position.
    #[allow(unsafe_code)]
    let chosen = unsafe {
        TrackPopupMenuEx(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            hwnd,
            null(),
        )
    };
    with_state(|rt| rt.menu_open = false);
    // SAFETY: Completes popup menu focus cycle per Win32 docs.
    #[allow(unsafe_code)]
    let _ = unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
    match chosen as u32 {
        CTX_OPEN => {
            hide_drawer_overlay();
            launch_item(&item.launch_target);
        }
        CTX_OPEN_LOCATION => {
            if let Some(ref p) = item.target_path {
                hide_drawer_overlay();
                reveal_item_in_explorer(p);
            }
        }
        CTX_REFRESH => start_async_item_scan(),
        _ => {}
    }
}

fn current_grid_metrics(hwnd: HWND) -> (RECT, GridLayout, u32) {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 620,
        bottom: 500,
    };
    // SAFETY: Queries client rect of live owned drawer HWND.
    #[allow(unsafe_code)]
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let dpi = active_dpi();
    let count = with_state(|rt| rt.filtered.len()).unwrap_or(0);
    let layout = compute_grid_layout(rc.right - rc.left, rc.bottom - rc.top, count, dpi);
    (rc, layout, dpi)
}

fn draw_icon_bgra(hdc: HDC, icon: &CachedIcon, x: i32, y: i32, draw_size: i32) {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: icon.width as i32,
            biHeight: -(icon.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        // SAFETY: Zero-initialized `RGBQUAD` placeholder for `BI_RGB` 32-bit DIB.
        #[allow(unsafe_code)]
        bmiColors: [unsafe { std::mem::zeroed() }],
    };
    // SAFETY: `icon.bgra` holds `width * height * 4` bytes matching `bmi`.
    #[allow(unsafe_code)]
    let _ = unsafe {
        StretchDIBits(
            hdc,
            x,
            y,
            draw_size,
            draw_size,
            0,
            0,
            icon.width as i32,
            icon.height as i32,
            icon.bgra.as_ptr().cast::<c_void>(),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        )
    };
}

#[allow(clippy::too_many_arguments)]
fn paint_single_tile(
    hdc: HDC,
    rt: &DrawerRuntime,
    vis_idx: usize,
    item_idx: usize,
    layout: &GridLayout,
    dpi: u32,
    hover_brush: HBRUSH,
    tile_brush: HBRUSH,
) {
    let r = item_rect(layout, vis_idx, rt.scroll_y);
    if r.y + r.height < layout.content_top || r.y > layout.content_top + layout.viewport_h {
        return;
    }
    let icon_sz = scale_px(36, dpi);
    let radius = scale_px(8, dpi);
    if rt.hover_idx == Some(vis_idx) {
        // SAFETY: Draws rounded hover highlight onto double-buffer DC.
        #[allow(unsafe_code)]
        unsafe {
            let old_b = SelectObject(hdc, hover_brush.cast::<c_void>());
            let _ = RoundRect(
                hdc,
                r.x + 4,
                r.y + 4,
                r.x + r.width - 4,
                r.y + r.height - 4,
                radius,
                radius,
            );
            SelectObject(hdc, old_b);
        }
    }
    let item = &rt.items[item_idx];
    let ix = r.x + (r.width - icon_sz) / 2;
    let iy = r.y + scale_px(10, dpi);
    if let Some(icon) = rt.icons.get(&item.launch_target, item.mtime_secs) {
        draw_icon_bgra(hdc, icon, ix, iy, icon_sz);
    } else {
        let pr = RECT {
            left: ix + 2,
            top: iy + 2,
            right: ix + icon_sz - 2,
            bottom: iy + icon_sz - 2,
        };
        // SAFETY: Draws placeholder rounded tile before async icon completes.
        #[allow(unsafe_code)]
        unsafe {
            FillRect(hdc, &pr, tile_brush);
        }
    }
    let mut tr = RECT {
        left: r.x + scale_px(6, dpi),
        top: iy + icon_sz + scale_px(5, dpi),
        right: r.x + r.width - scale_px(6, dpi),
        bottom: r.y + r.height - scale_px(4, dpi),
    };
    let wide = utf16_null(&item.label);
    // SAFETY: Draws centered Unicode label clipped cleanly within tile rect.
    #[allow(unsafe_code)]
    unsafe {
        let _ = DrawTextW(
            hdc,
            wide.as_ptr(),
            (wide.len().saturating_sub(1)) as i32,
            &mut tr,
            DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

fn paint_drawer_tiles(hdc: HDC, layout: &GridLayout, dpi: u32, pal: DrawerPalette) {
    let font = make_font(dpi, 12, false);
    // SAFETY: Creates temporary solid brush released by `OwnedBrush`.
    #[allow(unsafe_code)]
    let hover_brush = OwnedBrush(unsafe { CreateSolidBrush(pal.card_hover) });
    // SAFETY: Creates temporary solid brush released by `OwnedBrush`.
    #[allow(unsafe_code)]
    let tile_brush = OwnedBrush(unsafe { CreateSolidBrush(pal.placeholder_tile) });
    // SAFETY: Selects font and transparent background onto caller's memory DC; restores prior font.
    #[allow(unsafe_code)]
    let old_font = unsafe {
        let prev = SelectObject(hdc, font.0.cast::<c_void>());
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, pal.text);
        prev
    };
    with_state(|rt| {
        for (vis_idx, &item_idx) in rt.filtered.iter().enumerate() {
            paint_single_tile(
                hdc,
                rt,
                vis_idx,
                item_idx,
                layout,
                dpi,
                hover_brush.0,
                tile_brush.0,
            );
        }
    });
    // SAFETY: Restores previous GDI font before `OwnedFont` drops.
    #[allow(unsafe_code)]
    unsafe {
        let _ = SelectObject(hdc, old_font);
    }
}

fn paint_drawer_chrome(
    mem_dc: HDC,
    rc: &RECT,
    w: i32,
    layout: &GridLayout,
    dpi: u32,
    pal: DrawerPalette,
) {
    // SAFETY: Temporary solid brush released by `OwnedBrush`.
    #[allow(unsafe_code)]
    let bg_brush = OwnedBrush(unsafe { CreateSolidBrush(pal.bg) });
    // SAFETY: Temporary solid brush released by `OwnedBrush`.
    #[allow(unsafe_code)]
    let hdr_brush = OwnedBrush(unsafe { CreateSolidBrush(pal.header_bg) });
    // SAFETY: Temporary solid brush released by `OwnedBrush`.
    #[allow(unsafe_code)]
    let border_brush = OwnedBrush(unsafe { CreateSolidBrush(pal.border) });
    let hdr_rc = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: layout.content_top - scale_px(6, dpi),
    };
    // SAFETY: Fills back buffer background, header strip, and 1px outer frame.
    #[allow(unsafe_code)]
    unsafe {
        FillRect(mem_dc, rc, bg_brush.0);
        FillRect(mem_dc, &hdr_rc, hdr_brush.0);
        FrameRect(mem_dc, rc, border_brush.0);
    }
}

fn paint_drawer_window(hwnd: HWND) {
    // SAFETY: `PAINTSTRUCT` is a plain Win32 POD struct initialized by `BeginPaint`.
    #[allow(unsafe_code)]
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: Balanced `BeginPaint` / `EndPaint` on live drawer HWND.
    #[allow(unsafe_code)]
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }
    let (rc, layout, dpi) = current_grid_metrics(hwnd);
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);
    let pal = palette_for(current_theme());
    // SAFETY: Double-buffered GDI memory DC freed by `OwnedMemDc`.
    #[allow(unsafe_code)]
    let mem_dc = OwnedMemDc(unsafe { CreateCompatibleDC(hdc) });
    // SAFETY: Double-buffered GDI bitmap freed by `OwnedBitmap`.
    #[allow(unsafe_code)]
    let bmp = OwnedBitmap(unsafe { CreateCompatibleBitmap(hdc, w, h) });
    if !mem_dc.0.is_null() && !bmp.0.is_null() {
        // SAFETY: Selects bitmap into memory DC and paints chrome + tiles.
        #[allow(unsafe_code)]
        let old_bmp: HGDIOBJ = unsafe { SelectObject(mem_dc.0, bmp.0.cast::<c_void>()) };
        paint_drawer_chrome(mem_dc.0, &rc, w, &layout, dpi, pal);
        paint_drawer_tiles(mem_dc.0, &layout, dpi, pal);
        // SAFETY: Blits completed frame to screen DC and restores previous bitmap.
        #[allow(unsafe_code)]
        unsafe {
            let _ = BitBlt(hdc, 0, 0, w, h, mem_dc.0, 0, 0, SRCCOPY);
            let _ = SelectObject(mem_dc.0, old_bmp);
        }
    }
    // SAFETY: Matches `BeginPaint` above.
    #[allow(unsafe_code)]
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

fn read_search_query() -> String {
    let edit = SEARCH_HWND.load(Ordering::Acquire) as HWND;
    if edit.is_null() {
        return String::new();
    }
    // SAFETY: Queries text length on owned child `EDIT` box.
    #[allow(unsafe_code)]
    let len = unsafe { GetWindowTextLengthW(edit) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    // SAFETY: `buf` length equals `len + 1`.
    #[allow(unsafe_code)]
    let copied = unsafe { GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

#[allow(unsafe_code)]
unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN {
        if wparam as u16 == VK_ESCAPE {
            hide_drawer_overlay();
            return 0;
        }
        if wparam as u16 == VK_RETURN {
            let first = with_state(|rt| {
                let vis = rt.hover_idx.unwrap_or(0);
                rt.filtered
                    .get(vis)
                    .and_then(|&idx| rt.items.get(idx))
                    .map(|i| i.launch_target.clone())
            })
            .flatten();
            if let Some(target) = first {
                hide_drawer_overlay();
                launch_item(&target);
            }
            return 0;
        }
    }
    let orig = ORIG_EDIT_PROC.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: Forwards unhandled messages to original `EDIT` window procedure.
        let proc_fn: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
            std::mem::transmute(orig);
        return proc_fn(hwnd, msg, wparam, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn handle_edge_hover_timer(hwnd: HWND) {
    cancel_edge_hover_timer(hwnd);
    let mut pt = POINT { x: 0, y: 0 };
    let mut wr = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: Queries current cursor and owned edge window rect to confirm pointer remained inside.
    #[allow(unsafe_code)]
    let cursor_inside = unsafe {
        GetCursorPos(&mut pt) != 0
            && GetWindowRect(hwnd, &mut wr) != 0
            && pt.x >= wr.left
            && pt.x <= wr.right
            && pt.y >= wr.top
            && pt.y <= wr.bottom
    };
    let enabled = with_state(|rt| rt.cfg.enabled).unwrap_or(false);
    let visible = EDGE_VISIBLE.load(Ordering::Acquire);
    let (_, _, hmon) = monitor_work_and_dpi(pt);
    if should_open_drawer_on_hover_timer(
        enabled,
        visible,
        is_fullscreen_active(),
        maximized_monitors().contains(&hmon),
        cursor_inside,
    ) {
        show_drawer_overlay();
    }
}

#[allow(unsafe_code)]
unsafe extern "system" fn edge_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT {
                hdc: null_mut(),
                fErase: 0,
                rcPaint: RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                fRestore: 0,
                fIncUpdate: 0,
                rgbReserved: [0; 32],
            };
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_null() {
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                let _ = GetClientRect(hwnd, &mut rc);
                let pal = palette_for(current_theme());
                let br = OwnedBrush(CreateSolidBrush(pal.handle));
                FillRect(hdc, &rc, br.0);
                let _ = EndPaint(hwnd, &ps);
            }
            0
        }
        WM_SETCURSOR => {
            let hand = LoadCursorW(null_mut(), IDC_HAND);
            let _ = SetCursor(hand);
            1
        }
        WM_MOUSEMOVE => {
            if !HOVER_ARMED.swap(true, Ordering::AcqRel) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                let _ = SetTimer(hwnd, TIMER_EDGE_HOVER_ID, EDGE_HOVER_MS, None);
            }
            0
        }
        WM_MOUSELEAVE_MSG => {
            cancel_edge_hover_timer(hwnd);
            0
        }
        WM_TIMER if wparam == TIMER_EDGE_HOVER_ID => {
            handle_edge_hover_timer(hwnd);
            0
        }
        WM_LBUTTONDOWN => {
            cancel_edge_hover_timer(hwnd);
            show_drawer_overlay();
            0
        }
        WM_DESTROY => {
            cancel_edge_hover_timer(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn handle_drawer_command(wparam: WPARAM) {
    let id = (wparam & 0xFFFF) as isize;
    let code = ((wparam >> 16) & 0xFFFF) as u32;
    if id == ID_SEARCH_EDIT && code == EN_CHANGE {
        let q = read_search_query();
        with_state(|rt| {
            rt.query = q;
            rt.filtered = filter_drawer_items(&rt.items, &rt.query);
            rt.scroll_y = 0;
            rt.hover_idx = None;
        });
        let hwnd = DRAWER_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: Repaints owned drawer window after search filter changes.
            #[allow(unsafe_code)]
            let _ = unsafe { InvalidateRect(hwnd as HWND, null(), 0) };
        }
    } else if id == ID_REFRESH_BTN {
        start_async_item_scan();
    }
}

fn hit_test_drawer_item(hwnd: HWND, lparam: LPARAM) -> Option<(usize, DrawerItem)> {
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    let (_, layout, _) = current_grid_metrics(hwnd);
    with_state(|rt| {
        let vis = hit_test_grid(&layout, rt.filtered.len(), rt.scroll_y, x, y)?;
        let item_idx = *rt.filtered.get(vis)?;
        Some((vis, rt.items.get(item_idx)?.clone()))
    })
    .flatten()
}

#[allow(unsafe_code)]
unsafe extern "system" fn drawer_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_drawer_window(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        DRAWER_ICONS_READY_MSG => {
            flush_pending_icons();
            0
        }
        WM_COMMAND => {
            handle_drawer_command(wparam);
            0
        }
        WM_CTLCOLOREDIT => {
            let theme = current_theme();
            let pal = palette_for(theme);
            let hdc = wparam as HDC;
            SetTextColor(hdc, pal.text);
            SetBkColor(hdc, pal.header_bg);
            cached_edit_bg_brush(theme) as LRESULT
        }
        WM_MOUSEMOVE => handle_drawer_mouse_move(hwnd, lparam),
        WM_MOUSEWHEEL => handle_drawer_wheel(hwnd, wparam),
        WM_LBUTTONUP => {
            if let Some((_, item)) = hit_test_drawer_item(hwnd, lparam) {
                hide_drawer_overlay();
                launch_item(&item.launch_target);
            }
            0
        }
        WM_RBUTTONUP => {
            if let Some((_, item)) = hit_test_drawer_item(hwnd, lparam) {
                show_item_context_menu(hwnd, item);
            }
            0
        }
        WM_KEYDOWN if wparam as u16 == VK_ESCAPE => {
            hide_drawer_overlay();
            0
        }
        WM_ACTIVATE if (wparam & 0xFFFF) as u32 == WA_INACTIVE => {
            let menu_open = with_state(|rt| rt.menu_open).unwrap_or(false);
            if !menu_open {
                hide_drawer_overlay();
            }
            0
        }
        WM_DESTROY => 0,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn handle_drawer_mouse_move(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let hit = hit_test_drawer_item(hwnd, lparam).map(|(v, _)| v);
    let changed = with_state(|rt| {
        if rt.hover_idx != hit {
            rt.hover_idx = hit;
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if changed {
        // SAFETY: Repaints owned drawer window when hovered tile changes.
        #[allow(unsafe_code)]
        let _ = unsafe { InvalidateRect(hwnd, null(), 0) };
    }
    0
}

fn handle_drawer_wheel(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
    let (_, layout, dpi) = current_grid_metrics(hwnd);
    let step = (delta * scale_px(44, dpi)) / WHEEL_DELTA_BASE;
    with_state(|rt| rt.scroll_y = clamp_scroll(rt.scroll_y - step, layout.max_scroll));
    // SAFETY: Repaints owned drawer window after vertical scroll update.
    #[allow(unsafe_code)]
    let _ = unsafe { InvalidateRect(hwnd, null(), 0) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round4_sync_and_hover_timer_and_explorer_arg_guards() {
        assert!(!should_rescan_on_sync(
            true,
            true,
            Language::En,
            Language::En
        ));
        assert!(should_rescan_on_sync(
            true,
            false,
            Language::En,
            Language::En
        ));
        assert!(should_rescan_on_sync(
            true,
            true,
            Language::En,
            Language::Vi
        ));

        assert!(should_open_drawer_on_hover_timer(
            true, true, false, false, true
        ));
        assert!(!should_open_drawer_on_hover_timer(
            false, true, false, false, true
        ));
        assert!(!should_open_drawer_on_hover_timer(
            true, false, false, false, true
        ));
        assert!(!should_open_drawer_on_hover_timer(
            true, true, true, false, true
        ));
        assert!(!should_open_drawer_on_hover_timer(
            true, true, false, true, true
        ));
        assert!(!should_open_drawer_on_hover_timer(
            true, true, false, false, false
        ));

        assert_eq!(
            format_explorer_select_arg(Path::new(r"\\?\C:\Users\Hình nền & 100% [2026]\a.lnk")),
            r#"/select,"C:\Users\Hình nền & 100% [2026]\a.lnk""#
        );
        assert_eq!(
            format_explorer_select_arg(Path::new(r#"C:\dir\weird"name.txt"#)),
            r#"/select,"C:\dir\weirdname.txt""#
        );
    }
}
