//! A read-only text view that draws only the visible rows.
//!
//! It keeps its position as a row number instead of using `egui::ScrollArea`,
//! whose `f32` pixel offsets lose precision after about a million rows.

use std::{ops::Range, sync::Arc};

use askpad_core::{
    document::{Document, Syntax},
    folding::{Folds, part_at},
    json::{self, Token},
};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, Event, FontId, Galley, Id, Key, PointerButton,
    Pos2, Rect, Response, Sense, Shape, Stroke, TextFormat, TextStyle, Ui, UiBuilder, Vec2,
    WidgetInfo,
    accesskit::Role,
    text::{CCursor, LayoutJob},
};

use crate::{matches::Matches, theme};

const BAR_SIZE: f32 = 10.0;
const MIN_HANDLE: f32 = 24.0;
const GUTTER_PADDING: f32 = 10.0;
/// Next to the padding of the numbers, which also belongs to the arrow.
const ARROW_WIDTH: f32 = 8.0;
/// Room for the summary of a folded part, in characters.
const MAX_SUMMARY: usize = 24;

pub struct Viewer {
    document: Arc<Document>,
    folds: Folds,
    /// First visible row on the screen, with a fraction for smooth scrolling. Rows inside of
    /// folded parts do not count.
    top: f64,
    left: f32,
    /// Byte offsets where the selection started and where it ends.
    selection: Option<(usize, usize)>,
    /// Byte offset of the last click or of the last match of a search.
    place: Option<usize>,
    matches: Matches,
    /// A place that is moved into view when the size is known.
    shows: Option<usize>,
    /// A line with a problem, starting at 1.
    problem: Option<usize>,
    take_focus: bool,
    has_focus: bool,
    visible_rows: f64,
}

/// A visible row.
struct Shown {
    row: usize,
    y: f32,
    galley: Arc<Galley>,
    /// The end of the hidden text, if a part that starts here is folded.
    hidden_end: Option<usize>,
}

impl Viewer {
    pub fn new(document: Arc<Document>) -> Self {
        Self {
            document,
            folds: Folds::default(),
            top: 0.0,
            left: 0.0,
            selection: None,
            place: None,
            matches: Matches::default(),
            shows: None,
            problem: None,
            take_focus: false,
            has_focus: false,
            visible_rows: 0.0,
        }
    }

    /// Whether there is something to fold.
    pub fn can_fold(&self) -> bool {
        !self.document.parts().is_empty()
    }

    /// Leaves the outermost level open.
    pub fn fold_all(&mut self) {
        self.change_folds(|folds, document| folds.fold_all(document.parts()));
    }

    pub fn unfold_all(&mut self) {
        self.change_folds(|folds, _| folds.unfold_all());
    }

    /// Keeps the row at the top where it is.
    fn change_folds(&mut self, change: impl FnOnce(&mut Folds, &Document)) {
        let row = self.top_row();
        change(&mut self.folds, &self.document);
        self.top = self.folds.screen_row(row) as f64 + self.top.fract();
    }

    fn top_row(&self) -> usize {
        let row = self.folds.document_row(self.top as usize);
        row.min(self.document.row_count() - 1)
    }

    fn screen_rows(&self) -> usize {
        self.document.row_count() - self.folds.hidden_rows()
    }

    /// Marks a text and shows the first place after the top of the view, or after the place of
    /// [`Self::show`].
    pub fn find(&mut self, needle: &str) {
        if self.matches.needle() == needle {
            return;
        }
        let top = || self.document.row_range(self.top_row()).start;
        let from = self.shows.unwrap_or_else(top);
        self.matches.find(needle, self.document.text(), from);
        self.mark_match();
    }

    /// Goes to another match, and from the last one to the first.
    pub fn step(&mut self, forward: bool) {
        self.matches.step(forward);
        self.mark_match();
    }

    fn mark_match(&mut self) {
        if let Some(found) = self.matches.current() {
            self.place = Some(found.start);
        }
    }

    /// Goes to a place, which can be from an older text.
    pub fn show(&mut self, place: usize) {
        let place = self.document.text().floor_char_boundary(place);
        self.place = Some(place);
        self.shows = Some(place);
    }

