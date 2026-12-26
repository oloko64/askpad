//! The list of messages of a connection, with a filter and one message in full.

use std::{
    fmt::Write as _,
    sync::{Arc, MutexGuard},
};

use askpad_core::{
    document::{Document, Syntax},
    json,
    log::{Content, Entry, Kind, Log},
};
use eframe::egui::{
    self, Align, Frame, Label, Layout, Margin, Panel, RichText, ScrollArea, Sense, TextEdit,
    TextStyle, Ui, vec2,
};
use jiff::tz::TimeZone;

use crate::{response_panel, theme, viewer::Viewer};

const ROW_HEIGHT: f32 = 22.0;
/// More of a message does not fit in one row.
const PREVIEW_CHARS: usize = 300;
const MAX_NAME_CHARS: usize = 40;
/// Binary messages are shown up to here.
const MAX_HEX_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub struct MessageList {
    filter: String,
    matches: Matches,
    selected: Option<Selected>,
}

/// The message that is shown in full.
struct Selected {
    number: u64,
    viewer: Viewer,
    name: Option<Arc<str>>,
    id: Option<Arc<str>>,
}

impl MessageList {
    /// The row above the list. `status` is shown at its start.
    pub fn bar<'a>(
        &mut self,
        ui: &mut Ui,
        log: impl Fn() -> MutexGuard<'a, Log>,
        status: impl FnOnce(&mut Ui),
    ) {
        let mut clear = false;
        let row = vec2(ui.available_width(), 28.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            clear = ui
                .button("Clear")
                .on_hover_text("Forget these messages")
                .clicked();
            ui.add(
                TextEdit::singleline(&mut self.filter)
                    .hint_text("Filter")
                    .desired_width(130.0),
            )
            .accessible_name("Filter messages");
            ui.with_layout(Layout::left_to_right(Align::Center), status);
        });
        if clear {
            log().clear();
            self.selected = None;
            self.matches = Matches::default();
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, log: MutexGuard<'_, Log>) {
        if let Some(selected) = &mut self.selected {
            let mut close = false;
            Panel::bottom("message")
                .resizable(true)
                .default_size(ui.available_height() * 0.45)
                .min_size(80.0)
                .frame(Frame::new().inner_margin(Margin {
                    top: 6,
                    ..Margin::ZERO
                }))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .button("Copy")
                            .on_hover_text("Copy the message")
                            .clicked()
                        {
                            ui.copy_text(selected.viewer.document().text().to_owned());
                        }
                        close = ui.button("Hide").clicked();
                        if let Some(name) = &selected.name {
                            ui.strong(one_line(name, MAX_NAME_CHARS));
                        }
                        if let Some(id) = &selected.id {
                            ui.weak(format!("ID {}", one_line(id, MAX_NAME_CHARS)));
                        }
                    });
                    selected.viewer.ui(ui);
                });
            if close {
                self.selected = None;
            }
        }
        list(ui, self, log);
    }
}

/// Says how many messages are gone, if there were too many.
pub fn dropped(ui: &mut Ui, log: &Log) {
    if log.dropped > 0 {
        ui.weak(format!("{} older removed", log.dropped))
            .on_hover_text("Only the last 10,000 messages or 50 MB are kept");
    }
}

/// The messages that match the filter. Only new messages are searched.
#[derive(Default)]
struct Matches {
    filter: String,
    numbers: Vec<u64>,
    searched: u64,
}

impl Matches {
    fn update(&mut self, filter: &str, log: &Log) {
        let filter = filter.to_lowercase();
        if filter != self.filter {
            *self = Self {
                filter,
                ..Self::default()
            };
        }
        let first = log.entries.front().map_or(u64::MAX, |entry| entry.number);
        self.numbers.retain(|number| *number >= first);
        for entry in log.entries.iter().rev() {
            if entry.number <= self.searched {
                break;
            }
            let is_match = |text: &str| text.to_lowercase().contains(&self.filter);
            let is_in_text = matches!(&entry.content, Content::Text(text) if is_match(text));
            if is_in_text || entry.name.as_deref().is_some_and(is_match) {
                self.numbers.push(entry.number);
            }
        }
        self.numbers.sort_unstable();
        self.searched = log.entries.back().map_or(0, |entry| entry.number);
    }
}

fn list(ui: &mut Ui, view: &mut MessageList, log: MutexGuard<'_, Log>) {
    let filter = view.filter.trim();
    if !filter.is_empty() {
        view.matches.update(filter, &log);
    }
    let count = if filter.is_empty() {
        log.entries.len()
    } else {
        view.matches.numbers.len()
    };
    if count == 0 && !filter.is_empty() {
        ui.weak("Nothing matches the filter");
    }
    let first = log.entries.front().map_or(0, |entry| entry.number);
    let mut clicked = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical()
        .id_salt("messages")
        .auto_shrink(false)
        .stick_to_bottom(true)
        .show_rows(ui, ROW_HEIGHT, count, |ui, rows| {
            for index in rows {
                let index = if filter.is_empty() {
                    Some(index)
                } else {
                    usize::try_from(view.matches.numbers[index] - first).ok()
                };
                let Some(entry) = index.and_then(|index| log.entries.get(index)) else {
                    continue;
                };
                let selected = view.selected.as_ref().map(|selected| selected.number);
                if row(ui, entry, selected == Some(entry.number)) {
                    clicked = Some(entry.clone());
                }
            }
        });
    drop(log);
    if let Some(entry) = clicked {
        view.selected = Some(Selected {
            number: entry.number,
            viewer: Viewer::new(Arc::new(details(&entry.content))),
            name: entry.name,
            id: entry.id,
        });
    }
}

