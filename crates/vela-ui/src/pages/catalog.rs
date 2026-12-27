use eframe::egui::{self, CornerRadius, Stroke};
use vela_core::catalog::{preview_video_ext_from_url, CatalogItem};
use vela_core::library::format_file_size;

use crate::pages::library::{compute_card_layout, draw_preview_badge, CARD_GAP};
use crate::state::{CatalogActionState, NavPage, UiState};
use crate::theme::{
    active_card_stroke, apply_primary_button_visuals, glass_card_frame, glass_surface_fill,
    GlassTokens, Palette, RADIUS_CARD, RADIUS_CONTROL,
};

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    show_toolbar(ui, state, &glass);
    ui.add_space(10.0);

    if let Some(ref err) = state.remote_catalog_error {
        ui.colored_label(glass.palette.danger, err);
        ui.add_space(6.0);
    }

    let items = state.filtered_catalog_items();
    let has_manifest = state.remote_catalog_manifest.is_some();
    if state.configured_catalog_repo().is_none() && !has_manifest {
        show_unconfigured_state(ui, state, &glass);
        return;
    }
    if items.is_empty() {
        let key = if state.remote_catalog_fetching {
            "catalog.loading"
        } else {
            "catalog.empty"
        };
        ui.colored_label(glass.palette.text_secondary, state.catalog.t(key));
        return;
    }
    show_card_grid(ui, state, &items, &glass);
}

fn show_toolbar(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                glass.palette.text_primary,
                egui::RichText::new(state.catalog.t("catalog.title"))
                    .size(16.0)
                    .strong(),
            );
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.remote_catalog_search)
                    .hint_text(state.catalog.t("catalog.search"))
                    .desired_width(180.0),
            );
            let can_refresh =
                state.configured_catalog_repo().is_some() && !state.is_remote_catalog_fetch_busy();
            if ui
                .add_enabled(
                    can_refresh,
                    egui::Button::new(state.catalog.t("catalog.refresh")),
                )
                .clicked()
            {
                state.refresh_remote_catalog();
            }
            if state.remote_catalog_fetching {
                ui.colored_label(glass.palette.text_muted, state.catalog.t("catalog.loading"));
            } else if state.remote_catalog_loaded_from_cache {
                ui.colored_label(
                    glass.palette.warning,
                    state.catalog.t("catalog.offline_cache_badge"),
                );
            }
        });
    });
}

fn show_unconfigured_state(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    glass_card_frame(glass).inner_margin(16.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            glass.palette.text_secondary,
            state.catalog.t("catalog.unconfigured_hint"),
        );
        ui.add_space(8.0);
        if ui
            .button(state.catalog.t("catalog.open_settings"))
            .clicked()
        {
            state.page = NavPage::Displays;
        }
    });
}

fn show_card_grid(
    ui: &mut egui::Ui,
    state: &mut UiState,
    items: &[CatalogItem],
    glass: &GlassTokens,
) {
    let avail_w = ui.available_width();
    let (cols, card_outer_w) = compute_card_layout(avail_w);
    let inner_w = (card_outer_w - 16.0).max(160.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for row in items.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = CARD_GAP;
                    for item in row {
                        show_catalog_card(ui, state, item, inner_w, glass);
                    }
                });
                ui.add_space(CARD_GAP);
            }
        });
}

