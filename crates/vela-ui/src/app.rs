use std::time::{Duration, Instant};

use eframe::egui;
use vela_core::config::{Language, UiBackgroundMode};

use crate::backdrop::paint_backdrop;
use crate::pages;
use crate::state::{NavPage, UiState};
use crate::theme::{
    apply_theme, apply_theme_with_glass, glass_card_frame, glass_sidebar_fill,
    glass_specular_stroke, glass_status_fill, glass_surface_fill, nav_pill_frame,
    segmented_pill_frame, GlassTokens, ThemeMode, CONTENT_PADDING, INSPECTOR_WIDTH, SIDEBAR_WIDTH,
};

pub struct VelaUiApp {
    state: UiState,
    last_visuals_key: Option<(ThemeMode, bool, u8)>,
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
        let theme = state.theme;
        let glass_opacity = state.effective_ui_config().glass_opacity;
        apply_theme(&cc.egui_ctx, theme);
        Self {
            state,
            last_visuals_key: Some((theme, false, glass_opacity)),
        }
    }

    fn poll_and_schedule_repaints(&mut self, ctx: &egui::Context) {
        if let Some((w, h)) = ctx.input(|i| {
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
        let _ = self.state.sync_backdrop(ctx);

        if self
            .state
            .pending_engine_state_refresh
            .is_some_and(|at| Instant::now() >= at)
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
            ctx.request_repaint_after(Duration::from_millis(150));
        } else if eta_tick_busy {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn sync_visuals(&mut self, ctx: &egui::Context) -> GlassTokens {
        let has_backdrop = self.state.backdrop.texture().is_some();
        let glass = GlassTokens::from_config(
            self.state.theme,
            self.state.effective_ui_config(),
            has_backdrop,
        );
        let key = (self.state.theme, glass.enabled, glass.glass_opacity);
        if self.last_visuals_key != Some(key) {
            apply_theme_with_glass(ctx, self.state.theme, &glass);
            self.last_visuals_key = Some(key);
        }
        glass
    }

    fn render_backdrop(&self, ui: &egui::Ui) {
        paint_backdrop(
            ui.painter(),
            ui.ctx().viewport_rect(),
            self.state.theme,
            self.state.effective_ui_config(),
            self.state.backdrop.texture(),
        );
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, glass: &GlassTokens) -> bool {
        let mut theme_toggled = false;
        let mut frame = egui::Frame::NONE
            .fill(glass_sidebar_fill(glass))
            .inner_margin(12.0);
        if glass.enabled {
            frame = frame.stroke(glass_specular_stroke(glass));
        }
        egui::Panel::left("vela_sidebar")
            .exact_size(SIDEBAR_WIDTH)
            .frame(frame)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.colored_label(
                        glass.palette.text_primary,
                        egui::RichText::new("Vela").size(20.0).strong(),
                    );
                });
                ui.add_space(12.0);
                for page in NavPage::ALL {
                    self.render_nav_pill(ui, page, glass);
                    ui.add_space(2.0);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    theme_toggled = self.render_sidebar_footer(ui, glass);
                });
            });
        theme_toggled
    }

    fn render_nav_pill(&mut self, ui: &mut egui::Ui, page: NavPage, glass: &GlassTokens) {
        let selected = self.state.page == page;
        let label = self.state.catalog.t(page.i18n_key()).to_string();
        let text_color = if selected {
            glass.palette.text_primary
        } else {
            glass.palette.text_secondary
        };
        let frame_resp = nav_pill_frame(glass, selected).show(ui, |ui| {
            ui.set_width((ui.available_width()).max(120.0));
            ui.add(
                egui::Label::new(egui::RichText::new(&label).color(text_color).size(13.0))
                    .truncate()
                    .selectable(false),
            );
        });
        let pill_rect = frame_resp.response.rect;
        if selected {
            let rail = egui::Rect::from_min_size(
                egui::pos2(pill_rect.left() + 2.0, pill_rect.center().y - 8.0),
                egui::vec2(3.0, 16.0),
            );
            ui.painter()
                .rect_filled(rail, egui::CornerRadius::same(2), glass.palette.accent);
        }
        let resp = ui.interact(
            pill_rect,
            egui::Id::unique(("vela_nav_pill", page.i18n_key())),
            egui::Sense::click(),
        );
        if resp.hovered() && !selected {
            ui.painter().rect_filled(
                pill_rect,
                egui::CornerRadius::same(crate::theme::RADIUS_CONTROL),
                crate::theme::nav_pill_hover_fill(glass.mode),
            );
        }
        if resp.clicked() {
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

    fn render_sidebar_footer(&mut self, ui: &mut egui::Ui, glass: &GlassTokens) -> bool {
        let mut theme_toggled = false;
        self.render_engine_status_card(ui, glass);
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            let theme_key = match self.state.theme {
                ThemeMode::Dark => "common.dark",
                ThemeMode::Light => "common.light",
            };
            if render_footer_pill(ui, glass, self.state.catalog.t(theme_key), false, None) {
                self.state.set_theme(self.state.theme.toggle());
                theme_toggled = true;
            }
            let bg_mode = self.state.effective_ui_config().background_mode;
            let bg_key = match bg_mode {
                UiBackgroundMode::Solid => "common.backdrop_solid",
                UiBackgroundMode::SyncWallpaper => "common.backdrop_sync",
                UiBackgroundMode::CustomImage => "common.backdrop_custom",
            };
            let bg_active = bg_mode != UiBackgroundMode::Solid;
            let bg_hint = self.state.catalog.t("common.backdrop_custom_hint");
            if render_footer_pill(
                ui,
                glass,
                self.state.catalog.t(bg_key),
                bg_active,
                Some(bg_hint),
            ) {
                self.state.cycle_ui_background_mode();
                if self.state.effective_ui_config().background_mode != bg_mode {
                    theme_toggled = true;
                }
            }
            let lang = self.state.config.general.language;
            if render_footer_pill(ui, glass, "EN", lang == Language::En, None) {
                self.state.set_language(Language::En);
            }
            if render_footer_pill(ui, glass, "VI", lang == Language::Vi, None) {
                self.state.set_language(Language::Vi);
            }
        });
        ui.add_space(6.0);
        ui.separator();
        theme_toggled
    }

    fn render_engine_status_card(&mut self, ui: &mut egui::Ui, glass: &GlassTokens) {
        let palette = glass.palette;
        let (eng_label, eng_color) = if self.state.daemon_connected {
            (
                self.state.catalog.t("common.engine_running").to_string(),
                palette.success,
            )
        } else {
            (
                self.state.catalog.t("common.engine_offline").to_string(),
                palette.text_muted,
            )
        };
        glass_card_frame(glass).inner_margin(10.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.0, eng_color);
                let eng_resp = ui.add(
                    egui::Label::new(egui::RichText::new(eng_label).color(eng_color).size(11.5))
                        .truncate(),
                );
                if let Some(ref backend) = self.state.engine_active_backend {
                    eng_resp.on_hover_text(format!(
                        "{}: {backend}",
                        self.state.catalog.t("diagnostics.active_backend")
                    ));
                }
            });
            ui.add_space(6.0);
            let btn_w = ui.available_width();
            if self.state.daemon_connected {
                if ui
                    .add_sized(
                        [btn_w, 24.0],
                        egui::Button::new(self.state.catalog.t("common.engine_stop")),
                    )
                    .clicked()
                {
                    self.state.stop_engine();
                }
            } else if ui
                .add_sized(
                    [btn_w, 24.0],
                    egui::Button::new(self.state.catalog.t("common.engine_start")),
                )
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
    }

    fn render_inspector(&mut self, ui: &mut egui::Ui, glass: &GlassTokens) {
        let mut frame = egui::Frame::NONE
            .fill(glass_surface_fill(glass))
            .inner_margin(16.0);
        if glass.enabled {
            frame = frame.stroke(glass_specular_stroke(glass));
        }
        if self.state.page == NavPage::Library && self.state.selected_entry_id.is_some() {
            egui::Panel::right("vela_inspector")
                .exact_size(INSPECTOR_WIDTH)
                .frame(frame)
                .show(ui, |ui| {
                    pages::inspector::show(ui, &mut self.state);
                });
        } else if self.state.page == NavPage::Catalog
            && self.state.remote_catalog_selected_id.is_some()
        {
            egui::Panel::right("vela_catalog_inspector")
                .exact_size(INSPECTOR_WIDTH)
                .frame(frame)
                .show(ui, |ui| {
                    pages::catalog::show_inspector(ui, &mut self.state);
                });
        }
    }

    fn render_status_bar(&self, ui: &mut egui::Ui, glass: &GlassTokens) {
        let Some(ref msg) = self.state.status_message else {
            return;
        };
        let color = if self.state.status_is_error {
            glass.palette.danger
        } else {
            glass.palette.text_secondary
        };
        let mut frame = egui::Frame::NONE
            .fill(glass_status_fill(glass))
            .inner_margin(egui::Margin::symmetric(CONTENT_PADDING as i8, 6));
        if glass.enabled {
            frame = frame.stroke(glass_specular_stroke(glass));
        }
        egui::Panel::bottom("vela_status_bar")
            .frame(frame)
            .show(ui, |ui| {
                let resp = ui.add(
                    egui::Label::new(egui::RichText::new(msg).color(color).size(12.0)).truncate(),
                );
                let _ = resp.on_hover_text(msg);
            });
    }

    fn render_central_panel(&mut self, ui: &mut egui::Ui, glass: &GlassTokens) {
        let fill = if glass.enabled {
            egui::Color32::TRANSPARENT
        } else {
            glass.palette.window_bg
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(fill).inner_margin(CONTENT_PADDING))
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
    }
}

