//! A read-only text view that draws only the visible rows.
//!
//! It keeps its position as a row number instead of using `egui::ScrollArea`,
//! whose `f32` pixel offsets lose precision after about a million rows.

use std::{ops::Range, sync::Arc};

use askpad_core::{
    document::{Document, Syntax},
    json::{self, Token},
};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, Event, FontId, Galley, Id, Key, PointerButton,
    Pos2, Rect, Response, Sense, TextFormat, TextStyle, Ui, UiBuilder, Vec2, WidgetInfo,
    accesskit::Role,
    text::{CCursor, LayoutJob},
};

use crate::theme;

const BAR_SIZE: f32 = 10.0;
const MIN_HANDLE: f32 = 24.0;
const GUTTER_PADDING: f32 = 10.0;
const MAX_MATCHES: usize = 10_000;

pub struct Viewer {
    document: Arc<Document>,
    /// First visible row, with a fraction for smooth scrolling.
    top: f64,
    left: f32,
    /// Byte offsets where the selection started and where it ends.
    selection: Option<(usize, usize)>,
    /// Byte offset of the last click or of the last match of a search.
    place: Option<usize>,
    needle: String,
    matches: Vec<Range<usize>>,
    current: usize,
    /// Moves the current match into view when the size is known.
    reveal: bool,
}

impl Viewer {
    pub fn new(document: Arc<Document>) -> Self {
        Self {
            document,
            top: 0.0,
            left: 0.0,
            selection: None,
            place: None,
            needle: String::new(),
            matches: Vec::new(),
            current: 0,
            reveal: false,
        }
    }

    /// Marks a text and shows the first place after the top of the view.
    pub fn find(&mut self, needle: &str) {
        if self.needle == needle {
            return;
        }
        needle.clone_into(&mut self.needle);
        self.matches = self.document.find(needle, MAX_MATCHES);
        let top = (self.top as usize).min(self.document.row_count().saturating_sub(1));
        let top = self.document.row_range(top).start;
        let next = self.matches.partition_point(|found| found.start < top);
        self.current = if next < self.matches.len() { next } else { 0 };
        self.reveal = !self.matches.is_empty();
        self.mark_match();
    }

    /// Goes to another match, and from the last one to the first.
    pub fn step(&mut self, forward: bool) {
        let count = self.matches.len();
        if count > 0 {
            let step = if forward { 1 } else { count - 1 };
            self.current = (self.current + step) % count;
            self.reveal = true;
            self.mark_match();
        }
    }

    fn mark_match(&mut self) {
        if let Some(found) = self.matches.get(self.current) {
            self.place = Some(found.start);
        }
    }

    /// Where the user is in the text, if they clicked or searched.
    pub fn place(&self) -> Option<usize> {
        self.place
    }

    /// Such as "2 of 7".
    pub fn position(&self) -> String {
        match self.matches.len() {
            0 => "Not found".into(),
            MAX_MATCHES => format!("{} of {MAX_MATCHES}+", self.current + 1),
            count => format!("{} of {count}", self.current + 1),
        }
    }

    fn reveal_match(&mut self, visible_rows: f64, char_width: f32, width: f32) {
        self.reveal = false;
        let Some(found) = self.matches.get(self.current) else {
            return;
        };
        let row = self.document.row_at(found.start);
        let is_visible = (self.top..self.top + visible_rows - 1.0).contains(&(row as f64));
        if !is_visible {
            self.top = row as f64 - visible_rows / 3.0;
        }
        let start = found.start - self.document.row_range(row).start;
        let before = self.document.row_text(row)[..start].chars().count();
        let x = before as f32 * char_width;
        if x < self.left || x > self.left + width * 0.8 {
            self.left = x - width / 3.0;
        }
    }

    pub fn document(&self) -> &Arc<Document> {
        &self.document
    }

    pub fn selected_text(&self) -> Option<&str> {
        let range = self.selected_range()?;
        Some(&self.document.text()[range])
    }

    fn selected_range(&self) -> Option<Range<usize>> {
        let (a, b) = self.selection?;
        (a != b).then(|| a.min(b)..a.max(b))
    }

    /// The response is for menus. [`Self::place`] says where they were opened.
    pub fn ui(&mut self, ui: &mut Ui) -> Response {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::click_and_drag());
        let id = response.id;
        if !ui.is_rect_visible(rect) {
            return response;
        }

