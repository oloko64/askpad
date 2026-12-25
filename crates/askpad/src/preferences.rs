//! The menu for the look of the app.

use eframe::egui::{Context, Grid, ThemePreference, Ui};
use serde::{Deserialize, Serialize};

/// In percent.
const SIZES: [u32; 7] = [80, 90, 100, 110, 125, 150, 200];

const SHORTCUTS: [(&str, &str); 9] = [
    ("Send", "Enter"),
    ("Save", "S"),
    ("New tab", "N"),
    ("Close tab", "W"),
    ("Next tab", "Tab"),
    ("Open a request", "K"),
    ("Find in the response", "F"),
    ("Larger", "+"),
    ("Smaller", "-"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// `None` follows the system.
    dark: Option<bool>,
    /// In percent.
    size: u32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            dark: None,
            size: 100,
        }
    }
}

impl Preferences {
    /// The current values, which can also change through the keyboard.
    pub fn read(ctx: &Context) -> Self {
        Self {
            dark: match ctx.options(|options| options.theme_preference) {
                ThemePreference::System => None,
                ThemePreference::Dark => Some(true),
                ThemePreference::Light => Some(false),
            },
            size: (ctx.zoom_factor() * 100.0).round() as u32,
        }
    }

    pub fn apply(self, ctx: &Context) {
        ctx.set_theme(match self.dark {
            None => ThemePreference::System,
            Some(true) => ThemePreference::Dark,
            Some(false) => ThemePreference::Light,
        });
        // A damaged file must not make the app unusable.
        ctx.set_zoom_factor(self.size.clamp(50, 300) as f32 / 100.0);
    }
}

pub fn menu(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let old = Preferences::read(&ctx);
    let mut new = old;
    ui.menu_button("Theme", |ui| {
        ui.radio_value(&mut new.dark, None, "Same as the system");
        ui.radio_value(&mut new.dark, Some(true), "Dark");
        ui.radio_value(&mut new.dark, Some(false), "Light");
    });
    ui.menu_button("Size", |ui| {
        for size in SIZES {
            ui.radio_value(&mut new.size, size, format!("{size}%"));
        }
    });
    ui.menu_button("Shortcuts", |ui| {
        Grid::new("shortcuts").num_columns(2).show(ui, |ui| {
            let modifier = if cfg!(target_os = "macos") {
                "Cmd"
            } else {
                "Ctrl"
            };
            for (name, key) in SHORTCUTS {
                // The system uses Cmd+Tab.
                let modifier = if key == "Tab" { "Ctrl" } else { modifier };
                ui.label(name);
                ui.weak(format!("{modifier}+{key}"));
                ui.end_row();
            }
        });
    });
    ui.separator();
    ui.weak(format!("askpad {}", askpad_core::VERSION));
    if new != old {
        new.apply(&ctx);
    }
}
