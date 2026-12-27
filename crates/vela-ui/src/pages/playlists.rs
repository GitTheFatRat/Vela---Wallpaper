use eframe::egui::{self, CornerRadius, Stroke};
use vela_core::config::DisplayMode;
use vela_core::library::{format_entry_meta_line, LibraryEntry};
use vela_core::package::PackageKind;
use vela_core::playlist::{
    add_monitor_assignment, add_schedule_rule, format_hhmm, parse_hhmm, remove_monitor_assignment,
    remove_schedule_rule, MonitorAssignment, Playlist, PlaylistEditError, PlaylistStore,
    RotationInterval, ScheduleRule, MAX_ROTATION_MINUTES,
};

use crate::state::{ScheduleDraft, UiState};
use crate::theme::{
    active_card_stroke, glass_card_frame, glass_surface_fill, segmented_pill_frame, GlassTokens,
    Palette, RADIUS_CONTROL,
};

const WEEKDAY_LABELS_EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAY_LABELS_VI: [&str; 7] = ["CN", "T2", "T3", "T4", "T5", "T6", "T7"];
const SPLIT_MIN_WIDTH: f32 = 600.0;
const LIST_COLUMN_WIDTH: f32 = 220.0;

fn slugify_ascii(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 36 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "playlist".to_string()
    } else {
        trimmed
    }
}

/// Generates a collision-free ASCII playlist ID independent of `existing.len()`.
pub fn generate_unique_playlist_id(name: &str, existing: &[Playlist]) -> String {
    let base = format!("pl-{}", slugify_ascii(name));
    if !existing.iter().any(|p| p.id == base) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.iter().any(|p| p.id == candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

/// Deletes a playlist and removes or clears monitor assignments pointing to its ID.
pub fn delete_playlist_and_clean_assignments(store: &mut PlaylistStore, idx: usize) {
    if idx >= store.playlists.len() {
        return;
    }
    let removed = store.playlists.remove(idx);
    for assign in &mut store.assignments {
        if assign.playlist_id.as_deref() == Some(removed.id.as_str()) {
            assign.playlist_id = None;
        }
    }
    store
        .assignments
        .retain(|a| a.playlist_id.is_some() || a.entry_id.is_some());
}

/// Persists `state.playlist_store` or restores both `playlist_store` and `schedule_drafts` on error.
pub fn commit_playlists_or_rollback(
    state: &mut UiState,
    prev_store: PlaylistStore,
    prev_drafts: std::collections::HashMap<String, ScheduleDraft>,
) {
    match state.save_playlists() {
        Ok(()) => state.notify_engine_playlists_saved(),
        Err(err) => {
            state.playlist_store = prev_store;
            state.schedule_drafts = prev_drafts;
            state.set_status(err, true);
        }
    }
}

fn ensure_valid_selection(state: &mut UiState) {
    let valid = state
        .selected_playlist_id
        .as_deref()
        .is_some_and(|id| state.playlist_store.playlists.iter().any(|p| p.id == id));
    if !valid {
        state.selected_playlist_id = state.playlist_store.playlists.first().map(|p| p.id.clone());
    }
}

fn show_playlist_list_row(
    ui: &mut egui::Ui,
    id: &str,
    name: &str,
    cnt_text: &str,
    selected: bool,
    glass: &GlassTokens,
) -> bool {
    let palette = glass.palette;
    let resp = egui::Frame::NONE
        .fill(glass_surface_fill(glass))
        .stroke(active_card_stroke(glass, selected))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(name)
                            .color(palette.text_primary)
                            .size(12.5),
                    )
                    .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.colored_label(
                        palette.text_muted,
                        egui::RichText::new(cnt_text).font(egui::FontId::monospace(10.0)),
                    );
                });
            });
        })
        .response;
    ui.interact(
        resp.rect,
        egui::Id::unique(("vela_pl_row", id)),
        egui::Sense::click(),
    )
    .clicked()
}