fn draw_catalog_preview(
    ui: &mut egui::Ui,
    state: &mut UiState,
    item: &CatalogItem,
    width: f32,
    palette: Palette,
    download_frac: Option<f32>,
) -> egui::Response {
    let height = (width * 9.0 / 16.0).round();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if resp.hovered() {
        if let Some(ref url) = item.preview_video_url {
            if matches!(preview_video_ext_from_url(url), "webp" | "gif") {
                state.hover_preview.mark_hovered(&item.id);
            }
        }
    }
    let animated_tex = state.hover_preview.texture_for(&item.id);
    let is_animating = animated_tex.is_some();
    let tex_opt = animated_tex.or_else(|| state.texture_for_catalog_item(ui.ctx(), item));
    let corner = CornerRadius::same(RADIUS_CONTROL);

    if let Some(tex_id) = tex_opt {
        ui.painter().image(
            tex_id,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        ui.painter().rect_stroke(
            rect,
            corner,
            Stroke::new(1.0, palette.border),
            egui::StrokeKind::Inside,
        );
    } else {
        ui.painter().rect_filled(rect, corner, palette.sidebar_bg);
        let placeholder = if state.remote_catalog_preview_failed.contains(&item.id) {
            state.catalog.t("catalog.preview_failed")
        } else {
            state.catalog.t("library.no_preview")
        };
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            placeholder,
            egui::FontId::proportional(11.0),
            palette.text_muted,
        );
    }
    if is_animating {
        draw_preview_badge(ui, rect, state.catalog.t("catalog.preview_playing"), true);
    }
    if let Some(frac) = download_frac {
        let track = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 2.0, rect.bottom() - 5.0),
            egui::pos2(rect.right() - 2.0, rect.bottom() - 2.0),
        );
        ui.painter().rect_filled(
            track,
            CornerRadius::same(2),
            egui::Color32::from_black_alpha(160),
        );
        if frac > 0.0 {
            let mut fill = track;
            fill.set_width(track.width() * frac.clamp(0.0, 1.0));
            ui.painter()
                .rect_filled(fill, CornerRadius::same(2), palette.accent);
        }
    }
    resp
}

fn format_catalog_meta(item: &CatalogItem) -> String {
    let mut parts = Vec::new();
    if !item.resolution.is_empty() {
        parts.push(item.resolution.clone());
    }
    if item.fps > 0 {
        parts.push(format!("{}fps", item.fps));
    }
    if item.duration_sec > 0.0 {
        parts.push(format!("{:.0}s", item.duration_sec.round()));
    }
    if let Some(size) = format_file_size(item.size_bytes) {
        parts.push(size);
    }
    parts.join(" · ")
}

fn download_fraction(action: &CatalogActionState) -> Option<f32> {
    match action {
        CatalogActionState::Downloading {
            downloaded, total, ..
        } => {
            if *total > 0 {
                Some((*downloaded as f32 / *total as f32).clamp(0.0, 1.0))
            } else {
                Some(0.0)
            }
        }
        _ => None,
    }
}

fn show_catalog_card(
    ui: &mut egui::Ui,
    state: &mut UiState,
    item: &CatalogItem,
    inner_w: f32,
    glass: &GlassTokens,
) {
    let palette = glass.palette;
    let selected = state.remote_catalog_selected_id.as_deref() == Some(item.id.as_str());
    let title = item
        .localized_title(state.config.general.language)
        .to_string();
    let meta = format_catalog_meta(item);
    let action = state.catalog_item_action_state(item);
    let dl_frac = download_fraction(&action);

    egui::Frame::NONE
        .fill(glass_surface_fill(glass))
        .stroke(active_card_stroke(glass, selected))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.vertical(|ui| {
                let img_resp = draw_catalog_preview(ui, state, item, inner_w, palette, dl_frac);
                ui.add_space(6.0);
                let title_resp = ui.add_sized(
                    [inner_w, 18.0],
                    egui::Label::new(
                        egui::RichText::new(title.as_str()).color(palette.text_primary),
                    )
                    .truncate()
                    .selectable(false)
                    .sense(egui::Sense::click()),
                );
                let _ = title_resp.clone().on_hover_text(&title);
                if img_resp.clicked() || title_resp.clicked() {
                    state.remote_catalog_selected_id = Some(item.id.clone());
                }
                if !meta.is_empty() {
                    ui.add_sized(
                        [inner_w, 15.0],
                        egui::Label::new(
                            egui::RichText::new(meta)
                                .font(egui::FontId::monospace(10.5))
                                .color(palette.text_muted),
                        )
                        .truncate(),
                    );
                }
                ui.add_space(6.0);
                show_action_control(ui, state, item, action, inner_w, palette);
            });
        });
}

