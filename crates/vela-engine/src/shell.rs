use std::path::Path;

#[allow(unused_imports)]
pub use vela_core::hotkeys::{
    format_hotkey, parse_hotkey, HotkeyBinding, HotkeyError, MOD_ALT, MOD_CONTROL, MOD_SHIFT,
    MOD_WIN,
};
use vela_core::ipc::IpcRequest;

pub const STARTUP_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const STARTUP_VALUE_NAME: &str = "Vela";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    TogglePause,
    NextWallpaper,
    ToggleMute,
    OpenUi,
    RestoreWindowsWallpaper,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayMenuItem {
    pub action: TrayAction,
    pub i18n_key: &'static str,
}

/// Returns the ordered System Tray menu model referencing flat keys in `locales/*.toml`.
pub fn tray_menu_items(paused: bool) -> Vec<TrayMenuItem> {
    let pause_key = if paused { "tray.resume" } else { "tray.pause" };
    vec![
        TrayMenuItem {
            action: TrayAction::TogglePause,
            i18n_key: pause_key,
        },
        TrayMenuItem {
            action: TrayAction::NextWallpaper,
            i18n_key: "tray.next",
        },
        TrayMenuItem {
            action: TrayAction::ToggleMute,
            i18n_key: "tray.mute",
        },
        TrayMenuItem {
            action: TrayAction::OpenUi,
            i18n_key: "tray.open_ui",
        },
        TrayMenuItem {
            action: TrayAction::RestoreWindowsWallpaper,
            i18n_key: "tray.restore_wallpaper",
        },
        TrayMenuItem {
            action: TrayAction::Quit,
            i18n_key: "tray.quit",
        },
    ]
}

/// Maps a tray menu action into an IPC request where applicable (`OpenUi` launches `vela-ui`).
pub fn tray_action_to_ipc(action: TrayAction, paused: bool, muted: bool) -> Option<IpcRequest> {
    match action {
        TrayAction::TogglePause => Some(IpcRequest::SetPaused(!paused)),
        TrayAction::NextWallpaper => Some(IpcRequest::NextWallpaper),
        TrayAction::ToggleMute => Some(IpcRequest::SetMuted(!muted)),
        TrayAction::OpenUi => None,
        TrayAction::RestoreWindowsWallpaper => Some(IpcRequest::RestoreDefaultWallpaper),
        TrayAction::Quit => Some(IpcRequest::Shutdown),
    }
}

/// Builds a quoted Windows `Run` registry command line, handling spaces, metacharacters, and portable mode.
pub fn build_startup_command(exe_path: &Path, portable_mode: bool) -> String {
    let raw = exe_path.to_string_lossy().replace('"', "");
    let quoted = format!("\"{raw}\"");
    if portable_mode {
        format!("{quoted} --portable")
    } else {
        quoted
    }
}

/// Abstraction for `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` autostart management.
pub trait StartupManager {
    fn set_enabled(
        &mut self,
        exe_path: &Path,
        portable_mode: bool,
        enabled: bool,
    ) -> Result<(), String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_disabled_and_invalid_hotkeys() {
        assert_eq!(parse_hotkey("  "), Ok(None));
        assert_eq!(
            parse_hotkey("ctrl+Alt+p"),
            Ok(Some(HotkeyBinding {
                modifiers: MOD_CONTROL | MOD_ALT,
                virtual_key: u32::from(b'P'),
            }))
        );
        assert_eq!(
            parse_hotkey("Shift+F10"),
            Ok(Some(HotkeyBinding {
                modifiers: MOD_SHIFT,
                virtual_key: 0x79,
            }))
        );
        assert!(matches!(
            parse_hotkey("Ctrl+Ctrl+P"),
            Err(HotkeyError::DuplicateModifier(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+Alt"),
            Err(HotkeyError::MissingOrDuplicateKey)
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+Banana"),
            Err(HotkeyError::UnsupportedToken(_))
        ));
    }

    #[test]
    fn builds_quoted_startup_command_with_portable_flag() {
        assert_eq!(
            build_startup_command(Path::new(r"C:\Apps\Vela\vela-engine.exe"), false),
            "\"C:\\Apps\\Vela\\vela-engine.exe\""
        );
        assert_eq!(
            build_startup_command(Path::new(r"C:\Program Files\Vela\vela-engine.exe"), true),
            r#""C:\Program Files\Vela\vela-engine.exe" --portable"#
        );
    }

    #[test]
    fn maps_tray_actions_to_ipc_and_i18n_keys() {
        let running = tray_menu_items(false);
        assert_eq!(running[0].i18n_key, "tray.pause");
        let paused = tray_menu_items(true);
        assert_eq!(paused[0].i18n_key, "tray.resume");

        assert_eq!(
            tray_action_to_ipc(TrayAction::TogglePause, false, false),
            Some(IpcRequest::SetPaused(true))
        );
        assert_eq!(
            tray_action_to_ipc(TrayAction::ToggleMute, false, true),
            Some(IpcRequest::SetMuted(false))
        );
        assert_eq!(tray_action_to_ipc(TrayAction::OpenUi, false, false), None);
        assert_eq!(
            tray_action_to_ipc(TrayAction::RestoreWindowsWallpaper, false, false),
            Some(IpcRequest::RestoreDefaultWallpaper)
        );
        assert_eq!(
            tray_action_to_ipc(TrayAction::Quit, false, false),
            Some(IpcRequest::Shutdown)
        );
    }

    #[test]
    fn qa_r2_bug_016_build_startup_command_special_chars_and_unhandled_portable_flag() {
        let p = Path::new(r"C:\Vela&100%;test\vela-engine.exe");
        let cmd = build_startup_command(p, true);
        // No spaces -> build_startup_command omits quotes around '&', ';', '%' shell metacharacters.
        assert!(
            cmd.starts_with('"'),
            "expected metacharacter path without spaces to be quoted, got: {cmd}"
        );
        let vn = Path::new(r"C:\Hình nền [2026]\Vela & 100% test\Vela.exe");
        assert_eq!(
            build_startup_command(vn, false),
            r#""C:\Hình nền [2026]\Vela & 100% test\Vela.exe""#
        );
        assert_eq!(
            build_startup_command(vn, true),
            r#""C:\Hình nền [2026]\Vela & 100% test\Vela.exe" --portable"#
        );
        let quoted_in = Path::new("C:\\Bad\"Name\\Vela.exe");
        assert_eq!(
            build_startup_command(quoted_in, false),
            r#""C:\BadName\Vela.exe""#
        );
    }
}
