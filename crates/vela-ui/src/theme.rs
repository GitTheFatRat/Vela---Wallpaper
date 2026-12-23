use eframe::egui::{self, Color32, CornerRadius, Shadow, Stroke, Visuals};

pub const SIDEBAR_WIDTH: f32 = 200.0;
pub const INSPECTOR_WIDTH: f32 = 280.0;
pub const CONTENT_PADDING: f32 = 20.0;
pub const DEFAULT_WINDOW_SIZE: [f32; 2] = [1040.0, 680.0];
pub const MIN_WINDOW_SIZE: [f32; 2] = [840.0, 560.0];

pub const RADIUS_CONTROL: u8 = 6;
pub const RADIUS_CARD: u8 = 8;
pub const RADIUS_MODAL: u8 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub window_bg: Color32,
    pub sidebar_bg: Color32,
    pub surface: Color32,
    pub surface_hover: Color32,
    pub control_bg: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_text: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
}

impl Palette {
    pub const DARK: Self = Self {
        window_bg: Color32::from_rgb(0x14, 0x14, 0x16),
        sidebar_bg: Color32::from_rgb(0x19, 0x19, 0x1C),
        surface: Color32::from_rgb(0x1E, 0x1E, 0x22),
        surface_hover: Color32::from_rgb(0x25, 0x25, 0x2A),
        control_bg: Color32::from_rgb(0x2E, 0x2E, 0x36),
        border: Color32::from_rgb(0x2C, 0x2C, 0x32),
        text_primary: Color32::from_rgb(0xED, 0xED, 0xEF),
        text_secondary: Color32::from_rgb(0xA1, 0xA1, 0xAA),
        text_muted: Color32::from_rgb(0x8E, 0x8E, 0x98),
        accent: Color32::from_rgb(0x5E, 0x8B, 0xFF),
        accent_hover: Color32::from_rgb(0x72, 0x9B, 0xFF),
        accent_text: Color32::from_rgb(0x14, 0x14, 0x16),
        success: Color32::from_rgb(0x4B, 0xA6, 0x7A),
        warning: Color32::from_rgb(0xC8, 0x94, 0x45),
        danger: Color32::from_rgb(0xD9, 0x6B, 0x6B),
    };

    pub const LIGHT: Self = Self {
        window_bg: Color32::from_rgb(0xF5, 0xF5, 0xF7),
        sidebar_bg: Color32::from_rgb(0xEC, 0xEC, 0xEF),
        surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
        surface_hover: Color32::from_rgb(0xF0, 0xF0, 0xF3),
        control_bg: Color32::from_rgb(0xDD, 0xDD, 0xE3),
        border: Color32::from_rgb(0xDF, 0xDF, 0xE4),
        text_primary: Color32::from_rgb(0x18, 0x18, 0x1B),
        text_secondary: Color32::from_rgb(0x52, 0x52, 0x5B),
        text_muted: Color32::from_rgb(0x5E, 0x5E, 0x68),
        accent: Color32::from_rgb(0x2F, 0x63, 0xE0),
        accent_hover: Color32::from_rgb(0x25, 0x53, 0xC4),
        accent_text: Color32::WHITE,
        success: Color32::from_rgb(0x22, 0x6A, 0x4A),
        warning: Color32::from_rgb(0x8A, 0x5E, 0x14),
        danger: Color32::from_rgb(0xB5, 0x3D, 0x3D),
    };

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Light => Self::LIGHT,
        }
    }
}

/// Applies the `docs/DESIGN.md` Quiet Utility palette, 1px borders, and flat geometry.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    let p = Palette::for_mode(mode);
    let mut visuals = match mode {
        ThemeMode::Dark => Visuals::dark(),
        ThemeMode::Light => Visuals::light(),
    };

    visuals.panel_fill = p.window_bg;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.window_bg;
    visuals.faint_bg_color = p.sidebar_bg;
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.window_corner_radius = CornerRadius::same(RADIUS_MODAL);
    visuals.override_text_color = Some(p.text_primary);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0, p.text_primary);

    visuals.widgets.noninteractive.bg_fill = p.surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    // Distinct rail/track fill so sliders remain visible when idle; buttons stay on `surface`.
    visuals.widgets.inactive.bg_fill = p.control_bg;
    visuals.widgets.inactive.weak_bg_fill = p.surface;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.hovered.bg_fill = p.surface_hover;
    visuals.widgets.hovered.weak_bg_fill = p.surface_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.weak_bg_fill = p.accent_hover;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.accent_text);
    visuals.widgets.active.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    ctx.set_visuals(visuals);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Color32) -> f32 {
        let ch = |v: u8| {
            let s = f32::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn dark_and_light_palettes_have_readable_contrast_and_toggle() {
        assert_eq!(ThemeMode::Dark.toggle(), ThemeMode::Light);
        assert_eq!(ThemeMode::Light.toggle(), ThemeMode::Dark);

        assert!(contrast_ratio(Palette::DARK.text_primary, Palette::DARK.window_bg) >= 7.0);
        assert!(contrast_ratio(Palette::LIGHT.text_primary, Palette::LIGHT.window_bg) >= 7.0);
        assert!(contrast_ratio(Palette::DARK.text_secondary, Palette::DARK.surface) >= 4.5);
        assert!(contrast_ratio(Palette::LIGHT.text_secondary, Palette::LIGHT.surface) >= 4.5);
    }

    #[test]
    fn qa_r9_bug_053_text_muted_contrast_below_wcag_aa_4_5() {
        let dark_muted_surface = contrast_ratio(Palette::DARK.text_muted, Palette::DARK.surface);
        let light_muted_surface = contrast_ratio(Palette::LIGHT.text_muted, Palette::LIGHT.surface);
        let light_muted_sidebar =
            contrast_ratio(Palette::LIGHT.text_muted, Palette::LIGHT.sidebar_bg);
        assert!(
            dark_muted_surface >= 4.5 && light_muted_surface >= 4.5 && light_muted_sidebar >= 4.5,
            "text_muted contrast below 4.5:1 — dark_surface={dark_muted_surface:.2}, light_surface={light_muted_surface:.2}, light_sidebar={light_muted_sidebar:.2}"
        );
    }

    #[test]
    fn sl_r19_palette_wcag_aa_contrast_all_semantic_tokens() {
        for (name, p) in [("dark", Palette::DARK), ("light", Palette::LIGHT)] {
            for (bg_name, bg) in [("accent", p.accent), ("accent_hover", p.accent_hover)] {
                let cr = contrast_ratio(p.accent_text, bg);
                assert!(cr >= 4.5, "{name} accent_text on {bg_name} = {cr:.2}");
            }
            for (bg_name, bg) in [
                ("window_bg", p.window_bg),
                ("sidebar_bg", p.sidebar_bg),
                ("surface", p.surface),
            ] {
                for (fg_name, fg) in [
                    ("text_primary", p.text_primary),
                    ("text_secondary", p.text_secondary),
                    ("text_muted", p.text_muted),
                    ("success", p.success),
                    ("warning", p.warning),
                    ("danger", p.danger),
                ] {
                    let cr = contrast_ratio(fg, bg);
                    assert!(cr >= 4.5, "{name} {fg_name} on {bg_name} = {cr:.2}");
                }
            }
        }
    }
}
