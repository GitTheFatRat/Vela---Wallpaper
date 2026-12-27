use eframe::egui;
use vela_core::config::Language;

use crate::pages;
use crate::state::{NavPage, UiState};
use crate::theme::{
    apply_theme, Palette, ThemeMode, CONTENT_PADDING, INSPECTOR_WIDTH, SIDEBAR_WIDTH,
};

pub struct VelaUiApp {
    state: UiState,
}

impl Drop for VelaUiApp {
    fn drop(&mut self) {
        self.state.shutdown_background_workers();
    }
}

impl VelaUiApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut state = UiState::new();
        if let Some(ref rs) = cc.wgpu_render_state {
            let info = rs.adapter.get_info();
            state.detected_is_igpu = info.device_type == eframe::wgpu::DeviceType::IntegratedGpu;
            state.ui_adapter_name = info.name;
            state.ui_renderer_backend = match info.backend {
                eframe::wgpu::Backend::Dx12 => "dx12",
                eframe::wgpu::Backend::Vulkan => "vulkan",
                eframe::wgpu::Backend::Gl => "gl",
                eframe::wgpu::Backend::Metal => "metal",
                eframe::wgpu::Backend::BrowserWebGpu => "webgpu",
                eframe::wgpu::Backend::Noop => "noop",
            }
            .to_string();
        }
        apply_theme(&cc.egui_ctx, state.theme);
        Self { state }
    }
}

