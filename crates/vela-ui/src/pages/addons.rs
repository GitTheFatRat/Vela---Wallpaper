use eframe::egui::{self, CornerRadius, Stroke};
use vela_core::addons::{AddonProgress, AddonStatus};
use vela_core::boost::{
    compute_boost_plan, estimate_boost_plan_disk_bytes, select_best_rife_model, BoostJobState,
    BoostOutputResolution, BoostSharpen, TargetFpsMode,
};
use vela_core::i18n::Catalog;
use vela_core::package::PackageKind;
use vela_core::progress::{format_duration_compact, format_rate_fps, EtaStatus};
use vela_core::upscale::{plan_scale_dimensions, ScaleDirection, UpscaleModel};

use crate::state::UiState;
use crate::theme::{
    centered_settings_column, glass_card_frame, GlassTokens, Palette, SETTINGS_MAX_WIDTH,
};

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let palette = glass.palette;

    egui::ScrollArea::vertical()
        .id_salt("vela_addons_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            centered_settings_column(ui, SETTINGS_MAX_WIDTH, |ui| {
                ui.colored_label(
                    palette.text_primary,
                    egui::RichText::new(state.catalog.t("addons.title"))
                        .size(20.0)
                        .strong(),
                );
                ui.add_space(10.0);
                show_runtime_addons_card(ui, state, &glass);
                ui.add_space(12.0);
                show_boost_fps_card(ui, state, &glass);
                ui.add_space(12.0);
                show_cache_card(ui, state, &glass);
                ui.add_space(24.0);
            });
        });
}

fn draw_flat_bar(
    ui: &mut egui::Ui,
    width: f32,
    fraction: f32,
    fill_color: egui::Color32,
    bg: egui::Color32,
) {
    let (bar_rect, _) = ui.allocate_exact_size(egui::vec2(width, 4.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(bar_rect, CornerRadius::same(2), bg);
    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.0 {
        let mut fill = bar_rect;
        fill.set_width(bar_rect.width() * clamped);
        ui.painter()
            .rect_filled(fill, CornerRadius::same(2), fill_color);
    }
}

fn format_progress_line(state: &UiState, progress: &AddonProgress) -> (String, bool) {
    match progress {
        AddonProgress::Checking { id } => (
            state.catalog.t_args("addons.checking", &[("id", id)]),
            false,
        ),
        AddonProgress::Downloading { id, percent } => {
            let pct = format!("{percent:.0}");
            (
                state
                    .catalog
                    .t_args("addons.downloading", &[("id", id), ("pct", &pct)]),
                false,
            )
        }
        AddonProgress::Verifying { id } => (
            state.catalog.t_args("addons.verifying", &[("id", id)]),
            false,
        ),
        AddonProgress::Extracting { id } => (
            state.catalog.t_args("addons.extracting", &[("id", id)]),
            false,
        ),
        AddonProgress::SkippedExisting { id, path } => (format!("{id}: {}", path.display()), false),
        AddonProgress::Completed { id, .. } => (
            state.catalog.t_args("addons.completed", &[("id", id)]),
            false,
        ),
        AddonProgress::NeedsConsent {
            asset_name,
            size_bytes,
            tag_name,
            ..
        } => {
            let mb = format!("{:.0}", *size_bytes as f64 / (1024.0 * 1024.0));
            (
                state.catalog.t_args(
                    "addons.consent_hint",
                    &[("tag", tag_name), ("asset", asset_name), ("mb", &mb)],
                ),
                true,
            )
        }
        AddonProgress::Failed { id, reason } => (format!("{id}: {reason}"), true),
        AddonProgress::Cancelled => (state.catalog.t("addons.cancelled").to_string(), false),
    }
}

fn show_runtime_addons_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.colored_label(
                palette.text_primary,
                egui::RichText::new(state.catalog.t("addons.section_runtime")).strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(state.catalog.t("addons.open_folder")).clicked() {
                    let dir = state.paths.addons_dir.clone();
                    state.open_directory(&dir);
                }
                if state.addon_running {
                    if ui.button(state.catalog.t("addons.cancel")).clicked() {
                        state.cancel_addon_setup();
                    }
                } else if ui.button(state.catalog.t("addons.check")).clicked() {
                    state.refresh_addon_statuses();
                }
            });
        });
        ui.add_space(4.0);
        ui.colored_label(palette.text_muted, state.catalog.t("addons.runtime_hint"));
        ui.add_space(8.0);
        let mut auto_setup = state.settings.auto_setup_addons;
        if ui
            .checkbox(
                &mut auto_setup,
                state.catalog.t("settings.storage.auto_setup_addons"),
            )
            .changed()
        {
            state.set_auto_setup_addons(auto_setup);
        }

        // Only show the blue progress bar while a background addon transfer is actively running.
        if state.addon_running {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let pct = state.addon_progress_pct.clamp(0.0, 100.0);
                draw_flat_bar(ui, 300.0, pct / 100.0, palette.accent, palette.border);
                ui.monospace(format!("{pct:.0}%"));
            });
            if let Some(ref st) = state.addon_setup_status {
                let (line, _) = format_progress_line(state, st);
                ui.colored_label(palette.text_secondary, line);
            }
        } else if let Some(ref st) = state.addon_setup_status {
            if matches!(
                st,
                AddonProgress::Failed { .. } | AddonProgress::NeedsConsent { .. }
            ) {
                let (line, _) = format_progress_line(state, st);
                let color = if matches!(st, AddonProgress::Failed { .. }) {
                    palette.danger
                } else {
                    palette.warning
                };
                ui.add_space(6.0);
                ui.colored_label(color, line);
            }
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);

        show_addons_grid(ui, state, palette);
    });
}

