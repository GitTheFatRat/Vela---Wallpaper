use eframe::egui;
use vela_core::config::{DisplayMode, FitMode, PauseMode, RendererBackend, TaskbarStyle};
use vela_core::i18n::Catalog;

use crate::state::{NavPage, UiState};
use crate::theme::Palette;

pub fn display_mode_label(catalog: &Catalog, mode: DisplayMode) -> &str {
    match mode {
        DisplayMode::PerMonitor => catalog.t("enum.display.per_monitor"),
        DisplayMode::Clone => catalog.t("enum.display.clone"),
        DisplayMode::Span => catalog.t("enum.display.span"),
    }
}

pub fn fit_mode_label(catalog: &Catalog, mode: FitMode) -> &str {
    match mode {
        FitMode::Fill => catalog.t("enum.fit.fill"),
        FitMode::Fit => catalog.t("enum.fit.fit"),
        FitMode::Stretch => catalog.t("enum.fit.stretch"),
        FitMode::Center => catalog.t("enum.fit.center"),
    }
}

pub fn pause_mode_label(catalog: &Catalog, mode: PauseMode) -> &str {
    match mode {
        PauseMode::Auto => catalog.t("enum.pause.auto"),
        PauseMode::Soft => catalog.t("enum.pause.soft"),
        PauseMode::Deep => catalog.t("enum.pause.deep"),
    }
}

pub fn renderer_label(catalog: &Catalog, backend: RendererBackend) -> &str {
    match backend {
        RendererBackend::Auto => catalog.t("enum.renderer.auto"),
        RendererBackend::Dx12 => catalog.t("enum.renderer.dx12"),
        RendererBackend::Vulkan => catalog.t("enum.renderer.vulkan"),
        RendererBackend::Gl => catalog.t("enum.renderer.gl"),
    }
}

pub fn taskbar_style_label(catalog: &Catalog, style: TaskbarStyle) -> &str {
    match style {
        TaskbarStyle::Off => catalog.t("taskbar.style_off"),
        TaskbarStyle::Clear => catalog.t("taskbar.style_clear"),
        TaskbarStyle::Blur => catalog.t("taskbar.style_blur"),
        TaskbarStyle::Acrylic => catalog.t("taskbar.style_acrylic"),
    }
}

pub fn truncate_chip_label(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars || max_chars <= 3 {
        return name.to_string();
    }
    let prefix: String = name.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let palette = Palette::for_mode(state.theme);

    if !state.daemon_connected {
        ui.colored_label(
            palette.text_secondary,
            state.catalog.t("common.daemon_disconnected"),
        );
        ui.add_space(8.0);
    }

    match state.page {
        NavPage::Displays => show_displays(ui, state, palette),
        NavPage::Performance => show_performance(ui, state, palette),
        NavPage::Graphics => show_graphics(ui, state),
        _ => {}
    }

    ui.add_space(16.0);
    if ui.button(state.catalog.t("common.save")).clicked() {
        state.save_settings();
    }
}

fn show_displays(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.heading(state.catalog.t("nav.displays"));
    egui::ComboBox::from_label(state.catalog.t("settings.display.mode"))
        .selected_text(display_mode_label(
            &state.catalog,
            state.settings.display_mode,
        ))
        .show_ui(ui, |ui| {
            for mode in [
                DisplayMode::PerMonitor,
                DisplayMode::Clone,
                DisplayMode::Span,
            ] {
                let enabled = mode == DisplayMode::PerMonitor;
                let label = display_mode_label(&state.catalog, mode);
                ui.add_enabled_ui(enabled, |ui| {
                    ui.selectable_value(&mut state.settings.display_mode, mode, label);
                });
            }
        });
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("settings.display.clone_span_v1_note")).size(11.0),
    );
    egui::ComboBox::from_label(state.catalog.t("settings.display.fit_mode"))
        .selected_text(fit_mode_label(&state.catalog, state.settings.fit_mode))
        .show_ui(ui, |ui| {
            for mode in [
                FitMode::Fill,
                FitMode::Fit,
                FitMode::Stretch,
                FitMode::Center,
            ] {
                let label = fit_mode_label(&state.catalog, mode);
                ui.selectable_value(&mut state.settings.fit_mode, mode, label);
            }
        });
    ui.add_enabled(
        false,
        egui::Slider::new(&mut state.settings.crossfade_ms, 0..=5000)
            .text(state.catalog.t("settings.display.crossfade")),
    );
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("settings.display.crossfade_v1_note")).size(11.0),
    );

    ui.separator();
    ui.label(state.catalog.t("settings.audio.title"));
    ui.add(
        egui::Slider::new(&mut state.settings.master_volume, 0.0..=1.0)
            .custom_formatter(|v, _| format!("{:.0}%", (v * 100.0).round()))
            .text(state.catalog.t("settings.audio.master_volume")),
    );
    ui.checkbox(
        &mut state.settings.muted,
        state.catalog.t("settings.audio.muted"),
    );
    ui.checkbox(
        &mut state.settings.auto_mute_fullscreen,
        state.catalog.t("settings.audio.auto_mute_fullscreen"),
    );
    ui.checkbox(
        &mut state.settings.auto_mute_other_audio,
        state.catalog.t("settings.audio.auto_mute_other"),
    );
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("library.volume_unavailable")).size(11.0),
    );

    ui.separator();
    ui.checkbox(
        &mut state.settings.portable_mode,
        state.catalog.t("settings.storage.portable_mode"),
    );
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(format!(
            "{}: {} = {} | {} = {}",
            state.catalog.t("settings.storage.resolved_paths"),
            state.catalog.t("settings.storage.addons_dir_label"),
            state.paths.addons_dir.display(),
            state.catalog.t("settings.storage.cache_dir_label"),
            state.paths.cache_dir.display(),
        ))
        .size(11.0),
    );
    if state.paths.portable {
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("settings.storage.portable_isolated")).size(11.0),
        );
    }
    ui.checkbox(
        &mut state.settings.auto_setup_addons,
        state.catalog.t("settings.storage.auto_setup_addons"),
    );
    ui.checkbox(
        &mut state.settings.start_with_windows,
        state.catalog.t("settings.general.start_with_windows"),
    );

    show_taskbar_section(ui, state, palette);
}

