use std::ops::RangeInclusive;

use eframe::egui::{self, CornerRadius, Stroke};
use vela_core::boost::OptimizePreset;
use vela_core::config::FitMode;
use vela_core::library::LibraryEntry;
use vela_core::package::PackageKind;
use vela_core::upscale::{
    plan_scale_dimensions, ScaleDirection, UpscaleModel, UpscaleProgress, UpscaleTarget,
};

use crate::pages::library::draw_preview_box;
use crate::pages::settings::fit_mode_label;
use crate::state::{NavPage, UiState};
use crate::theme::{
    apply_primary_button_visuals, glass_card_frame, segmented_pill_frame, GlassTokens, Palette,
    RADIUS_CONTROL,
};

fn is_editing_active_entry(state: &UiState) -> bool {
    state.selected_entry_id.is_some() && state.selected_entry_id == state.active_entry_id
}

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
    ui.spacing_mut().slider_width = (ui.available_width() - 4.0).max(110.0);
    let resp = ui.add(egui::Slider::new(value, range).show_value(false));
    ui.spacing_mut().slider_width = prev_slider_w;
    ui.add_space(5.0);
    let commit = resp.drag_stopped() || (resp.changed() && !resp.dragged());
    (resp.changed(), commit)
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

/// Returns `Some((decoded_fps, cap_fps))` only when video speed exceeds a finite `max_fps` cap.
///
/// `max_fps == 0` means Unlimited in config and never triggers an over-decode warning.
pub fn speed_overdecode_warning(
    kind: PackageKind,
    default_fps: u32,
    speed: f32,
    max_fps: u32,
) -> Option<(u32, u32)> {
    if kind != PackageKind::Video || default_fps == 0 || max_fps == 0 {
        return None;
    }
    let safe_speed = if speed.is_finite() {
        speed.clamp(0.5, 2.0)
    } else {
        1.0
    };
    let decoded = (default_fps as f32 * safe_speed).round() as u32;
    (decoded > max_fps).then_some((decoded, max_fps))
}

fn show_playback_controls(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    palette: Palette,
) -> (bool, bool, bool) {
    let mut changed = false;
    let mut live_changed = false;
    let mut force_ipc = false;

    let vol_pct = format!("{:.0}%", (state.inspector.volume * 100.0).round());
    let (vc, vs) = labeled_slider(
        ui,
        state.catalog.t("library.volume"),
        &mut state.inspector.volume,
        0.0..=1.0,
        vol_pct,
        palette,
    );
    changed |= vc;
    if vs && is_editing_active_entry(state) {
        state.commit_inspector();
        state.notify_engine_active_config_changed();
    }
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("library.volume_unavailable")).size(10.5),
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
    let effective_cap = vela_core::config::resolve_configured_fps_cap(
        state.config.performance.unlimited_fps,
        state.config.performance.max_fps,
        state.config.performance.match_video_fps,
        (entry.kind == PackageKind::Video && entry.default_fps > 0)
            .then_some(f64::from(entry.default_fps)),
    );
    if let Some((decoded, cap)) = effective_cap.and_then(|cap| {
        speed_overdecode_warning(entry.kind, entry.default_fps, state.inspector.speed, cap)
    }) {
        ui.colored_label(
            palette.warning,
            egui::RichText::new(state.catalog.t_args(
                "library.speed_overdecode_hint",
                &[("decoded", &decoded.to_string()), ("cap", &cap.to_string())],
            ))
            .size(10.5),
        );
        ui.add_space(4.0);
    }
    (changed, live_changed, force_ipc)
}

fn show_color_controls(
    ui: &mut egui::Ui,
    state: &mut UiState,
    palette: Palette,
) -> (bool, bool, bool) {
    let mut changed = false;
    let mut live_changed = false;
    let mut force_ipc = false;

    let sliders = [
        (
            "library.brightness",
            &mut state.inspector.brightness,
            -0.5..=0.5,
            true,
        ),
        (
            "library.contrast",
            &mut state.inspector.contrast,
            0.5..=1.5,
            false,
        ),
        (
            "library.saturation",
            &mut state.inspector.saturation,
            0.0..=2.0,
            false,
        ),
        (
            "library.sharpness",
            &mut state.inspector.sharpness,
            0.0..=1.0,
            false,
        ),
    ];
    for (key, val, range, signed) in sliders {
        let formatted = if signed {
            format!("{:+.2}", *val)
        } else {
            format!("{:.2}", *val)
        };
        let (c, s) = labeled_slider(ui, state.catalog.t(key), val, range, formatted, palette);
        changed |= c;
        live_changed |= c || s;
        force_ipc |= s;
    }
    (changed, live_changed, force_ipc)
}

