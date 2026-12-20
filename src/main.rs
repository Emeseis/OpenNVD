mod app;
mod config;
mod nvr;
mod player;
mod ui;

use eframe::egui;
use tracing::warn;
use tracing_subscriber::EnvFilter;

use crate::app::OpenNvdApp;
use crate::config::AppConfig;

fn main() -> eframe::Result {
    player::ensure_c_numeric_locale();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("opennvd=info")),
        )
        .init();

    let config = match AppConfig::load_or_default() {
        Ok(cfg) => cfg,
        Err(err) => {
            warn!(%err, "Failed to load configuration; falling back to defaults");
            AppConfig::default()
        }
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("OpenNVD")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([800.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        "OpenNVD",
        options,
        Box::new(move |cc| Ok(Box::new(OpenNvdApp::new(cc, config)))),
    )
}