fn show_addons_grid(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    let count = state.addon_specs.len();
    egui::Grid::new("vela_addons_grid")
        .num_columns(3)
        .spacing([20.0, 10.0])
        .striped(false)
        .show(ui, |ui| {
            ui.colored_label(palette.text_muted, state.catalog.t("addons.col_name"));
            ui.colored_label(palette.text_muted, state.catalog.t("addons.col_status"));
            ui.colored_label(palette.text_muted, state.catalog.t("addons.col_actions"));
            ui.end_row();

            for idx in 0..count {
                show_addon_row(ui, state, palette, idx);
                ui.end_row();
            }
        });
}

fn addon_status_display(
    state: &UiState,
    status: &AddonStatus,
    palette: Palette,
) -> (String, egui::Color32) {
    match status {
        AddonStatus::InstalledLocal { detail, .. } => (
            format!("{} ({detail})", state.catalog.t("addons.status_local")),
            palette.success,
        ),
        AddonStatus::InstalledSystem { .. } => (
            state.catalog.t("addons.status_system").to_string(),
            palette.success,
        ),
        AddonStatus::NeedsConsent {
            size_bytes,
            tag_name,
            ..
        } => {
            let mb = *size_bytes as f64 / (1024.0 * 1024.0);
            (
                format!(
                    "{} — {tag_name} ({mb:.0} MB)",
                    state.catalog.t("addons.status_needs_consent")
                ),
                palette.warning,
            )
        }
        AddonStatus::Error { reason } => (
            format!("{}: {reason}", state.catalog.t("addons.status_error")),
            palette.danger,
        ),
        AddonStatus::Missing => (
            state.catalog.t("addons.status_missing").to_string(),
            palette.text_secondary,
        ),
    }
}

fn show_addon_action_buttons(
    ui: &mut egui::Ui,
    state: &mut UiState,
    status: &AddonStatus,
    idx: usize,
) {
    let transfer_enabled = !state.addon_running;
    let mutate_enabled = transfer_enabled && !state.is_media_tool_busy();
    match status {
        AddonStatus::Missing => {
            if ui
                .add_enabled(
                    transfer_enabled,
                    egui::Button::new(state.catalog.t("addons.install")),
                )
                .clicked()
            {
                state.start_addon_install_one(idx, false);
            }
        }
        AddonStatus::NeedsConsent { .. } => {
            if ui
                .add_enabled(
                    transfer_enabled,
                    egui::Button::new(state.catalog.t("addons.install_unverified")),
                )
                .clicked()
            {
                state.start_addon_install_one(idx, true);
            }
        }
        AddonStatus::Error { .. } => {
            if ui
                .add_enabled(
                    transfer_enabled,
                    egui::Button::new(state.catalog.t("addons.retry")),
                )
                .clicked()
            {
                state.start_addon_install_one(idx, false);
            }
        }
        AddonStatus::InstalledLocal { .. } => {
            if ui
                .add_enabled(
                    mutate_enabled,
                    egui::Button::new(state.catalog.t("addons.remove")),
                )
                .clicked()
            {
                state.remove_addon_by_index(idx);
            }
        }
        AddonStatus::InstalledSystem { .. } => {}
    }

    if !matches!(status, AddonStatus::InstalledSystem { .. })
        && ui
            .add_enabled(
                mutate_enabled,
                egui::Button::new(state.catalog.t("addons.locate")),
            )
            .clicked()
    {
        if let Some(picked) = rfd::FileDialog::new()
            .add_filter("Executable", &["exe"])
            .pick_file()
        {
            if let Err(err) = state.locate_addon_exe(idx, &picked) {
                state.set_status(err, true);
            }
        }
    }
}