fn show_playlist_list_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) -> bool {
    let mut dirty = false;
    let palette = glass.palette;
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("nav.playlists"))
                .size(14.0)
                .strong(),
        );
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.new_playlist_name)
                .hint_text(state.catalog.t("playlists.new_name"))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);
        if ui
            .add_sized(
                [ui.available_width(), 24.0],
                egui::Button::new(format!("+ {}", state.catalog.t("playlists.create"))),
            )
            .clicked()
        {
            let name = state.new_playlist_name.trim().to_string();
            if !name.is_empty() {
                let id = generate_unique_playlist_id(&name, &state.playlist_store.playlists);
                state.playlist_store.playlists.push(Playlist {
                    id: id.clone(),
                    name,
                    entry_ids: Vec::new(),
                    interval: RotationInterval::Every1h,
                    shuffle: false,
                    schedules: Vec::new(),
                });
                state.selected_playlist_id = Some(id);
                state.new_playlist_name.clear();
                dirty = true;
            }
        }
        ui.add_space(8.0);
        if state.playlist_store.playlists.is_empty() {
            ui.colored_label(palette.text_muted, state.catalog.t("playlists.empty"));
            return;
        }
        let entries: Vec<_> = state
            .playlist_store
            .playlists
            .iter()
            .map(|p| (p.id.clone(), p.name.clone(), p.entry_ids.len()))
            .collect();
        for (id, name, count) in entries {
            let selected = state.selected_playlist_id.as_deref() == Some(id.as_str());
            let cnt_text = state
                .catalog
                .t_args("playlists.items_count", &[("count", &count.to_string())]);
            if show_playlist_list_row(ui, &id, &name, &cnt_text, selected, glass) {
                state.selected_playlist_id = Some(id);
            }
            ui.add_space(4.0);
        }
    });
    dirty
}

fn show_playlist_header_controls(
    ui: &mut egui::Ui,
    playlist: &mut Playlist,
    catalog: &vela_core::i18n::Catalog,
    palette: Palette,
) -> (bool, bool) {
    let mut dirty = false;
    let mut delete_me = false;
    ui.horizontal(|ui| {
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(&playlist.name).size(15.0).strong(),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button(catalog.t("playlists.delete")).clicked() {
                delete_me = true;
            }
        });
    });
    ui.add_space(6.0);
    let prev_interval = playlist.interval;
    let custom_seed = match playlist.interval {
        RotationInterval::Custom(m) => m.clamp(1, MAX_ROTATION_MINUTES),
        other => other.as_minutes().clamp(1, MAX_ROTATION_MINUTES),
    };
    ui.horizontal_wrapped(|ui| {
        if ui
            .checkbox(&mut playlist.shuffle, catalog.t("playlists.shuffle"))
            .changed()
        {
            dirty = true;
        }
        egui::ComboBox::from_id_salt(format!("pl_interval_{}", playlist.id))
            .selected_text(format!("{}m", playlist.interval.as_minutes()))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut playlist.interval, RotationInterval::Every15m, "15m");
                ui.selectable_value(&mut playlist.interval, RotationInterval::Every1h, "1h");
                ui.selectable_value(&mut playlist.interval, RotationInterval::Daily, "24h");
                ui.selectable_value(
                    &mut playlist.interval,
                    RotationInterval::Custom(custom_seed),
                    catalog.t("playlists.custom_option"),
                );
            });
        if let RotationInterval::Custom(ref mut mins) = playlist.interval {
            ui.label(catalog.t("playlists.custom_minutes"));
            if ui
                .add(egui::DragValue::new(mins).range(1..=MAX_ROTATION_MINUTES))
                .changed()
            {
                dirty = true;
            }
        }
    });
    if playlist.interval != prev_interval {
        dirty = true;
    }
    (dirty, delete_me)
}

fn draw_mini_thumb(
    ui: &mut egui::Ui,
    state: &mut UiState,
    entry: Option<&LibraryEntry>,
    palette: Palette,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(44.0, 25.0), egui::Sense::hover());
    let corner = CornerRadius::same(4);
    let tex_id = entry.and_then(|e| state.texture_for_entry(ui.ctx(), e));
    if let Some(id) = tex_id {
        ui.painter().image(
            id,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        ui.painter().rect_filled(rect, corner, palette.sidebar_bg);
    }
    ui.painter().rect_stroke(
        rect,
        corner,
        Stroke::new(1.0, palette.border),
        egui::StrokeKind::Inside,
    );
}

