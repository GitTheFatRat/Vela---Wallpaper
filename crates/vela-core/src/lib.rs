//! Shared core types and logic for Vela.

pub mod addons;
pub mod boost;
pub mod catalog;
pub mod config;
pub mod diagnostics;
pub mod error;
pub mod hotkeys;
pub mod i18n;
pub mod ipc;
pub mod library;
pub mod package;
pub mod paths;
pub mod playlist;
pub mod probe;
pub mod progress;
pub mod session;
pub mod upscale;

pub const APP_NAME: &str = "Vela";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Logs basic crate metadata so binaries can verify `vela-core` linkage and tracing.
pub fn report_core_ready(component: &str) {
    tracing::info!(app = APP_NAME, version = VERSION, component, "core ready");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_app_identity() {
        assert_eq!(APP_NAME, "Vela");
        assert!(!VERSION.is_empty());
    }
}