fn show_addon_row(ui: &mut egui::Ui, state: &mut UiState, palette: Palette, idx: usize) {
    let id = state.addon_specs[idx].id.clone();
    let status = state
        .addon_statuses
        .get(idx)
        .cloned()
        .unwrap_or(AddonStatus::Missing);
    let (status_label, status_color) = addon_status_display(state, &status, palette);

    ui.monospace(&id);
    ui.scope(|ui| {
        ui.set_max_width(250.0);
        let pill_fill = egui::Color32::from_rgba_unmultiplied(
            status_color.r(),
            status_color.g(),
            status_color.b(),
            28,
        );
        egui::Frame::NONE
            .fill(pill_fill)
            .stroke(Stroke::new(1.0, status_color))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(8, 2))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(status_label)
                            .color(status_color)
                            .font(egui::FontId::monospace(10.5)),
                    )
                    .wrap(),
                );
            });
    });
    ui.horizontal(|ui| {
        show_addon_action_buttons(ui, state, &status, idx);
    });
}

fn show_boost_fps_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("addons.section_boost")).strong(),
        );
        ui.add_space(10.0);
        show_boost_inputs(ui, state, palette);
        ui.add_space(10.0);
        show_boost_actions_and_progress(ui, state, palette);
    });
}

fn show_boost_inputs(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    let videos: Vec<(String, std::path::PathBuf)> = state
        .library
        .entries
        .iter()
        .filter(|e| e.kind == PackageKind::Video && !e.missing)
        .map(|e| (e.title.clone(), e.source_path.clone()))
        .collect();

    let mut picked_video: Option<std::path::PathBuf> = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("addons.video_label"));
        let selected_text = state
            .boost_video_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| state.catalog.t("addons.no_video_selected").to_string());
        egui::ComboBox::from_id_salt("vela_boost_video_picker")
            .selected_text(selected_text)
            .width(240.0)
            .show_ui(ui, |ui| {
                for (title, path) in &videos {
                    let is_selected = state.boost_video_path.as_ref() == Some(path);
                    if ui.selectable_label(is_selected, title).clicked() {
                        picked_video = Some(path.clone());
                    }
                }
            });
        if ui.button(state.catalog.t("addons.browse")).clicked() {
            if let Some(picked) = rfd::FileDialog::new()
                .add_filter("Video", &["mp4", "mkv", "webm", "mov"])
                .pick_file()
            {
                picked_video = Some(picked);
            }
        }
    });
    if let Some(video_path) = picked_video {
        state.request_boost_source_meta(Some(video_path));
    }

    let source_fps = state
        .boost_video_meta
        .as_ref()
        .and_then(|m| m.meta.as_ref().ok().map(|v| v.1))
        .or_else(|| {
            state.boost_video_path.as_ref().and_then(|p| {
                state
                    .library
                    .entries
                    .iter()
                    .find(|e| &e.source_path == p)
                    .map(|e| e.default_fps)
            })
        })
        .unwrap_or(25);
    show_boost_target_and_plan(ui, state, source_fps, palette);
}

pub fn has_sufficient_disk(free_bytes: Option<u64>, required_bytes: u64) -> bool {
    free_bytes.is_none_or(|free| free >= required_bytes)
}

fn active_boost_source_dims_and_secs(state: &UiState) -> ((u32, u32), u64) {
    if let Some(&(dims, _, dur)) = state
        .boost_video_meta
        .as_ref()
        .and_then(|m| m.meta.as_ref().ok())
    {
        return (dims, dur.ceil().max(1.0) as u64);
    }
    if let Some(dims) = state.boost_video_path.as_ref().and_then(|p| {
        state
            .library
            .entries
            .iter()
            .find(|e| &e.source_path == p)
            .and_then(|e| e.width.zip(e.height))
    }) {
        return (dims, 30);
    }
    ((1920, 1080), 30)
}