fn show_fit_mode_control(
    ui: &mut egui::Ui,
    state: &mut UiState,
    palette: Palette,
) -> (bool, bool, bool) {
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
    let diff = state.inspector.fit_mode != prev_fit;
    (diff, diff, diff)
}

fn show_optimize_section(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    glass: &GlassTokens,
) {
    if entry.kind != PackageKind::Video {
        return;
    }
    let palette = glass.palette;
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("library.optimize_title")).strong(),
        );
        ui.add_space(4.0);
        egui::ComboBox::from_id_salt("vela_inspector_optimize_preset")
            .width(ui.available_width())
            .selected_text(state.catalog.t(state.optimize_preset.i18n_key()))
            .show_ui(ui, |ui| {
                for preset in OptimizePreset::ALL {
                    let label = state.catalog.t(preset.i18n_key());
                    ui.selectable_value(&mut state.optimize_preset, preset, label);
                }
            });
        ui.add_space(6.0);
        let ffmpeg_ready = state.is_ffmpeg_ready();
        let label = if state.optimize_running {
            state.catalog.t("library.optimize_running")
        } else {
            state.catalog.t("library.optimize_create")
        };
        if ui
            .add_enabled(
                ffmpeg_ready && !state.optimize_running,
                egui::Button::new(label),
            )
            .clicked()
        {
            state.start_optimize_copy();
        }
        if !ffmpeg_ready {
            ui.add_space(4.0);
            ui.colored_label(
                palette.text_muted,
                egui::RichText::new(state.catalog.t("library.optimize_requires_ffmpeg")).size(10.5),
            );
            ui.add_space(2.0);
            if ui
                .small_button(state.catalog.t("library.open_addons_cache"))
                .clicked()
            {
                state.page = NavPage::Addons;
                state.refresh_addon_statuses();
                state.refresh_cache_sizes();
            }
        }
    });
}

