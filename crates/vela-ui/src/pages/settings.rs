use eframe::egui::{self, CornerRadius};
use vela_core::config::{
    DisplayMode, DrawerEdge, FitMode, PauseMode, RendererBackend, TaskbarStyle, UiBackgroundMode,
};
use vela_core::i18n::Catalog;

use crate::state::{NavPage, UiState};
use crate::theme::{
    apply_primary_button_visuals, centered_settings_column, glass_card_frame, segmented_pill_frame,
    GlassTokens, Palette, RADIUS_CONTROL, SETTINGS_MAX_WIDTH,
};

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

fn card_heading(ui: &mut egui::Ui, text: &str, palette: Palette) {
    ui.colored_label(
        palette.text_primary,
        egui::RichText::new(text).size(14.0).strong(),
    );
    ui.add_space(6.0);
}

pub fn show(ui: &mut egui::Ui, state: &mut UiState) {
    let glass = GlassTokens::from_config(
        state.theme,
        state.effective_ui_config(),
        state.backdrop.texture().is_some(),
    );
    let palette = glass.palette;
    egui::ScrollArea::vertical()
        .id_salt("vela_settings_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            centered_settings_column(ui, SETTINGS_MAX_WIDTH, |ui| {
                let heading_key = match state.page {
                    NavPage::Displays => "nav.displays",
                    NavPage::Performance => "nav.performance",
                    _ => "nav.graphics",
                };
                ui.colored_label(
                    palette.text_primary,
                    egui::RichText::new(state.catalog.t(heading_key))
                        .size(20.0)
                        .strong(),
                );
                if !state.daemon_connected {
                    ui.add_space(4.0);
                    ui.colored_label(
                        palette.text_secondary,
                        state.catalog.t("common.daemon_disconnected"),
                    );
                }
                ui.add_space(10.0);
                match state.page {
                    NavPage::Displays => show_displays(ui, state, &glass),
                    NavPage::Performance => show_performance(ui, state, &glass),
                    NavPage::Graphics => show_graphics(ui, state, &glass),
                    _ => {}
                }
                ui.add_space(12.0);
                let save_clicked = ui
                    .scope(|ui| {
                        apply_primary_button_visuals(ui.visuals_mut(), palette);
                        ui.add_sized(
                            [132.0, 30.0],
                            egui::Button::new(
                                egui::RichText::new(state.catalog.t("common.save"))
                                    .color(palette.accent_text)
                                    .strong(),
                            )
                            .corner_radius(CornerRadius::same(RADIUS_CONTROL)),
                        )
                        .clicked()
                    })
                    .inner;
                if save_clicked {
                    state.save_settings();
                }
                ui.add_space(20.0);
            });
        });
}

fn show_displays(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    show_display_layout_card(ui, state, glass);
    ui.add_space(12.0);
    show_taskbar_section(ui, state, glass);
    ui.add_space(12.0);
    show_desktop_drawer_section(ui, state, glass);
}

fn show_audio_inline(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.separator();
    ui.add_space(4.0);
    ui.colored_label(
        palette.text_secondary,
        egui::RichText::new(state.catalog.t("settings.audio.title")).strong(),
    );
    ui.add(
        egui::Slider::new(&mut state.settings.master_volume, 0.0..=1.0)
            .custom_formatter(|v, _| format!("{:.0}%", (v * 100.0).round()))
            .text(state.catalog.t("settings.audio.master_volume")),
    );
    ui.horizontal_wrapped(|ui| {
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
    });
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("library.volume_unavailable")).size(11.0),
    );
}

fn show_display_layout_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(ui, state.catalog.t("settings.display.card_layout"), palette);
        ui.horizontal_wrapped(|ui| {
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
        });
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("settings.display.clone_span_v1_note")).size(11.0),
        );
        ui.add_enabled(
            false,
            egui::Slider::new(&mut state.settings.crossfade_ms, 0..=5000)
                .text(state.catalog.t("settings.display.crossfade")),
        );
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("settings.display.crossfade_v1_note")).size(11.0),
        );
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(state.catalog.t("catalog.repo_label"));
            ui.add(
                egui::TextEdit::singleline(&mut state.remote_catalog_repo_draft)
                    .desired_width(220.0),
            );
            if ui.button(state.catalog.t("catalog.repo_save")).clicked() {
                let _ = state.save_catalog_repo();
            }
        });
        ui.add_space(6.0);
        show_audio_inline(ui, state, palette);
    });
}