fn show_downloading_control(
    ui: &mut egui::Ui,
    state: &mut UiState,
    downloaded: u64,
    total: u64,
    stage: &str,
    width: f32,
    palette: Palette,
) {
    let stage_key = if stage == "verify" {
        "catalog.stage_verify"
    } else {
        "catalog.stage_download"
    };
    let dl_str = format_file_size(downloaded).unwrap_or_else(|| "0 B".to_string());
    let tot_str = format_file_size(total).unwrap_or_else(|| "?".to_string());
    ui.colored_label(
        palette.text_secondary,
        egui::RichText::new(format!(
            "{} ({dl_str} / {tot_str})",
            state.catalog.t(stage_key)
        ))
        .font(egui::FontId::monospace(10.5)),
    );
    ui.add_space(2.0);
    if ui
        .add_sized(
            [width, 24.0],
            egui::Button::new(state.catalog.t("catalog.cancel")),
        )
        .clicked()
    {
        state.cancel_catalog_install();
    }
}

fn show_action_control(
    ui: &mut egui::Ui,
    state: &mut UiState,
    item: &CatalogItem,
    action: CatalogActionState,
    width: f32,
    palette: Palette,
) {
    match action {
        CatalogActionState::Install => {
            let size_label = format_file_size(item.size_bytes).unwrap_or_else(|| "MP4".to_string());
            let label = state
                .catalog
                .t_args("catalog.install_fmt", &[("size", &size_label)]);
            let enabled = !state.is_remote_catalog_install_busy();
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(label).min_size(egui::vec2(width, 26.0)),
                )
                .clicked()
            {
                state.start_catalog_install(item.clone());
            }
        }
        CatalogActionState::Downloading {
            downloaded,
            total,
            stage,
        } => {
            show_downloading_control(ui, state, downloaded, total, &stage, width, palette);
        }
        CatalogActionState::Apply { .. } => {
            let clicked = ui
                .scope(|ui| {
                    apply_primary_button_visuals(ui.visuals_mut(), palette);
                    ui.add_sized(
                        [width, 26.0],
                        egui::Button::new(
                            egui::RichText::new(state.catalog.t("catalog.apply"))
                                .color(palette.accent_text)
                                .strong(),
                        )
                        .corner_radius(CornerRadius::same(RADIUS_CONTROL)),
                    )
                    .clicked()
                })
                .inner;
            if clicked {
                state.apply_catalog_item(&item.id);
            }
        }
    }
}

pub fn show_inspector(ui: &mut egui::Ui, state: &mut UiState) {
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let palette = glass.palette;
    let Some(item) = state.selected_catalog_item() else {
        ui.colored_label(palette.text_muted, state.catalog.t("catalog.empty"));
        return;
    };
    let title = item
        .localized_title(state.config.general.language)
        .to_string();
    let meta = format_catalog_meta(&item);
    let action = state.catalog_item_action_state(&item);
    let dl_frac = download_fraction(&action);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            glass_card_frame(&glass).inner_margin(10.0).show(ui, |ui| {
                let width = ui.available_width().max(140.0);
                let _ = draw_catalog_preview(ui, state, &item, width, palette, dl_frac);
                ui.add_space(8.0);
                ui.colored_label(palette.text_primary, egui::RichText::new(title).strong());
                if !meta.is_empty() {
                    ui.colored_label(
                        palette.text_muted,
                        egui::RichText::new(meta).font(egui::FontId::monospace(10.5)),
                    );
                }
                ui.add_space(6.0);
                let audio_key = if item.has_audio {
                    "catalog.audio_yes"
                } else {
                    "catalog.audio_no"
                };
                ui.small(state.catalog.t(audio_key));
                if !item.license.is_empty() {
                    ui.small(format!(
                        "{}: {}",
                        state.catalog.t("catalog.license"),
                        item.license
                    ));
                }
                if !item.tags.is_empty() {
                    ui.small(item.tags.join(", "));
                }
                if !item.sha256.is_empty() {
                    ui.add_space(6.0);
                    let short: String = item.sha256.chars().take(8).collect();
                    let label = format!("{}: {short}", state.catalog.t("catalog.sha256_label"));
                    let resp = ui.colored_label(
                        palette.success,
                        egui::RichText::new(label).font(egui::FontId::monospace(10.5)),
                    );
                    let _ = resp.on_hover_text(format!(
                        "{}\n{}",
                        state.catalog.t("catalog.sha256_verified"),
                        item.sha256
                    ));
                }
                ui.add_space(10.0);
                show_action_control(ui, state, &item, action, width, palette);
            });
        });
}