        let font = TextStyle::Monospace.resolve(ui.style());
        let (row_height, char_width) =
            ui.fonts_mut(|fonts| (fonts.row_height(&font), fonts.glyph_width(&font, '0')));
        let digits = self.document.line_count().max(100).ilog10() + 1;
        let gutter = digits as f32 * char_width + 2.0 * GUTTER_PADDING;
        let text_rect = Rect::from_min_max(
            Pos2::new(rect.left() + gutter, rect.top()),
            rect.max - Vec2::splat(BAR_SIZE),
        );
        let visible_rows = f64::from(text_rect.height() / row_height);

        let ui = &mut ui.new_child(UiBuilder::new().max_rect(rect));
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));

        if response.hovered() {
            let delta = ui.input(egui::InputState::smooth_scroll_delta);
            self.top -= f64::from(delta.y / row_height);
            self.left -= delta.x;
            if ui.input(|i| i.pointer.hover_pos().is_some_and(|p| text_rect.contains(p))) {
                ui.set_cursor_icon(CursorIcon::Text);
            }
        }
        if response.clicked() || response.secondary_clicked() || response.drag_started() {
            response.request_focus();
        }
        if response.has_focus() {
            self.handle_keys(ui, id, visible_rows);
        }

        if self.reveal {
            self.reveal_match(visible_rows, char_width, text_rect.width());
        }
        let max_top = (self.document.row_count() as f64 - visible_rows + 1.0).max(0.0);
        let content_width = (self.document.widest_row() + 2) as f32 * char_width;
        let max_left = (content_width - text_rect.width()).max(0.0);
        self.vertical_bar(ui, id, rect, visible_rows, max_top);
        self.horizontal_bar(ui, id, text_rect, content_width, max_left);

        if response.dragged_by(PointerButton::Primary)
            && let Some(pos) = ui.input(|i| i.pointer.latest_pos())
        {
            // Dragging past an edge scrolls in that direction.
            let above = (text_rect.top() - pos.y).max(0.0);
            let below = (pos.y - text_rect.bottom()).max(0.0);
            if above > 0.0 || below > 0.0 {
                self.top += f64::from((below - above) / row_height) * 0.2;
                ui.request_repaint();
            }
        }
        self.top = self.top.clamp(0.0, max_top);
        self.left = self.left.clamp(0.0, max_left);

        let first = self.top as usize;
        let last = (self.top + visible_rows).ceil() as usize + 1;
        let last = last.min(self.document.row_count());
        let top = self.top;
        let y_of = |row: usize| rect.top() + ((row as f64 - top) * f64::from(row_height)) as f32;
        let x = text_rect.left() - self.left;

        let rows: Vec<(usize, Arc<Galley>)> = (first..last)
            .map(|row| (row, self.layout_row(ui, row, &font)))
            .collect();

        response.widget_info(|| {
            let visible = first.min(last)..last;
            let text: Vec<_> = visible.map(|row| self.document.row_text(row)).collect();
            WidgetInfo::labeled(Role::Label, true, text.join("\n"))
        });
        if let Some(pos) = response.interact_pointer_pos() {
            let offset = rows
                .iter()
                .rev()
                .find(|(row, _)| pos.y >= y_of(*row))
                .or(rows.first())
                .map(|(row, galley)| self.offset_at(*row, galley, pos.x - x));
            if let Some(offset) = offset {
                self.select(ui, &response, offset);
            }
        }

        let text_painter = ui.painter().with_clip_rect(Rect::from_min_max(
            Pos2::new(text_rect.left(), rect.top()),
            Pos2::new(text_rect.right(), text_rect.bottom()),
        ));
        let selected = self.selected_range();
        let numbers = ui
            .painter()
            .with_clip_rect(Rect::from_min_max(rect.min, text_rect.max));
        for (row, galley) in rows {
            let y = y_of(row);
            let origin = Pos2::new(x, y);
            let row_range = self.document.row_range(row);
            let from = self
                .matches
                .partition_point(|found| found.end <= row_range.start);
            for (index, found) in self.matches.iter().enumerate().skip(from) {
                if found.start >= row_range.end {
                    break;
                }
                let strength = if index == self.current { 0.6 } else { 0.25 };
                let color = theme::warning(ui.visuals().dark_mode).gamma_multiply(strength);
                self.paint_range(&text_painter, row, &galley, found, origin, color);
            }
            if let Some(selected) = &selected {
                let color = ui.visuals().selection.bg_fill.gamma_multiply(0.6);
                self.paint_range(&text_painter, row, &galley, selected, origin, color);
            }
            text_painter.galley(Pos2::new(x, y), galley, ui.visuals().text_color());
            if let Some(line) = self.document.line_number(row) {
                numbers.text(
                    Pos2::new(text_rect.left() - GUTTER_PADDING, y),
                    Align2::RIGHT_TOP,
                    line,
                    font.clone(),
                    ui.visuals().weak_text_color(),
                );
            }
        }
        response
    }

    fn layout_row(&self, ui: &Ui, row: usize, font: &FontId) -> Arc<Galley> {
        let text = self.document.row_text(row);
        let plain = ui.visuals().text_color();
        let mut job = LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        job.break_on_newline = false;
        match self.document.syntax() {
            Syntax::Plain => job.append(text, 0.0, TextFormat::simple(font.clone(), plain)),
            Syntax::Json => {
                for (token, range) in json::tokens(text, self.document.starts_in_string(row)) {
                    let color = token_color(token, ui.visuals().dark_mode).unwrap_or(plain);
                    job.append(&text[range], 0.0, TextFormat::simple(font.clone(), color));
                }
            }
        }
        ui.painter().layout_job(job)
    }

    fn offset_at(&self, row: usize, galley: &Galley, x: f32) -> usize {
        let cursor = galley.cursor_from_pos(Vec2::new(x, 0.0));
        let text = self.document.row_text(row);
        let index = text
            .char_indices()
            .nth(cursor.index.0)
            .map_or(text.len(), |(index, _)| index);
        self.document.row_range(row).start + index
    }

    fn select(&mut self, ui: &Ui, response: &Response, offset: usize) {
        if ui.input(|i| i.pointer.any_pressed()) {
            self.place = Some(offset);
        }
        if response.triple_clicked() {
            let range = self.document.row_range(self.document.row_at(offset));
            self.selection = Some((range.start, range.end));
        } else if response.double_clicked() {
            let range = word_at(self.document.text(), offset);
            self.selection = Some((range.start, range.end));
        } else if ui.input(|i| i.pointer.primary_pressed()) {
            let anchor = match self.selection {
                Some((anchor, _)) if ui.input(|i| i.modifiers.shift) => anchor,
                _ => offset,
            };
            self.selection = Some((anchor, offset));
        } else if response.dragged_by(PointerButton::Primary)
            && let Some((_, end)) = &mut self.selection
        {
            *end = offset;
        }
    }

    fn paint_range(
        &self,
        painter: &egui::Painter,
        row: usize,
        galley: &Galley,
        selected: &Range<usize>,
        origin: Pos2,
        color: Color32,
    ) {
        let range = self.document.row_range(row);
        if selected.start > range.end || selected.end < range.start {
            return;
        }
        let text = self.document.row_text(row);
        let x_of = |offset: usize| {
            let chars = text[..offset - range.start].chars().count();
            galley.pos_from_cursor(CCursor::new(chars)).left()
        };
        let left = x_of(selected.start.max(range.start));
        let mut right = x_of(selected.end.min(range.end));
        if selected.end > range.end {
            // Shows that the line break is selected too.
            right += 5.0;
        }
        painter.rect_filled(
            Rect::from_min_max(
                origin + Vec2::new(left, 0.0),
                origin + Vec2::new(right, galley.size().y),
            ),
            CornerRadius::ZERO,
            color,
        );
    }

    fn handle_keys(&mut self, ui: &Ui, id: Id, visible_rows: f64) {
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let page = (visible_rows - 1.0).max(1.0);
        let mut copy = false;
        ui.input(|input| {
            for event in &input.events {
                match event {
                    Event::Copy => copy = true,
                    Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => match key {
                        Key::ArrowUp => self.top -= 1.0,
                        Key::ArrowDown => self.top += 1.0,
                        Key::ArrowLeft => self.left -= 40.0,
                        Key::ArrowRight => self.left += 40.0,
                        Key::PageUp => self.top -= page,
                        Key::PageDown => self.top += page,
                        Key::Home => (self.top, self.left) = (0.0, 0.0),
                        Key::End => self.top = self.document.row_count() as f64,
                        Key::A if modifiers.command => {
                            self.selection = Some((0, self.document.text().len()));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        });
        if copy && let Some(text) = self.selected_text() {
            ui.copy_text(text.to_owned());
        }
    }

    fn vertical_bar(&mut self, ui: &Ui, id: Id, rect: Rect, visible_rows: f64, max_top: f64) {
        let track = Rect::from_min_max(
            Pos2::new(rect.right() - BAR_SIZE, rect.top()),
            Pos2::new(rect.right(), rect.bottom() - BAR_SIZE),
        );
        if max_top <= 0.0 || track.height() < MIN_HANDLE {
            return;
        }
        let share = (visible_rows / self.document.row_count() as f64) as f32;
        let handle = (track.height() * share).clamp(MIN_HANDLE, track.height());
        let travel = track.height() - handle;
        let response = ui.interact(track, id.with("vertical"), Sense::click_and_drag());
        if let Some(pos) = response.interact_pointer_pos()
            && travel > 0.0
        {
            let ratio = (pos.y - track.top() - handle / 2.0) / travel;
            self.top = f64::from(ratio.clamp(0.0, 1.0)) * max_top;
        }
        let ratio = (self.top / max_top).clamp(0.0, 1.0) as f32;
        let handle = Rect::from_min_size(
            Pos2::new(track.left(), track.top() + ratio * travel),
            Vec2::new(BAR_SIZE, handle),
        );
        paint_handle(ui, &response, handle);
    }

    fn horizontal_bar(&mut self, ui: &Ui, id: Id, text_rect: Rect, width: f32, max_left: f32) {
        let track = Rect::from_min_max(
            text_rect.left_bottom(),
            text_rect.right_bottom() + Vec2::new(0.0, BAR_SIZE),
        );
        if max_left <= 0.0 || track.width() < MIN_HANDLE {
            return;
        }
        let handle = (track.width() * text_rect.width() / width).max(MIN_HANDLE);
        let travel = track.width() - handle;
        let response = ui.interact(track, id.with("horizontal"), Sense::click_and_drag());
        if let Some(pos) = response.interact_pointer_pos()
            && travel > 0.0
        {
            let ratio = (pos.x - track.left() - handle / 2.0) / travel;
            self.left = ratio.clamp(0.0, 1.0) * max_left;
        }
        let ratio = (self.left / max_left).clamp(0.0, 1.0);
        let handle = Rect::from_min_size(
            Pos2::new(track.left() + ratio * travel, track.top()),
            Vec2::new(handle, BAR_SIZE),
        );
        paint_handle(ui, &response, handle);
    }
}

fn paint_handle(ui: &Ui, response: &Response, rect: Rect) {
    let strength = if response.dragged() {
        0.6
    } else if response.hovered() {
        0.45
    } else {
        0.25
    };
    ui.painter().rect_filled(
        rect.shrink(2.0),
        CornerRadius::same(3),
        ui.visuals().text_color().gamma_multiply(strength),
    );
}

pub fn token_color(token: Token, dark: bool) -> Option<Color32> {
    let (dark_color, light_color) = match token {
        Token::Key => ((0x8c, 0xc8, 0xff), (0x0b, 0x57, 0xa4)),
        Token::String => ((0xb5, 0xd6, 0x9a), (0x2e, 0x6b, 0x1f)),
        Token::Number => ((0xf0, 0xb0, 0x7a), (0x9a, 0x4a, 0x00)),
        Token::Literal => ((0xd6, 0xa0, 0xe8), (0x7a, 0x2f, 0x9a)),
        Token::Punctuation | Token::Text => return None,
    };
    let (r, g, b) = if dark { dark_color } else { light_color };
    Some(Color32::from_rgb(r, g, b))
}

/// The word around a byte offset, or the single character there.
fn word_at(text: &str, offset: usize) -> Range<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let end = text[offset..]
        .find(|c| !is_word(c))
        .map_or(text.len(), |i| offset + i);
    let start = text[..offset].rfind(|c| !is_word(c)).map_or(0, |i| {
        i + text[i..].chars().next().map_or(0, char::len_utf8)
    });
    if start == end {
        let next = text[offset..].chars().next().filter(|c| *c != '\n');
        return offset..offset + next.map_or(0, char::len_utf8);
    }
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_words() {
        let text = "\"user-id\": é";
        assert_eq!(&text[word_at(text, 3)], "user-id");
        assert_eq!(&text[word_at(text, 1)], "user-id");
        assert_eq!(&text[word_at(text, 11)], "é");
        assert_eq!(&text[word_at(text, 10)], " ");
        assert_eq!(word_at(text, text.len()), 11..13);
        assert_eq!(word_at("", 0), 0..0);
    }
}
