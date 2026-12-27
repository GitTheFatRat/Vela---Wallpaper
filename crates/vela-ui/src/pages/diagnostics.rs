use eframe::egui;
#[cfg(test)]
use vela_core::ipc::IpcRequest;

use crate::state::UiState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticAction {
    ClearPreviewCache,
    ClearBoostCache,
    RestoreWallpaper,
    ExportSystemReport,
    CheckUpdatesNow,
}

impl DiagnosticAction {
    #[cfg(test)]
    pub fn to_ipc_request(self) -> Option<IpcRequest> {
        match self {
            Self::RestoreWallpaper => Some(IpcRequest::RestoreDefaultWallpaper),
            Self::ClearPreviewCache
            | Self::ClearBoostCache
            | Self::ExportSystemReport
            | Self::CheckUpdatesNow => None,
        }
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::ClearPreviewCache => "diagnostics.clear_preview_cache",
            Self::ClearBoostCache => "diagnostics.clear_boost_cache",
            Self::RestoreWallpaper => "diagnostics.restore_wallpaper",
            Self::ExportSystemReport => "diagnostics.export_report",
            Self::CheckUpdatesNow => "diagnostics.check_now",
        }
    }
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    ui.heading(state.catalog.t("diagnostics.title"));
    ui.add_space(8.0);
    let backend_label = state
        .engine_active_backend
        .as_deref()
        .unwrap_or_else(|| state.catalog.t("diagnostics.offline"));
    ui.horizontal(|ui| {
        ui.label(state.catalog.t("diagnostics.active_backend"));
        ui.monospace(backend_label);
    });
    let effective_line = crate::pages::settings::format_effective_max_fps_line(
        &state.catalog,
        if state.daemon_connected {
            state.engine_unlimited_fps
        } else {
            state.config.performance.unlimited_fps
        },
        state.config.performance.match_video_fps,
        state.config.performance.max_fps,
        state.engine_source_video_fps,
        state.engine_effective_max_fps,
    );
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("settings.performance.effective_max_fps"));
        ui.monospace(effective_line);
    });
    ui.add_space(10.0);
    show_diagnostic_actions(ui, state);
    show_updates_section(ui, state);
}

fn show_diagnostic_actions(ui: &mut egui::Ui, state: &mut UiState) {
    if ui
        .button(
            state
                .catalog
                .t(DiagnosticAction::ClearPreviewCache.i18n_key()),
        )
        .clicked()
    {
        let dir = state.preview_cache_dir();
        state.clear_cache_dir(&dir);
    }

    if ui
        .button(
            state
                .catalog
                .t(DiagnosticAction::ClearBoostCache.i18n_key()),
        )
        .clicked()
    {
        let dir = state.boost_cache_dir();
        state.clear_cache_dir(&dir);
    }

    if ui
        .button(
            state
                .catalog
                .t(DiagnosticAction::RestoreWallpaper.i18n_key()),
        )
        .clicked()
    {
        state.restore_windows_wallpaper();
    }

    if ui
        .button(
            state
                .catalog
                .t(DiagnosticAction::ExportSystemReport.i18n_key()),
        )
        .clicked()
    {
        if let Some(dest) = rfd::FileDialog::new()
            .add_filter(state.catalog.t("diagnostics.report_json"), &["json"])
            .add_filter(state.catalog.t("diagnostics.report_txt"), &["txt"])
            .set_file_name("vela-system-report.json")
            .save_file()
        {
            if let Err(err) = state.save_system_report(&dest) {
                state.set_status(err, true);
            }
        }
    }
}

fn show_updates_section(ui: &mut egui::Ui, state: &mut UiState) {
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("diagnostics.update_repo"));
        ui.add(egui::TextEdit::singleline(&mut state.update_repo_draft).desired_width(220.0));
        if ui
            .button(state.catalog.t("diagnostics.save_repo"))
            .clicked()
        {
            let _ = state.save_update_repo();
        }
    });
    let updates_enabled = state.configured_update_repo().is_some();
    let mut check_updates = state.config.general.check_updates;
    if ui
        .add_enabled(
            updates_enabled,
            egui::Checkbox::new(
                &mut check_updates,
                state.catalog.t("diagnostics.check_updates_toggle"),
            ),
        )
        .changed()
    {
        state.set_check_updates(check_updates);
    }
    if ui
        .add_enabled(
            updates_enabled && !state.update_check_running,
            egui::Button::new(
                state
                    .catalog
                    .t(DiagnosticAction::CheckUpdatesNow.i18n_key()),
            ),
        )
        .clicked()
    {
        state.check_updates_now();
    }
    if !updates_enabled {
        ui.small(state.catalog.t("diagnostics.updates_unconfigured"));
        return;
    }
    if let Some(ref msg) = state.update_check_message {
        let color = if state.update_check_is_error {
            crate::theme::Palette::for_mode(state.theme).danger
        } else {
            ui.visuals().text_color()
        };
        ui.colored_label(color, msg);
    }
    show_update_action_controls(ui, state);
}

fn show_update_action_controls(ui: &mut egui::Ui, state: &mut UiState) {
    if state.update_download_running {
        let frac = if state.update_download_total > 0 {
            (state.update_download_downloaded as f32 / state.update_download_total as f32)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        ui.add(
            egui::ProgressBar::new(frac)
                .show_percentage()
                .text(state.catalog.t("diagnostics.updates_downloading")),
        );
        if ui
            .button(state.catalog.t("diagnostics.updates_cancel"))
            .clicked()
        {
            state.cancel_update_download();
        }
        return;
    }
    if state.update_download_ready_path.is_some() {
        if ui
            .button(state.catalog.t("diagnostics.updates_apply_restart"))
            .clicked()
        {
            state.apply_update_and_restart();
        }
        return;
    }
    let Some(ref latest) = state.update_latest.clone() else {
        return;
    };
    if !latest.update_available {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if latest.has_verified_binary()
            && ui
                .button(state.catalog.t("diagnostics.updates_download"))
                .clicked()
        {
            state.start_update_download();
        }
        if !latest.html_url.is_empty()
            && ui
                .button(state.catalog.t("diagnostics.updates_open_release"))
                .clicked()
        {
            state.open_update_release_page(&latest.html_url);
        }
    });
}

#[cfg(test)]
mod tests {
    use vela_core::config::Language;
    use vela_core::i18n::Catalog;

    use super::*;

    #[test]
    fn maps_diagnostic_actions_to_ipc_and_i18n_keys() {
        assert_eq!(
            DiagnosticAction::RestoreWallpaper.to_ipc_request(),
            Some(IpcRequest::RestoreDefaultWallpaper)
        );
        assert_eq!(DiagnosticAction::ExportSystemReport.to_ipc_request(), None);
        assert_eq!(DiagnosticAction::ClearBoostCache.to_ipc_request(), None);

        let en = Catalog::load_default(Language::En).unwrap();
        let vi = Catalog::load_default(Language::Vi).unwrap();
        for action in [
            DiagnosticAction::ClearPreviewCache,
            DiagnosticAction::ClearBoostCache,
            DiagnosticAction::RestoreWallpaper,
            DiagnosticAction::ExportSystemReport,
            DiagnosticAction::CheckUpdatesNow,
        ] {
            assert_ne!(en.t(action.i18n_key()), action.i18n_key());
            assert_ne!(vi.t(action.i18n_key()), action.i18n_key());
        }
    }
}