fn show_taskbar_section(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(ui, state.catalog.t("taskbar.title"), palette);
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
        show_taskbar_layout_controls(ui, state, palette);
    });
}

fn show_taskbar_layout_controls(ui: &mut egui::Ui, state: &mut UiState, palette: Palette) {
    ui.add_space(6.0);
    ui.checkbox(
        &mut state.settings.taskbar_center_icons,
        state.catalog.t("taskbar.center_icons"),
    );
    ui.add_space(4.0);
    ui.colored_label(
        palette.text_secondary,
        egui::RichText::new(state.catalog.t("taskbar.elements_title")).size(12.0),
    );
    let cols = if ui.available_width() >= 400.0 { 2 } else { 1 };
    egui::Grid::new("taskbar_hide_elements_grid")
        .num_columns(cols)
        .spacing([24.0, 4.0])
        .show(ui, |ui| {
            let mut items: Vec<(&mut bool, &str)> = vec![
                (
                    &mut state.settings.taskbar_hide_start_button,
                    state.catalog.t("taskbar.hide_start_button"),
                ),
                (
                    &mut state.settings.taskbar_hide_search,
                    state.catalog.t("taskbar.hide_search"),
                ),
                (
                    &mut state.settings.taskbar_hide_task_view,
                    state.catalog.t("taskbar.hide_task_view"),
                ),
                (
                    &mut state.settings.taskbar_hide_tray_icons,
                    state.catalog.t("taskbar.hide_tray_icons"),
                ),
                (
                    &mut state.settings.taskbar_hide_clock,
                    state.catalog.t("taskbar.hide_clock"),
                ),
                (
                    &mut state.settings.taskbar_hide_action_center,
                    state.catalog.t("taskbar.hide_action_center"),
                ),
                (
                    &mut state.settings.taskbar_hide_show_desktop,
                    state.catalog.t("taskbar.hide_show_desktop"),
                ),
            ];
            for (idx, (flag, label)) in items.iter_mut().enumerate() {
                ui.checkbox(flag, *label);
                if (idx + 1) % cols == 0 {
                    ui.end_row();
                }
            }
        });
    ui.colored_label(
        palette.text_muted,
        egui::RichText::new(state.catalog.t("taskbar.restore_hint")).size(11.0),
    );
}

fn show_desktop_drawer_section(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(ui, state.catalog.t("drawer.title"), palette);
        ui.checkbox(
            &mut state.settings.drawer_enabled,
            state.catalog.t("drawer.enabled"),
        );
        if !state.settings.drawer_enabled {
            ui.colored_label(
                palette.text_muted,
                egui::RichText::new(state.catalog.t("drawer.description")).size(11.0),
            );
            return;
        }
        ui.checkbox(
            &mut state.settings.drawer_hide_native_icons,
            state.catalog.t("drawer.hide_native_icons"),
        );
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("drawer.hide_icons_hint")).size(11.0),
        );
        ui.add_space(4.0);
        egui::ComboBox::from_label(state.catalog.t("drawer.edge"))
            .selected_text(state.catalog.t(state.settings.drawer_edge.i18n_key()))
            .show_ui(ui, |ui| {
                for edge in DrawerEdge::ALL {
                    let lbl = state.catalog.t(edge.i18n_key());
                    ui.selectable_value(&mut state.settings.drawer_edge, edge, lbl);
                }
            });
        ui.checkbox(
            &mut state.settings.drawer_show_edge_handle,
            state.catalog.t("drawer.show_edge_handle"),
        );
        ui.checkbox(
            &mut state.settings.drawer_include_recycle_bin,
            state.catalog.t("drawer.include_recycle_bin"),
        );
        let drawer_err = state
            .settings
            .validate_hotkeys()
            .err()
            .filter(|(act, _)| act == vela_core::hotkeys::HOTKEY_DRAWER)
            .map(|(_, err)| err.to_string());
        let drawer_hotkey_label = state.catalog.t("drawer.hotkey");
        let invalid_msg = state.catalog.t("settings.hotkeys.invalid");
        if state.settings.drawer_hotkey.trim().is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(drawer_hotkey_label);
                ui.add(
                    egui::TextEdit::singleline(&mut state.settings.drawer_hotkey)
                        .desired_width(140.0),
                );
            });
        } else {
            show_hotkey_row(
                ui,
                drawer_hotkey_label,
                &mut state.settings.drawer_hotkey,
                palette,
                invalid_msg,
                drawer_err.as_deref(),
            );
        }
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("drawer.hotkey_hint")).size(11.0),
        );
    });
}