fn show_playlist_entry_row(
    ui: &mut egui::Ui,
    state: &mut UiState,
    eid: &str,
    pos: usize,
    total: usize,
    palette: Palette,
) -> (Option<usize>, Option<(usize, isize)>) {
    let mut remove_pos = None;
    let mut move_op = None;
    let entry_opt = state.library.get(eid).cloned();
    let title = entry_opt
        .as_ref()
        .map(|e| e.title.clone())
        .unwrap_or_else(|| format!("{eid} ({})", state.catalog.t("library.missing")));
    let meta = entry_opt
        .as_ref()
        .map(|e| {
            let kind = match e.kind {
                PackageKind::Video => state.catalog.t("library.kind_video"),
                PackageKind::Shader => state.catalog.t("library.kind_shader"),
                PackageKind::Image => state.catalog.t("library.kind_image"),
            };
            format_entry_meta_line(e, kind)
        })
        .unwrap_or_default();
    ui.horizontal(|ui| {
        draw_mini_thumb(ui, state, entry_opt.as_ref(), palette);
        let text_w = (ui.available_width() - 108.0).max(60.0);
        ui.allocate_ui_with_layout(
            egui::vec2(text_w, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_max_width(text_w);
                ui.add(egui::Label::new(title).truncate());
                if !meta.is_empty() {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(meta)
                                .font(egui::FontId::monospace(10.0))
                                .color(palette.text_muted),
                        )
                        .truncate(),
                    );
                }
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button(state.catalog.t("playlists.remove_item"))
                .clicked()
            {
                remove_pos = Some(pos);
            }
            if pos + 1 < total && ui.small_button("v").clicked() {
                move_op = Some((pos, 1));
            }
            if pos > 0 && ui.small_button("^").clicked() {
                move_op = Some((pos, -1));
            }
        });
    });
    (remove_pos, move_op)
}

fn show_playlist_entry_picker(
    ui: &mut egui::Ui,
    pl: &mut Playlist,
    library_choices: &[(String, String)],
    glass: &GlassTokens,
) -> bool {
    let mut dirty = false;
    if library_choices.is_empty() {
        return false;
    }
    let palette = glass.palette;
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for (entry_id, title) in library_choices {
            let included = pl.entry_ids.contains(entry_id);
            let fg = if included {
                palette.accent_text
            } else {
                palette.text_secondary
            };
            let resp = segmented_pill_frame(glass, included)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(title).color(fg).size(11.0))
                            .selectable(false),
                    );
                })
                .response;
            if ui
                .interact(
                    resp.rect,
                    egui::Id::unique(("vela_pl_pick", &pl.id, entry_id)),
                    egui::Sense::click(),
                )
                .clicked()
            {
                if included {
                    pl.entry_ids.retain(|id| id != entry_id);
                } else {
                    pl.entry_ids.push(entry_id.clone());
                }
                dirty = true;
            }
        }
    });
    dirty
}

fn show_playlist_entries_card(
    ui: &mut egui::Ui,
    state: &mut UiState,
    pl_idx: usize,
    library_choices: &[(String, String)],
    glass: &GlassTokens,
) -> bool {
    let mut dirty = false;
    let palette = glass.palette;
    let Some(entry_ids) = state
        .playlist_store
        .playlists
        .get(pl_idx)
        .map(|p| p.entry_ids.clone())
    else {
        return false;
    };

    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("playlists.items_title")).strong(),
        );
        ui.add_space(6.0);
        let mut move_op: Option<(usize, isize)> = None;
        let mut remove_pos: Option<usize> = None;
        for (pos, eid) in entry_ids.iter().enumerate() {
            let (rm, mv) = show_playlist_entry_row(ui, state, eid, pos, entry_ids.len(), palette);
            if rm.is_some() {
                remove_pos = rm;
            }
            if mv.is_some() {
                move_op = mv;
            }
            ui.add_space(4.0);
        }
        if let Some(pl) = state.playlist_store.playlists.get_mut(pl_idx) {
            if let Some(pos) = remove_pos {
                if pos < pl.entry_ids.len() {
                    pl.entry_ids.remove(pos);
                    dirty = true;
                }
            } else if let Some((pos, delta)) = move_op {
                let target = pos as isize + delta;
                if target >= 0 && (target as usize) < pl.entry_ids.len() {
                    pl.entry_ids.swap(pos, target as usize);
                    dirty = true;
                }
            }
            dirty |= show_playlist_entry_picker(ui, pl, library_choices, glass);
        }
    });
    dirty
}

