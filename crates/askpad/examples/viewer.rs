//! Opens a file in the response viewer: `cargo run --example viewer -- file.json`

use std::sync::Arc;

use askpad::viewer::Viewer;
use askpad_core::document::Document;
use eframe::egui;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: viewer <file>")?;
    let text = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
    let mut viewer = Viewer::new(Arc::new(Document::pretty(text)));
    eframe::run_ui_native("viewer", eframe::NativeOptions::default(), move |ui, _| {
        egui::CentralPanel::default().show(ui, |ui| {
            viewer.ui(ui);
        });
    })?;
    Ok(())
}