fn row(ui: &mut Ui, entry: &Entry, is_selected: bool) -> bool {
    let dark = ui.visuals().dark_mode;
    let is_note = entry.kind == Kind::Note;
    let sense = if is_note {
        Sense::hover()
    } else {
        Sense::click()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), sense);
    let preview = preview(&entry.content);
    let event = entry
        .name
        .as_deref()
        .map(|name| one_line(name, MAX_NAME_CHARS));
    let (arrow, name, color) = match entry.kind {
        Kind::Sent => ("↑", "Sent", theme::info(dark)),
        Kind::Received => ("↓", "Received", theme::success(dark)),
        Kind::Note => ("•", "Note", ui.visuals().weak_text_color()),
    };
    response.widget_info(|| {
        let label = match &event {
            Some(event) => format!("{name} {event}: {preview}"),
            None => format!("{name}: {preview}"),
        };
        egui::WidgetInfo::selected(egui::Role::Button, true, is_selected, label)
    });
    let fill = if is_selected {
        Some(ui.visuals().selection.bg_fill.gamma_multiply(0.5))
    } else if !is_note && (response.hovered() || response.has_focus()) {
        Some(ui.visuals().widgets.hovered.weak_bg_fill)
    } else {
        None
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, 3.0, fill);
    }
    let content = egui::UiBuilder::new()
        .max_rect(rect.shrink2(vec2(4.0, 0.0)))
        .layout(Layout::left_to_right(Align::Center));
    ui.scope_builder(content, |ui| {
        let time = entry.time.to_zoned(TimeZone::system());
        let time = time.strftime("%H:%M:%S%.3f").to_string();
        let mono = |text: String| RichText::new(text).text_style(TextStyle::Monospace);
        ui.add(Label::new(mono(time).small().weak()).selectable(false));
        ui.add(Label::new(mono(arrow.into()).color(color)).selectable(false));
        if let Some(event) = &event {
            ui.add(Label::new(RichText::new(event).strong()).selectable(false));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !is_note {
                let size = response_panel::size(entry.content.len() as u64);
                ui.add(Label::new(RichText::new(size).small().weak()).selectable(false));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let text = if is_note {
                    RichText::new(preview).weak()
                } else {
                    mono(preview)
                };
                ui.add(Label::new(text).selectable(false).truncate());
            });
        });
    });
    response.clicked()
}

fn one_line(text: &str, max_chars: usize) -> String {
    let chars = text.chars().take(max_chars);
    chars
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn preview(content: &Content) -> String {
    match content {
        Content::Text(text) => one_line(text, PREVIEW_CHARS),
        Content::Binary(bytes) => {
            let mut text = String::from("Binary");
            for byte in bytes.iter().take(24) {
                let _ = write!(text, " {byte:02x}");
            }
            text
        }
    }
}

fn details(content: &Content) -> Document {
    match content {
        Content::Text(text) => match json::format(text) {
            Some(formatted) => Document::foldable(formatted, Syntax::Json),
            None => Document::new(text.to_string(), Syntax::Plain),
        },
        Content::Binary(bytes) => Document::new(hex(bytes), Syntax::Plain),
    }
}

/// Writes 16 bytes per line, with their position and their characters.
fn hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (index, line) in bytes[..bytes.len().min(MAX_HEX_BYTES)]
        .chunks(16)
        .enumerate()
    {
        let _ = write!(out, "{:06x} ", index * 16);
        for position in 0..16 {
            let _ = match line.get(position) {
                Some(byte) => write!(out, " {byte:02x}"),
                None => write!(out, "   "),
            };
        }
        let characters = line.iter().map(|byte| match byte {
            b' '..=b'~' => char::from(*byte),
            _ => '.',
        });
        out.push_str("  ");
        out.extend(characters);
        out.push('\n');
    }
    if bytes.len() > MAX_HEX_BYTES {
        out.push_str("…\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_messages_are_shown_as_hex() {
        assert_eq!(
            hex(b"0123456789abcdef\x00z"),
            "000000  30 31 32 33 34 35 36 37 38 39 61 62 63 64 65 66  0123456789abcdef\n\
             000010  00 7a                                            .z\n"
        );
        assert!(hex(&vec![0; MAX_HEX_BYTES + 1]).ends_with("…\n"));
    }
}
