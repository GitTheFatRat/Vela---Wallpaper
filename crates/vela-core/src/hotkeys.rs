use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Adds `MOD_NOREPEAT` for Win32 `RegisterHotKey` without polluting canonical `HotkeyBinding`.
pub fn win32_register_modifiers(modifiers: u32) -> u32 {
    modifiers | MOD_NOREPEAT
}

pub const HOTKEY_PAUSE: &str = "pause";
pub const HOTKEY_NEXT: &str = "next";
pub const HOTKEY_MUTE: &str = "mute";
pub const HOTKEY_DRAWER: &str = "desktop_drawer";

pub const DEFAULT_HOTKEY_PAUSE: &str = "Ctrl+Alt+P";
pub const DEFAULT_HOTKEY_NEXT: &str = "Ctrl+Alt+Right";
pub const DEFAULT_HOTKEY_MUTE: &str = "Ctrl+Alt+M";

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
    #[error("global hotkey requires at least one modifier (Ctrl, Alt, Shift, or Win)")]
    MissingModifier,
    #[error("duplicate hotkey binding '{0}' assigned to multiple actions")]
    DuplicateBinding(String),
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
    if modifiers == 0 {
        return Err(HotkeyError::MissingModifier);
    }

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

/// Formats a parsed `HotkeyBinding` back into canonical text (e.g. `"Ctrl+Alt+Right"`).
pub fn format_hotkey(binding: HotkeyBinding) -> String {
    let mut parts = Vec::with_capacity(5);
    if (binding.modifiers & MOD_CONTROL) != 0 {
        parts.push("Ctrl".to_string());
    }
    if (binding.modifiers & MOD_ALT) != 0 {
        parts.push("Alt".to_string());
    }
    if (binding.modifiers & MOD_SHIFT) != 0 {
        parts.push("Shift".to_string());
    }
    if (binding.modifiers & MOD_WIN) != 0 {
        parts.push("Win".to_string());
    }
    let key = match binding.virtual_key {
        0x20 => "Space".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        vk @ 0x70..=0x7B => format!("F{}", (vk - 0x70) + 1),
        vk @ (0x30..=0x39 | 0x41..=0x5A) => char::from(vk as u8).to_string(),
        vk => format!("0x{vk:02X}"),
    };
    parts.push(key);
    parts.join("+")
}

