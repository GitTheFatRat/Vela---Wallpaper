use eframe::egui::{self, CornerRadius, Stroke};
use vela_core::library::{format_entry_meta_line, LibraryEntry};
use vela_core::package::PackageKind;

use crate::state::UiState;
use crate::theme::{
    active_card_stroke, glass_badge_fill, glass_card_frame, glass_surface_fill,
    segmented_pill_frame, GlassTokens, Palette, RADIUS_CARD, RADIUS_CONTROL,
};

pub const CARD_TARGET_WIDTH: f32 = 250.0;
pub const CARD_MIN_WIDTH: f32 = 200.0;
pub const CARD_MAX_WIDTH: f32 = 280.0;
pub const CARD_GAP: f32 = 12.0;

/// Computes `(columns, card_outer_width)` for a clean vertical-card grid inside `available_width`.
pub fn compute_card_layout(available_width: f32) -> (usize, f32) {
    let usable = available_width.max(CARD_MIN_WIDTH);
    let cols = ((usable + CARD_GAP) / (CARD_TARGET_WIDTH + CARD_GAP))
        .floor()
        .max(1.0) as usize;
    let total_gaps = CARD_GAP * (cols.saturating_sub(1) as f32);
    let width = ((usable - total_gaps) / (cols as f32)).clamp(CARD_MIN_WIDTH, CARD_MAX_WIDTH);
    (cols, width)
}

fn pick_media_files() -> Vec<std::path::PathBuf> {
    rfd::FileDialog::new()
        .add_filter(
            "Vela media",
            &[
                "mp4", "mkv", "webm", "mov", "png", "jpg", "jpeg", "gif", "webp", "wgsl",
            ],
        )
        .pick_files()
        .unwrap_or_default()
}

fn pick_vela_folder() -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().pick_folder()
}

pub fn draw_preview_badge(ui: &egui::Ui, rect: egui::Rect, label: &str, top_left: bool) {
    let badge_font = egui::FontId::monospace(10.5);
    let badge_fg = egui::Color32::from_rgb(0xED, 0xED, 0xEF);
    let badge_galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), badge_font, badge_fg);
    let badge_w = (badge_galley.size().x + 12.0).min((rect.width() - 12.0).max(0.0));
    let min_pos = if top_left {
        rect.left_top() + egui::vec2(6.0, 6.0)
    } else {
        rect.left_bottom() + egui::vec2(6.0, -22.0)
    };
    let badge_rect = egui::Rect::from_min_size(min_pos, egui::vec2(badge_w, 16.0));
    ui.painter()
        .rect_filled(badge_rect, CornerRadius::same(4), glass_badge_fill());
    let text_pos = egui::pos2(
        badge_rect.left() + ((badge_rect.width() - badge_galley.size().x) * 0.5).max(0.0),
        badge_rect.center().y - badge_galley.size().y * 0.5,
    );
    ui.painter()
        .with_clip_rect(badge_rect)
        .galley(text_pos, badge_galley, badge_fg);
}

fn draw_favorite_heart_button(
    ui: &mut egui::Ui,
    preview_rect: egui::Rect,
    id: &str,
    favorite: bool,
    accent: egui::Color32,
) -> bool {
    let btn_rect = egui::Rect::from_min_size(
        egui::pos2(preview_rect.right() - 28.0, preview_rect.top() + 6.0),
        egui::vec2(22.0, 22.0),
    );
    ui.painter()
        .rect_filled(btn_rect, CornerRadius::same(11), glass_badge_fill());
    let c = btn_rect.center();
    let color = if favorite {
        accent
    } else {
        egui::Color32::from_rgb(0xED, 0xED, 0xEF)
    };
    if favorite {
        ui.painter()
            .circle_filled(c + egui::vec2(-2.6, -1.6), 2.8, color);
        ui.painter()
            .circle_filled(c + egui::vec2(2.6, -1.6), 2.8, color);
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                c + egui::vec2(-5.1, -0.3),
                c + egui::vec2(5.1, -0.3),
                c + egui::vec2(0.0, 5.2),
            ],
            color,
            Stroke::NONE,
        ));
    } else {
        let s = Stroke::new(1.3, color);
        ui.painter()
            .circle_stroke(c + egui::vec2(-2.4, -1.4), 2.4, s);
        ui.painter()
            .circle_stroke(c + egui::vec2(2.4, -1.4), 2.4, s);
        ui.painter()
            .line_segment([c + egui::vec2(-4.4, 0.2), c + egui::vec2(0.0, 4.9)], s);
        ui.painter()
            .line_segment([c + egui::vec2(4.4, 0.2), c + egui::vec2(0.0, 4.9)], s);
    }
    let resp = ui.interact(
        btn_rect,
        egui::Id::unique(("vela_lib_fav", id)),
        egui::Sense::click(),
    );
    resp.clicked()
}