    /// Gives the focus to the text in the next frame.
    pub fn take_focus(&mut self) {
        self.take_focus = true;
    }

    /// Whether the text or one of its arrows has the focus.
    pub fn has_focus(&self) -> bool {
        self.has_focus
    }

    /// The number of this line gets another color, starting at 1.
    pub fn mark_line(&mut self, line: Option<usize>) {
        self.problem = line;
    }

    /// Where the user is in the text, if they clicked or searched.
    pub fn place(&self) -> Option<usize> {
        self.place
    }

    /// The same if it is on the screen, and otherwise the start of the first row there.
    pub fn visible_place(&self) -> usize {
        let is_visible = |place: &usize| {
            let row = self.folds.screen_row(self.document.row_at(*place)) as f64;
            (self.top - 1.0..self.top + self.visible_rows).contains(&row)
        };
        let first = || self.document.row_range(self.top_row()).start;
        self.place.filter(is_visible).unwrap_or_else(first)
    }

    /// Such as "2 of 7".
    pub fn position(&self) -> String {
        self.matches.position()
    }

    /// Opens the parts around a place and moves it into view.
    fn reveal(&mut self, found: &Range<usize>, visible_rows: f64, char_width: f32, width: f32) {
        let row = self.document.row_at(found.start);
        let last_row = self
            .document
            .row_at(found.start.max(found.end.saturating_sub(1)));
        self.change_folds(|folds, document| {
            folds.reveal(document.parts(), row);
            folds.reveal(document.parts(), last_row);
        });
        let screen_row = self.folds.screen_row(row) as f64;
        let is_visible = (self.top..self.top + visible_rows - 1.0).contains(&screen_row);
        if !is_visible {
            self.top = screen_row - visible_rows / 3.0;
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
        let gutter = gutter_width(self.document.line_count() as usize, char_width);
        let arrow_width = GUTTER_PADDING + ARROW_WIDTH;
        let arrows = if self.can_fold() { ARROW_WIDTH } else { 0.0 };
        let text_rect = Rect::from_min_max(
            Pos2::new(rect.left() + gutter + arrows, rect.top()),
            rect.max - Vec2::splat(BAR_SIZE),
        );
        let visible_rows = f64::from(text_rect.height() / row_height);

        let ui = &mut ui.new_child(UiBuilder::new().max_rect(rect));
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));