fn render_footer_pill(
    ui: &mut egui::Ui,
    glass: &GlassTokens,
    label: &str,
    selected: bool,
    tooltip: Option<&str>,
) -> bool {
    let fg = if selected {
        glass.palette.accent_text
    } else {
        glass.palette.text_secondary
    };
    let resp = segmented_pill_frame(glass, selected)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(label).color(fg).size(11.0)).selectable(false),
            );
        })
        .response;
    let interactive = ui.interact(
        resp.rect,
        egui::Id::unique(("vela_footer_pill", label)),
        egui::Sense::click(),
    );
    let interactive = if let Some(hint) = tooltip {
        interactive.on_hover_text(hint)
    } else {
        interactive
    };
    interactive.clicked()
}

impl VelaUiApp {
    pub(crate) fn render_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.poll_and_schedule_repaints(&ctx);
        let mut glass = self.sync_visuals(&ctx);

        if self.state.page == NavPage::Catalog {
            self.state.hover_preview.begin_frame();
        }
        self.render_backdrop(ui);
        if self.render_sidebar(ui, &glass) {
            let _ = self.state.sync_backdrop(&ctx);
            self.last_visuals_key = None;
            glass = self.sync_visuals(&ctx);
        }
        self.render_inspector(ui, &glass);
        self.render_status_bar(ui, &glass);
        self.render_central_panel(ui, &glass);