pub fn draw_preview_box(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    width: f32,
    palette: Palette,
) -> egui::Response {
    let height = (width * 9.0 / 16.0).round();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let tex_id = state.texture_for_entry(ui.ctx(), entry);
    let corner = CornerRadius::same(RADIUS_CONTROL);

    if let Some(id) = tex_id {
        ui.painter().image(
            id,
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
        let placeholder = if entry.kind == PackageKind::Video && state.thumb_ffmpeg_missing {
            state.catalog.t("library.no_ffmpeg_preview")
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
        if let Some(reason) = state.thumb_errors.get(&entry.id) {
            let _ = resp.clone().on_hover_text(reason);
        } else if entry.kind == PackageKind::Video && state.thumb_ffmpeg_missing {
            let _ = resp
                .clone()
                .on_hover_text(state.catalog.t("library.no_ffmpeg_preview"));
        }
    }

    if state.active_entry_id.as_deref() == Some(entry.id.as_str()) {
        draw_preview_badge(ui, rect, state.catalog.t("library.active_badge"), true);
    }
    let kind_label = match entry.kind {
        PackageKind::Video => state.catalog.t("library.kind_video"),
        PackageKind::Shader => state.catalog.t("library.kind_shader"),
        PackageKind::Image => state.catalog.t("library.kind_image"),
    };
    let badge = if entry.kind == PackageKind::Video {
        format!("{kind_label}  {}fps", entry.default_fps)
    } else {
        kind_label.to_string()
    };
    draw_preview_badge(ui, rect, &badge, false);
    resp
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let dropped: Vec<_> = ui.ctx().input(|i| {
        i.raw
            .dropped_files
            .iter()
            .map(|f| f.path().to_path_buf())
            .collect()
    });
    if !dropped.is_empty() {
        let _ = state.import_paths(&dropped);
    }

    show_toolbar(ui, state, &glass);

    let tags = state.all_tags();
    if !tags.is_empty() {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let all_selected = state.active_tag.is_none();
            if tag_pill(
                ui,
                &glass,
                state.catalog.t("library.all_tags"),
                all_selected,
            ) {
                state.active_tag = None;
            }
            for tag in tags {
                let selected = state.active_tag.as_deref() == Some(tag.as_str());
                if tag_pill(ui, &glass, &tag, selected) {
                    state.active_tag = if selected { None } else { Some(tag) };
                }
            }
        });
    }

    ui.add_space(12.0);
    let filtered: Vec<_> = state
        .library
        .filter_entries(
            &state.search_query,
            state.active_tag.as_deref(),
            state.favorites_only,
        )
        .into_iter()
        .cloned()
        .collect();

    if filtered.is_empty() {
        show_empty_state(ui, state, &glass);
        return;
    }
    show_card_grid(ui, state, &filtered, &glass);
}

fn tag_pill(ui: &mut egui::Ui, glass: &GlassTokens, label: &str, selected: bool) -> bool {
    let fg = if selected {
        glass.palette.accent_text
    } else {
        glass.palette.text_secondary
    };
    let resp = segmented_pill_frame(glass, selected)
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(label).color(fg).size(11.5)).selectable(false),
            );
        })
        .response;
    ui.interact(
        resp.rect,
        egui::Id::unique(("vela_lib_tag", label)),
        egui::Sense::click(),
    )
    .clicked()
}

pub const TOOLBAR_SINGLE_ROW_MIN_WIDTH: f32 = 620.0;

/// Returns true when the Library toolbar should wrap onto two rows to avoid clipping buttons.
pub fn toolbar_uses_two_rows(available_width: f32) -> bool {
    available_width < TOOLBAR_SINGLE_ROW_MIN_WIDTH
}

fn show_toolbar(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let avail_w = ui.available_width();
        let hint = state.catalog.t("library.search").to_string();
        if toolbar_uses_two_rows(avail_w) {
            ui.add(
                egui::TextEdit::singleline(&mut state.search_query)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                show_toolbar_actions(ui, state, glass);
            });
        } else {
            ui.horizontal(|ui| {
                let input_w = (avail_w - 310.0).clamp(130.0, 300.0);
                ui.add(
                    egui::TextEdit::singleline(&mut state.search_query)
                        .hint_text(hint)
                        .desired_width(input_w),
                );
                show_toolbar_actions(ui, state, glass);
            });
        }
    });
}

fn show_toolbar_actions(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let fav_label = state.catalog.t("library.favorites");
    if tag_pill(ui, glass, fav_label, state.favorites_only) {
        state.favorites_only = !state.favorites_only;
    }
    if ui.button(state.catalog.t("library.import")).clicked() {
        let files = pick_media_files();
        if !files.is_empty() {
            let _ = state.import_paths(&files);
        }
    }
    if ui
        .button(state.catalog.t("library.import_folder"))
        .clicked()
    {
        if let Some(folder) = pick_vela_folder() {
            let _ = state.import_paths(&[folder]);
        }
    }
}

