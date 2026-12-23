use std::ops::RangeInclusive;

use eframe::egui::{self, Color32, CornerRadius, Stroke};
use vela_core::boost::OptimizePreset;
use vela_core::config::FitMode;
use vela_core::library::LibraryEntry;
use vela_core::package::PackageKind;

use crate::pages::library::draw_preview_box;
use crate::pages::settings::fit_mode_label;
use crate::state::UiState;
use crate::theme::{Palette, RADIUS_CONTROL};

fn labeled_slider(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    formatted: String,
    palette: Palette,
) -> (bool, bool) {
    ui.horizontal(|ui| {
        ui.colored_label(palette.text_secondary, label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.monospace(formatted);
        });
    });
    let prev_slider_w = ui.spacing().slider_width;
    ui.spacing_mut().slider_width = (ui.available_width() - 4.0).max(120.0);
    let resp = ui.add(egui::Slider::new(value, range).show_value(false));
    ui.spacing_mut().slider_width = prev_slider_w;
    ui.add_space(6.0);
    (resp.changed(), resp.drag_stopped())
}

fn show_metadata_fields(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) -> bool {
    let mut changed = false;
    ui.colored_label(
        palette.text_secondary,
        state.catalog.t("library.title_field"),
    );
    if ui
        .add(egui::TextEdit::singleline(&mut state.inspector.title).desired_width(f32::INFINITY))
        .changed()
    {
        changed = true;
    }
    ui.add_space(6.0);
    ui.colored_label(
        palette.text_secondary,
        state.catalog.t("library.tags_field"),
    );
    if ui
        .add(
            egui::TextEdit::singleline(&mut state.inspector.tags_text).desired_width(f32::INFINITY),
        )
        .changed()
    {
        changed = true;
    }
    ui.add_space(4.0);
    if ui
        .checkbox(
            &mut state.inspector.favorite,
            state.catalog.t("library.favorites"),
        )
        .changed()
    {
        changed = true;
    }
    changed
}

fn show_sliders_and_fit(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    palette: Palette,
) -> (bool, bool, bool) {
    let mut changed = false;
    let mut live_changed = false;
    let mut force_ipc = false;

    let vol_pct = format!("{:.0}%", (state.inspector.volume * 100.0).round());
    ui.add_enabled_ui(false, |ui| {
        let _ = labeled_slider(
            ui,
            state.catalog.t("library.volume"),
            &mut state.inspector.volume,
            0.0..=1.0,
            vol_pct,
            palette,
        );
    });
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("library.volume_unavailable")).size(11.0),
    );
    ui.add_space(4.0);

    let speed_str = format!("{:.2}x", state.inspector.speed);
    let (sc, ss) = labeled_slider(
        ui,
        state.catalog.t("library.speed"),
        &mut state.inspector.speed,
        0.5..=2.0,
        speed_str,
        palette,
    );
    changed |= sc;
    live_changed |= sc || ss;
    force_ipc |= ss;
    if entry.kind == PackageKind::Video && entry.default_fps > 0 {
        let decoded = (entry.default_fps as f32 * state.inspector.speed).round() as u32;
        let cap = state.config.performance.max_fps.max(1);
        if decoded > cap {
            ui.colored_label(
                palette.warning,
                egui::RichText::new(state.catalog.t_args(
                    "library.speed_overdecode_hint",
                    &[("decoded", &decoded.to_string()), ("cap", &cap.to_string())],
                ))
                .size(11.0),
            );
            ui.add_space(4.0);
        }
    }

    let bright_str = format!("{:+.2}", state.inspector.brightness);
    let (bc, bs) = labeled_slider(
        ui,
        state.catalog.t("library.brightness"),
        &mut state.inspector.brightness,
        -0.5..=0.5,
        bright_str,
        palette,
    );
    changed |= bc;
    live_changed |= bc || bs;
    force_ipc |= bs;

    let contrast_str = format!("{:.2}", state.inspector.contrast);
    let (cc, cs) = labeled_slider(
        ui,
        state.catalog.t("library.contrast"),
        &mut state.inspector.contrast,
        0.5..=1.5,
        contrast_str,
        palette,
    );
    changed |= cc;
    live_changed |= cc || cs;
    force_ipc |= cs;

    let sat_str = format!("{:.2}", state.inspector.saturation);
    let (satc, sats) = labeled_slider(
        ui,
        state.catalog.t("library.saturation"),
        &mut state.inspector.saturation,
        0.0..=2.0,
        sat_str,
        palette,
    );
    changed |= satc;
    live_changed |= satc || sats;
    force_ipc |= sats;

    let sharp_str = format!("{:.2}", state.inspector.sharpness);
    let (shc, shs) = labeled_slider(
        ui,
        state.catalog.t("library.sharpness"),
        &mut state.inspector.sharpness,
        0.0..=1.0,
        sharp_str,
        palette,
    );
    changed |= shc;
    live_changed |= shc || shs;
    force_ipc |= shs;

    ui.colored_label(
        palette.text_secondary,
        state.catalog.t("settings.display.fit_mode"),
    );
    let prev_fit = state.inspector.fit_mode;
    egui::ComboBox::from_id_salt("vela_inspector_fit_mode")
        .width(ui.available_width())
        .selected_text(fit_mode_label(&state.catalog, state.inspector.fit_mode))
        .show_ui(ui, |ui| {
            for mode in [
                FitMode::Fill,
                FitMode::Fit,
                FitMode::Stretch,
                FitMode::Center,
            ] {
                let label = fit_mode_label(&state.catalog, mode);
                ui.selectable_value(&mut state.inspector.fit_mode, mode, label);
            }
        });
    if state.inspector.fit_mode != prev_fit {
        changed = true;
        live_changed = true;
        force_ipc = true;
    }
    (changed, live_changed, force_ipc)
}