fn show_boost_target_and_plan(
    ui: &mut egui::Ui,
    state: &mut UiState,
    source_fps: u32,
    palette: Palette,
) {
    let (src_dims, duration_secs) = active_boost_source_dims_and_secs(state);
    let display_dims = state.detected_display_size;
    let (model_name, supports_n) = select_best_rife_model(&state.installed_rife_models());

    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("addons.target_fps_label"));
        let is_custom = matches!(state.boost_target_mode, TargetFpsMode::Custom(_));
        if ui
            .selectable_label(
                state.boost_target_mode == TargetFpsMode::Off,
                state.catalog.t("upscale.target_off"),
            )
            .clicked()
        {
            state.boost_target_mode = TargetFpsMode::Off;
        }
        for (label, mode) in [
            ("x2", TargetFpsMode::X2),
            ("x4", TargetFpsMode::X4),
            ("60", TargetFpsMode::Fps60),
            ("120", TargetFpsMode::Fps120),
            ("144", TargetFpsMode::Fps144),
        ] {
            if ui
                .selectable_label(state.boost_target_mode == mode, label)
                .clicked()
            {
                state.boost_target_mode = mode;
            }
        }
        if ui
            .selectable_label(is_custom, state.catalog.t("addons.target_custom"))
            .clicked()
        {
            let parsed = state
                .boost_custom_fps_text
                .trim()
                .parse::<u32>()
                .unwrap_or(60);
            state.boost_target_mode = TargetFpsMode::Custom(parsed);
        }
    });

    if matches!(state.boost_target_mode, TargetFpsMode::Custom(_)) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(state.catalog.t("addons.custom_fps_label"));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut state.boost_custom_fps_text).desired_width(72.0),
            );
            if resp.changed() {
                let parsed = state
                    .boost_custom_fps_text
                    .trim()
                    .parse::<u32>()
                    .unwrap_or(0);
                state.boost_target_mode = TargetFpsMode::Custom(parsed);
            }
        });
    }

    show_boost_options_and_estimate(
        ui,
        state,
        src_dims,
        duration_secs,
        display_dims,
        source_fps,
        &model_name,
        supports_n,
        palette,
    );
}

fn tier_direction(src_dims: (u32, u32), res: BoostOutputResolution) -> Option<ScaleDirection> {
    let target = res.as_upscale_target()?;
    plan_scale_dimensions(src_dims.0, src_dims.1, target)
        .ok()
        .flatten()
        .map(|d| d.direction)
}

fn show_boost_resolution_tiers(
    ui: &mut egui::Ui,
    state: &mut UiState,
    src_dims: (u32, u32),
    palette: Palette,
) {
    let has_known_dims = state
        .boost_video_meta
        .as_ref()
        .and_then(|m| m.meta.as_ref().ok())
        .is_some()
        || state
            .boost_video_path
            .as_ref()
            .and_then(|p| {
                state
                    .library
                    .entries
                    .iter()
                    .find(|e| &e.source_path == p)
                    .and_then(|e| e.width.zip(e.height))
            })
            .is_some();
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("addons.output_res_label"));
        let source_badge = state.catalog.t("upscale.source_badge");
        for res in BoostOutputResolution::ALL_TIERS {
            let is_same =
                has_known_dims && tier_direction(src_dims, res) == Some(ScaleDirection::Same);
            let label = if is_same {
                format!("{} ({source_badge})", state.catalog.t(res.i18n_key()))
            } else {
                state.catalog.t(res.i18n_key()).to_string()
            };
            if ui
                .add_enabled(
                    !is_same,
                    egui::Button::selectable(state.boost_output_res == res, label),
                )
                .clicked()
            {
                state.boost_output_res = res;
            }
        }
    });
    if let Some(dir) = tier_direction(src_dims, state.boost_output_res) {
        let (key, color) = match dir {
            ScaleDirection::Upscale => ("upscale.mode_upscale", palette.accent),
            ScaleDirection::Downscale => ("upscale.mode_downscale", palette.success),
            ScaleDirection::Same => ("upscale.same_resolution_hint", palette.text_muted),
        };
        ui.add_space(4.0);
        ui.colored_label(color, egui::RichText::new(state.catalog.t(key)).size(11.0));
        if dir == ScaleDirection::Upscale {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(state.catalog.t("upscale.style"));
                for model in UpscaleModel::ALL {
                    let lbl = state.catalog.t(model.i18n_key());
                    ui.radio_value(&mut state.upscale_model, model, lbl);
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn show_boost_options_and_estimate(
    ui: &mut egui::Ui,
    state: &mut UiState,
    src_dims: (u32, u32),
    duration_secs: u64,
    display_dims: (u32, u32),
    source_fps: u32,
    model_name: &str,
    supports_n: bool,
    palette: Palette,
) {
    ui.add_space(8.0);
    show_boost_resolution_tiers(ui, state, src_dims, palette);
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("addons.sharpen_label"));
        let off_label = state.catalog.t("addons.sharpen_off");
        let light_label = state.catalog.t("addons.sharpen_light");
        let med_label = state.catalog.t("addons.sharpen_medium");
        ui.radio_value(&mut state.boost_sharpen, BoostSharpen::Off, off_label);
        ui.radio_value(&mut state.boost_sharpen, BoostSharpen::Light, light_label);
        ui.radio_value(&mut state.boost_sharpen, BoostSharpen::Medium, med_label);
    });
    show_boost_plan_summary(
        ui,
        state,
        src_dims,
        duration_secs,
        display_dims,
        source_fps,
        model_name,
        supports_n,
        palette,
    );
}

