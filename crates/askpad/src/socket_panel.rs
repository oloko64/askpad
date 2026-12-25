//! Shows a WebSocket connection and its messages.

use std::{fmt::Write as _, sync::Arc, time::Duration};

use askpad_core::{
    document::{Document, Syntax},
    json,
    socket::{Content, Entry, Kind, Log, Socket, State},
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
/// Binary messages are shown up to here.
const MAX_HEX_BYTES: usize = 64 * 1024;

pub struct SocketView {
    pub socket: Socket,
    /// Whether the connection is in the history.
    pub is_recorded: bool,
    filter: String,
    matches: Matches,
    /// The number and the content of the message that is shown in full.
    selected: Option<(u64, Viewer)>,
}

impl SocketView {
    pub fn new(socket: Socket) -> Self {
        Self {
            socket,
            is_recorded: false,
            filter: String::new(),
            matches: Matches::default(),
            selected: None,
        }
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
            if let Content::Text(text) = &entry.content
                && text.to_lowercase().contains(&self.filter)
            {
                self.numbers.push(entry.number);
            }
        }
        self.numbers.sort_unstable();
        self.searched = log.entries.back().map_or(0, |entry| entry.number);
    }
}

pub fn ui(ui: &mut Ui, view: &mut SocketView) {
    let mut clear = false;
    {
        let log = view.socket.log();
        if let State::Failed(error) = &log.state {
            response_panel::message(ui, |ui| {
                let color = theme::error(ui.visuals().dark_mode);
                ui.add(Label::new(RichText::new(error).color(color)).wrap());
            });
            return;
        }
        let row = vec2(ui.available_width(), 28.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            clear = ui
                .button("Clear")
                .on_hover_text("Forget these messages")
                .clicked();
            ui.add(
                TextEdit::singleline(&mut view.filter)
                    .hint_text("Filter")
                    .desired_width(130.0),
            )
            .accessible_name("Filter messages");
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| status(ui, &log));
        });
    }
    if clear {
        view.socket.log().clear();
        view.selected = None;
        view.matches = Matches::default();
    }

    if let Some((_, viewer)) = &mut view.selected {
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
                        ui.copy_text(viewer.document().text().to_owned());
                    }
                    close = ui.button("Hide").clicked();
                });
                viewer.ui(ui);
            });
        if close {
            view.selected = None;
        }
    }
    list(ui, view);
}

fn status(ui: &mut Ui, log: &Log) {
    let dark = ui.visuals().dark_mode;
    match &log.state {
        State::Connecting => {
            ui.spinner();
            ui.weak("Connecting");
        }
        State::Open { since } => {
            ui.strong(RichText::new("Connected").color(theme::success(dark)));
            let seconds = since.elapsed().as_secs();
            let text = format!("{}:{:02}", seconds / 60, seconds % 60);
            ui.weak(text);
            ui.request_repaint_after(Duration::from_secs(1));
        }
        State::Closed | State::Failed(_) => {
            ui.strong("Closed");
        }
    }
    if log.dropped > 0 {
        ui.weak(format!("{} older removed", log.dropped))
            .on_hover_text("Only the last 10,000 messages or 50 MB are kept");
    }
}

fn list(ui: &mut Ui, view: &mut SocketView) {
    let log = view.socket.log();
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
                let selected = view.selected.as_ref().map(|(number, _)| *number);
                if row(ui, entry, selected == Some(entry.number)) {
                    clicked = Some((entry.number, entry.content.clone()));
                }
            }
        });
    drop(log);
    if let Some((number, content)) = clicked {
        view.selected = Some((number, Viewer::new(Arc::new(details(&content)))));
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
    let (arrow, name, color) = match entry.kind {
        Kind::Sent => ("↑", "Sent", theme::info(dark)),
        Kind::Received => ("↓", "Received", theme::success(dark)),
        Kind::Note => ("•", "Note", ui.visuals().weak_text_color()),
    };
    response.widget_info(|| {
        let label = format!("{name}: {preview}");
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

fn preview(content: &Content) -> String {
    match content {
        Content::Text(text) => text
            .chars()
            .take(PREVIEW_CHARS)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect(),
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
            Some(formatted) => Document::new(formatted, Syntax::Json),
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