fn submit_schedule_draft(
    playlist: &mut Playlist,
    draft: &mut ScheduleDraft,
    catalog: &vela_core::i18n::Catalog,
) -> (bool, Option<String>) {
    let (Some(start_minute), Some(end_minute)) =
        (parse_hhmm(&draft.start_hhmm), parse_hhmm(&draft.end_hhmm))
    else {
        return (
            false,
            Some(catalog.t("playlists.schedule_error_invalid").to_string()),
        );
    };
    let days_of_week = draft
        .days
        .iter()
        .enumerate()
        .filter_map(|(i, &on)| on.then_some(i as u8))
        .collect();
    let rule = ScheduleRule {
        label: draft.label.clone(),
        start_minute,
        end_minute,
        entry_ids: draft.entry_ids.clone(),
        days_of_week,
    };
    match add_schedule_rule(playlist, rule) {
        Ok(()) => {
            *draft = ScheduleDraft::default();
            (true, None)
        }
        Err(PlaylistEditError::Duplicate) => (
            false,
            Some(catalog.t("playlists.schedule_error_duplicate").to_string()),
        ),
        Err(PlaylistEditError::Invalid) => (
            false,
            Some(catalog.t("playlists.schedule_error_invalid").to_string()),
        ),
    }
}

fn show_schedule_draft_fields(
    ui: &mut egui::Ui,
    playlist: &mut Playlist,
    draft: &mut ScheduleDraft,
    library_choices: &[(String, String)],
    day_labels: [&str; 7],
    catalog: &vela_core::i18n::Catalog,
    palette: Palette,
) -> (bool, Option<String>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(catalog.t("playlists.schedule_label"));
        ui.add(egui::TextEdit::singleline(&mut draft.label).desired_width(110.0));
        ui.label(catalog.t("playlists.schedule_start"));
        ui.add(egui::TextEdit::singleline(&mut draft.start_hhmm).desired_width(56.0));
        ui.label(catalog.t("playlists.schedule_end"));
        ui.add(egui::TextEdit::singleline(&mut draft.end_hhmm).desired_width(56.0));
    });
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(palette.text_muted, catalog.t("playlists.schedule_days"));
        for (d_idx, lbl) in day_labels.iter().enumerate() {
            ui.checkbox(&mut draft.days[d_idx], *lbl);
        }
    });
    if !library_choices.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for (entry_id, title) in library_choices {
                let picked = draft.entry_ids.contains(entry_id);
                if ui.selectable_label(picked, title).clicked() {
                    if picked {
                        draft.entry_ids.retain(|id| id != entry_id);
                    } else {
                        draft.entry_ids.push(entry_id.clone());
                    }
                }
            }
        });
    }
    if ui
        .small_button(catalog.t("playlists.schedule_add"))
        .clicked()
    {
        submit_schedule_draft(playlist, draft, catalog)
    } else {
        (false, None)
    }
}

fn show_schedule_editor(
    ui: &mut egui::Ui,
    playlist: &mut Playlist,
    draft: &mut ScheduleDraft,
    library_choices: &[(String, String)],
    catalog: &vela_core::i18n::Catalog,
    is_vi: bool,
    palette: Palette,
) -> (bool, Option<String>) {
    let mut dirty = false;
    let mut err_msg = None;
    let day_labels = if is_vi {
        WEEKDAY_LABELS_VI
    } else {
        WEEKDAY_LABELS_EN
    };

    let count = playlist.schedules.len().to_string();
    ui.colored_label(
        palette.text_primary,
        egui::RichText::new(catalog.t_args("playlists.schedule_summary", &[("count", &count)]))
            .strong(),
    );
    let mut del_rule: Option<usize> = None;
    for (r_idx, rule) in playlist.schedules.iter().enumerate() {
        let days_str = if rule.days_of_week.is_empty() {
            catalog.t("playlists.schedule_daily").to_string()
        } else {
            rule.days_of_week
                .iter()
                .filter_map(|&d| day_labels.get(d as usize).copied())
                .collect::<Vec<_>>()
                .join(",")
        };
        ui.horizontal_wrapped(|ui| {
            ui.monospace(format!(
                "{}  {} -> {}  [{}]  ({})",
                rule.label,
                format_hhmm(rule.start_minute),
                format_hhmm(rule.end_minute),
                days_str,
                rule.entry_ids.len()
            ));
            if ui.small_button(catalog.t("playlists.delete")).clicked() {
                del_rule = Some(r_idx);
            }
        });
    }
    if let Some(r_idx) = del_rule {
        dirty |= remove_schedule_rule(playlist, r_idx);
    }
    egui::CollapsingHeader::new(catalog.t("playlists.schedule_add"))
        .id_salt(format!("pl_sched_add_{}", playlist.id))
        .show(ui, |ui| {
            let (added, err) = show_schedule_draft_fields(
                ui,
                playlist,
                draft,
                library_choices,
                day_labels,
                catalog,
                palette,
            );
            dirty |= added;
            err_msg = err;
        });
    (dirty, err_msg)
}