/// Normalizes a `(action -> raw hotkey)` map, rejecting invalid syntax or duplicate bindings.
pub fn validate_hotkey_map(
    raw: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, (String, HotkeyError)> {
    let mut out = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (action, text) in raw {
        if let Some(binding) = parse_hotkey(text).map_err(|err| (action.clone(), err))? {
            let formatted = format_hotkey(binding);
            if !used.insert(formatted.clone()) {
                return Err((action.clone(), HotkeyError::DuplicateBinding(formatted)));
            }
            out.insert(action.clone(), formatted);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_validates_hotkeys() {
        assert_eq!(parse_hotkey("  "), Ok(None));
        let b = parse_hotkey("ctrl+alt+right").unwrap().unwrap();
        assert_eq!(format_hotkey(b), "Ctrl+Alt+Right");
        let p = parse_hotkey("alt+shift+f10").unwrap().unwrap();
        assert_eq!(format_hotkey(p), "Alt+Shift+F10");

        let mut map = BTreeMap::new();
        map.insert(HOTKEY_PAUSE.to_string(), "ctrl+alt+p".to_string());
        map.insert(HOTKEY_NEXT.to_string(), "".to_string());
        let cleaned = validate_hotkey_map(&map).unwrap();
        assert_eq!(
            cleaned.get(HOTKEY_PAUSE).map(String::as_str),
            Some("Ctrl+Alt+P")
        );
        assert!(!cleaned.contains_key(HOTKEY_NEXT));

        map.insert(HOTKEY_MUTE.to_string(), "Ctrl+Banana".to_string());
        assert!(validate_hotkey_map(&map).is_err());

        // Edge cases: duplicate modifiers (aliases), empty token, F13, non-ASCII, duplicate binding.
        assert!(matches!(
            parse_hotkey("Ctrl+Control+P"),
            Err(HotkeyError::DuplicateModifier(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl++P"),
            Err(HotkeyError::UnsupportedToken(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+F13"),
            Err(HotkeyError::UnsupportedToken(_))
        ));
        assert!(matches!(
            parse_hotkey("Ctrl+đ"),
            Err(HotkeyError::UnsupportedToken(_))
        ));
        assert_eq!(parse_hotkey("  alt + space "), parse_hotkey("Alt+Space"));

        let mut dup = BTreeMap::new();
        dup.insert(HOTKEY_PAUSE.to_string(), "Ctrl+Alt+P".to_string());
        dup.insert(HOTKEY_NEXT.to_string(), " ctrl+alt+p ".to_string());
        assert!(matches!(
            validate_hotkey_map(&dup),
            Err((_, HotkeyError::DuplicateBinding(k))) if k == "Ctrl+Alt+P"
        ));

        let mut disabled = BTreeMap::new();
        disabled.insert(HOTKEY_PAUSE.to_string(), "   ".to_string());
        disabled.insert(HOTKEY_NEXT.to_string(), "".to_string());
        assert!(validate_hotkey_map(&disabled).unwrap().is_empty());
    }

    #[test]
    fn sl_r10_modifiers_aliases_norepeat_and_bare_key_rejection() {
        // Aliases normalize identically and win32_register_modifiers always sets MOD_NOREPEAT.
        let a = parse_hotkey("Control+Alt+P").unwrap().unwrap();
        let b = parse_hotkey("ctrl+alt+p").unwrap().unwrap();
        assert_eq!(a, b);
        assert_eq!(a.modifiers & MOD_NOREPEAT, 0);
        assert_eq!(
            win32_register_modifiers(a.modifiers),
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT
        );
        let super_k = parse_hotkey("Super+Meta+Space");
        assert!(matches!(super_k, Err(HotkeyError::DuplicateModifier(_))));
        assert_eq!(
            format_hotkey(parse_hotkey("Meta+Left").unwrap().unwrap()),
            "Win+Left"
        );
        assert_eq!(
            format_hotkey(parse_hotkey("Super+Up").unwrap().unwrap()),
            "Win+Up"
        );
        assert_eq!(
            format_hotkey(parse_hotkey("Shift+Down").unwrap().unwrap()),
            "Shift+Down"
        );
        for k in [
            "F1", "F12", "0", "9", "A", "Z", "Space", "Left", "Right", "Up", "Down",
        ] {
            let parsed = parse_hotkey(&format!("Ctrl+{k}")).unwrap().unwrap();
            assert_ne!(parsed.virtual_key, 0);
            assert_eq!(
                parse_hotkey(k),
                Err(HotkeyError::MissingModifier),
                "bare key {k} must be rejected so typing is not hijacked"
            );
        }
        // Unsupported keys must stay rejected so parser never passes something Win32 maps wrongly.
        for bad in [
            "Ctrl+Enter",
            "Ctrl+Return",
            "Ctrl+Esc",
            "Ctrl+Escape",
            "Ctrl+Plus",
            "Ctrl+,",
            "Ctrl+-",
            "Ctrl++P",
            "Ctrl+F13",
            "Ctrl+F24",
            "Ctrl+đ",
            "Ctrl+Control+P",
        ] {
            assert!(parse_hotkey(bad).is_err(), "expected {bad} rejected");
        }
        // Duplicate binding detected after alias normalization.
        let mut dup = BTreeMap::new();
        dup.insert(HOTKEY_PAUSE.to_string(), "Control+Alt+P".to_string());
        dup.insert(HOTKEY_NEXT.to_string(), "ctrl+alt+p".to_string());
        assert!(matches!(
            validate_hotkey_map(&dup),
            Err((_, HotkeyError::DuplicateBinding(k))) if k == "Ctrl+Alt+P"
        ));
    }
}
