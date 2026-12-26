//! The menu for the look of the app and for its other settings.

use eframe::egui::{Context, Grid, ThemePreference, Ui};
use serde::{Deserialize, Serialize};

use crate::{fields, sidebar::button_unless};

/// In percent.
const SIZES: [u32; 7] = [80, 90, 100, 110, 125, 150, 200];

/// The key of most shortcuts.
pub const MODIFIER: &str = if cfg!(target_os = "macos") {
    "Cmd"
} else {
    "Ctrl"
};

const SHORTCUTS: [(&str, &str); 11] = [
    ("Send", "Enter"),
    ("Save", "S"),
    ("Save all", "Shift+S"),
    ("New tab", "N"),
    ("Close tab", "W"),
    ("Close other tabs", "Shift+W"),
    ("Next tab", "Tab"),
    ("Open a request", "K"),
    ("Find in the body or the response", "F"),
    ("Larger", "+"),
    ("Smaller", "-"),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Look {
    System,
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Saved")]
pub struct Preferences {
    theme: Look,
    /// In percent.
    size: u32,
    /// Whether the built-in variables are in the list of names.
    built_ins: bool,
}

#[derive(Deserialize)]
struct Saved {
    theme: Option<Look>,
    /// Written until version 0.4. There, `null` was the default and meant the system.
    dark: Option<bool>,
    size: Option<u32>,
    built_ins: Option<bool>,
}

impl From<Saved> for Preferences {
    fn from(saved: Saved) -> Self {
        let old = match saved.dark {
            Some(false) => Look::Light,
            Some(true) | None => Look::Dark,
        };
        Self {
            theme: saved.theme.unwrap_or(old),
            size: saved.size.unwrap_or(100),
            built_ins: saved.built_ins.unwrap_or(true),
        }
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: Look::default(),
            size: 100,
            built_ins: true,
        }
    }
}

impl Preferences {
    /// The current values, which can also change through the keyboard.
    pub fn read(ctx: &Context) -> Self {
        Self {
            theme: match ctx.options(|options| options.theme_preference) {
                ThemePreference::System => Look::System,
                ThemePreference::Dark => Look::Dark,
                ThemePreference::Light => Look::Light,
            },
            size: (ctx.zoom_factor() * 100.0).round() as u32,
            built_ins: fields::suggests_built_ins(ctx),
        }
    }

    pub fn apply(self, ctx: &Context) {
        ctx.set_theme(match self.theme {
            Look::System => ThemePreference::System,
            Look::Dark => ThemePreference::Dark,
            Look::Light => ThemePreference::Light,
        });
        // A damaged file must not make the app unusable.
        ctx.set_zoom_factor(self.size.clamp(50, 300) as f32 / 100.0);
        fields::suggest_built_ins(ctx, self.built_ins);
    }
}

/// Windows that the menu opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Folder,
    Password,
    Proxy,
    Deleted,
    History,
    About,
}

pub fn menu(ui: &mut Ui, is_locked: bool) -> Option<Item> {
    let ctx = ui.ctx().clone();
    let old = Preferences::read(&ctx);
    let mut new = old;
    ui.menu_button("Theme", |ui| {
        ui.radio_value(&mut new.theme, Look::System, "Same as the system");
        ui.radio_value(&mut new.theme, Look::Dark, "Dark");
        ui.radio_value(&mut new.theme, Look::Light, "Light");
    });
    ui.menu_button("Size", |ui| {
        for size in SIZES {
            ui.radio_value(&mut new.size, size, format!("{size}%"));
        }
    });
    ui.checkbox(&mut new.built_ins, "Suggest built-in variables")
        .on_hover_text("Lists names such as $uuid after {{ was typed. They work either way.");
    let mut item = None;
    for (label, target) in [
        ("Collections folder…", Item::Folder),
        ("Protection of secrets…", Item::Password),
        ("Proxy…", Item::Proxy),
        ("Deleted items…", Item::Deleted),
    ] {
        if ui.button(label).clicked() {
            item = Some(target);
        }
    }
    if button_unless(ui, is_locked, "History of unsaved requests…")
        .on_hover_text("Requests that you sent outside of a collection")
        .clicked()
    {
        item = Some(Item::History);
    }
    ui.menu_button("Shortcuts", |ui| {
        Grid::new("shortcuts").num_columns(2).show(ui, |ui| {
            for (name, key) in SHORTCUTS {
                // The system uses Cmd+Tab.
                let modifier = if key == "Tab" { "Ctrl" } else { MODIFIER };
                ui.label(name);
                ui.weak(format!("{modifier}+{key}"));
                ui.end_row();
            }
        });
    });
    ui.separator();
    if ui.button("About…").clicked() {
        item = Some(Item::About);
    }
    if new != old {
        new.apply(&ctx);
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(json: &str) -> Look {
        serde_json::from_str::<Preferences>(json).unwrap().theme
    }

    #[test]
    fn old_sessions_become_dark_once() {
        assert_eq!(Preferences::default().theme, Look::Dark);
        assert_eq!(theme(r#"{ "dark": null, "size": 100 }"#), Look::Dark);
        assert_eq!(theme(r#"{ "dark": true }"#), Look::Dark);
        assert_eq!(theme(r#"{ "dark": false }"#), Look::Light);

        let chosen = Preferences {
            theme: Look::System,
            size: 125,
            built_ins: false,
        };
        assert!(serde_json::from_str::<Preferences>("{}").unwrap().built_ins);
        let saved = serde_json::to_string(&chosen).unwrap();
        assert_eq!(serde_json::from_str::<Preferences>(&saved).unwrap(), chosen);
    }
}