fn show_monitor_picker_row(ui: &mut egui::Ui, state: &mut UiState) {
    let mut monitor_choices = state.engine_monitors.clone();
    for fallback in [r"\\.\DISPLAY1", r"\\.\DISPLAY2"] {
        if !monitor_choices.iter().any(|m| m == fallback) {
            monitor_choices.push(fallback.to_string());
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("playlists.assign_monitor"));
        egui::ComboBox::from_id_salt("pl_assign_monitor_combo")
            .selected_text(&state.assign_monitor_draft)
            .show_ui(ui, |ui| {
                for m in &monitor_choices {
                    ui.selectable_value(&mut state.assign_monitor_draft, m.clone(), m);
                }
            });
        ui.add(egui::TextEdit::singleline(&mut state.assign_monitor_draft).desired_width(120.0));
    });
}

fn show_assignment_target_row(
    ui: &mut egui::Ui,
    state: &mut UiState,
    library_choices: &[(String, String)],
) -> bool {
    let mut dirty = false;
    ui.horizontal_wrapped(|ui| {
        let pl_lbl = state.catalog.t("playlists.assign_target_playlist");
        let en_lbl = state.catalog.t("playlists.assign_target_entry");
        if ui
            .selectable_label(!state.assign_target_is_entry, pl_lbl)
            .clicked()
        {
            state.assign_target_is_entry = false;
            state.assign_target_id.clear();
        }
        if ui
            .selectable_label(state.assign_target_is_entry, en_lbl)
            .clicked()
        {
            state.assign_target_is_entry = true;
            state.assign_target_id.clear();
        }
        let target_items: Vec<(String, String)> = if state.assign_target_is_entry {
            library_choices.to_vec()
        } else {
            state
                .playlist_store
                .playlists
                .iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect()
        };
        let current_text = target_items
            .iter()
            .find(|(id, _)| id == &state.assign_target_id)
            .map(|(_, label)| label.as_str())
            .unwrap_or("-");
        egui::ComboBox::from_id_salt("pl_assign_target_combo")
            .selected_text(current_text)
            .show_ui(ui, |ui| {
                for (id, label) in &target_items {
                    ui.selectable_value(&mut state.assign_target_id, id.clone(), label);
                }
            });
        if ui
            .small_button(state.catalog.t("playlists.assign_add"))
            .clicked()
        {
            let assign = MonitorAssignment {
                monitor_name: state.assign_monitor_draft.clone(),
                mode: DisplayMode::PerMonitor,
                playlist_id: (!state.assign_target_is_entry)
                    .then(|| state.assign_target_id.clone()),
                entry_id: state
                    .assign_target_is_entry
                    .then(|| state.assign_target_id.clone()),
            };
            match add_monitor_assignment(&mut state.playlist_store, assign) {
                Ok(()) => dirty = true,
                Err(PlaylistEditError::Duplicate) => state.set_status(
                    state
                        .catalog
                        .t("playlists.assign_error_duplicate")
                        .to_string(),
                    true,
                ),
                Err(PlaylistEditError::Invalid) => state.set_status(
                    state
                        .catalog
                        .t("playlists.assign_error_invalid")
                        .to_string(),
                    true,
                ),
            }
        }
    });
    dirty
}

