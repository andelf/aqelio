//! `aqelio-panel` — the aqelio settings window.
//!
//! Thin eframe/egui client of the aqeliod NDJSON control socket
//! (`aqelio_core::paths::control_socket()`). The Settings schema in
//! `aqelio-core::config` (served via `settings_get`) is the single source of
//! truth for the widgets; every change goes back through `settings_set`.
//! The window is a single native top-level; winit handles Wayland with an
//! X11 fallback, so there are no Wayland-specific dependencies here.

mod app;
mod client;
mod theme;
mod util;

fn main() -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Aqelio Settings")
            .with_inner_size([1020.0, 740.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Aqelio Settings",
        native_options,
        Box::new(|cc| Ok(Box::new(app::PanelApp::new(&cc.egui_ctx)))),
    )
}