fn show_boost_plan_disk_row(
    ui: &mut egui::Ui,
    state: &UiState,
    est_bytes: u64,
    duration_secs: u64,
    palette: Palette,
) {
    let est_gb = est_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let secs = duration_secs.to_string();
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(
            palette.text_muted,
            state
                .catalog
                .t_args("addons.est_temp_space_fmt", &[("secs", &secs)]),
        );
        ui.monospace(format!("{est_gb:.2} GB"));
        if let Some(free) = state.boost_free_disk_bytes {
            let free_gb = free as f64 / (1024.0 * 1024.0 * 1024.0);
            ui.colored_label(
                palette.text_muted,
                state.catalog.t("addons.disk_free_label"),
            );
            ui.monospace(format!("{free_gb:.1} GB"));
        }
    });
    if !has_sufficient_disk(state.boost_free_disk_bytes, est_bytes) {
        let free_gb = state.boost_free_disk_bytes.unwrap_or(0) as f64 / (1024.0 * 1024.0 * 1024.0);
        let msg = state.catalog.t_args(
            "addons.boost_disk_insufficient",
            &[
                ("need_gb", &format!("{est_gb:.2}")),
                ("free_gb", &format!("{free_gb:.2}")),
            ],
        );
        ui.colored_label(palette.danger, msg);
    }
}

#[allow(clippy::too_many_arguments)]
fn show_boost_plan_summary(
    ui: &mut egui::Ui,
    state: &UiState,
    src_dims: (u32, u32),
    duration_secs: u64,
    display_dims: (u32, u32),
    source_fps: u32,
    model_name: &str,
    supports_n: bool,
    palette: Palette,
) {
    ui.add_space(6.0);
    if let Some(Err(ref err)) = state.boost_video_meta.as_ref().map(|m| &m.meta) {
        ui.colored_label(
            palette.danger,
            format!("{}: {err}", state.catalog.t("addons.boost_meta_invalid")),
        );
    }
    let plan_res = compute_boost_plan(
        src_dims.0,
        src_dims.1,
        source_fps,
        duration_secs,
        state.boost_target_mode,
        state.boost_output_res,
        display_dims,
        supports_n,
        model_name,
        state.detected_is_igpu,
        state.detected_vram_mb,
    );
    match plan_res {
        Ok(plan) => {
            let mode_tag = if plan.rife_supports_arbitrary_n {
                "-n"
            } else {
                "2^k + fps"
            };
            ui.horizontal_wrapped(|ui| {
                if plan.rife_passes == 0 {
                    ui.monospace(format!(
                        "{}x{} -> {}x{}",
                        src_dims.0, src_dims.1, plan.output_size.0, plan.output_size.1
                    ));
                } else {
                    ui.monospace(format!(
                        "{} -> {} fps ({:.1}x)",
                        plan.source_fps, plan.target_fps, plan.ratio
                    ));
                    ui.colored_label(
                        palette.text_muted,
                        format!(
                            "| {}: {} ({mode_tag})",
                            state.catalog.t("addons.model_label"),
                            plan.model_name
                        ),
                    );
                }
            });
            let est_bytes = estimate_boost_plan_disk_bytes(&plan);
            show_boost_plan_disk_row(ui, state, est_bytes, duration_secs, palette);
            for warn in plan.warnings {
                ui.colored_label(palette.warning, warn);
            }
        }
        Err(reason) => {
            ui.colored_label(palette.danger, reason);
        }
    }
}