/// Formats the live effective max FPS status line for Performance and Diagnostics views.
pub fn format_effective_max_fps_line(
    catalog: &Catalog,
    unlimited_fps: bool,
    match_video_fps: bool,
    configured_max_fps: u32,
    source_video_fps: Option<f64>,
    engine_effective_max_fps: Option<u32>,
) -> String {
    if unlimited_fps && engine_effective_max_fps.is_none() {
        return catalog
            .t("settings.performance.effective_unlimited")
            .to_string();
    }
    let effective = match engine_effective_max_fps {
        Some(v) => v,
        None => match vela_core::config::resolve_configured_fps_cap(
            unlimited_fps,
            configured_max_fps,
            match_video_fps,
            source_video_fps,
        ) {
            Some(v) => v,
            None => {
                return catalog
                    .t("settings.performance.effective_unlimited")
                    .to_string();
            }
        },
    };
    if effective == 0 {
        return catalog
            .t("settings.performance.effective_unlimited")
            .to_string();
    }
    if match_video_fps && !unlimited_fps {
        if let Some(src) = source_video_fps.filter(|v| v.is_finite() && (1.0..=240.0).contains(v)) {
            let matched =
                vela_core::config::compute_effective_max_fps(configured_max_fps, true, Some(src));
            if effective == matched {
                let src_label = if (src - src.round()).abs() < 0.005 {
                    format!("{}", src.round() as u32)
                } else {
                    format!("{src:.2}")
                };
                return catalog.t_args(
                    "settings.performance.effective_video_fmt",
                    &[
                        ("effective", &effective.to_string()),
                        ("source", &src_label),
                    ],
                );
            }
        }
    }
    catalog.t_args(
        "settings.performance.effective_manual_fmt",
        &[("effective", &effective.to_string())],
    )
}

fn show_performance(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    show_autopause_card(ui, state, glass);
    ui.add_space(12.0);
    show_pacing_card(ui, state, glass);
    ui.add_space(12.0);
    show_startup_and_mode_card(ui, state, glass);
}

fn show_autopause_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(
            ui,
            state.catalog.t("settings.performance.card_autopause"),
            palette,
        );
        egui::ComboBox::from_label(state.catalog.t("settings.performance.pause_mode"))
            .selected_text(pause_mode_label(&state.catalog, state.settings.pause_mode))
            .show_ui(ui, |ui| {
                for mode in [PauseMode::Auto, PauseMode::Soft, PauseMode::Deep] {
                    let label = pause_mode_label(&state.catalog, mode);
                    ui.selectable_value(&mut state.settings.pause_mode, mode, label);
                }
            });
        ui.horizontal_wrapped(|ui| {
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
        });
        ui.add_space(4.0);
        show_blacklist_section(ui, state);
    });
}

fn show_pacing_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(
            ui,
            state.catalog.t("settings.performance.card_pacing"),
            palette,
        );
        ui.checkbox(
            &mut state.settings.adaptive_fps,
            state.catalog.t("settings.performance.adaptive_fps"),
        );
        ui.checkbox(
            &mut state.settings.unlimited_fps,
            state.catalog.t("settings.performance.unlimited_fps"),
        );
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("settings.performance.unlimited_fps_note"))
                .size(11.0),
        );
        ui.add_enabled_ui(!state.settings.unlimited_fps, |ui| {
            ui.checkbox(
                &mut state.settings.match_video_fps,
                state.catalog.t("settings.performance.match_video_fps"),
            );
            ui.colored_label(
                palette.text_muted,
                egui::RichText::new(state.catalog.t("settings.performance.match_video_fps_note"))
                    .size(11.0),
            );
            ui.add(
                egui::Slider::new(&mut state.settings.max_fps, 30..=300)
                    .text(state.catalog.t("settings.performance.max_fps")),
            );
        });
        let effective_line = format_effective_max_fps_line(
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
            ui.label(format!(
                "{}:",
                state.catalog.t("settings.performance.effective_max_fps")
            ));
            ui.monospace(effective_line);
        });
        ui.add(
            egui::Slider::new(&mut state.settings.occlusion_fps, 1..=120)
                .text(state.catalog.t("settings.performance.occlusion_fps")),
        );
    });
}

