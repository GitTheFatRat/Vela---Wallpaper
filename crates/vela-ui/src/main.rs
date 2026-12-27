#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backdrop;
mod boost_runner;
mod catalog_preview;
mod ipc_client;
mod pages;
mod state;
mod theme;
mod thumbnails;
mod upscale_runner;

use eframe::egui::ViewportBuilder;
use tracing_subscriber::EnvFilter;

use crate::app::VelaUiApp;
use crate::theme::{DEFAULT_WINDOW_SIZE, MIN_WINDOW_SIZE};

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

#[cfg(any(feature = "single-file-portable", test))]
fn is_engine_cli_mode(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let s = arg.as_str();
        matches!(
            s,
            "--daemon"
                | "--probe"
                | "--wgpu"
                | "--probe-desktop"
                | "--probe-mf"
                | "--poc-shader"
                | "--help"
                | "-h"
        ) || (s.starts_with('-') && s != "--portable")
    })
}

fn main() -> eframe::Result {
    #[cfg(feature = "single-file-portable")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if is_engine_cli_mode(&args) {
            let exit_code = vela_engine::run_engine_entry(&args, true, true);
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            return Ok(());
        }
    }

    init_tracing();
    vela_core::report_core_ready("vela-ui");
    if let Ok(exe) = std::env::current_exe() {
        vela_core::addons::cleanup_update_leftovers(&exe);
    }

    match state::try_acquire_ui_instance_lock(
        &state::default_app_paths().base_dir.join("vela-ui.lock"),
    ) {
        Ok(Some(lock)) => state::store_ui_instance_lock(lock),
        Ok(None) => {
            tracing::info!("vela-ui instance already running; exiting duplicate launch");
            return Ok(());
        }
        Err(err) => {
            tracing::warn!(%err, "failed to acquire vela-ui instance lock; continuing");
        }
    }

    let mut options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Vela")
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE),
        ..Default::default()
    };
    let ui_renderer = vela_core::config::load_config(&state::default_app_paths().config_file)
        .map(|cfg| cfg.graphics.renderer)
        .unwrap_or_default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut create_new) =
        options.wgpu_options.wgpu_setup
    {
        create_new.instance_descriptor.backends = match ui_renderer {
            vela_core::config::RendererBackend::Auto => {
                eframe::wgpu::Backends::PRIMARY | eframe::wgpu::Backends::GL
            }
            vela_core::config::RendererBackend::Dx12 => eframe::wgpu::Backends::DX12,
            vela_core::config::RendererBackend::Vulkan => eframe::wgpu::Backends::VULKAN,
            vela_core::config::RendererBackend::Gl => eframe::wgpu::Backends::GL,
        };
    }

    eframe::run_native(
        "Vela",
        options,
        Box::new(|cc| Ok(Box::new(VelaUiApp::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::is_engine_cli_mode;

    #[test]
    fn engine_cli_mode_matches_only_explicit_engine_flags() {
        let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert!(!is_engine_cli_mode(&to_args(&[])));
        assert!(!is_engine_cli_mode(&to_args(&["--portable"])));
        assert!(is_engine_cli_mode(&to_args(&["--daemon"])));
        assert!(is_engine_cli_mode(&to_args(&["--daemon", "--portable"])));
        assert!(is_engine_cli_mode(&to_args(&["--probe"])));
        assert!(is_engine_cli_mode(&to_args(&["--wgpu"])));
        assert!(is_engine_cli_mode(&to_args(&["--probe-desktop"])));
        assert!(is_engine_cli_mode(&to_args(&["--probe-mf", "a.mp4"])));
        assert!(is_engine_cli_mode(&to_args(&["--poc-shader"])));
        assert!(is_engine_cli_mode(&to_args(&["--help"])));
        assert!(is_engine_cli_mode(&to_args(&["-h"])));
    }

    #[test]
    fn sl_r20_single_file_cli_routing_precedes_ui_instance_lock() {
        let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        for cli in [
            &["--daemon"][..],
            &["--daemon", "--portable"][..],
            &["--probe"][..],
            &["--probe", "--wgpu"][..],
            &["--probe-desktop"][..],
            &["--probe-mf", "clip.mp4"][..],
            &["--poc-shader", "--seconds=2"][..],
            &["--help"][..],
            &["-h"][..],
            &["--bench-secs=2"][..],
            &["--seconds=5"][..],
            &["--reattach-after=2"][..],
            &["--speed=1.5"][..],
            &["--cap-fps=60"][..],
            &["--pause-secs=1"][..],
            &["--bogus"][..],
        ] {
            assert!(
                is_engine_cli_mode(&to_args(cli)),
                "expected CLI routing before UI lock for {cli:?}"
            );
        }
        assert!(!is_engine_cli_mode(&to_args(&[])));
        assert!(!is_engine_cli_mode(&to_args(&["--portable"])));

        let src = include_str!("main.rs");
        let cli_pos = src
            .find("if is_engine_cli_mode(&args)")
            .expect("CLI branch must exist");
        let lock_pos = src
            .find("try_acquire_ui_instance_lock")
            .expect("UI instance lock must exist");
        assert!(
            cli_pos < lock_pos,
            "single-file CLI branch must execute before UiInstanceLock::try_acquire"
        );
    }
}