/// Formats an `EtaStatus` into a localized compact suffix for Boost FPS and AI Upscale labels.
pub fn format_eta_suffix(catalog: &Catalog, status: EtaStatus) -> String {
    match status {
        EtaStatus::Estimating { .. } => catalog.t("progress.estimating").to_string(),
        EtaStatus::Estimated {
            rate_fps, eta_secs, ..
        } => {
            let eta = format_duration_compact(eta_secs);
            format!(
                "{} · {}",
                format_rate_fps(rate_fps),
                catalog.t_args("progress.eta_fmt", &[("eta", &eta)])
            )
        }
        EtaStatus::Indeterminate { elapsed_secs } => {
            let elapsed = format_duration_compact(elapsed_secs);
            catalog.t_args("progress.elapsed_fmt", &[("elapsed", &elapsed)])
        }
    }
}

fn show_boost_job_status(ui: &mut egui::Ui, state: &UiState, palette: Palette) {
    match state.boost_job.state.clone() {
        BoostJobState::Running { progress, stage } => {
            ui.add_space(8.0);
            let pct = (progress * 100.0).round() as u32;
            ui.horizontal_wrapped(|ui| {
                let bar_w = ui.available_width().clamp(160.0, 260.0);
                draw_flat_bar(ui, bar_w, progress, palette.accent, palette.border);
                let mut suffix = if state.boost_detail.is_empty() {
                    format!("{pct}% ({stage})")
                } else {
                    format!("{pct}% ({stage}: {})", state.boost_detail)
                };
                if let Some(eta) = state.boost_eta.snapshot_at(std::time::Instant::now()) {
                    suffix.push_str(&format!(" · {}", format_eta_suffix(&state.catalog, eta)));
                }
                ui.monospace(suffix);
            });
        }
        BoostJobState::Completed { output_path } => {
            ui.add_space(8.0);
            let path_str = output_path.display().to_string();
            ui.colored_label(
                palette.success,
                state
                    .catalog
                    .t_args("addons.boost_completed", &[("path", &path_str)]),
            );
        }
        BoostJobState::Failed { reason } => {
            ui.add_space(8.0);
            draw_flat_bar(ui, 260.0, 1.0, palette.danger, palette.border);
            ui.add_space(4.0);
            ui.colored_label(palette.danger, reason);
        }
        BoostJobState::Cancelled => {
            ui.add_space(6.0);
            ui.colored_label(palette.text_secondary, state.catalog.t("addons.cancelled"));
        }
        BoostJobState::Idle => {}
    }
    if let Some(ref warning) = state.boost_warning {
        if !matches!(state.boost_job.state, BoostJobState::Failed { .. }) {
            ui.add_space(6.0);
            ui.colored_label(palette.warning, warning);
        }
    }
}

fn current_boost_source_fps(state: &UiState) -> u32 {
    state
        .boost_video_meta
        .as_ref()
        .and_then(|m| m.meta.as_ref().ok().map(|v| v.1))
        .or_else(|| {
            state.boost_video_path.as_ref().and_then(|p| {
                state
                    .library
                    .entries
                    .iter()
                    .find(|e| &e.source_path == p)
                    .map(|e| e.default_fps)
            })
        })
        .unwrap_or(25)
}

