//! The row of open requests.

use eframe::egui::{
    self, Atom, Atoms, Button, Color32, Painter, Rect, RichText, ScrollArea, Stroke, Ui,
};
use jiff::Zoned;

use crate::{history_window, tab::Tab, theme};

pub enum Action {
    Select(u64),
    Close(u64),
    /// Closes all tabs except this one.
    CloseOthers(u64),
    SaveAll,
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
                        if let Some(chosen) = one(ui, tab, tab.id == active, tabs.len() == 1) {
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

fn one(ui: &mut Ui, tab: &Tab, is_active: bool, is_only: bool) -> Option<Action> {
    let mut action = None;
    let dark = ui.visuals().dark_mode;
    let method = tab.request.method_label();
    let mut name: String = tab.request.name.chars().take(28).collect();
    if name.len() < tab.request.name.len() {
        name.push('…');
    }
    let mut atoms = Atoms::new((
        RichText::new(method)
            .small()
            .monospace()
            .color(theme::method_color(method, dark)),
        RichText::new(name),
    ));
    if tab.history.is_some() {
        atoms.push_left(Atom::paint(egui::Vec2::splat(12.0), |ui, args| {
            clock(ui.painter(), args.rect, args.fallback_text_color);
        }));
    }
    let note = if tab.history.is_some() {
        ", from the history"
    } else {
        ""
    };
    let response = ui
        .add(Button::selectable(is_active, atoms))
        .on_hover_text(match (&tab.source, &tab.history) {
            (Some(source), _) => source.path.display().to_string(),
            (None, Some(copy)) => {
                let sent = history_window::sent(copy.time, &Zoned::now());
                format!("From the history, {sent}")
            }
            (None, None) => "Not saved yet".into(),
        })
        .accessible_name(format!("Tab {}{note}", tab.request.name));
    if is_active && ui.input(|input| input.pointer.any_released()) {
        response.scroll_to_me(None);
    }
    if response.clicked() {
        action = Some(Action::Select(tab.id));
    }
    if response.middle_clicked() {
        action = Some(Action::Close(tab.id));
    }
    response.context_menu(|ui| {
        if ui.button("Close").clicked() {
            action = Some(Action::Close(tab.id));
        }
        if ui
            .add_enabled(!is_only, Button::new("Close others"))
            .clicked()
        {
            action = Some(Action::CloseOthers(tab.id));
        }
        ui.separator();
        if ui
            .button("Save all")
            .on_hover_text("All open requests that were saved before")
            .clicked()
        {
            action = Some(Action::SaveAll);
        }
    });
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

/// The bundled fonts have no symbol for it.
fn clock(painter: &Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.2, color);
    let center = rect.center();
    painter.circle_stroke(center, 5.0, stroke);
    painter.line_segment([center, center - egui::vec2(0.0, 3.2)], stroke);
    painter.line_segment([center, center + egui::vec2(2.4, 0.0)], stroke);
}