fn show_upscale_progress(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    let (label, fraction) = match state.upscale_stage {
        Some(UpscaleProgress::Upscaling {
            done_frames,
            total_frames,
        }) => {
            let frac = if total_frames > 0 {
                (done_frames as f32 / total_frames as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let text = state.catalog.t_args(
                "upscale.stage_upscaling",
                &[
                    ("done", &done_frames.to_string()),
                    ("total", &total_frames.to_string()),
                ],
            );
            (text, frac)
        }
        Some(UpscaleProgress::Downscaling) => (
            state.catalog.t("upscale.stage_downscaling").to_string(),
            0.5,
        ),
        Some(UpscaleProgress::Encoding) => {
            (state.catalog.t("upscale.stage_encoding").to_string(), 0.95)
        }
        _ => (
            state.catalog.t("upscale.stage_extracting").to_string(),
            0.05,
        ),
    };
    let eta_suffix = state
        .upscale_eta
        .snapshot_at(std::time::Instant::now())
        .map(|eta| crate::pages::addons::format_eta_suffix(&state.catalog, eta));
    ui.horizontal_wrapped(|ui| {
        let full = match eta_suffix {
            Some(ref s) => format!("{label} · {s}"),
            None => label,
        };
        ui.colored_label(palette.text_secondary, egui::RichText::new(full).size(10.5));
    });
    ui.add_space(4.0);
    ui.add(egui::ProgressBar::new(fraction).desired_width(ui.available_width()));
    ui.add_space(6.0);
    if ui.button(state.catalog.t("upscale.cancel")).clicked() {
        state.cancel_video_upscale();
    }
}

fn short_scale_label(target: UpscaleTarget, catalog: &vela_core::i18n::Catalog) -> &str {
    match target {
        UpscaleTarget::Off => catalog.t("upscale.original_short"),
        UpscaleTarget::Hd720p => "720p",
        UpscaleTarget::Fhd1080p => "1080p",
        UpscaleTarget::Qhd2K => "2K",
        UpscaleTarget::Uhd4K => "4K",
    }
}

fn show_resolution_pills(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    glass: &GlassTokens,
    busy: bool,
) {
    let palette = glass.palette;
    let source_dims = entry.width.zip(entry.height);
    let source_badge = state.catalog.t("upscale.source_badge").to_string();
    ui.colored_label(palette.text_muted, state.catalog.t("upscale.resolution"));
    ui.add_enabled_ui(!busy, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            for target in UpscaleTarget::ALL {
                let is_same = source_dims.is_some_and(|(w, h)| {
                    matches!(
                        plan_scale_dimensions(w, h, target),
                        Ok(Some(d)) if d.direction == ScaleDirection::Same
                    )
                });
                let selected = state.upscale_target == target;
                let text = short_scale_label(target, &state.catalog);
                let fg = if selected {
                    palette.accent_text
                } else if is_same {
                    palette.text_muted
                } else {
                    palette.text_secondary
                };
                let resp = segmented_pill_frame(glass, selected)
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(text).color(fg).size(11.0))
                                .selectable(false),
                        );
                    })
                    .response;
                let mut click_resp = ui.interact(
                    resp.rect,
                    egui::Id::unique(("vela_scale_pill", target.i18n_key())),
                    if is_same {
                        egui::Sense::hover()
                    } else {
                        egui::Sense::click()
                    },
                );
                if is_same {
                    click_resp = click_resp.on_hover_text(format!(
                        "{} ({source_badge})",
                        state.catalog.t(target.i18n_key())
                    ));
                }
                if !is_same && click_resp.clicked() {
                    state.upscale_target = target;
                }
            }
        });
    });
}

fn show_upscale_selectors(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    direction: Option<ScaleDirection>,
    glass: &GlassTokens,
    busy: bool,
) {
    let palette = glass.palette;
    show_resolution_pills(ui, state, entry, glass, busy);
    if let Some(dir) = direction {
        let (key, color) = match dir {
            ScaleDirection::Upscale => ("upscale.mode_upscale", palette.accent),
            ScaleDirection::Downscale => ("upscale.mode_downscale", palette.success),
            ScaleDirection::Same => ("upscale.same_resolution_hint", palette.text_muted),
        };
        ui.add_space(4.0);
        ui.colored_label(color, egui::RichText::new(state.catalog.t(key)).size(10.5));
    }
    if direction != Some(ScaleDirection::Downscale) && state.upscale_target != UpscaleTarget::Off {
        ui.add_space(4.0);
        ui.colored_label(palette.text_muted, state.catalog.t("upscale.style"));
        ui.add_enabled_ui(!busy, |ui| {
            egui::ComboBox::from_id_salt("vela_inspector_upscale_model")
                .width(ui.available_width())
                .selected_text(state.catalog.t(state.upscale_model.i18n_key()))
                .show_ui(ui, |ui| {
                    for model in UpscaleModel::ALL {
                        let label = state.catalog.t(model.i18n_key());
                        ui.selectable_value(&mut state.upscale_model, model, label);
                    }
                });
        });
    }
    ui.add_space(4.0);
    ui.add_enabled(
        !busy,
        egui::Checkbox::new(
            &mut state.upscale_auto_apply,
            state.catalog.t("upscale.auto_apply"),
        ),
    );
}