fn show_startup_and_mode_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(
            ui,
            state.catalog.t("settings.storage.card_startup"),
            palette,
        );
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut state.settings.portable_mode,
                state.catalog.t("settings.storage.portable_mode"),
            );
            if state.paths.portable {
                ui.colored_label(
                    palette.success,
                    egui::RichText::new(state.catalog.t("settings.storage.portable_mode"))
                        .font(egui::FontId::monospace(10.5)),
                );
            }
        });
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
            .font(egui::FontId::monospace(10.5)),
        );
        if state.paths.portable {
            ui.colored_label(
                palette.text_muted,
                egui::RichText::new(state.catalog.t("settings.storage.portable_isolated"))
                    .size(11.0),
            );
        }
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut state.settings.auto_setup_addons,
                state.catalog.t("settings.storage.auto_setup_addons"),
            );
            ui.checkbox(
                &mut state.settings.start_with_windows,
                state.catalog.t("settings.general.start_with_windows"),
            );
        });
        ui.add_space(6.0);
        show_hotkeys_section(ui, state, palette);
    });
}

fn show_blacklist_section(ui: &mut egui::Ui, state: &mut UiState) {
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
    ui.colored_label(
        palette.text_primary,
        egui::RichText::new(state.catalog.t("settings.hotkeys.title")).strong(),
    );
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsRuntimeSummary {
    pub adapter_name: String,
    pub ui_renderer: String,
    pub engine_renderer: String,
    pub video_backend: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct GraphicsRuntimeInput<'a> {
    pub ui_adapter: &'a str,
    pub ui_renderer: &'a str,
    pub engine_online: bool,
    pub engine_adapter: Option<&'a str>,
    pub engine_renderer: Option<&'a str>,
    pub engine_video_backend: Option<&'a str>,
    pub cached_adapter: Option<&'a str>,
    pub offline_label: &'a str,
}

/// Formats separated live adapter, UI renderer, Engine renderer, and video backend fields.
pub fn format_graphics_runtime_summary(input: GraphicsRuntimeInput<'_>) -> GraphicsRuntimeSummary {
    fn pick_nonempty(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|v| !v.is_empty())
    }
    let adapter_name = pick_nonempty(input.engine_adapter)
        .or_else(|| pick_nonempty(Some(input.ui_adapter)))
        .or_else(|| pick_nonempty(input.cached_adapter))
        .unwrap_or("unknown")
        .to_string();
    let ui_renderer = pick_nonempty(Some(input.ui_renderer))
        .unwrap_or("unknown")
        .to_string();
    let engine_renderer = if !input.engine_online {
        input.offline_label.to_string()
    } else {
        pick_nonempty(input.engine_renderer)
            .unwrap_or("idle")
            .to_string()
    };
    let video_backend = input
        .engine_online
        .then(|| pick_nonempty(input.engine_video_backend).map(str::to_string))
        .flatten();
    GraphicsRuntimeSummary {
        adapter_name,
        ui_renderer,
        engine_renderer,
        video_backend,
    }
}

fn show_graphics(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let summary = format_graphics_runtime_summary(GraphicsRuntimeInput {
        ui_adapter: &state.ui_adapter_name,
        ui_renderer: &state.ui_renderer_backend,
        engine_online: state.daemon_connected,
        engine_adapter: state.engine_adapter_name.as_deref(),
        engine_renderer: state.engine_renderer_backend.as_deref(),
        engine_video_backend: state.engine_active_backend.as_deref(),
        cached_adapter: state
            .config
            .graphics
            .cached_probe
            .as_ref()
            .map(|p| p.adapter_name.as_str()),
        offline_label: state.catalog.t("diagnostics.offline"),
    });
    show_rendering_engine_card(ui, state, &summary, glass);
    ui.add_space(12.0);
    show_video_decoding_card(ui, state, &summary, glass);
    ui.add_space(12.0);
    show_appearance_card(ui, state, glass);
}

