use eframe::egui::{self, Color32, CornerRadius, Shadow, Stroke, Visuals};
use vela_core::config::{
    UiAppearanceConfig, UiBackgroundMode, DEFAULT_UI_GLASS_OPACITY, DEFAULT_UI_SCRIM_OPACITY,
    MAX_UI_GLASS_OPACITY, MIN_UI_GLASS_OPACITY,
};

pub const SIDEBAR_WIDTH: f32 = 212.0;
pub const INSPECTOR_WIDTH: f32 = 280.0;
pub const SETTINGS_MAX_WIDTH: f32 = 760.0;
pub const CONTENT_PADDING: f32 = 20.0;
pub const DEFAULT_WINDOW_SIZE: [f32; 2] = [1040.0, 680.0];
pub const MIN_WINDOW_SIZE: [f32; 2] = [840.0, 560.0];

pub const RADIUS_CONTROL: u8 = 8;
pub const RADIUS_CARD: u8 = 10;
pub const RADIUS_MODAL: u8 = 12;
pub const GLASS_POPUP_MIN_ALPHA: u8 = 244;
pub const GLASS_STATUS_MIN_ALPHA: u8 = 246;
const GLASS_SPECULAR_ALPHA: u8 = 23; // ~0.09 subtle 1px highlight border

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlassTokens {
    pub enabled: bool,
    pub mode: ThemeMode,
    pub palette: Palette,
    pub glass_opacity: u8,
    pub scrim_opacity: u8,
}

impl GlassTokens {
    pub fn solid(mode: ThemeMode) -> Self {
        Self {
            enabled: false,
            mode,
            palette: Palette::for_mode(mode),
            glass_opacity: DEFAULT_UI_GLASS_OPACITY,
            scrim_opacity: DEFAULT_UI_SCRIM_OPACITY,
        }
    }

    pub fn from_config(mode: ThemeMode, ui: &UiAppearanceConfig, has_backdrop: bool) -> Self {
        let enabled = has_backdrop
            && ui.background_mode != UiBackgroundMode::Solid
            && !ui.reduce_transparency;
        Self {
            enabled,
            mode,
            palette: Palette::for_mode(mode),
            glass_opacity: ui
                .glass_opacity
                .clamp(MIN_UI_GLASS_OPACITY, MAX_UI_GLASS_OPACITY),
            scrim_opacity: ui.scrim_opacity,
        }
    }
}