impl eframe::App for VelaUiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some((w, h)) = ui.ctx().input(|i| {
            i.viewport().monitor_size.and_then(|s| {
                let scale = i.pixels_per_point().max(0.5);
                let pw = (s.x * scale).round() as u32;
                let ph = (s.y * scale).round() as u32;
                (pw >= 320 && ph >= 200).then_some((pw, ph))
            })
        }) {
            self.state.detected_display_size = (w, h);
        }
        self.state.poll_addon_progress();
        self.state.poll_boost_progress();
        self.state.poll_boost_meta();
        self.state.poll_optimize_progress();
        self.state.poll_upscale_progress();
        self.state.poll_update_check();
        self.state.poll_update_download();
        self.state.poll_remote_catalog();
        self.state.poll_thumbnails();
        if self
            .state
            .pending_engine_state_refresh
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.state.pending_engine_state_refresh = None;
            self.state.refresh_engine_state(true);
        } else {
            self.state.refresh_engine_state(false);
        }
        let boost_running = matches!(
            self.state.boost_job.state,
            vela_core::boost::BoostJobState::Running { .. }
        );
        let fast_poll_busy = self.state.addon_running
            || self.state.boost_meta_rx.is_some()
            || self.state.optimize_running
            || self.state.update_check_running
            || self.state.update_download_running
            || self.state.remote_catalog_fetching
            || self.state.is_remote_catalog_install_busy()
            || self.state.is_remote_catalog_preview_busy()
            || self.state.pending_engine_state_refresh.is_some()
            || self.state.thumb_running;
        let eta_tick_busy =
            boost_running || self.state.boost_rx.is_some() || self.state.is_upscale_worker_busy();
        if fast_poll_busy {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        } else if eta_tick_busy {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }

        let palette = Palette::for_mode(self.state.theme);
        if self.state.page == NavPage::Catalog {
            self.state.hover_preview.begin_frame();
        }

        egui::Panel::left("vela_sidebar")
            .exact_size(SIDEBAR_WIDTH)
            .frame(
                egui::Frame::NONE
                    .fill(palette.sidebar_bg)
                    .inner_margin(12.0),
            )
            .show(ui, |ui| {
                ui.heading("Vela");
                ui.add_space(12.0);
                for page in NavPage::ALL {
                    let selected = self.state.page == page;
                    let label = self.state.catalog.t(page.i18n_key());
                    if ui.selectable_label(selected, label).clicked() {
                        self.state.page = page;
                        if page == NavPage::Addons {
                            self.state.refresh_addon_statuses();
                            self.state.refresh_cache_sizes();
                        } else if page == NavPage::Displays {
                            self.state.refresh_windows_transparency();
                        } else if page == NavPage::Catalog {
                            self.state.open_catalog_page();
                        }
                    }
                }
                ui.add_space(16.0);
                let theme_label = match self.state.theme {
                    ThemeMode::Dark => self.state.catalog.t("common.dark"),
                    ThemeMode::Light => self.state.catalog.t("common.light"),
                };
                if ui
                    .button(format!(
                        "{}: {theme_label}",
                        self.state.catalog.t("common.theme")
                    ))
                    .clicked()
                {
                    self.state.set_theme(self.state.theme.toggle());
                    apply_theme(ui.ctx(), self.state.theme);
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let lang = self.state.config.general.language;
                    if ui.selectable_label(lang == Language::En, "EN").clicked() {
                        self.state.set_language(Language::En);
                    }
                    if ui.selectable_label(lang == Language::Vi, "VI").clicked() {
                        self.state.set_language(Language::Vi);
                    }
                });

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(8.0);
                let (eng_label, eng_color) = if self.state.daemon_connected {
                    (
                        self.state.catalog.t("common.engine_running"),
                        palette.success,
                    )
                } else {
                    (
                        self.state.catalog.t("common.engine_offline"),
                        palette.text_muted,
                    )
                };
                let eng_resp = ui.colored_label(eng_color, eng_label);
                if let Some(ref backend) = self.state.engine_active_backend {
                    eng_resp.on_hover_text(format!(
                        "{}: {backend}",
                        self.state.catalog.t("diagnostics.active_backend")
                    ));
                }
                if self.state.daemon_connected {
                    if ui
                        .small_button(self.state.catalog.t("common.engine_stop"))
                        .clicked()
                    {
                        self.state.stop_engine();
                    }
                } else if ui
                    .small_button(self.state.catalog.t("common.engine_start"))
                    .clicked()
                {
                    self.state.start_engine();
                }
                if let Some(ref err) = self.state.engine_error {
                    ui.add_space(4.0);
                    let resp = ui.add(
                        egui::Label::new(egui::RichText::new(err).color(palette.danger).size(11.0))
                            .wrap(),
                    );
                    let _ = resp.on_hover_text(err);
                }
            });

        if self.state.page == NavPage::Library && self.state.selected_entry_id.is_some() {
            egui::Panel::right("vela_inspector")
                .exact_size(INSPECTOR_WIDTH)
                .frame(egui::Frame::NONE.fill(palette.surface).inner_margin(16.0))
                .show(ui, |ui| {
                    pages::inspector::show(ui, &mut self.state);
                });
        } else if self.state.page == NavPage::Catalog
            && self.state.remote_catalog_selected_id.is_some()
        {
            egui::Panel::right("vela_catalog_inspector")
                .exact_size(INSPECTOR_WIDTH)
                .frame(egui::Frame::NONE.fill(palette.surface).inner_margin(16.0))
                .show(ui, |ui| {
                    pages::catalog::show_inspector(ui, &mut self.state);
                });
        }

        if let Some(ref msg) = self.state.status_message {
            let color = if self.state.status_is_error {
                palette.danger
            } else {
                palette.text_secondary
            };
            egui::Panel::bottom("vela_status_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(palette.sidebar_bg)
                        .inner_margin(egui::Margin::symmetric(CONTENT_PADDING as i8, 6)),
                )
                .show(ui, |ui| {
                    let resp = ui.add(
                        egui::Label::new(egui::RichText::new(msg).color(color).size(12.0))
                            .truncate(),
                    );
                    let _ = resp.on_hover_text(msg);
                });
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.window_bg)
                    .inner_margin(CONTENT_PADDING),
            )
            .show(ui, |ui| match self.state.page {
                NavPage::Library => pages::library::show(ui, &mut self.state),
                NavPage::Catalog => pages::catalog::show(ui, &mut self.state),
                NavPage::Playlists => pages::playlists::show(ui, &mut self.state),
                NavPage::Displays | NavPage::Performance | NavPage::Graphics => {
                    pages::settings::show(ui, &mut self.state);
                }
                NavPage::Addons => pages::addons::show(ui, &mut self.state),
                NavPage::Diagnostics => pages::diagnostics::show(ui, &mut self.state),
            });
        if self.state.page == NavPage::Catalog {
            if let Some(delay) = self.state.sync_hover_preview(ui.ctx()) {
                ui.ctx().request_repaint_after(delay);
            }
        } else {
            self.state.hover_preview.stop_and_clear();
        }
    }
}
