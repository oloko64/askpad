//! Lists deleted collections, requests, folders and environments, and restores them.

use askpad_core::trash::{Content, Item};
use eframe::egui::{
    Align, Button, Context, Id, Label, Layout, Modal, RichText, ScrollArea, Sides, Ui,
};
use jiff::{Timestamp, tz::TimeZone};

pub struct DeletedWindow {
    pub items: Vec<Item>,
    /// "Delete all" was clicked once.
    is_sure: bool,
}

pub enum Outcome {
    Restore(Item),
    Clear,
    Close,
}

impl DeletedWindow {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            is_sure: false,
        }
    }

    pub fn show(&mut self, ctx: &Context) -> Option<Outcome> {
        let mut outcome = None;
        let screen = ctx.content_rect().size();
        let response = Modal::new(Id::unique("deleted")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Deleted items");
            ui.weak("They are encrypted on this computer. The values of their secrets are gone.");
            ui.add_space(8.0);
            if self.items.is_empty() {
                ui.weak("Nothing was deleted");
            }
            ScrollArea::vertical()
                .max_height((screen.y - 220.0).max(100.0))
                .show(ui, |ui| {
                    for item in &self.items {
                        if row(ui, item) {
                            outcome = Some(Outcome::Restore(item.clone()));
                        }
                    }
                });
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    outcome = Some(Outcome::Close);
                }
                if self.items.is_empty() {
                    return;
                }
                if !self.is_sure {
                    self.is_sure = ui.button("Delete all…").clicked();
                } else if ui
                    .add(Button::new(
                        RichText::new("Delete all permanently").strong(),
                    ))
                    .clicked()
                {
                    outcome = Some(Outcome::Clear);
                }
            });
        });
        outcome.or(response.should_close().then_some(Outcome::Close))
    }
}

/// Returns whether the item is restored.
fn row(ui: &mut Ui, item: &Item) -> bool {
    let time = item
        .time
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map(|time| time.to_zoned(TimeZone::system()));
    let time = time.map_or_else(String::new, |time| {
        time.strftime("%Y-%m-%d %H:%M").to_string()
    });
    let mut restore = false;
    Sides::new().shrink_left().show(
        ui,
        |ui| ui.add(Label::new(item.name()).truncate()),
        |ui| {
            let button = ui.button("Restore");
            restore = button
                .accessible_name(format!("Restore {}", item.name()))
                .clicked();
            ui.weak(time);
            if matches!(item.content, Content::Collection(_)) {
                ui.weak("Collection");
            }
        },
    );
    restore
}