fn with_alpha(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

fn glass_alpha(opacity_pct: u8) -> u8 {
    let clamped = opacity_pct.clamp(MIN_UI_GLASS_OPACITY, MAX_UI_GLASS_OPACITY);
    ((f32::from(clamped) / 100.0) * 255.0).round() as u8
}

pub fn glass_surface_fill(tokens: &GlassTokens) -> Color32 {
    if !tokens.enabled {
        tokens.palette.surface
    } else {
        with_alpha(tokens.palette.surface, glass_alpha(tokens.glass_opacity))
    }
}

pub fn glass_sidebar_fill(tokens: &GlassTokens) -> Color32 {
    if !tokens.enabled {
        tokens.palette.sidebar_bg
    } else {
        with_alpha(tokens.palette.sidebar_bg, glass_alpha(tokens.glass_opacity))
    }
}

/// Keeps the bottom status bar legible over high-contrast custom backdrops.
pub fn glass_status_fill(tokens: &GlassTokens) -> Color32 {
    if !tokens.enabled {
        tokens.palette.sidebar_bg
    } else {
        let alpha = glass_alpha(tokens.glass_opacity).max(GLASS_STATUS_MIN_ALPHA);
        with_alpha(tokens.palette.sidebar_bg, alpha)
    }
}

/// Popups, combo-boxes, tooltips, and modals always keep alpha >= `GLASS_POPUP_MIN_ALPHA` (244).
pub fn glass_popup_fill(tokens: &GlassTokens) -> Color32 {
    if !tokens.enabled {
        tokens.palette.surface
    } else {
        let alpha = glass_alpha(tokens.glass_opacity).max(GLASS_POPUP_MIN_ALPHA);
        with_alpha(tokens.palette.surface, alpha)
    }
}

pub fn nav_pill_hover_fill(mode: ThemeMode) -> Color32 {
    match mode {
        ThemeMode::Dark => Color32::from_rgba_unmultiplied(255, 255, 255, 12),
        ThemeMode::Light => Color32::from_rgba_unmultiplied(15, 23, 42, 16),
    }
}

pub fn glass_specular_stroke(tokens: &GlassTokens) -> Stroke {
    if !tokens.enabled {
        return Stroke::new(1.0, tokens.palette.border);
    }
    let color = match tokens.mode {
        ThemeMode::Dark => Color32::from_rgba_unmultiplied(255, 255, 255, GLASS_SPECULAR_ALPHA),
        ThemeMode::Light => Color32::from_rgba_unmultiplied(15, 23, 42, GLASS_SPECULAR_ALPHA),
    };
    Stroke::new(1.0, color)
}

pub fn glass_card_frame(tokens: &GlassTokens) -> egui::Frame {
    egui::Frame::NONE
        .fill(glass_surface_fill(tokens))
        .stroke(glass_specular_stroke(tokens))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(14.0)
}

/// Renders a single centered column capped at `max_width`, collapsing cleanly down to narrow sizes.
pub fn centered_settings_column(
    ui: &mut egui::Ui,
    max_width: f32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let avail = ui.available_width();
    let col_w = avail.min(max_width).max(240.0);
    let side_pad = ((avail - col_w) * 0.5).max(0.0);
    ui.horizontal(|ui| {
        if side_pad > 0.0 {
            ui.add_space(side_pad);
        }
        ui.allocate_ui_with_layout(
            egui::vec2(col_w, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_max_width(col_w);
                add_contents(ui);
            },
        );
    });
}

pub fn active_card_stroke(tokens: &GlassTokens, selected: bool) -> Stroke {
    if selected {
        Stroke::new(1.5, tokens.palette.accent)
    } else {
        glass_specular_stroke(tokens)
    }
}

pub fn glass_badge_fill() -> Color32 {
    Color32::from_rgba_unmultiplied(0x14, 0x16, 0x1C, 210)
}

pub fn accent_tint_fill(palette: Palette, alpha: u8) -> Color32 {
    with_alpha(palette.accent, alpha)
}

/// Applies primary accent styling consistently across idle, hovered, and pressed button states.
pub fn apply_primary_button_visuals(visuals: &mut Visuals, palette: Palette) {
    visuals.widgets.inactive.weak_bg_fill = palette.accent;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.accent_text);
    visuals.widgets.hovered.weak_bg_fill = palette.accent_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.accent_hover);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.accent_text);
    visuals.widgets.active.weak_bg_fill = palette.accent_hover;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.accent_hover);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, palette.accent_text);
}

pub fn nav_pill_frame(tokens: &GlassTokens, selected: bool) -> egui::Frame {
    let (fill, stroke) = if selected {
        let tint_alpha = if tokens.mode == ThemeMode::Dark {
            42
        } else {
            28
        };
        (
            accent_tint_fill(tokens.palette, tint_alpha),
            Stroke::new(1.0, accent_tint_fill(tokens.palette, 95)),
        )
    } else {
        (Color32::TRANSPARENT, Stroke::NONE)
    };
    egui::Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
        .inner_margin(egui::Margin::symmetric(10, 6))
}

pub fn segmented_pill_frame(tokens: &GlassTokens, selected: bool) -> egui::Frame {
    let (fill, stroke) = if selected {
        (
            tokens.palette.accent,
            Stroke::new(1.0, tokens.palette.accent),
        )
    } else if tokens.enabled {
        (
            with_alpha(
                tokens.palette.surface_hover,
                glass_alpha(tokens.glass_opacity),
            ),
            glass_specular_stroke(tokens),
        )
    } else {
        (
            tokens.palette.surface,
            Stroke::new(1.0, tokens.palette.border),
        )
    };
    egui::Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
        .inner_margin(egui::Margin::symmetric(10, 4))
}