fn show_rendering_engine_card(
    ui: &mut egui::Ui,
    state: &mut UiState,
    summary: &GraphicsRuntimeSummary,
    glass: &GlassTokens,
) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(
            ui,
            state.catalog.t("settings.graphics.card_engine"),
            palette,
        );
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
        if state.settings.renderer != state.config.graphics.renderer {
            ui.colored_label(
                palette.warning,
                egui::RichText::new(state.catalog.t("settings.graphics.unsaved_renderer_hint"))
                    .size(11.0),
            );
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(state.catalog.t("settings.graphics.gpu_preference"));
            ui.add(
                egui::TextEdit::singleline(&mut state.settings.gpu_preference).desired_width(180.0),
            );
        });
        ui.add_space(6.0);
        ui.monospace(format!(
            "{}: {}",
            state.catalog.t("settings.graphics.active_adapter"),
            summary.adapter_name
        ));
        ui.monospace(format!(
            "{}: {}",
            state.catalog.t("settings.graphics.ui_renderer"),
            summary.ui_renderer
        ));
        ui.monospace(format!(
            "{}: {}",
            state.catalog.t("settings.graphics.engine_renderer"),
            summary.engine_renderer
        ));
    });
}

fn show_video_decoding_card(
    ui: &mut egui::Ui,
    state: &mut UiState,
    summary: &GraphicsRuntimeSummary,
    glass: &GlassTokens,
) {
    let palette = glass.palette;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(
            ui,
            state.catalog.t("settings.graphics.card_decoding"),
            palette,
        );
        if let Some(ref video) = summary.video_backend {
            ui.monospace(format!(
                "{}: {video}",
                state.catalog.t("settings.graphics.video_backend")
            ));
        }
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("settings.graphics.engine_dx11_note")).size(11.0),
        );
        ui.colored_label(
            palette.text_muted,
            egui::RichText::new(state.catalog.t("settings.graphics.restart_ui_note")).size(11.0),
        );
    });
}

fn show_appearance_mode_pills(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) -> bool {
    let mut changed = false;
    let palette = glass.palette;
    ui.horizontal_wrapped(|ui| {
        ui.label(state.catalog.t("settings.ui.background_mode"));
        for (mode, key) in [
            (UiBackgroundMode::Solid, "common.backdrop_solid"),
            (UiBackgroundMode::SyncWallpaper, "common.backdrop_sync"),
            (UiBackgroundMode::CustomImage, "common.backdrop_custom"),
        ] {
            let selected = state.settings.ui_background_mode == mode;
            let fg = if selected {
                palette.accent_text
            } else {
                palette.text_secondary
            };
            let label = state.catalog.t(key).to_string();
            let resp = segmented_pill_frame(glass, selected)
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&label).color(fg).size(11.5))
                            .selectable(false),
                    );
                })
                .response;
            if ui
                .interact(
                    resp.rect,
                    egui::Id::unique(("vela_ui_bg_mode", key)),
                    egui::Sense::click(),
                )
                .clicked()
            {
                state.settings.ui_background_mode = mode;
                changed = true;
            }
        }
    });
    changed
}

fn show_appearance_custom_image_row(ui: &mut egui::Ui, state: &mut UiState) -> bool {
    let mut changed = false;
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(state.catalog.t("settings.ui.choose_image"))
            .clicked()
        {
            if let Some(picked) = rfd::FileDialog::new()
                .add_filter("Image", &["png", "jpg", "jpeg", "webp"])
                .pick_file()
            {
                state.settings.ui_custom_background_path = picked.to_string_lossy().into_owned();
                changed = true;
            }
        }
        if !state.settings.ui_custom_background_path.trim().is_empty()
            && ui
                .button(state.catalog.t("settings.ui.clear_image"))
                .clicked()
        {
            state.settings.ui_custom_background_path.clear();
            state.settings.ui_background_mode = UiBackgroundMode::Solid;
            changed = true;
        }
        let shown = if state.settings.ui_custom_background_path.trim().is_empty() {
            state.catalog.t("settings.ui.no_image").to_string()
        } else {
            truncate_chip_label(&state.settings.ui_custom_background_path, 48)
        };
        ui.monospace(shown)
            .on_hover_text(&state.settings.ui_custom_background_path);
    });
    changed
}