        if self.state.page == NavPage::Catalog {
            if let Some(delay) = self.state.sync_hover_preview(&ctx) {
                ctx.request_repaint_after(delay);
            }
        } else {
            self.state.hover_preview.stop_and_clear();
        }
    }
}

impl eframe::App for VelaUiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vela_core::config::UiBackgroundMode;
    use vela_core::paths::resolve_app_paths_with_config;

    fn collect_shapes_flat(shape: &egui::Shape, out: &mut Vec<egui::Shape>) {
        if let egui::Shape::Vec(children) = shape {
            for ch in children {
                collect_shapes_flat(ch, out);
            }
        } else {
            out.push(shape.clone());
        }
    }

    fn assert_shape_finite(sh: &egui::Shape, label: &str) {
        let ok = match sh {
            egui::Shape::Rect(r) => {
                r.rect.min.x.is_finite()
                    && r.rect.min.y.is_finite()
                    && r.rect.max.x.is_finite()
                    && r.rect.max.y.is_finite()
            }
            egui::Shape::Text(t) => t.pos.x.is_finite() && t.pos.y.is_finite(),
            egui::Shape::Circle(c) => {
                c.center.x.is_finite() && c.center.y.is_finite() && c.radius.is_finite()
            }
            egui::Shape::LineSegment { points, .. } => {
                points.iter().all(|p| p.x.is_finite() && p.y.is_finite())
            }
            egui::Shape::Path(p) => p
                .points
                .iter()
                .all(|pt| pt.x.is_finite() && pt.y.is_finite()),
            _ => true,
        };
        assert!(ok, "{label}: non-finite geometry in shape {sh:?}");
    }

    fn check_frame_z_order(
        shapes: Vec<egui::epaint::ClippedShape>,
        viewport: egui::Rect,
        expect_backdrop_before_text: bool,
        label: &str,
    ) {
        let mut flat = Vec::new();
        for cs in shapes {
            collect_shapes_flat(&cs.shape, &mut flat);
        }
        let mut first_text_idx = None;
        let mut text_count = 0usize;
        let mut first_full_rect_idx = None;
        let mut last_full_rect_after_text = None;

        for (idx, sh) in flat.iter().enumerate() {
            assert_shape_finite(sh, label);
            match sh {
                egui::Shape::Text(_) => {
                    if first_text_idx.is_none() {
                        first_text_idx = Some(idx);
                    }
                    text_count += 1;
                }
                egui::Shape::Rect(r) => {
                    let covers_viewport = r.rect.width() >= viewport.width() * 0.9
                        && r.rect.height() >= viewport.height() * 0.9;
                    if covers_viewport && r.fill.a() >= 128 {
                        if first_full_rect_idx.is_none() {
                            first_full_rect_idx = Some(idx);
                        }
                        if first_text_idx.is_some() {
                            last_full_rect_after_text = Some((idx, r.rect, r.fill));
                        }
                    }
                }
                _ => {}
            }
        }

        assert!(
            text_count > 0,
            "{label}: expected Sidebar & page text shapes, got 0"
        );
        assert!(
            last_full_rect_after_text.is_none(),
            "{label}: full-viewport rect {last_full_rect_after_text:?} painted AFTER text (first_text_idx={first_text_idx:?})"
        );
        if expect_backdrop_before_text {
            let b_idx = first_full_rect_idx.expect("expected backdrop base/scrim rect");
            let t_idx = first_text_idx.expect("expected text shapes");
            assert!(
                b_idx < t_idx,
                "{label}: backdrop rect idx {b_idx} must precede first text idx {t_idx}"
            );
        }
    }

    fn populate_matrix_sample_data(app: &mut VelaUiApp) {
        let entry_id = app.state.library.entries.first().map(|e| e.id.clone());
        if let Some(ref id) = entry_id {
            app.state.selected_entry_id = Some(id.clone());
            app.state.active_entry_id = Some(id.clone());
            app.state.inspector.title = "Matrix Sample".to_string();
        }
        app.state.remote_catalog_loaded_once = true;
        app.state.remote_catalog_selected_id = Some("matrix-sample".to_string());
        app.state.remote_catalog_manifest = Some(vela_core::catalog::CatalogManifest {
            schema_version: 1,
            items: vec![vela_core::catalog::CatalogItem {
                id: "matrix-sample".to_string(),
                title_en: "Sample Wallpaper".to_string(),
                title_vi: "Hinh nen mau".to_string(),
                kind: vela_core::package::PackageKind::Video,
                resolution: "1920x1080".to_string(),
                fps: 60,
                duration_sec: 12.0,
                has_audio: true,
                size_bytes: 1024 * 1024,
                sha256: "a".repeat(64),
                download_url: "https://github.com/example/repo/releases/download/v1/a.mp4"
                    .to_string(),
                preview_url: "https://github.com/example/repo/releases/download/v1/a.jpg"
                    .to_string(),
                preview_video_url: None,
                preview_video_bytes: None,
                tags: vec!["scenic".to_string()],
                license: "CC0".to_string(),
            }],
        });
        app.state
            .playlist_store
            .playlists
            .push(vela_core::playlist::Playlist {
                id: "pl-matrix".to_string(),
                name: "Daily Rotation".to_string(),
                entry_ids: entry_id.into_iter().collect(),
                interval: vela_core::playlist::RotationInterval::Every1h,
                shuffle: false,
                schedules: Vec::new(),
            });
        app.state.selected_playlist_id = Some("pl-matrix".to_string());
        app.state.status_message = Some("Ready".to_string());
    }

    fn run_frames_z_order(
        app: &mut VelaUiApp,
        ctx: &egui::Context,
        viewport: egui::Rect,
        expect_backdrop: bool,
        frames: usize,
        label: &str,
    ) {
        for frame in 1..=frames {
            let input = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.render_ui(ui));
            out.textures_delta.clear();
            let shapes = out.shapes.clone();
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            assert!(!prims.is_empty(), "{label} frame {frame}: empty primitives");
            check_frame_z_order(
                shapes,
                viewport,
                expect_backdrop,
                &format!("{label} frame {frame}"),
            );
        }
    }

    fn configure_backdrop_mode(
        app: &mut VelaUiApp,
        ctx: &egui::Context,
        img_path: &std::path::Path,
        mode: UiBackgroundMode,
        reduce: bool,
    ) -> bool {
        app.state.config.ui.background_mode = mode;
        app.state.config.ui.reduce_transparency = reduce;
        app.state.config.ui.scrim_opacity = 58;
        if mode == UiBackgroundMode::CustomImage {
            app.state.config.ui.custom_background_path =
                Some(img_path.to_string_lossy().into_owned());
        } else if mode == UiBackgroundMode::SyncWallpaper {
            app.state.active_entry_id = app.state.library.entries.first().map(|e| e.id.clone());
        }
        let expect_backdrop = mode != UiBackgroundMode::Solid && !reduce;
        if expect_backdrop {
            let color_img =
                egui::ColorImage::from_rgba_unmultiplied([64, 36], &[100u8; 64 * 36 * 4]);
            let tex = ctx.load_texture("test_backdrop", color_img, egui::TextureOptions::LINEAR);
            app.state
                .backdrop
                .set_test_texture(img_path.to_path_buf(), 0, tex);
        }
        app.last_visuals_key = None;
        expect_backdrop
    }

    fn make_test_app(label: &str) -> (std::path::PathBuf, VelaUiApp) {
        let dir =
            std::env::temp_dir().join(format!("vela_app_zorder_{label}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("sample.png");
        image::RgbaImage::from_pixel(64, 36, image::Rgba([40, 90, 160, 255]))
            .save(&img)
            .unwrap();

        let paths = resolve_app_paths_with_config(&dir, &dir, true);
        let mut state = UiState::new_with_paths(paths);
        let _ = state.library.import_media_file(&img, None);
        let theme = state.theme;
        let opacity = state.config.ui.glass_opacity;
        let app = VelaUiApp {
            state,
            last_visuals_key: Some((theme, false, opacity)),
        };
        (dir, app)
    }

    #[test]
    fn multi_frame_backdrop_never_occludes_panels_across_modes_themes_and_reduce() {
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1040.0, 680.0));
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            for mode in [
                UiBackgroundMode::Solid,
                UiBackgroundMode::SyncWallpaper,
                UiBackgroundMode::CustomImage,
            ] {
                for reduce in [false, true] {
                    let tag = format!("{theme:?}_{mode:?}_{reduce}");
                    let (dir, mut app) = make_test_app(&tag);
                    let ctx = egui::Context::default();
                    let img_path = dir.join("sample.png");
                    app.state.theme = theme;
                    let expect_backdrop =
                        configure_backdrop_mode(&mut app, &ctx, &img_path, mode, reduce);
                    run_frames_z_order(&mut app, &ctx, viewport, expect_backdrop, 3, &tag);
                    app.state.shutdown_background_workers();
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
    }

    #[test]
    fn round5_full_matrix_render_all_pages_themes_sizes_and_backdrops() {
        let sizes = [(840.0, 560.0), (1280.0, 800.0)];
        let modes = [
            UiBackgroundMode::Solid,
            UiBackgroundMode::SyncWallpaper,
            UiBackgroundMode::CustomImage,
        ];
        let mut combos = 0usize;
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            for mode in modes {
                for (w, h) in sizes {
                    let tag = format!("m_{theme:?}_{mode:?}_{w}x{h}");
                    let (dir, mut app) = make_test_app(&tag);
                    populate_matrix_sample_data(&mut app);
                    let ctx = egui::Context::default();
                    let img_path = dir.join("sample.png");
                    app.state.theme = theme;
                    let expect_backdrop =
                        configure_backdrop_mode(&mut app, &ctx, &img_path, mode, false);
                    let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                    for page in NavPage::ALL {
                        app.state.page = page;
                        let label = format!("{tag}_{page:?}");
                        run_frames_z_order(&mut app, &ctx, viewport, expect_backdrop, 2, &label);
                        combos += 1;
                    }
                    app.state.shutdown_background_workers();
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
        assert_eq!(combos, 96);
    }
}