/// Applies the `docs/DESIGN.md` Quiet Utility palette with opaque surfaces.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    apply_theme_with_glass(ctx, mode, &GlassTokens::solid(mode));
}

/// Applies theme visuals, keeping opaque fallbacks when glass is disabled and high-alpha popups.
pub fn apply_theme_with_glass(ctx: &egui::Context, mode: ThemeMode, glass: &GlassTokens) {
    let p = Palette::for_mode(mode);
    let mut visuals = match mode {
        ThemeMode::Dark => Visuals::dark(),
        ThemeMode::Light => Visuals::light(),
    };

    let popup_fill = glass_popup_fill(glass);
    let panel_fill = if glass.enabled {
        Color32::TRANSPARENT
    } else {
        p.window_bg
    };
    let border_stroke = glass_specular_stroke(glass);

    visuals.panel_fill = panel_fill;
    visuals.window_fill = popup_fill;
    visuals.extreme_bg_color = p.window_bg;
    visuals.faint_bg_color = glass_sidebar_fill(glass);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.window_stroke = border_stroke;
    visuals.window_corner_radius = CornerRadius::same(RADIUS_MODAL);
    visuals.override_text_color = Some(p.text_primary);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0, p.text_primary);

    visuals.widgets.noninteractive.bg_fill = popup_fill;
    visuals.widgets.noninteractive.bg_stroke = border_stroke;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    // Distinct rail/track fill so sliders remain visible when idle; buttons stay on `surface`.
    visuals.widgets.inactive.bg_fill = p.control_bg;
    visuals.widgets.inactive.weak_bg_fill = glass_surface_fill(glass);
    visuals.widgets.inactive.bg_stroke = border_stroke;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.hovered.bg_fill = p.surface_hover;
    visuals.widgets.hovered.weak_bg_fill = p.surface_hover;
    visuals.widgets.hovered.bg_stroke = border_stroke;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.weak_bg_fill = p.accent_hover;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.accent_text);
    visuals.widgets.active.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.open.bg_fill = popup_fill;
    visuals.widgets.open.weak_bg_fill = p.surface_hover;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(RADIUS_CONTROL);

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

    #[test]
    fn glass_tokens_fallback_opaque_and_keep_popups_high_alpha() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = Palette::for_mode(mode);

            let solid_cfg = UiAppearanceConfig::default();
            let solid = GlassTokens::from_config(mode, &solid_cfg, true);
            assert!(!solid.enabled);
            assert_eq!(glass_surface_fill(&solid), p.surface);
            assert_eq!(glass_sidebar_fill(&solid), p.sidebar_bg);
            assert_eq!(glass_popup_fill(&solid), p.surface);
            assert_eq!(glass_specular_stroke(&solid), Stroke::new(1.0, p.border));

            let mut reduced_cfg = UiAppearanceConfig {
                background_mode: UiBackgroundMode::CustomImage,
                glass_opacity: 40,
                reduce_transparency: true,
                ..Default::default()
            };
            let reduced = GlassTokens::from_config(mode, &reduced_cfg, true);
            assert!(!reduced.enabled);
            assert_eq!(glass_surface_fill(&reduced), p.surface);
            assert_eq!(glass_sidebar_fill(&reduced), p.sidebar_bg);

            // Missing backdrop texture also falls back cleanly to opaque surfaces.
            reduced_cfg.reduce_transparency = false;
            let no_tex = GlassTokens::from_config(mode, &reduced_cfg, false);
            assert!(!no_tex.enabled);
            assert_eq!(glass_surface_fill(&no_tex), p.surface);

            // Active glass uses configured alpha for panels/cards but clamps popups/status high.
            let active = GlassTokens::from_config(mode, &reduced_cfg, true);
            assert!(active.enabled);
            assert!(glass_surface_fill(&active).a() < 200);
            assert!(glass_sidebar_fill(&active).a() < 200);
            assert!(glass_status_fill(&active).a() >= GLASS_STATUS_MIN_ALPHA);
            assert!(glass_popup_fill(&active).a() >= GLASS_POPUP_MIN_ALPHA);
            assert_eq!(
                glass_specular_stroke(&active).color.a(),
                GLASS_SPECULAR_ALPHA
            );
        }
    }

    fn blend_over(fg: Color32, bg: Color32) -> Color32 {
        let [fr, fg_c, fb, fa] = fg.to_srgba_unmultiplied();
        let a = f32::from(fa) / 255.0;
        let inv = 1.0 - a;
        let mix = |f: u8, b: u8| (f32::from(f) * a + f32::from(b) * inv).round() as u8;
        Color32::from_rgb(mix(fr, bg.r()), mix(fg_c, bg.g()), mix(fb, bg.b()))
    }

    #[test]
    fn popup_status_and_open_widget_keep_wcag_contrast_over_extreme_backdrops() {
        let extremos = [Color32::WHITE, Color32::BLACK];
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = Palette::for_mode(mode);
            let cfg = UiAppearanceConfig {
                background_mode: UiBackgroundMode::CustomImage,
                glass_opacity: 40,
                scrim_opacity: 20,
                reduce_transparency: false,
                ..Default::default()
            };
            let glass = GlassTokens::from_config(mode, &cfg, true);
            let scrim = crate::backdrop::scrim_color(mode, cfg.scrim_opacity);
            for raw_bg in extremos {
                let scrimmed = blend_over(scrim, raw_bg);
                let popup_eff = blend_over(glass_popup_fill(&glass), scrimmed);
                let status_eff = blend_over(glass_status_fill(&glass), scrimmed);
                for (fg_name, fg) in [
                    ("text_primary", p.text_primary),
                    ("text_secondary", p.text_secondary),
                    ("text_muted", p.text_muted),
                    ("danger", p.danger),
                ] {
                    let cr = contrast_ratio(fg, popup_eff);
                    assert!(
                        cr >= 4.5,
                        "{mode:?} popup {fg_name} over {raw_bg:?} = {cr:.2}"
                    );
                }
                for (fg_name, fg) in [("text_secondary", p.text_secondary), ("danger", p.danger)] {
                    let cr = contrast_ratio(fg, status_eff);
                    assert!(
                        cr >= 4.5,
                        "{mode:?} status {fg_name} over {raw_bg:?} = {cr:.2}"
                    );
                }
            }

            let ctx = egui::Context::default();
            apply_theme_with_glass(&ctx, mode, &glass);
            let visuals = ctx.global_style().visuals.clone();
            assert_eq!(visuals.widgets.open.bg_fill, glass_popup_fill(&glass));
            assert_eq!(visuals.widgets.open.bg_stroke, Stroke::new(1.0, p.accent));
            assert_eq!(
                visuals.widgets.open.corner_radius,
                CornerRadius::same(RADIUS_CONTROL)
            );
            assert_eq!(visuals.window_fill, glass_popup_fill(&glass));
        }

        let dark_hover = nav_pill_hover_fill(ThemeMode::Dark).to_srgba_unmultiplied();
        let light_hover = nav_pill_hover_fill(ThemeMode::Light).to_srgba_unmultiplied();
        assert!(dark_hover[0] > 200 && dark_hover[3] > 0);
        assert!(light_hover[0] < 40 && light_hover[3] > 0);
    }

    #[test]
    fn round2_primary_button_visuals_keep_contrast_across_hover_and_active() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = Palette::for_mode(mode);
            let mut visuals = Visuals::dark();
            apply_primary_button_visuals(&mut visuals, p);
            for w in [
                visuals.widgets.inactive,
                visuals.widgets.hovered,
                visuals.widgets.active,
            ] {
                assert_eq!(w.fg_stroke.color, p.accent_text);
                assert!(contrast_ratio(w.fg_stroke.color, w.weak_bg_fill) >= 4.5);
            }
        }
    }
}