fn show_upscale_actions(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    is_downscale: bool,
    is_noop: bool,
    palette: Palette,
) {
    let tools_ready = if is_downscale {
        state.is_ffmpeg_tools_ready()
    } else {
        state.is_upscale_tools_ready()
    };
    let btn_key = match (is_downscale, state.upscale_auto_apply) {
        (true, true) => "upscale.start_downscale",
        (true, false) => "upscale.start_downscale_only",
        (false, true) => "upscale.start",
        (false, false) => "upscale.start_only",
    };
    if ui
        .add_enabled(
            !is_noop && tools_ready && !entry.missing,
            egui::Button::new(state.catalog.t(btn_key)),
        )
        .clicked()
    {
        state.start_video_upscale();
    }
    if !is_noop && !tools_ready {
        let req_key = if is_downscale {
            "upscale.requires_ffmpeg"
        } else {
            "upscale.requires_tools"
        };
        ui.add_space(4.0);
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t(req_key)).size(10.5),
        );
    }
    ui.add_space(4.0);
    if ui
        .small_button(state.catalog.t("library.open_addons_cache"))
        .clicked()
    {
        state.page = NavPage::Addons;
        state.refresh_addon_statuses();
        state.refresh_cache_sizes();
    }
}

fn show_upscale_section(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    glass: &GlassTokens,
) {
    if entry.kind != PackageKind::Video {
        return;
    }
    let palette = glass.palette;
    let direction = state.scale_direction_for_entry(entry);
    let is_downscale = direction == Some(ScaleDirection::Downscale);
    let is_noop =
        state.upscale_target == UpscaleTarget::Off || direction == Some(ScaleDirection::Same);

    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.colored_label(
                palette.text_primary,
                egui::RichText::new(state.catalog.t("upscale.title")).strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.colored_label(
                    palette.text_muted,
                    egui::RichText::new(format!("{}fps", entry.default_fps))
                        .font(egui::FontId::monospace(10.5)),
                );
            });
        });
        ui.add_space(4.0);
        let busy = state.is_upscale_worker_busy();
        show_upscale_selectors(ui, state, entry, direction, glass, busy);
        ui.add_space(6.0);
        if busy {
            show_upscale_progress(ui, state, palette);
        } else {
            show_upscale_actions(ui, state, entry, is_downscale, is_noop, palette);
        }
    });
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
            apply_primary_button_visuals(ui.visuals_mut(), palette);
            ui.add_sized(
                [full_w, 30.0],
                egui::Button::new(
                    egui::RichText::new(state.catalog.t("library.apply"))
                        .color(palette.accent_text)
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

    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let palette = glass.palette;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut changed = false;
            glass_card_frame(&glass).inner_margin(10.0).show(ui, |ui| {
                let preview_w = ui.available_width().max(150.0);
                let _ = draw_preview_box(ui, state, &entry_snapshot, preview_w, palette);
                ui.add_space(8.0);
                changed |= show_metadata_fields(ui, state, palette);
                ui.add_space(8.0);
                show_action_buttons(ui, state, &selected_id, palette);
            });
            ui.add_space(10.0);
            show_upscale_section(ui, state, &entry_snapshot, &glass);
            ui.add_space(10.0);
            let mut live_changed = false;
            let mut force_ipc = false;
            glass_card_frame(&glass).inner_margin(10.0).show(ui, |ui| {
                let (c1, l1, f1) = show_playback_controls(ui, state, &entry_snapshot, palette);
                let (c2, l2, f2) = show_color_controls(ui, state, palette);
                let (c3, l3, f3) = show_fit_mode_control(ui, state, palette);
                changed |= c1 || c2 || c3;
                live_changed |= l1 || l2 || l3;
                force_ipc |= f1 || f2 || f3;
            });
            if changed {
                state.commit_inspector();
            }
            if live_changed && is_editing_active_entry(state) {
                state.send_live_playback_params(force_ipc);
            }
            ui.add_space(10.0);
            show_optimize_section(ui, state, &entry_snapshot, &glass);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round2_editing_active_entry_false_when_both_none() {
        let dir = std::env::temp_dir().join(format!("vela_inspector_r2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = vela_core::paths::resolve_app_paths_with_config(&dir, &dir, true);
        let mut state = UiState::new_with_paths(paths);
        state.selected_entry_id = None;
        state.active_entry_id = None;
        assert!(!is_editing_active_entry(&state));

        state.selected_entry_id = Some("a".to_string());
        state.active_entry_id = Some("b".to_string());
        assert!(!is_editing_active_entry(&state));

        state.active_entry_id = Some("a".to_string());
        assert!(is_editing_active_entry(&state));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
