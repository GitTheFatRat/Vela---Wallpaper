use eframe::egui;
#[cfg(test)]
use vela_core::ipc::IpcRequest;

use crate::state::UiState;
use crate::theme::{centered_settings_column, glass_card_frame, GlassTokens, SETTINGS_MAX_WIDTH};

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
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let palette = glass.palette;
    egui::ScrollArea::vertical()
        .id_salt("vela_diagnostics_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            centered_settings_column(ui, SETTINGS_MAX_WIDTH, |ui| {
                ui.colored_label(
                    palette.text_primary,
                    egui::RichText::new(state.catalog.t("diagnostics.title"))
                        .size(20.0)
                        .strong(),
                );
                ui.add_space(10.0);
                show_updates_card(ui, state, &glass);
                ui.add_space(12.0);
                show_system_diagnostics_card(ui, state, &glass);
                ui.add_space(12.0);
                show_troubleshooting_card(ui, state, &glass);
                ui.add_space(20.0);
            });
        });
}

fn show_check_updates_toggle(ui: &mut egui::Ui, state: &mut UiState, updates_enabled: bool) {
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
}

fn show_updates_controls_inner(
    ui: &mut egui::Ui,
    state: &mut UiState,
    palette: crate::theme::Palette,
) {
    let updates_enabled = state.configured_update_repo().is_some();
    ui.horizontal_wrapped(|ui| {
        show_check_updates_toggle(ui, state, updates_enabled);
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
    });
    if !updates_enabled {
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("diagnostics.updates_unconfigured")).size(11.0),
        );
        return;
    }
    if let Some(ref msg) = state.update_check_message {
        let color = if state.update_check_is_error {
            palette.danger
        } else {
            palette.text_secondary
        };
        ui.colored_label(color, msg);
    }
    show_update_action_controls(ui, state, palette);
}

fn show_updates_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.colored_label(
                palette.text_primary,
                egui::RichText::new("Vela").size(16.0).strong(),
            );
            ui.monospace(format!("v{}", env!("CARGO_PKG_VERSION")));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.colored_label(
                    palette.text_muted,
                    egui::RichText::new(state.catalog.t("diagnostics.card_header")).size(11.5),
                );
            });
        });
        ui.add_space(8.0);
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
        show_updates_controls_inner(ui, state, palette);
    });
}

fn show_update_action_controls(
    ui: &mut egui::Ui,
    state: &mut UiState,
    palette: crate::theme::Palette,
) {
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
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if latest.has_verified_binary() {
            ui.colored_label(
                palette.success,
                egui::RichText::new(state.catalog.t("catalog.sha256_verified"))
                    .font(egui::FontId::monospace(10.5)),
            );
            if ui
                .button(state.catalog.t("diagnostics.updates_download"))
                .clicked()
            {
                state.start_update_download();
            }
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

fn diag_row(ui: &mut egui::Ui, label: &str, value: String, palette: crate::theme::Palette) {
    ui.colored_label(palette.text_muted, label);
    ui.add(egui::Label::new(egui::RichText::new(value).font(egui::FontId::monospace(11.0))).wrap());
    ui.end_row();
}

fn show_diag_grid_rows(ui: &mut egui::Ui, state: &UiState, palette: crate::theme::Palette) {
    let backend_label = state
        .engine_active_backend
        .as_deref()
        .unwrap_or_else(|| state.catalog.t("diagnostics.offline"));
    let engine_status = if state.daemon_connected {
        state.catalog.t("common.engine_running")
    } else {
        state.catalog.t("common.engine_offline")
    };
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
    let adapter = if state.ui_adapter_name.is_empty() {
        "unknown"
    } else {
        state.ui_adapter_name.as_str()
    };
    let ui_ren = if state.ui_renderer_backend.is_empty() {
        "unknown"
    } else {
        state.ui_renderer_backend.as_str()
    };
    let portable_key = if state.paths.portable {
        "diagnostics.label_yes"
    } else {
        "diagnostics.label_no"
    };
    let c = &state.catalog;
    diag_row(
        ui,
        c.t("diagnostics.label_os"),
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        palette,
    );
    diag_row(
        ui,
        c.t("diagnostics.label_gpu"),
        format!("{adapter} ({ui_ren})"),
        palette,
    );
    diag_row(
        ui,
        c.t("diagnostics.label_engine"),
        format!("{engine_status} · {backend_label}"),
        palette,
    );
    diag_row(
        ui,
        c.t("settings.performance.effective_max_fps"),
        effective_line,
        palette,
    );
    diag_row(
        ui,
        c.t("diagnostics.label_data_path"),
        state.paths.base_dir.display().to_string(),
        palette,
    );
    diag_row(
        ui,
        c.t("diagnostics.label_portable"),
        c.t(portable_key).to_string(),
        palette,
    );
}

fn show_system_diagnostics_card(ui: &mut egui::Ui, state: &UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("diagnostics.card_system"))
                .size(14.0)
                .strong(),
        );
        ui.add_space(6.0);
        egui::Grid::new("vela_diag_grid")
            .num_columns(2)
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                show_diag_grid_rows(ui, state, palette);
            });
    });
}

fn format_summary_text(state: &UiState) -> String {
    let backend = state.engine_active_backend.as_deref().unwrap_or("offline");
    let username = std::env::var("USERNAME").ok();
    let raw_data = state.paths.base_dir.display().to_string();
    let redacted_data =
        vela_core::diagnostics::redact_personal_paths(&raw_data, username.as_deref());
    format!(
        "Vela v{}\nOS: {} {}\nUI Renderer: {} ({})\nEngine: {} ({backend})\nPortable: {}\nData: {redacted_data}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        state.ui_adapter_name,
        state.ui_renderer_backend,
        if state.daemon_connected {
            "running"
        } else {
            "offline"
        },
        state.paths.portable,
    )
}

fn show_troubleshooting_buttons(ui: &mut egui::Ui, state: &mut UiState) {
    if ui
        .button(state.catalog.t("diagnostics.open_data_folder"))
        .clicked()
    {
        let dir = state.paths.base_dir.clone();
        state.open_directory(&dir);
    }
    if ui
        .button(state.catalog.t("diagnostics.copy_summary"))
        .clicked()
    {
        ui.ctx().copy_text(format_summary_text(state));
        state.set_status(
            state.catalog.t("diagnostics.copied_summary").to_string(),
            false,
        );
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
}

fn show_troubleshooting_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(
            palette.text_primary,
            egui::RichText::new(state.catalog.t("diagnostics.card_tools"))
                .size(14.0)
                .strong(),
        );
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            show_troubleshooting_buttons(ui, state);
        });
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

    #[test]
    fn round3_summary_text_redacts_username_path() {
        let dir = std::env::temp_dir().join(format!("vela_diag_r3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = vela_core::paths::resolve_app_paths_with_config(
            std::path::Path::new(r"C:\Users\Alice Smith\AppData\Roaming\Vela"),
            std::path::Path::new(r"C:\Users\Alice Smith\AppData\Local\Vela"),
            false,
        );
        let mut state = UiState::new_with_paths(vela_core::paths::resolve_app_paths_with_config(
            &dir, &dir, true,
        ));
        state.paths = paths;
        let text = format_summary_text(&state);
        assert!(
            !text.contains("Alice Smith"),
            "copy summary leaked username: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
