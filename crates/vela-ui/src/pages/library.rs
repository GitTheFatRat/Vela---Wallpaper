use eframe::egui::{self, CornerRadius, Stroke};
use vela_core::library::{format_entry_meta_line, LibraryEntry};
use vela_core::package::PackageKind;

use crate::state::UiState;
use crate::theme::{Palette, RADIUS_CARD};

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

    if let Some(id) = tex_id {
        ui.painter().image(
            id,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0, palette.border),
            egui::StrokeKind::Inside,
        );
    } else {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), palette.sidebar_bg);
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
    let badge_font = egui::FontId::monospace(10.5);
    let badge_fg = egui::Color32::from_rgb(0xED, 0xED, 0xEF);
    let badge_galley = ui.painter().layout_no_wrap(badge, badge_font, badge_fg);
    let badge_w = (badge_galley.size().x + 12.0).min((rect.width() - 12.0).max(0.0));
    let badge_rect = egui::Rect::from_min_size(
        rect.left_bottom() + egui::vec2(6.0, -22.0),
        egui::vec2(badge_w, 16.0),
    );
    ui.painter().rect_filled(
        badge_rect,
        CornerRadius::same(4),
        egui::Color32::from_rgba_unmultiplied(0x14, 0x14, 0x16, 200),
    );
    let text_pos = egui::pos2(
        badge_rect.left() + ((badge_rect.width() - badge_galley.size().x) * 0.5).max(0.0),
        badge_rect.center().y - badge_galley.size().y * 0.5,
    );
    let clipped = ui.painter().with_clip_rect(badge_rect);
    clipped.galley(text_pos, badge_galley, badge_fg);
    resp
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let palette = Palette::for_mode(state.theme);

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

    show_toolbar(ui, state);

    let tags = state.all_tags();
    if !tags.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let all_selected = state.active_tag.is_none();
            if ui
                .selectable_label(all_selected, state.catalog.t("library.all_tags"))
                .clicked()
            {
                state.active_tag = None;
            }
            for tag in tags {
                let selected = state.active_tag.as_deref() == Some(tag.as_str());
                if ui.selectable_label(selected, &tag).clicked() {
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
        show_empty_state(ui, state, palette);
        return;
    }

    show_card_grid(ui, state, &filtered, palette);
}

pub const TOOLBAR_SINGLE_ROW_MIN_WIDTH: f32 = 620.0;

/// Returns true when the Library toolbar should wrap onto two rows to avoid clipping buttons.
pub fn toolbar_uses_two_rows(available_width: f32) -> bool {
    available_width < TOOLBAR_SINGLE_ROW_MIN_WIDTH
}

fn show_toolbar(ui: &mut egui::Ui, state: &mut UiState) {
    let avail_w = ui.available_width();
    if toolbar_uses_two_rows(avail_w) {
        ui.horizontal(|ui| {
            ui.label(state.catalog.t("library.search"));
            let input_w = (ui.available_width() - 4.0).max(120.0);
            ui.add(egui::TextEdit::singleline(&mut state.search_query).desired_width(input_w));
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            show_toolbar_actions(ui, state);
        });
    } else {
        ui.horizontal(|ui| {
            ui.label(state.catalog.t("library.search"));
            let input_w = (avail_w - 315.0).clamp(110.0, 280.0);
            ui.add(egui::TextEdit::singleline(&mut state.search_query).desired_width(input_w));
            show_toolbar_actions(ui, state);
        });
    }
}

fn show_toolbar_actions(ui: &mut egui::Ui, state: &mut UiState) {
    ui.checkbox(
        &mut state.favorites_only,
        state.catalog.t("library.favorites"),
    );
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

fn show_empty_state(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space(48.0);
        ui.colored_label(palette.text_secondary, state.catalog.t("library.empty"));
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
}

fn show_card_grid(
    ui: &mut egui::Ui,
    state: &mut UiState,
    filtered: &[LibraryEntry],
    palette: Palette,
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
                        show_library_card(ui, state, entry, inner_w, palette);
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
    palette: Palette,
) {
    let selected = state.selected_entry_id.as_deref() == Some(entry.id.as_str());
    let stroke_color = if selected {
        palette.accent
    } else {
        palette.border
    };
    let frame = egui::Frame::NONE
        .fill(palette.surface)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(8.0);

    let resp = frame
        .show(ui, |ui| {
            ui.set_width(inner_w);
            ui.set_max_width(inner_w);
            ui.vertical(|ui| {
                let img_resp = draw_preview_box(ui, state, entry, inner_w, palette);
                ui.add_space(6.0);
                let title_resp = ui.add_sized(
                    [inner_w, 18.0],
                    egui::Label::new(entry.title.as_str()).truncate(),
                );
                let _ = title_resp.on_hover_text(&entry.title);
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
                                .size(11.0)
                                .color(palette.text_muted),
                        )
                        .truncate(),
                    );
                    let _ = meta_resp.on_hover_text(meta_line);
                }
                if entry.missing {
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
                img_resp
            })
            .inner
        })
        .inner;

    if resp.clicked() {
        state.select_entry(&entry.id);
    }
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
