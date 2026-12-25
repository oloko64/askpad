#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use askpad::app::App;
use askpad_core::local::LocalStore;
use eframe::egui;

fn main() -> eframe::Result {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("askpad {}", askpad_core::VERSION);
        return Ok(());
    }

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))
        .expect("the icon is a valid PNG");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("askpad")
            .with_app_id("askpad")
            .with_icon(icon)
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([720.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "askpad",
        options,
        Box::new(|creation| {
            Ok(Box::new(App::new(
                &creation.egui_ctx,
                LocalStore::for_user()?,
            )?))
        }),
    )
}
