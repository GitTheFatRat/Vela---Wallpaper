#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod boost_runner;
mod ipc_client;
mod pages;
mod state;
mod theme;
mod thumbnails;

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
        matches!(
            arg.as_str(),
            "--daemon"
                | "--probe"
                | "--probe-desktop"
                | "--probe-mf"
                | "--poc-shader"
                | "--help"
                | "-h"
        )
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

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Vela")
            .with_inner_size(DEFAULT_WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE),
        ..Default::default()
    };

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
        assert!(is_engine_cli_mode(&to_args(&["--probe-desktop"])));
        assert!(is_engine_cli_mode(&to_args(&["--probe-mf", "a.mp4"])));
        assert!(is_engine_cli_mode(&to_args(&["--poc-shader"])));
        assert!(is_engine_cli_mode(&to_args(&["--help"])));
        assert!(is_engine_cli_mode(&to_args(&["-h"])));
    }
}