fn show_taskbar_section(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.separator();
    ui.strong(state.catalog.t("taskbar.title"));
    ui.add_space(4.0);
    egui::ComboBox::from_label(state.catalog.t("taskbar.style"))
        .selected_text(taskbar_style_label(
            &state.catalog,
            state.settings.taskbar_style,
        ))
        .show_ui(ui, |ui| {
            for style in [
                TaskbarStyle::Off,
                TaskbarStyle::Clear,
                TaskbarStyle::Blur,
                TaskbarStyle::Acrylic,
            ] {
                let label = taskbar_style_label(&state.catalog, style);
                ui.selectable_value(&mut state.settings.taskbar_style, style, label);
            }
        });
    if state.settings.taskbar_style != TaskbarStyle::Off {
        ui.add(
            egui::Slider::new(&mut state.settings.taskbar_opacity, 0..=100)
                .suffix("%")
                .text(state.catalog.t("taskbar.opacity")),
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(state.catalog.t("taskbar.tint_color"));
            egui::color_picker::color_edit_button_srgb(ui, &mut state.settings.taskbar_tint);
            let [r, g, b] = state.settings.taskbar_tint;
            ui.monospace(format!("#{r:02X}{g:02X}{b:02X}"));
        });
        ui.checkbox(
            &mut state.settings.taskbar_opaque_when_maximized,
            state.catalog.t("taskbar.opaque_when_maximized"),
        );
        if state.settings.taskbar_style == TaskbarStyle::Acrylic {
            ui.colored_label(
                palette.text_muted,
                egui::RichText::new(state.catalog.t("taskbar.acrylic_hint")).size(11.0),
            );
        }
        if state.windows_transparency_enabled == Some(false) {
            ui.colored_label(
                palette.warning,
                egui::RichText::new(state.catalog.t("taskbar.transparency_disabled_hint"))
                    .size(11.0),
            );
        }
    }
}

fn show_performance(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.heading(state.catalog.t("nav.performance"));
    egui::ComboBox::from_label(state.catalog.t("settings.performance.pause_mode"))
        .selected_text(pause_mode_label(&state.catalog, state.settings.pause_mode))
        .show_ui(ui, |ui| {
            for mode in [PauseMode::Auto, PauseMode::Soft, PauseMode::Deep] {
                let label = pause_mode_label(&state.catalog, mode);
                ui.selectable_value(&mut state.settings.pause_mode, mode, label);
            }
        });
    ui.checkbox(
        &mut state.settings.adaptive_fps,
        state.catalog.t("settings.performance.adaptive_fps"),
    );
    ui.add(
        egui::Slider::new(&mut state.settings.max_fps, 0..=240)
            .text(state.catalog.t("settings.performance.max_fps")),
    );
    ui.add(
        egui::Slider::new(&mut state.settings.occlusion_fps, 1..=120)
            .text(state.catalog.t("settings.performance.occlusion_fps")),
    );
    ui.checkbox(
        &mut state.settings.battery_pause,
        state.catalog.t("settings.performance.battery_pause"),
    );
    ui.checkbox(
        &mut state.settings.battery_saver_pause,
        state.catalog.t("settings.performance.battery_saver_pause"),
    );
    ui.checkbox(
        &mut state.settings.pause_on_lock,
        state.catalog.t("settings.performance.pause_on_lock"),
    );

    ui.separator();
    ui.label(state.catalog.t("settings.performance.blacklist"));
    ui.horizontal(|ui| {
        ui.text_edit_singleline(&mut state.settings.blacklist_draft);
        if ui
            .button(state.catalog.t("settings.performance.add_process"))
            .clicked()
        {
            state.settings.add_blacklist_draft();
        }
    });
    let mut remove_idx: Option<usize> = None;
    ui.horizontal_wrapped(|ui| {
        for (idx, name) in state.settings.process_blacklist.iter().enumerate() {
            let short = truncate_chip_label(name, 28);
            if ui
                .small_button(format!("{short} x"))
                .on_hover_text(name)
                .clicked()
            {
                remove_idx = Some(idx);
            }
        }
    });
    if let Some(idx) = remove_idx {
        state.settings.process_blacklist.remove(idx);
    }
    ui.add_space(6.0);
    show_hotkeys_section(ui, state, palette);
}