fn show_boost_actions_and_progress(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    let source_fps = current_boost_source_fps(state);
    let (src_dims, duration_secs) = active_boost_source_dims_and_secs(state);
    let (model_name, supports_n) = select_best_rife_model(&state.installed_rife_models());
    let plan_ok = compute_boost_plan(
        src_dims.0,
        src_dims.1,
        source_fps,
        duration_secs,
        state.boost_target_mode,
        state.boost_output_res,
        state.detected_display_size,
        supports_n,
        &model_name,
        state.detected_is_igpu,
        state.detected_vram_mb,
    )
    .ok();
    let disk_ok = plan_ok.as_ref().is_some_and(|p| {
        has_sufficient_disk(
            state.boost_free_disk_bytes,
            estimate_boost_plan_disk_bytes(p),
        )
    });
    let meta_ok = !matches!(
        state.boost_video_meta.as_ref().map(|m| &m.meta),
        Some(Err(_))
    );
    let scale_dir = plan_ok.as_ref().map(|p| p.scale_direction);
    let fps_enabled = state.boost_target_mode.is_enabled();
    let addons_ready = state.addons_ready_for_boost_plan(fps_enabled, scale_dir);
    let has_video = state.boost_video_path.is_some();
    let is_running = matches!(state.boost_job.state, BoostJobState::Running { .. });
    let busy = state.is_boost_worker_busy();
    let can_start = addons_ready
        && has_video
        && plan_ok.is_some()
        && disk_ok
        && meta_ok
        && !is_running
        && !busy;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                can_start,
                egui::Button::new(state.catalog.t("addons.boost_start")),
            )
            .clicked()
        {
            state.start_boost_job();
        }
        if is_running && ui.button(state.catalog.t("addons.cancel")).clicked() {
            state.cancel_boost_job();
        }
    });
    if !addons_ready {
        let req_key = if !fps_enabled && scale_dir == Some(ScaleDirection::Downscale) {
            "upscale.requires_ffmpeg"
        } else if !fps_enabled && scale_dir == Some(ScaleDirection::Upscale) {
            "upscale.requires_tools"
        } else {
            "addons.boost_requires_addons"
        };
        ui.add_space(4.0);
        ui.colored_label(palette.warning, state.catalog.t(req_key));
    } else if !has_video {
        ui.add_space(4.0);
        ui.colored_label(
            palette.text_secondary,
            state.catalog.t("addons.boost_select_video"),
        );
    }
    show_boost_job_status(ui, state, palette);
}

/// Computes non-overlapping, clamped `(boost_w, preview_w)` segments within `bar_w`.
pub fn compute_cache_bar_widths(
    bar_w: f32,
    boost_bytes: u64,
    preview_bytes: u64,
    quota_bytes: u64,
) -> (f32, f32) {
    let safe_w = if bar_w.is_finite() {
        bar_w.max(0.0)
    } else {
        0.0
    };
    let total_used = boost_bytes.saturating_add(preview_bytes);
    let denom = quota_bytes.max(total_used).max(1) as f64;
    let boost_w = ((safe_w as f64) * ((boost_bytes as f64) / denom).clamp(0.0, 1.0)) as f32;
    let prev_raw = ((safe_w as f64) * ((preview_bytes as f64) / denom).clamp(0.0, 1.0)) as f32;
    let clamped_boost = boost_w.clamp(0.0, safe_w);
    let clamped_prev = prev_raw.clamp(0.0, (safe_w - clamped_boost).max(0.0));
    (clamped_boost, clamped_prev)
}

fn draw_cache_breakdown_bar(
    ui: &mut egui::Ui,
    width: f32,
    boost_bytes: u64,
    preview_bytes: u64,
    quota_bytes: u64,
    palette: Palette,
) {
    let (bar_rect, _) = ui.allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(bar_rect, CornerRadius::same(3), palette.border);
    let (boost_w, prev_w) =
        compute_cache_bar_widths(bar_rect.width(), boost_bytes, preview_bytes, quota_bytes);
    if boost_w > 0.5 {
        let mut r = bar_rect;
        r.set_width(boost_w);
        ui.painter()
            .rect_filled(r, CornerRadius::same(3), palette.accent);
    }
    if prev_w > 0.5 {
        let left = (bar_rect.left() + boost_w).min(bar_rect.right());
        let right = (left + prev_w).min(bar_rect.right());
        let r = egui::Rect::from_min_max(
            egui::pos2(left, bar_rect.top()),
            egui::pos2(right, bar_rect.bottom()),
        );
        ui.painter()
            .rect_filled(r, CornerRadius::same(3), palette.success);
    }
}

