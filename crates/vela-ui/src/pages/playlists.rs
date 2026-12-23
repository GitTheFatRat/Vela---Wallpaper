use eframe::egui;
use vela_core::playlist::{Playlist, PlaylistStore, RotationInterval, MAX_ROTATION_MINUTES};

use crate::state::UiState;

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

/// Deletes a playlist and clears any monitor assignments pointing to its ID.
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
}

fn show_playlist_item(
    ui: &mut egui::Ui,
    idx: usize,
    playlist: &mut Playlist,
    library_choices: &[(String, String)],
    catalog: &vela_core::i18n::Catalog,
) -> (bool, bool) {
    let mut dirty = false;
    let mut delete_me = false;
    ui.separator();
    ui.horizontal(|ui| {
        ui.strong(&playlist.name);
        if ui.small_button(catalog.t("playlists.delete")).clicked() {
            delete_me = true;
        }
    });
    if ui
        .checkbox(&mut playlist.shuffle, catalog.t("playlists.shuffle"))
        .changed()
    {
        dirty = true;
    }
    let prev_interval = playlist.interval;
    let custom_seed = match playlist.interval {
        RotationInterval::Custom(m) => m.clamp(1, MAX_ROTATION_MINUTES),
        other => other.as_minutes().clamp(1, MAX_ROTATION_MINUTES),
    };
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(format!("pl_interval_{idx}"))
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
    if !playlist.schedules.is_empty() {
        let count = playlist.schedules.len().to_string();
        ui.label(catalog.t_args("playlists.schedule_summary", &[("count", &count)]));
    }

    if !library_choices.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for (entry_id, title) in library_choices {
                let included = playlist.entry_ids.contains(entry_id);
                if ui.selectable_label(included, title).clicked() {
                    if included {
                        playlist.entry_ids.retain(|id| id != entry_id);
                    } else {
                        playlist.entry_ids.push(entry_id.clone());
                    }
                    dirty = true;
                }
            }
        });
    }
    (dirty, delete_me)
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    ui.heading(state.catalog.t("nav.playlists"));
    ui.add_space(8.0);

    let mut dirty = false;

    ui.horizontal(|ui| {
        ui.label(state.catalog.t("playlists.new_name"));
        ui.text_edit_singleline(&mut state.new_playlist_name);
        if ui.button(state.catalog.t("playlists.create")).clicked() {
            let name = state.new_playlist_name.trim().to_string();
            if !name.is_empty() {
                let id = generate_unique_playlist_id(&name, &state.playlist_store.playlists);
                state.playlist_store.playlists.push(Playlist {
                    id,
                    name,
                    entry_ids: Vec::new(),
                    interval: RotationInterval::Every1h,
                    shuffle: false,
                    schedules: Vec::new(),
                });
                state.new_playlist_name.clear();
                dirty = true;
            }
        }
    });
    ui.add_space(8.0);

    if state.playlist_store.playlists.is_empty() {
        ui.label(state.catalog.t("playlists.empty"));
    }

    let library_choices: Vec<(String, String)> = state
        .library
        .entries
        .iter()
        .map(|e| (e.id.clone(), e.title.clone()))
        .collect();
    let mut delete_idx: Option<usize> = None;

    for (idx, playlist) in state.playlist_store.playlists.iter_mut().enumerate() {
        let (item_dirty, item_del) =
            show_playlist_item(ui, idx, playlist, &library_choices, &state.catalog);
        dirty |= item_dirty;
        if item_del {
            delete_idx = Some(idx);
        }
    }

    if let Some(idx) = delete_idx {
        delete_playlist_and_clean_assignments(&mut state.playlist_store, idx);
        dirty = true;
    }

    ui.add_space(8.0);
    let assign_count = state.playlist_store.assignments.len().to_string();
    ui.small(state.catalog.t_args(
        "playlists.monitor_assign_summary",
        &[("count", &assign_count)],
    ));
    ui.small(state.catalog.t("playlists.schedule_note"));

    if dirty {
        match state.save_playlists() {
            Ok(()) => state.notify_engine_playlists_saved(),
            Err(err) => state.set_status(err, true),
        }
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
        assert_eq!(store.assignments[0].playlist_id, None);

        let id_b2 = generate_unique_playlist_id("B", &store.playlists);
        assert_ne!(id_b2, id_b);
    }
}
