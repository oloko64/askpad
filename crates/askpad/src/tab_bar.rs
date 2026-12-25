//! The row of open requests.

use eframe::egui::{self, Button, RichText, ScrollArea, Ui};

use crate::{tab::Tab, theme};

pub enum Action {
    Select(u64),
    Close(u64),
    New,
}

pub fn ui(ui: &mut Ui, tabs: &[Tab], active: u64) -> Option<Action> {
    let mut action = None;
    ScrollArea::horizontal()
        .id_salt("tabs")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for tab in tabs {
                    ui.push_id(tab.id, |ui| {
                        if let Some(chosen) = one(ui, tab, tab.id == active) {
                            action = Some(chosen);
                        }
                    });
                }
                if ui
                    .add(Button::new("+").frame(false))
                    .on_hover_text("New request")
                    .accessible_name("New tab")
                    .clicked()
                {
                    action = Some(Action::New);
                }
            });
        });
    action
}

fn one(ui: &mut Ui, tab: &Tab, is_active: bool) -> Option<Action> {
    let mut action = None;
    let dark = ui.visuals().dark_mode;
    let method = tab.request.method_label();
    let mut name: String = tab.request.name.chars().take(28).collect();
    if name.len() < tab.request.name.len() {
        name.push('…');
    }
    let atoms = (
        RichText::new(method)
            .small()
            .monospace()
            .color(theme::method_color(method, dark)),
        RichText::new(name),
    );
    let response = ui
        .add(Button::selectable(is_active, atoms))
        .on_hover_text(match &tab.source {
            Some(source) => source.path.display().to_string(),
            None => "Not saved yet".into(),
        })
        .accessible_name(format!("Tab {}", tab.request.name));
    if is_active && ui.input(|input| input.pointer.any_released()) {
        response.scroll_to_me(None);
    }
    if response.clicked() {
        action = Some(Action::Select(tab.id));
    }
    if response.middle_clicked() {
        action = Some(Action::Close(tab.id));
    }
    let is_changed = tab.is_changed();
    let close = ui
        .add(
            Button::new(
                RichText::new(if is_changed { "●" } else { "✕" })
                    .weak()
                    .small(),
            )
            .frame(false)
            .min_size(egui::vec2(16.0, 16.0)),
        )
        .on_hover_text(if is_changed {
            "Has unsaved changes. Click to close."
        } else {
            "Close"
        })
        .accessible_name(format!("Close {}", tab.request.name));
    if close.clicked() {
        action = Some(Action::Close(tab.id));
    }
    action
}
