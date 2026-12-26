#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use askpad::{app::App, window_size::WindowSize};
use askpad_core::local::LocalStore;

fn main() -> eframe::Result {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("askpad {}", askpad_core::VERSION);
        return Ok(());
    }

    let icon = eframe::icon_data::from_png_bytes(askpad::ICON).expect("the icon is a valid PNG");
    let local = LocalStore::for_user();
    let size = local.as_ref().map(WindowSize::read).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: size
            .builder()
            .with_title("askpad")
            .with_app_id("askpad")
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        "askpad",
        options,
        Box::new(|creation| Ok(Box::new(App::new(&creation.egui_ctx, local?)?))),
    )
}
