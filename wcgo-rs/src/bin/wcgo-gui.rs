//! wcgo-gui — graphical photo manager for the Creative Video Blaster WebCam Go.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    env_logger::Builder::new().filter_level(log::LevelFilter::Warn).init();
    wcgo::gui::run()
}