fn show_hotkey_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    palette: Palette,
    invalid_msg: &str,
    cross_err: Option<&str>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        ui.add(egui::TextEdit::singleline(value).desired_width(140.0));
        if let Err(err) = vela_core::hotkeys::parse_hotkey(value) {
            ui.colored_label(
                palette.danger,
                egui::RichText::new(format!("{invalid_msg}: {err}")).size(11.0),
            );
        } else if let Some(msg) = cross_err {
            ui.colored_label(
                palette.danger,
                egui::RichText::new(format!("{invalid_msg}: {msg}")).size(11.0),
            );
        }
    });
}

fn show_hotkeys_section(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.separator();
    ui.strong(state.catalog.t("settings.hotkeys.title"));
    ui.checkbox(
        &mut state.settings.hotkeys_enabled,
        state.catalog.t("settings.hotkeys.enable"),
    );
    let invalid_msg = state.catalog.t("settings.hotkeys.invalid");
    let map_err = if state.settings.hotkeys_enabled {
        state
            .settings
            .validate_hotkeys()
            .err()
            .map(|(act, err)| (act, err.to_string()))
    } else {
        None
    };
    let err_for = |action: &str| {
        map_err
            .as_ref()
            .filter(|(act, _)| act == action)
            .map(|(_, msg)| msg.as_str())
    };
    ui.add_enabled_ui(state.settings.hotkeys_enabled, |ui| {
        show_hotkey_row(
            ui,
            state.catalog.t("settings.hotkeys.pause"),
            &mut state.settings.hotkey_pause,
            palette,
            invalid_msg,
            err_for(vela_core::hotkeys::HOTKEY_PAUSE),
        );
        show_hotkey_row(
            ui,
            state.catalog.t("settings.hotkeys.next"),
            &mut state.settings.hotkey_next,
            palette,
            invalid_msg,
            err_for(vela_core::hotkeys::HOTKEY_NEXT),
        );
        show_hotkey_row(
            ui,
            state.catalog.t("settings.hotkeys.mute"),
            &mut state.settings.hotkey_mute,
            palette,
            invalid_msg,
            err_for(vela_core::hotkeys::HOTKEY_MUTE),
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .small_button(state.catalog.t("settings.hotkeys.defaults"))
                .clicked()
            {
                state.settings.hotkey_pause = vela_core::hotkeys::DEFAULT_HOTKEY_PAUSE.to_string();
                state.settings.hotkey_next = vela_core::hotkeys::DEFAULT_HOTKEY_NEXT.to_string();
                state.settings.hotkey_mute = vela_core::hotkeys::DEFAULT_HOTKEY_MUTE.to_string();
            }
            if ui
                .small_button(state.catalog.t("settings.hotkeys.clear"))
                .clicked()
            {
                state.settings.hotkey_pause.clear();
                state.settings.hotkey_next.clear();
                state.settings.hotkey_mute.clear();
            }
        });
    });
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("settings.performance.v1_scope_note")).size(11.0),
    );
}

fn show_graphics(ui: &mut egui::Ui, state: &mut UiState) {
    ui.heading(state.catalog.t("nav.graphics"));
    egui::ComboBox::from_label(state.catalog.t("settings.graphics.renderer"))
        .selected_text(renderer_label(&state.catalog, state.settings.renderer))
        .show_ui(ui, |ui| {
            for r in [
                RendererBackend::Auto,
                RendererBackend::Dx12,
                RendererBackend::Vulkan,
                RendererBackend::Gl,
            ] {
                let label = renderer_label(&state.catalog, r);
                ui.selectable_value(&mut state.settings.renderer, r, label);
            }
        });
    ui.label(state.catalog.t("settings.graphics.gpu_preference"));
    ui.text_edit_singleline(&mut state.settings.gpu_preference);
    if let Some(ref probe) = state.config.graphics.cached_probe {
        ui.separator();
        ui.monospace(format!(
            "{}: {} ({})",
            state.catalog.t("settings.graphics.active_adapter"),
            probe.adapter_name,
            probe.resolved_backend
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa_w3_bug_054_truncates_long_blacklist_chip_labels() {
        let short = truncate_chip_label("game.exe", 28);
        assert_eq!(short, "game.exe");
        let long = "a_very_long_process_name_for_testing_layout_clipping.exe";
        let truncated = truncate_chip_label(long, 28);
        assert_eq!(truncated.chars().count(), 28);
        assert!(truncated.ends_with("..."));
    }
}