fn show_cache_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("addons.section_cache"))
                .size(14.0)
                .strong(),
        );
        ui.add_space(8.0);
        let boost_mb = state.cache_used_bytes as f64 / (1024.0 * 1024.0);
        let prev_mb = state.preview_cache_bytes as f64 / (1024.0 * 1024.0);
        let max_mb = state.config.storage.boost_cache_max_mb.max(1);
        let bar_w = ui.available_width().max(160.0);
        draw_cache_breakdown_bar(
            ui,
            bar_w,
            state.cache_used_bytes,
            state.preview_cache_bytes,
            max_mb.saturating_mul(1024 * 1024),
            palette,
        );
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(palette.accent, "●");
            ui.monospace(format!(
                "{}: {:.2} MB / {max_mb} MB",
                state.catalog.t("addons.cache_boost"),
                boost_mb
            ));
            if ui
                .small_button(state.catalog.t("addons.clear_cache"))
                .clicked()
            {
                let dir = state.boost_cache_dir();
                state.clear_cache_dir(&dir);
            }
            if ui
                .small_button(state.catalog.t("addons.open_folder"))
                .clicked()
            {
                let dir = state.boost_cache_dir();
                state.open_directory(&dir);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(palette.success, "●");
            ui.monospace(format!(
                "{}: {:.2} MB",
                state.catalog.t("addons.cache_preview"),
                prev_mb
            ));
            if ui
                .small_button(state.catalog.t("diagnostics.clear_preview_cache"))
                .clicked()
            {
                let dir = state.preview_cache_dir();
                state.clear_cache_dir(&dir);
            }
            if ui
                .small_button(state.catalog.t("addons.open_folder"))
                .clicked()
            {
                let dir = state.preview_cache_dir();
                state.open_directory(&dir);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa_w3_bug_040_disk_space_gate_blocks_when_free_below_required() {
        assert!(has_sufficient_disk(None, 100));
        assert!(has_sufficient_disk(Some(500), 500));
        assert!(!has_sufficient_disk(Some(499), 500));
    }

    #[test]
    fn format_eta_suffix_covers_en_and_vi_statuses() {
        let en = Catalog::load_default(vela_core::config::Language::En).unwrap();
        let vi = Catalog::load_default(vela_core::config::Language::Vi).unwrap();
        assert_eq!(
            format_eta_suffix(&en, EtaStatus::Estimating { elapsed_secs: 1 }),
            "Calculating..."
        );
        assert_eq!(
            format_eta_suffix(&vi, EtaStatus::Estimating { elapsed_secs: 1 }),
            "Đang ước tính..."
        );
        assert_eq!(
            format_eta_suffix(
                &en,
                EtaStatus::Estimated {
                    elapsed_secs: 10,
                    rate_fps: 6.0,
                    eta_secs: 255
                }
            ),
            "~6.0 fps · ETA 4m 15s"
        );
        assert_eq!(
            format_eta_suffix(&en, EtaStatus::Indeterminate { elapsed_secs: 45 }),
            "Elapsed 45s"
        );
        assert_eq!(
            format_eta_suffix(&vi, EtaStatus::Indeterminate { elapsed_secs: 45 }),
            "Đã chạy 45s"
        );
    }

    #[test]
    fn round2_boost_dims_fallback_uses_library_entry_dims() {
        let dir = std::env::temp_dir().join(format!("vela_addons_r2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = vela_core::paths::resolve_app_paths_with_config(&dir, &dir, true);
        let mut state = UiState::new_with_paths(paths);
        let vid = dir.join("clip4k.mp4");
        state.boost_video_path = Some(vid.clone());
        state
            .library
            .entries
            .push(vela_core::library::LibraryEntry {
                id: "v4k".to_string(),
                title: "4K".to_string(),
                author: String::new(),
                kind: PackageKind::Video,
                source_path: vid,
                package_dir: None,
                preview_path: None,
                tags: Vec::new(),
                favorite: false,
                volume: 0.0,
                speed: 1.0,
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                sharpness: 0.0,
                fit_mode: vela_core::config::FitMode::Fill,
                default_fps: 60,
                width: Some(3840),
                height: Some(2160),
                file_size_bytes: None,
                catalog_id: None,
                missing: false,
            });
        assert_eq!(
            active_boost_source_dims_and_secs(&state),
            ((3840, 2160), 30)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round3_cache_bar_widths_safe_for_zero_quota_and_overflow() {
        assert_eq!(compute_cache_bar_widths(200.0, 0, 0, 0), (0.0, 0.0));
        assert_eq!(
            compute_cache_bar_widths(f32::NAN, 100, 100, 100),
            (0.0, 0.0)
        );

        let (b, p) = compute_cache_bar_widths(200.0, 750, 750, 100);
        assert!(b.is_finite() && p.is_finite());
        assert!((b - 100.0).abs() < 0.01);
        assert!((p - 100.0).abs() < 0.01);
        assert!(b + p <= 200.001);

        let (b2, p2) = compute_cache_bar_widths(100.0, u64::MAX, u64::MAX, 0);
        assert!(b2 >= 0.0 && p2 >= 0.0 && b2 + p2 <= 100.0);
    }
}
