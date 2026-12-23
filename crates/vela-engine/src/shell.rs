use std::path::Path;

use thiserror::Error;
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

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyBinding {
    pub modifiers: u32,
    pub virtual_key: u32,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HotkeyError {
    #[error("duplicate modifier '{0}' in hotkey")]
    DuplicateModifier(String),
    #[error("unsupported key or token '{0}' in hotkey")]
    UnsupportedToken(String),
    #[error("hotkey must specify exactly one primary key")]
    MissingOrDuplicateKey,
}

/// Parses a hotkey string such as `"Ctrl+Alt+P"`. Empty/whitespace returns `Ok(None)` (disabled).
pub fn parse_hotkey(raw: &str) -> Result<Option<HotkeyBinding>, HotkeyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let mut modifiers = 0u32;
    let mut virtual_key: Option<u32> = None;

    for token in trimmed.split('+').map(str::trim) {
        if token.is_empty() {
            return Err(HotkeyError::UnsupportedToken(raw.to_string()));
        }
        let lower = token.to_ascii_lowercase();
        let mod_flag = match lower.as_str() {
            "ctrl" | "control" => Some(MOD_CONTROL),
            "alt" => Some(MOD_ALT),
            "shift" => Some(MOD_SHIFT),
            "win" | "super" | "meta" => Some(MOD_WIN),
            _ => None,
        };

        if let Some(flag) = mod_flag {
            if (modifiers & flag) != 0 {
                return Err(HotkeyError::DuplicateModifier(token.to_string()));
            }
            modifiers |= flag;
            continue;
        }

        if virtual_key.is_some() {
            return Err(HotkeyError::MissingOrDuplicateKey);
        }
        virtual_key = Some(parse_virtual_key(&lower)?);
    }

    let Some(vk) = virtual_key else {
        return Err(HotkeyError::MissingOrDuplicateKey);
    };

    Ok(Some(HotkeyBinding {
        modifiers,
        virtual_key: vk,
    }))
}

fn parse_virtual_key(lower: &str) -> Result<u32, HotkeyError> {
    if lower.len() == 1 {
        let ch = lower.as_bytes()[0];
        if ch.is_ascii_alphabetic() {
            return Ok(u32::from(ch.to_ascii_uppercase()));
        }
        if ch.is_ascii_digit() {
            return Ok(u32::from(ch));
        }
    }

    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Ok(0x70 + (n - 1));
            }
        }
    }

    match lower {
        "space" => Ok(0x20),
        "left" => Ok(0x25),
        "up" => Ok(0x26),
        "right" => Ok(0x27),
        "down" => Ok(0x28),
        _ => Err(HotkeyError::UnsupportedToken(lower.to_string())),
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
    }
}
