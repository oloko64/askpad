//! Lists the requests that were sent.

use std::path::PathBuf;

use askpad_core::history::Summary;
use eframe::egui::{
    Align, Context, Id, Label, Layout, Modal, RichText, ScrollArea, Sense, TextEdit, Ui, vec2,
};
use jiff::{Timestamp, Zoned, tz::TimeZone};
use uuid::Uuid;

use crate::{response_panel, theme};

/// Which requests a history is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Requests outside of a collection.
    Unsaved,
    Collection(PathBuf),
    Request {
        root: PathBuf,
        path: PathBuf,
    },
}

pub struct HistoryWindow {
    pub scope: Scope,
    pub title: String,
    pub collection: Option<Uuid>,
    pub entries: Vec<Summary>,
    pub filter: String,
    pub is_kept: bool,
}

pub enum Action {
    Open(Uuid),
    Clear,
    Close,
}

pub fn show(ctx: &Context, window: &mut HistoryWindow) -> Option<Action> {
    let mut action = None;
    let screen = ctx.content_rect().size();
    let response = Modal::new(Id::unique("history")).show(ctx, |ui| {
        ui.set_width((screen.x - 80.0).min(760.0));
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(
                    TextEdit::singleline(&mut window.filter)
                        .hint_text("Filter")
                        .desired_width(220.0),
                )
                .accessible_name("Filter history");
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(Label::new(RichText::new(&window.title).strong()).truncate());
                });
            });
        });
        ui.add_space(6.0);
        let filter = window.filter.trim().to_lowercase();
        let entries: Vec<_> = window
            .entries
            .iter()
            .filter(|entry| matches(entry, &filter))
            .collect();
        if entries.is_empty() {
            ui.weak(match (&window.scope, window.entries.is_empty()) {
                (_, false) => "Nothing matches the filter",
                (Scope::Request { .. }, true) => {
                    "Nothing yet. Only what you send with this request from now on appears here"
                }
                (_, true) => "Requests that you send appear here",
            });
        }
        let now = Zoned::now();
        ScrollArea::vertical()
            .max_height((screen.y - 220.0).max(100.0))
            .auto_shrink([false, true])
            .show_rows(ui, 24.0, entries.len(), |ui, rows| {
                for entry in &entries[rows] {
                    if row(ui, entry, &now) {
                        action = Some(Action::Open(entry.id));
                    }
                }
            });
        ui.add_space(8.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Close").clicked() {
                action = Some(Action::Close);
            }
            // It would clear the history of the whole collection.
            let can_clear = !matches!(window.scope, Scope::Request { .. });
            if can_clear && !window.entries.is_empty() && ui.button("Clear history").clicked() {
                action = Some(Action::Clear);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.checkbox(&mut window.is_kept, "Keep a history")
                    .on_hover_text("For all requests. It stays on this computer.");
            });
        });
    });
    if response.should_close() {
        action = Some(Action::Close);
    }
    action
}

fn matches(entry: &Summary, filter: &str) -> bool {
    let status = entry.status.map(|status| status.to_string());
    let status = status.unwrap_or_else(|| "failed".into());
    let text = format!("{} {} {} {status}", entry.method, entry.url, entry.name).to_lowercase();
    filter.split_whitespace().all(|word| text.contains(word))
}

fn row(ui: &mut Ui, entry: &Summary, now: &Zoned) -> bool {
    let dark = ui.visuals().dark_mode;
    let size = vec2(ui.available_width(), 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let label = format!("{} {}", entry.method, entry.url);
    response.widget_info(|| {
        eframe::egui::WidgetInfo::labeled(eframe::egui::Role::Button, true, &label)
    });
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let content = eframe::egui::UiBuilder::new()
        .max_rect(rect.shrink2(vec2(6.0, 0.0)))
        .layout(Layout::left_to_right(Align::Center));
    ui.scope_builder(content, |ui| {
        let cell = |ui: &mut Ui, width: f32, text: RichText| {
            ui.allocate_ui_with_layout(
                vec2(width, 24.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(width);
                    ui.add(Label::new(text).selectable(false).truncate());
                },
            );
        };
        cell(ui, 92.0, RichText::new(when(entry.time, now)).weak());
        let status = match entry.status {
            Some(status) => {
                RichText::new(status.to_string()).color(theme::status_color(status, dark))
            }
            None => RichText::new("failed").color(theme::error(dark)),
        };
        cell(ui, 42.0, status);
        let method = RichText::new(&entry.method).color(theme::method_color(&entry.method, dark));
        cell(ui, 58.0, method);
        let url_width = ui.available_width() - 80.0;
        cell(ui, url_width, RichText::new(&entry.url));
        if entry.status.is_some() {
            let duration = std::time::Duration::from_millis(entry.milliseconds);
            cell(
                ui,
                64.0,
                RichText::new(response_panel::duration(duration)).weak(),
            );
        }
    });
    response.on_hover_text(&entry.name).clicked()
}

/// The same as `when`, as the end of a sentence.
pub fn sent(milliseconds: i64, now: &Zoned) -> String {
    let word = if is_today(milliseconds, now) {
        "at"
    } else {
        "on"
    };
    format!("sent {word} {}", when(milliseconds, now))
}

fn is_today(milliseconds: i64, now: &Zoned) -> bool {
    Timestamp::from_millisecond(milliseconds)
        .is_ok_and(|time| time.to_zoned(TimeZone::system()).date() == now.date())
}

/// The time for entries of today, and the day for older ones.
pub fn when(milliseconds: i64, now: &Zoned) -> String {
    let Ok(time) = Timestamp::from_millisecond(milliseconds) else {
        return String::new();
    };
    let time = time.to_zoned(TimeZone::system());
    let format = if is_today(milliseconds, now) {
        "%H:%M:%S"
    } else if time.year() == now.year() {
        "%b %d %H:%M"
    } else {
        "%Y-%m-%d"
    };
    time.strftime(format).to_string()
}