fn show_empty_state(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    glass_card_frame(glass).inner_margin(24.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.colored_label(
                glass.palette.text_secondary,
                state.catalog.t("library.empty"),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button(state.catalog.t("library.import")).clicked() {
                    let files = pick_media_files();
                    if !files.is_empty() {
                        let _ = state.import_paths(&files);
                    }
                }
                if ui
                    .button(state.catalog.t("library.import_folder"))
                    .clicked()
                {
                    if let Some(folder) = pick_vela_folder() {
                        let _ = state.import_paths(&[folder]);
                    }
                }
            });
        });
    });
}

fn show_card_grid(
    ui: &mut egui::Ui,
    state: &mut UiState,
    filtered: &[LibraryEntry],
    glass: &GlassTokens,
) {
    let avail_w = ui.available_width();
    let (cols, card_outer_w) = compute_card_layout(avail_w);
    let inner_w = (card_outer_w - 16.0).max(160.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for row in filtered.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = CARD_GAP;
                    for entry in row {
                        show_library_card(ui, state, entry, inner_w, glass);
                    }
                });
                ui.add_space(CARD_GAP);
            }
        });
}

fn show_library_card(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    inner_w: f32,
    glass: &GlassTokens,
) {
    let palette = glass.palette;
    let selected = state.selected_entry_id.as_deref() == Some(entry.id.as_str());
    let frame = egui::Frame::NONE
        .fill(glass_surface_fill(glass))
        .stroke(active_card_stroke(glass, selected))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(8.0);

    let (img_resp, title_resp, fav_clicked) = frame
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.vertical(|ui| {
                let img_resp = draw_preview_box(ui, state, entry, inner_w, palette);
                let fav = draw_favorite_heart_button(
                    ui,
                    img_resp.rect,
                    &entry.id,
                    entry.favorite,
                    palette.accent,
                );
                ui.add_space(6.0);
                let title_resp = ui.add_sized(
                    [inner_w, 18.0],
                    egui::Label::new(
                        egui::RichText::new(entry.title.as_str()).color(palette.text_primary),
                    )
                    .truncate()
                    .selectable(false)
                    .sense(egui::Sense::click()),
                );
                let _ = title_resp.clone().on_hover_text(&entry.title);
                let kind_label = match entry.kind {
                    PackageKind::Video => state.catalog.t("library.kind_video"),
                    PackageKind::Shader => state.catalog.t("library.kind_shader"),
                    PackageKind::Image => state.catalog.t("library.kind_image"),
                };
                let meta_line = format_entry_meta_line(entry, kind_label);
                if !meta_line.is_empty() {
                    let meta_resp = ui.add_sized(
                        [inner_w, 15.0],
                        egui::Label::new(
                            egui::RichText::new(&meta_line)
                                .font(egui::FontId::monospace(10.5))
                                .color(palette.text_muted),
                        )
                        .truncate(),
                    );
                    let _ = meta_resp.on_hover_text(meta_line);
                }
                if entry.missing {
                    show_missing_card_actions(ui, state, entry, palette);
                }
                (img_resp, title_resp, fav)
            })
            .inner
        })
        .inner;

    if fav_clicked {
        state.toggle_entry_favorite(&entry.id);
    } else if img_resp.clicked() || title_resp.clicked() {
        state.select_entry(&entry.id);
    }
}

fn show_missing_card_actions(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: &LibraryEntry,
    palette: Palette,
) {
    ui.add_space(4.0);
    ui.colored_label(palette.warning, state.catalog.t("library.missing"));
    ui.horizontal(|ui| {
        if ui.small_button(state.catalog.t("library.relink")).clicked() {
            if let Some(new_file) = rfd::FileDialog::new().pick_file() {
                if let Err(err) = state.relink_entry(&entry.id, &new_file) {
                    state.set_status(err, true);
                }
            }
        }
        if ui.small_button(state.catalog.t("library.remove")).clicked() {
            state.remove_entry(&entry.id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_card_grid_columns_and_widths() {
        let (cols_narrow, w_narrow) = compute_card_layout(320.0);
        assert_eq!(cols_narrow, 1);
        assert!((CARD_MIN_WIDTH..=CARD_MAX_WIDTH).contains(&w_narrow));

        let (cols_mid, w_mid) = compute_card_layout(540.0);
        assert_eq!(cols_mid, 2);
        assert!((CARD_MIN_WIDTH..=CARD_MAX_WIDTH).contains(&w_mid));

        let (cols_wide, w_wide) = compute_card_layout(1060.0);
        assert!(cols_wide >= 3);
        assert!((CARD_MIN_WIDTH..=CARD_MAX_WIDTH).contains(&w_wide));

        // At default 1040px window with Inspector open (~520px content), toolbar uses two rows.
        assert!(toolbar_uses_two_rows(520.0));
        assert!(!toolbar_uses_two_rows(780.0));
    }
}