fn format_assignment_target(state: &UiState, a: &MonitorAssignment) -> String {
    match (&a.playlist_id, &a.entry_id) {
        (Some(pl), _) => {
            let exists = state.playlist_store.playlists.iter().any(|p| &p.id == pl);
            let suffix = if exists {
                String::new()
            } else {
                format!(" ({})", state.catalog.t("library.missing"))
            };
            format!(
                "{}: {pl}{suffix}",
                state.catalog.t("playlists.assign_target_playlist")
            )
        }
        (None, Some(en)) => {
            let valid = state.library.get(en).is_some_and(|e| !e.missing);
            let suffix = if valid {
                String::new()
            } else {
                format!(" ({})", state.catalog.t("library.missing"))
            };
            format!(
                "{}: {en}{suffix}",
                state.catalog.t("playlists.assign_target_entry")
            )
        }
        (None, None) => "-".to_string(),
    }
}

fn show_monitor_assignments_section(
    ui: &mut egui::Ui,
    state: &mut UiState,
    library_choices: &[(String, String)],
    glass: &GlassTokens,
) -> bool {
    let mut dirty = false;
    let palette = glass.palette;
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let assign_count = state.playlist_store.assignments.len().to_string();
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t_args(
                "playlists.monitor_assign_summary",
                &[("count", &assign_count)],
            ))
            .strong(),
        );
        ui.add_space(4.0);
        if state.playlist_store.assignments.is_empty() {
            ui.colored_label(
                palette.text_muted,
                state.catalog.t("playlists.assign_empty"),
            );
        }
        let mut del_assign: Option<usize> = None;
        for (a_idx, a) in state.playlist_store.assignments.iter().enumerate() {
            let target = format_assignment_target(state, a);
            ui.horizontal_wrapped(|ui| {
                ui.monospace(format!("{} -> {target}", a.monitor_name));
                if ui
                    .small_button(state.catalog.t("playlists.delete"))
                    .clicked()
                {
                    del_assign = Some(a_idx);
                }
            });
        }
        if let Some(a_idx) = del_assign {
            dirty |= remove_monitor_assignment(&mut state.playlist_store, a_idx);
        }
        ui.add_space(6.0);
        show_monitor_picker_row(ui, state);
        dirty |= show_assignment_target_row(ui, state, library_choices);
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("playlists.assign_runtime_note")).size(10.5),
        );
    });
    dirty
}

fn show_selected_playlist_detail(
    ui: &mut egui::Ui,
    state: &mut UiState,
    library_choices: &[(String, String)],
    is_vi: bool,
    glass: &GlassTokens,
) -> (bool, Option<String>) {
    let mut dirty = false;
    let mut pending_err = None;
    let sel_idx = state.selected_playlist_id.as_deref().and_then(|id| {
        state
            .playlist_store
            .playlists
            .iter()
            .position(|p| p.id == id)
    });
    let Some(idx) = sel_idx else {
        glass_card_frame(glass).inner_margin(16.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.colored_label(
                glass.palette.text_muted,
                state.catalog.t("playlists.select_hint"),
            );
        });
        return (false, None);
    };

    let mut delete_me = false;
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if let Some(pl) = state.playlist_store.playlists.get_mut(idx) {
            let (hd, del) = show_playlist_header_controls(ui, pl, &state.catalog, glass.palette);
            dirty |= hd;
            delete_me = del;
        }
    });
    if delete_me {
        let rid = state
            .playlist_store
            .playlists
            .get(idx)
            .map(|p| p.id.clone());
        delete_playlist_and_clean_assignments(&mut state.playlist_store, idx);
        if let Some(id) = rid {
            state.schedule_drafts.remove(&id);
        }
        state.selected_playlist_id = None;
        return (true, None);
    }

    ui.add_space(8.0);
    dirty |= show_playlist_entries_card(ui, state, idx, library_choices, glass);
    ui.add_space(8.0);
    glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if let Some(pl) = state.playlist_store.playlists.get_mut(idx) {
            let draft = state.schedule_drafts.entry(pl.id.clone()).or_default();
            let (sd, err) = show_schedule_editor(
                ui,
                pl,
                draft,
                library_choices,
                &state.catalog,
                is_vi,
                glass.palette,
            );
            dirty |= sd;
            pending_err = err;
        }
    });
    (dirty, pending_err)
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let is_vi = state.config.general.language == vela_core::config::Language::Vi;
    let prev_store = state.playlist_store.clone();
    let prev_drafts = state.schedule_drafts.clone();
    let library_choices: Vec<(String, String)> = state
        .library
        .entries
        .iter()
        .map(|e| (e.id.clone(), e.title.clone()))
        .collect();
    ensure_valid_selection(state);

    let mut dirty = false;
    let mut pending_err = None;
    let avail_w = ui.available_width();

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if avail_w >= SPLIT_MIN_WIDTH {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(LIST_COLUMN_WIDTH, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            dirty |= show_playlist_list_card(ui, state, &glass);
                        },
                    );
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        let (d, err) = show_selected_playlist_detail(
                            ui,
                            state,
                            &library_choices,
                            is_vi,
                            &glass,
                        );
                        dirty |= d;
                        pending_err = err;
                        ui.add_space(8.0);
                        dirty |=
                            show_monitor_assignments_section(ui, state, &library_choices, &glass);
                    });
                });
            } else {
                dirty |= show_playlist_list_card(ui, state, &glass);
                ui.add_space(8.0);
                let (d, err) =
                    show_selected_playlist_detail(ui, state, &library_choices, is_vi, &glass);
                dirty |= d;
                pending_err = err;
                ui.add_space(8.0);
                dirty |= show_monitor_assignments_section(ui, state, &library_choices, &glass);
            }
            ui.add_space(6.0);
            ui.small(state.catalog.t("playlists.schedule_note"));
        });

    if let Some(err) = pending_err {
        state.set_status(err, true);
    }
    if dirty {
        commit_playlists_or_rollback(state, prev_store, prev_drafts);
    }
}