        // An arrow is a button of its own, so the text is not hovered there.
        let is_over_arrows = ui.input(|i| {
            let hovered = i.pointer.hover_pos();
            hovered.is_some_and(|p| p.x >= text_rect.left() - arrow_width && p.x < text_rect.left())
        });
        if response.hovered() || is_over_arrows && response.contains_pointer() {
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
        if std::mem::take(&mut self.take_focus) {
            response.request_focus();
        }
        self.has_focus = response.has_focus();
        if self.has_focus {
            self.handle_keys(ui, id, visible_rows);
        }

        self.visible_rows = visible_rows;
        let start = self.shows.take().map(|place| place..place);
        let is_match_new = std::mem::take(&mut self.matches.reveal);
        let found = self.matches.current().filter(|_| is_match_new);
        for place in [start, found].into_iter().flatten() {
            self.reveal(&place, visible_rows, char_width, text_rect.width());
        }
        let max_top = (self.screen_rows() as f64 - visible_rows + 1.0).max(0.0);
        let summary = if self.folds.is_empty() {
            0
        } else {
            MAX_SUMMARY
        };
        let content_width = (self.document.widest_row() + summary + 2) as f32 * char_width;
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
        let last = last.min(self.screen_rows());
        let x = text_rect.left() - self.left;
        let mut texts = Vec::new();
        let rows: Vec<Shown> = (first..last)
            .map(|screen_row| {
                let row = self.folds.document_row(screen_row);
                let offset = (screen_row as f64 - self.top) * f64::from(row_height);
                let summary = self.summary(row);
                texts.push(match &summary {
                    Some((summary, _)) => format!("{}{summary}", self.document.row_text(row)),
                    None => self.document.row_text(row).to_owned(),
                });
                Shown {
                    row,
                    y: rect.top() + offset as f32,
                    galley: self.layout_row(ui, row, summary.as_ref().map(|s| &*s.0), &font),
                    hidden_end: summary.map(|(_, end)| end),
                }
            })
            .collect();

        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, texts.join("\n")));
        if let Some(pos) = response.interact_pointer_pos() {
            let shown = rows.iter().rev().find(|shown| pos.y >= shown.y);
            if let Some(shown) = shown.or(rows.first()) {
                self.select(ui, &response, shown, pos.x - x);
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
        let mut toggled = None;
        for shown in rows {
            let (row, y) = (shown.row, shown.y);
            let origin = Pos2::new(x, y);
            let row_range = self.document.row_range(row);
            let places = self.matches.places();
            let from = places.partition_point(|found| found.end <= row_range.start);
            for (index, found) in places.iter().enumerate().skip(from) {
                if found.start >= row_range.end {
                    break;
                }
                let color = self.matches.color(ui, index);
                self.paint_range(&text_painter, &shown, found, origin, color);
            }
            if let Some(selected) = &selected {
                let color = ui.visuals().selection.bg_fill.gamma_multiply(0.6);
                self.paint_range(&text_painter, &shown, selected, origin, color);
            }
            text_painter.galley(origin, shown.galley, ui.visuals().text_color());
            let part = part_at(self.document.parts(), row);
            if let Some(line) = self.document.line_number(row) {
                let folded = part.filter(|part| self.folds.is_folded(*part));
                let last = folded.map_or(row, |part| self.document.parts()[part].last_row());
                let lines = line..=self.line_of(last);
                let color = if self
                    .problem
                    .is_some_and(|line| lines.contains(&(line as u32)))
                {
                    theme::warning(ui.visuals().dark_mode)
                } else {
                    ui.visuals().weak_text_color()
                };
                paint_line_number(
                    &numbers,
                    Pos2::new(text_rect.left() - arrows, y),
                    line,
                    &font,
                    color,
                );
            }
            if let Some(part) = part {
                let arrow = Rect::from_min_size(
                    Pos2::new(text_rect.left() - arrow_width, y),
                    Vec2::new(arrow_width, row_height),
                );
                let line = self.line_of(row);
                let is_folded = self.folds.is_folded(part);
                let button = arrow_button(ui, &numbers, id, arrow, line, is_folded);
                self.has_focus |= button.has_focus();
                if button.clicked() {
                    toggled = Some(part);
                }
            }
        }
        if let Some(part) = toggled {
            self.change_folds(|folds, document| folds.toggle(document.parts(), part));
            // A click with the mouse takes the focus away, and with it the keys.
            if ui.memory(|memory| memory.focused().is_none()) {
                response.request_focus();
                self.has_focus = true;
            }
            ui.request_repaint();
        }
        response
    }

    /// The number of the line that a row belongs to.
    fn line_of(&self, row: usize) -> u32 {
        let mut rows = (0..=row).rev();
        let line = rows.find_map(|row| self.document.line_number(row));
        line.unwrap_or(1)
    }

    /// What is shown after a row if a part that starts there is folded, and where the
    /// hidden text ends.
    fn summary(&self, row: usize) -> Option<(String, usize)> {
        let parts = self.document.parts();
        let part = part_at(parts, row).filter(|part| self.folds.is_folded(*part))?;
        let end = self.document.row_range(parts[part].last_row()).end;
        Some((parts[part].summary(), end))
    }

    fn layout_row(&self, ui: &Ui, row: usize, summary: Option<&str>, font: &FontId) -> Arc<Galley> {
        let text = self.document.row_text(row);
        let plain = ui.visuals().text_color();
        let mut job = LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        job.break_on_newline = false;
        match self.document.syntax() {
            Syntax::Plain | Syntax::Yaml => {
                job.append(text, 0.0, TextFormat::simple(font.clone(), plain));
            }
            Syntax::Json => {
                for (token, range) in json::tokens(text, self.document.starts_in_string(row)) {
                    let color = token_color(token, ui.visuals().dark_mode).unwrap_or(plain);
                    job.append(&text[range], 0.0, TextFormat::simple(font.clone(), color));
                }
            }
        }
        if let Some(summary) = summary {
            let weak = TextFormat::simple(font.clone(), ui.visuals().weak_text_color());
            job.append(summary, 0.0, weak);
        }
        ui.painter().layout_job(job)
    }

    /// The place for the pointer in a row, and where a selection starts or ends there. They
    /// are only different behind the `…` of a folded part: the place is its start, so that
    /// it leads to the whole value, and the selection has the hidden text too.
    fn offsets_at(&self, shown: &Shown, x: f32) -> (usize, usize) {
        let cursor = shown.galley.cursor_from_pos(Vec2::new(x, 0.0)).index.0;
        let range = self.document.row_range(shown.row);
        let text = self.document.row_text(shown.row);
        if let Some((index, _)) = text.char_indices().nth(cursor) {
            return (range.start + index, range.start + index);
        }
        let Some(hidden_end) = shown.hidden_end else {
            return (range.end, range.end);
        };
        let last = text
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        let is_behind = cursor >= text.chars().count() + " …".chars().count();
        let end = if is_behind { hidden_end } else { range.end };
        (range.start + last, end)
    }

    fn select(&mut self, ui: &Ui, response: &Response, shown: &Shown, x: f32) {
        let (place, offset) = self.offsets_at(shown, x);
        if ui.input(|i| i.pointer.any_pressed()) {
            self.place = Some(place);
        }
        if response.triple_clicked() {
            let range = self.document.row_range(shown.row);
            self.selection = Some((range.start, shown.hidden_end.unwrap_or(range.end)));
        } else if response.double_clicked() {
            let range = word_at(self.document.text(), place);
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
        shown: &Shown,
        selected: &Range<usize>,
        origin: Pos2,
        color: Color32,
    ) {
        let (range, galley) = (self.document.row_range(shown.row), &shown.galley);
        let end = shown.hidden_end.unwrap_or(range.end);
        if selected.start > end || selected.end < range.start {
            return;
        }
        let text = self.document.row_text(shown.row);
        let x_of = |offset: usize| {
            let chars = text[..offset - range.start].chars().count();
            galley.pos_from_cursor(CCursor::new(chars)).left()
        };
        let left = x_of(selected.start.clamp(range.start, range.end));
        let mut right = x_of(selected.end.min(range.end));
        if selected.end > range.end && shown.hidden_end.is_some() {
            right = galley.size().x;
        }
        if selected.end > end {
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
                        Key::End => self.top = self.screen_rows() as f64,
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
        let share = (visible_rows / self.screen_rows() as f64) as f32;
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

fn arrow_button(
    ui: &Ui,
    painter: &egui::Painter,
    id: Id,
    rect: Rect,
    line: u32,
    is_folded: bool,
) -> Response {
    // It also takes drags, or they would select text.
    let response = ui.interact(rect, id.with(("fold", line)), Sense::click_and_drag());
    let action = if is_folded { "Unfold" } else { "Fold" };
    response
        .widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{action} line {line}")));
    let visuals = ui.visuals();
    let color = if response.hovered() || response.has_focus() {
        visuals.strong_text_color()
    } else {
        visuals.weak_text_color()
    };
    let points = if is_folded {
        [(-2.0, -4.0), (3.0, 0.0), (-2.0, 4.0)]
    } else {
        [(-4.0, -2.0), (4.0, -2.0), (0.0, 3.0)]
    };
    let points = points.map(|(x, y)| rect.center() + Vec2::new(x, y));
    painter.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
    if response.has_focus() {
        let stroke = visuals.widgets.hovered.fg_stroke;
        painter.rect_stroke(rect.shrink(1.0), 2, stroke, egui::StrokeKind::Inside);
    }
    response
}

/// The space for line numbers, here and in the editor of a body.
pub fn gutter_width(lines: usize, char_width: f32) -> f32 {
    let digits = lines.max(100).ilog10() + 1;
    digits as f32 * char_width + 2.0 * GUTTER_PADDING
}

/// `text` is the place where the text of the line starts.
pub fn paint_line_number(
    painter: &egui::Painter,
    text: Pos2,
    line: impl ToString,
    font: &FontId,
    color: Color32,
) {
    let end = text - Vec2::new(GUTTER_PADDING, 0.0);
    painter.text(end, Align2::RIGHT_TOP, line, font.clone(), color);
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