fn show_optimize_section(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    palette: Palette,
) {
    if entry.kind != PackageKind::Video {
        return;
    }
    ui.separator();
    ui.add_space(4.0);
    ui.colored_label(
        palette.text_secondary,
        state.catalog.t("library.optimize_title"),
    );
    egui::ComboBox::from_id_salt("vela_inspector_optimize_preset")
        .width(ui.available_width())
        .selected_text(state.catalog.t(state.optimize_preset.i18n_key()))
        .show_ui(ui, |ui| {
            for preset in OptimizePreset::ALL {
                let label = state.catalog.t(preset.i18n_key());
                ui.selectable_value(&mut state.optimize_preset, preset, label);
            }
        });
    ui.add_space(4.0);
    let ffmpeg_ready = state.is_ffmpeg_ready();
    let label = if state.optimize_running {
        state.catalog.t("library.optimize_running")
    } else {
        state.catalog.t("library.optimize_create")
    };
    let clicked = ui
        .add_enabled(
            ffmpeg_ready && !state.optimize_running,
            egui::Button::new(label),
        )
        .clicked();
    if clicked {
        state.start_optimize_copy();
    }
    if !ffmpeg_ready {
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("library.optimize_requires_ffmpeg")).size(11.0),
        );
    }
}

fn show_action_buttons(
    ui: &mut egui::Ui,
    state: &mut UiState,
    selected_id: &str,
    palette: Palette,
) {
    let full_w = ui.available_width();
    let apply_clicked = ui
        .scope(|ui| {
            let visuals = ui.visuals_mut();
            visuals.widgets.inactive.weak_bg_fill = palette.accent;
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.accent);
            visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            visuals.widgets.hovered.weak_bg_fill = palette.accent_hover;
            visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.accent_hover);
            visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            visuals.widgets.active.weak_bg_fill = palette.accent_hover;
            visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
            ui.add_sized(
                [full_w, 30.0],
                egui::Button::new(
                    egui::RichText::new(state.catalog.t("library.apply"))
                        .color(Color32::WHITE)
                        .strong(),
                )
                .corner_radius(CornerRadius::same(RADIUS_CONTROL)),
            )
            .clicked()
        })
        .inner;
    if apply_clicked {
        state.apply_selected_wallpaper();
    }

    ui.add_space(6.0);
    let gap = 8.0;
    let half_w = ((full_w - gap) * 0.5).max(80.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        if ui
            .add_sized(
                [half_w, 26.0],
                egui::Button::new(state.catalog.t("library.export"))
                    .fill(palette.surface)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(RADIUS_CONTROL)),
            )
            .clicked()
        {
            if let Some(dest) = rfd::FileDialog::new().pick_folder() {
                let export_dir = dest.join(format!("{selected_id}.vela"));
                if let Err(err) = state.export_selected_package(&export_dir) {
                    state.set_status(err, true);
                }
            }
        }
        let remove_clicked = ui
            .scope(|ui| {
                let visuals = ui.visuals_mut();
                visuals.widgets.inactive.weak_bg_fill = palette.surface;
                visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border);
                visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text_secondary);
                visuals.widgets.hovered.weak_bg_fill = palette.surface_hover;
                visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.danger);
                visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.danger);
                ui.add_sized(
                    [half_w, 26.0],
                    egui::Button::new(state.catalog.t("library.remove"))
                        .corner_radius(CornerRadius::same(RADIUS_CONTROL)),
                )
                .clicked()
            })
            .inner;
        if remove_clicked {
            state.remove_entry(selected_id);
        }
    });
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let Some(selected_id) = state.selected_entry_id.clone() else {
        return;
    };
    let Some(entry_snapshot) = state.library.get(&selected_id).cloned() else {
        state.selected_entry_id = None;
        return;
    };

    let palette = Palette::for_mode(state.theme);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let preview_w = ui.available_width().max(160.0);
            let _ = draw_preview_box(ui, state, &entry_snapshot, preview_w, palette);
            ui.add_space(10.0);

            let mut changed = show_metadata_fields(ui, state, palette);
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            let (slider_changed, live_changed, force_ipc) =
                show_sliders_and_fit(ui, state, &entry_snapshot, palette);
            if slider_changed {
                changed = true;
            }
            if changed {
                state.commit_inspector();
            }
            if live_changed && state.selected_entry_id == state.active_entry_id {
                state.send_live_playback_params(force_ipc);
            }

            ui.add_space(8.0);
            show_optimize_section(ui, state, &entry_snapshot, palette);
            ui.add_space(10.0);
            show_action_buttons(ui, state, &selected_id, palette);
        });
}