#[cfg(test)]
mod tests {
    use vela_core::config::DisplayMode;
    use vela_core::playlist::MonitorAssignment;

    use super::*;

    #[test]
    fn qa_w3_bug_031_playlist_ids_vietnamese_and_dangling_assignments() {
        let mut store = PlaylistStore::default();
        let id_a = generate_unique_playlist_id("Hình nền sáng", &store.playlists);
        assert!(id_a.starts_with("pl-"));
        assert!(id_a.is_ascii());
        store.playlists.push(Playlist {
            id: id_a.clone(),
            name: "Hình nền sáng".to_string(),
            entry_ids: Vec::new(),
            interval: RotationInterval::Every1h,
            shuffle: false,
            schedules: Vec::new(),
        });

        let id_b = generate_unique_playlist_id("B", &store.playlists);
        store.playlists.push(Playlist {
            id: id_b.clone(),
            name: "B".to_string(),
            entry_ids: Vec::new(),
            interval: RotationInterval::Every1h,
            shuffle: false,
            schedules: Vec::new(),
        });
        store.assignments.push(MonitorAssignment {
            monitor_name: "DISPLAY1".to_string(),
            mode: DisplayMode::PerMonitor,
            playlist_id: Some(id_a.clone()),
            entry_id: None,
        });

        delete_playlist_and_clean_assignments(&mut store, 0);
        assert!(store.assignments.is_empty());

        let id_b2 = generate_unique_playlist_id("B", &store.playlists);
        assert_ne!(id_b2, id_b);
    }

    #[test]
    fn sl_r09_commit_playlists_rolls_back_when_locked_and_handles_50_dups() {
        let dir = std::env::temp_dir().join(format!("vela_sl_r09_ui_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = vela_core::paths::resolve_app_paths_with_config(&dir, &dir, true);
        let mut state = UiState::new_with_paths(paths);

        for _ in 0..50 {
            let id = generate_unique_playlist_id("Night", &state.playlist_store.playlists);
            state.playlist_store.playlists.push(Playlist {
                id,
                name: "Night".to_string(),
                entry_ids: Vec::new(),
                interval: RotationInterval::Every1h,
                shuffle: false,
                schedules: Vec::new(),
            });
        }
        let unique_ids: std::collections::BTreeSet<&str> = state
            .playlist_store
            .playlists
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(unique_ids.len(), 50);

        let prev_store = state.playlist_store.clone();
        let prev_drafts = state.schedule_drafts.clone();
        state.playlists_locked = true;
        state.playlist_store.playlists.clear();
        state
            .schedule_drafts
            .insert("temp".to_string(), ScheduleDraft::default());
        commit_playlists_or_rollback(&mut state, prev_store.clone(), prev_drafts.clone());
        assert_eq!(state.playlist_store, prev_store);
        assert_eq!(state.schedule_drafts.len(), prev_drafts.len());
        assert!(state.status_is_error);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