fn show_appearance_card(ui: &mut egui::Ui, state: &mut UiState, glass: &GlassTokens) {
    let palette = glass.palette;
    let mut changed = false;
    glass_card_frame(glass).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_heading(
            ui,
            state.catalog.t("settings.graphics.card_appearance"),
            palette,
        );
        changed |= show_appearance_mode_pills(ui, state, glass);

        if state.settings.ui_background_mode == UiBackgroundMode::CustomImage {
            changed |= show_appearance_custom_image_row(ui, state);
        }

        ui.add_space(6.0);
        changed |= ui
            .add(
                egui::Slider::new(&mut state.settings.ui_blur_strength, 0..=24)
                    .text(state.catalog.t("settings.ui.blur_strength")),
            )
            .changed();
        changed |= ui
            .add(
                egui::Slider::new(&mut state.settings.ui_scrim_opacity, 20..=95)
                    .suffix("%")
                    .text(state.catalog.t("settings.ui.scrim_opacity")),
            )
            .changed();
        changed |= ui
            .add(
                egui::Slider::new(&mut state.settings.ui_glass_opacity, 40..=100)
                    .suffix("%")
                    .text(state.catalog.t("settings.ui.glass_opacity")),
            )
            .changed();
        changed |= ui
            .checkbox(
                &mut state.settings.ui_reduce_transparency,
                state.catalog.t("settings.ui.reduce_transparency"),
            )
            .changed();
        if state.ui_preview.is_some() {
            ui.add_space(6.0);
            if ui.small_button(state.catalog.t("addons.cancel")).clicked() {
                state.discard_ui_appearance_preview();
                changed = false;
            }
        }
    });
    if changed {
        state.apply_ui_appearance_preview();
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

    #[test]
    fn graphics_runtime_summary_separates_ui_engine_and_video_backend() {
        let live_vulkan = format_graphics_runtime_summary(GraphicsRuntimeInput {
            ui_adapter: "NVIDIA GeForce RTX 3060",
            ui_renderer: "vulkan",
            engine_online: true,
            engine_adapter: Some("NVIDIA GeForce RTX 3060"),
            engine_renderer: Some("vulkan"),
            engine_video_backend: Some("ffmpeg-pipe (d3d11va)"),
            cached_adapter: Some("Stale Adapter"),
            offline_label: "Offline",
        });
        assert_eq!(live_vulkan.adapter_name, "NVIDIA GeForce RTX 3060");
        assert_eq!(live_vulkan.ui_renderer, "vulkan");
        assert_eq!(live_vulkan.engine_renderer, "vulkan");
        assert_eq!(
            live_vulkan.video_backend.as_deref(),
            Some("ffmpeg-pipe (d3d11va)")
        );

        let native_d3d11 = format_graphics_runtime_summary(GraphicsRuntimeInput {
            ui_adapter: "NVIDIA GeForce RTX 3060",
            ui_renderer: "dx12",
            engine_online: true,
            engine_adapter: Some("NVIDIA GeForce RTX 3060"),
            engine_renderer: Some("d3d11"),
            engine_video_backend: Some("mf-d3d11-zerocopy"),
            cached_adapter: None,
            offline_label: "Offline",
        });
        assert_eq!(native_d3d11.ui_renderer, "dx12");
        assert_eq!(native_d3d11.engine_renderer, "d3d11");
        assert_eq!(
            native_d3d11.video_backend.as_deref(),
            Some("mf-d3d11-zerocopy")
        );

        let offline = format_graphics_runtime_summary(GraphicsRuntimeInput {
            ui_adapter: "",
            ui_renderer: "",
            engine_online: false,
            engine_adapter: None,
            engine_renderer: Some("vulkan"),
            engine_video_backend: Some("ffmpeg-pipe (sw)"),
            cached_adapter: Some("NVIDIA GeForce RTX 3060"),
            offline_label: "Offline",
        });
        assert_eq!(offline.adapter_name, "NVIDIA GeForce RTX 3060");
        assert_eq!(offline.ui_renderer, "unknown");
        assert_eq!(offline.engine_renderer, "Offline");
        assert!(offline.video_backend.is_none());
    }

    #[test]
    fn formats_effective_max_fps_line_for_video_manual_and_unlimited() {
        let en = Catalog::load_default(vela_core::config::Language::En).unwrap();
        let vi = Catalog::load_default(vela_core::config::Language::Vi).unwrap();
        assert_eq!(
            format_effective_max_fps_line(&en, false, true, 60, Some(100.0), Some(120)),
            "120 (video 100 fps + 20)"
        );
        assert_eq!(
            format_effective_max_fps_line(&en, false, true, 60, Some(29.97), None),
            "50 (video 29.97 fps + 20)"
        );
        assert_eq!(
            format_effective_max_fps_line(&en, false, false, 60, Some(100.0), Some(60)),
            "60 (manual)"
        );
        for line in [
            format_effective_max_fps_line(&en, true, true, 60, Some(100.0), None),
            format_effective_max_fps_line(&en, false, true, 0, None, None),
            format_effective_max_fps_line(&en, false, true, 0, None, Some(0)),
        ] {
            assert_eq!(line, "Unlimited (source / V-Sync)");
            assert!(!line.contains("0 FPS"));
        }
        assert_eq!(
            format_effective_max_fps_line(&vi, true, true, 60, Some(100.0), None),
            "Không giới hạn (theo nguồn / V-Sync)"
        );
        assert_eq!(
            format_effective_max_fps_line(&en, false, true, 60, Some(100.0), Some(30)),
            "30 (manual)"
        );
        assert_eq!(
            format_effective_max_fps_line(&en, false, false, 60, Some(100.0), Some(30)),
            "30 (manual)"
        );
    }

    #[test]
    fn settings_appearance_preview_clamps_and_clears_custom_image() {
        let dir = std::env::temp_dir().join(format!("vela_ui_appearance_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = vela_core::paths::resolve_app_paths_with_config(&dir, &dir, true);
        let mut state = UiState::new_with_paths(paths);

        state.settings.ui_background_mode = UiBackgroundMode::CustomImage;
        state.settings.ui_custom_background_path = "  C:/wall/hero.webp  ".to_string();
        state.settings.ui_blur_strength = 99;
        state.settings.ui_scrim_opacity = 5;
        state.settings.ui_glass_opacity = 200;
        state.apply_ui_appearance_preview();

        // Preview lives separately from persisted config until Save.
        let preview = state.effective_ui_config();
        assert_eq!(preview.background_mode, UiBackgroundMode::CustomImage);
        assert_eq!(
            preview.custom_background_path.as_deref(),
            Some("C:/wall/hero.webp")
        );
        assert_eq!(preview.blur_strength, 24);
        assert_eq!(preview.scrim_opacity, 20);
        assert_eq!(preview.glass_opacity, 100);
        assert_eq!(state.config.ui.background_mode, UiBackgroundMode::Solid);
        assert_eq!(state.config.ui.custom_background_path, None);

        state.settings.ui_custom_background_path.clear();
        state.settings.ui_background_mode = UiBackgroundMode::Solid;
        state.apply_ui_appearance_preview();
        assert_eq!(
            state.effective_ui_config().background_mode,
            UiBackgroundMode::Solid
        );
        assert_eq!(state.effective_ui_config().custom_background_path, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round3_drawer_hotkey_conflicts_and_settings_form_preserves_new_structs() {
        let mut cfg = vela_core::config::Config::default();
        cfg.taskbar.center_icons = true;
        cfg.taskbar.hide_clock = true;
        cfg.taskbar.hide_search = true;
        cfg.desktop_drawer.enabled = true;
        cfg.desktop_drawer.hide_native_icons = true;
        cfg.desktop_drawer.edge = DrawerEdge::Left;
        cfg.desktop_drawer.show_edge_handle = false;
        cfg.desktop_drawer.include_recycle_bin = false;
        cfg.desktop_drawer.hotkey = Some("Ctrl+Alt+D".to_string());
        cfg.ui.background_mode = UiBackgroundMode::CustomImage;
        cfg.ui.custom_background_path = Some("C:/wall/hero.png".to_string());
        cfg.ui.glass_opacity = 65;
        cfg.ui.blur_strength = 18;
        cfg.ui.scrim_opacity = 50;
        cfg.ui.reduce_transparency = true;

        let mut form = crate::state::SettingsForm::from_config(&cfg);
        form.hotkeys_enabled = true;
        form.hotkey_pause = "Ctrl+Alt+D".to_string();
        assert!(matches!(form.validate_hotkeys(), Err((_, _))));

        form.hotkey_pause = "Ctrl+Alt+P".to_string();
        assert!(form.validate_hotkeys().is_ok());

        let mut out = vela_core::config::Config::default();
        form.apply_to_config(&mut out);
        assert_eq!(out.taskbar, cfg.taskbar);
        assert_eq!(out.desktop_drawer, cfg.desktop_drawer);
        assert_eq!(out.ui, cfg.ui);
    }
}
