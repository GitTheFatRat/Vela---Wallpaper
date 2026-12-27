//! Native Win32 Desktop Drawer overlay with edge handle, search, and cached Shell icons.

pub mod items;
pub mod layout;
#[cfg(windows)]
pub mod window;

#[cfg(windows)]
pub use window::{
    destroy_desktop_drawer, handle_drawer_wnd_message, is_edge_handle_timer_needed,
    on_display_change, on_taskbar_created, refresh_edge_handle_visibility,
    sync_desktop_drawer_config, toggle_drawer_on_thread,
};

#[cfg(not(windows))]
pub fn sync_desktop_drawer_config(
    _cfg: &vela_core::config::DesktopDrawerConfig,
    _theme: vela_core::config::UiTheme,
    _lang: vela_core::config::Language,
) {
}

#[cfg(not(windows))]
pub fn toggle_desktop_drawer() {}

#[cfg(not(windows))]
pub fn refresh_edge_handle_visibility() {}

#[cfg(not(windows))]
pub fn on_taskbar_created() {}

#[cfg(not(windows))]
pub fn on_display_change() {}

#[cfg(not(windows))]
pub fn destroy_desktop_drawer() {}

#[cfg(not(windows))]
pub fn is_edge_handle_timer_needed() -> bool {
    false
}
