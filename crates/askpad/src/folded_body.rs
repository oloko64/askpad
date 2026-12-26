//! Folds parts of a text in its editor.
//!
//! The editor always has the whole text. Hidden lines are only drawn without a height, so
//! typing, undoing, copying, saving and sending do not know about them.

use std::{ops::Range, sync::Arc};

use askpad_core::{
    document::Syntax,
    folding::{Folds, Part, part_at, parts_of_lines},
};
use eframe::egui::{
    Align, FontId, Galley, Key, Pos2, Rect, Response, TextEdit, Ui, Vec2,
    epaint::text::{PlacedRow, Row, RowVisuals},
    style::ScrollAnimation,
    text::CCursor,
};

use crate::{
    fields::{VisibleLine, byte_index},
    viewer::{ARROW_WIDTH, GUTTER_PADDING, arrow_button},
};

/// The folded parts of the editor that was drawn last.
#[derive(Default)]
pub struct FoldedBody {
    editor: Option<Editor>,
}

impl FoldedBody {
    /// Forgets what is folded.
    pub fn close(&mut self) {
        self.editor = None;
    }

    /// The parts of an editor. Call it before the editor is drawn.
    pub fn editor(&mut self, name: &'static str, text: &str, syntax: Syntax) -> &mut Editor {
        self.editor
            .take_if(|editor| editor.name != name || editor.syntax != syntax);
        let editor = self.editor.get_or_insert_with(|| Editor::new(name, syntax));
        editor.follow(text);
        editor
    }
}

pub struct Editor {
    name: &'static str,
    syntax: Syntax,
    text: String,
    /// Where each line starts, in bytes.
    lines: Vec<usize>,
    parts: Vec<Part>,
    folds: Folds,
    /// The last text that was laid out, and the same without the hidden lines.
    drawn: Option<(Arc<Galley>, Arc<Galley>)>,
    /// Where the cursor was, in characters.
    cursor: usize,
    /// The first line on the screen, and how far its top is above the edge.
    top: (usize, f32),
    keeps_top: bool,
    /// Whether Escape was the last key in the editor.
    was_left: bool,
}

impl Editor {
    fn new(name: &'static str, syntax: Syntax) -> Self {
        Self {
            name,
            syntax,
            text: String::new(),
            lines: vec![0],
            parts: Vec::new(),
            folds: Folds::default(),
            drawn: None,
            cursor: 0,
            top: (0, 0.0),
            keeps_top: false,
            was_left: false,
        }
    }

    /// Whether there is something to fold.
    pub fn can_fold(&self) -> bool {
        !self.parts.is_empty()
    }

    /// Leaves the outermost level open.
    pub fn fold_all(&mut self) {
        self.folds.fold_all(&self.parts);
        self.folds_changed();
        self.keeps_top = true;
    }

    pub fn unfold_all(&mut self) {
        self.folds.unfold_all();
        self.folds_changed();
        self.keeps_top = true;
    }

    fn folds_changed(&mut self) {
        self.drawn = None;
    }

    /// Finds the parts of a new text. Those that did not change stay folded.
    fn follow(&mut self, text: &str) {
        if self.text == text {
            return;
        }
        let new_lines = line_starts(text);
        let folded = self.kept(text, &new_lines);
        text.clone_into(&mut self.text);
        self.lines = new_lines;
        self.parts = parts_of_lines(text, self.syntax);
        self.folds = Folds::new(&self.parts, |part| {
            folded.binary_search(&part.first_row()).is_ok()
        });
        self.folds_changed();
    }

    /// The first lines of the folded parts, counted in the new text.
    fn kept(&self, text: &str, new_lines: &[usize]) -> Vec<usize> {
        if self.folds.is_empty() {
            return Vec::new();
        }
        let changed = changed_range(&self.text, text);
        let mut kept = Vec::new();
        for (index, part) in self.parts.iter().enumerate() {
            if !self.folds.is_folded(index) {
                continue;
            }
            let start = self.end_of_line(part.first_row());
            if changed.start >= self.end_of_line(part.last_row()) {
                kept.push(part.first_row());
            } else if changed.end <= start {
                kept.push(line_at(new_lines, start + text.len() - self.text.len()));
            }
        }
        kept
    }

    fn end_of_line(&self, line: usize) -> usize {
        let next = self.lines.get(line + 1);
        next.map_or(self.text.len(), |next| next - 1)
    }

    /// Opens the parts that hide a range of bytes. Returns whether there were any.
    pub fn reveal(&mut self, range: &Range<usize>) -> bool {
        let mut is_new = false;
        for place in [range.start, range.end] {
            let line = line_at(&self.lines, place);
            if self.folds.gap_around(line).is_some() {
                self.folds.reveal(&self.parts, line);
                self.folds_changed();
                is_new = true;
            }
        }
        is_new
    }

    /// Hides the folded lines of a text. The editor calls it for every text that it draws.
    pub fn layout(&mut self, text: &str, galley: Arc<Galley>) -> Arc<Galley> {
        self.follow(text);
        if self.folds.is_empty() {
            return galley;
        }
        if let Some((from, folded)) = &self.drawn
            && Arc::ptr_eq(from, &galley)
        {
            return folded.clone();
        }
        let folded = Arc::new(without_hidden(&galley, &self.folds));
        self.drawn = Some((galley, folded.clone()));
        folded
    }

    /// Call it after the editor was drawn. The cursor is never in a hidden line: a change
    /// there opens the part, and the arrow keys jump over it.
    pub fn follow_cursor(&mut self, ui: &Ui, editor: &Response, text: &str, drawn: Drawn) {
        self.follow(text);
        let state = TextEdit::load_state(ui.ctx(), editor.id);
        let Some(mut state) = state.filter(|_| editor.has_focus()) else {
            return;
        };
        let Some(mut range) = state.cursor.char_range() else {
            return;
        };
        let before = std::mem::replace(&mut self.cursor, range.primary.index.0);
        if self.folds.is_empty() {
            return;
        }
        let primary = byte_index(text, range.primary);
        if editor.changed() {
            if self.reveal(&(primary..primary)) {
                ui.ctx().request_repaint();
            }
            return;
        }

        let hidden = |place: usize| self.folds.gap_around(line_at(&self.lines, place));
        let character = |place: usize| CCursor::new(text[..place].chars().count());
        let is_selection = range.primary.index != range.secondary.index;
        // Such as after Ctrl+A. The end of the text can only be selected there.
        let is_end = |place: usize| is_selection && place == text.len();
        let mut is_moved = false;
        if let Some((first, last)) = hidden(primary).filter(|_| !is_end(primary)) {
            let next = self.lines.get(last + 1);
            let next = next.filter(|_| range.primary.index.0 > before);
            let place = next.copied().unwrap_or_else(|| self.end_of_line(first));
            let mut target = character(place);
            if let Some(x) = range.h_pos {
                let y = drawn.galley.pos_from_cursor(target).center().y;
                target = drawn.galley.cursor_from_pos(Vec2::new(x, y));
            }
            if range.primary.index.0 != before {
                let rect = drawn.galley.pos_from_cursor(target);
                ui.scroll_to_rect(rect.translate(drawn.position.to_vec2()), None);
            }
            if !is_selection {
                range.secondary = target;
            }
            range.primary = target;
            is_moved = true;
        }
        let secondary = byte_index(text, range.secondary);
        if let Some((first, _)) = hidden(secondary).filter(|_| !is_end(secondary)) {
            range.secondary = character(self.end_of_line(first));
            is_moved = true;
        }
        if is_moved {
            self.cursor = range.primary.index.0;
            state.cursor.set_char_range(Some(range));
            TextEdit::store_state(ui.ctx(), editor.id, state);
            ui.ctx().request_repaint();
        }
    }

    /// Draws the arrows, and what is left of the folded parts.
    pub fn arrows(&mut self, ui: &Ui, editor: &Response, lines: &[VisibleLine], font: &FontId) {
        let edge = ui.clip_rect().top();
        if !self.keeps_top
            && let Some(first) = lines.first()
        {
            self.top = (first.index, edge - first.top);
        }
        let mut toggled = None;
        let mut takes_focus = self.takes_focus(ui, editor);
        for line in lines {
            let Some(index) = part_at(&self.parts, line.index) else {
                continue;
            };
            let is_folded = self.folds.is_folded(index);
            if is_folded {
                let summary = self.parts[index].summary();
                let color = ui.visuals().weak_text_color();
                let galley = ui.painter().layout_no_wrap(summary, font.clone(), color);
                ui.painter().galley(line.end, galley, color);
            }
            let size = Vec2::new(GUTTER_PADDING + ARROW_WIDTH, line.height);
            let place = Pos2::new(line.left - size.x, line.top);
            let rect = Rect::from_min_size(place, size);
            let name = format!("line {} of the body", line.index + 1);
            let arrow = arrow_button(ui, ui.painter(), editor.id, rect, &name, is_folded);
            if std::mem::take(&mut takes_focus) {
                arrow.request_focus();
            }
            if arrow.clicked() {
                toggled = Some(index);
            }
        }
        if let Some(index) = toggled {
            self.folds.toggle(&self.parts, index);
            self.folds_changed();
            // A click with the mouse takes the focus away, and with it the keys.
            if ui.memory(|memory| memory.focused().is_none()) {
                editor.request_focus();
            }
            ui.ctx().request_repaint();
        }
    }

    /// The editor needs Tab for itself, so Escape leads out of it. After that, egui would start
    /// at the top of the window again, and never get to the arrows.
    fn takes_focus(&mut self, ui: &Ui, editor: &Response) -> bool {
        let (escape, tab) = ui.input(|input| {
            let tab = input.key_pressed(Key::Tab) && input.modifiers.is_none();
            (input.key_pressed(Key::Escape), tab)
        });
        if editor.lost_focus() && escape {
            self.was_left = true;
        } else if self.was_left && tab {
            self.was_left = false;
            return true;
        } else if ui.memory(|memory| memory.focused().is_some()) {
            self.was_left = false;
        }
        false
    }

    /// Scrolls to the line that was at the top before all parts were folded or opened.
    pub fn keep_top(&mut self, ui: &Ui, drawn: Drawn) {
        if !std::mem::take(&mut self.keeps_top) {
            return;
        }
        let (line, above) = self.top;
        let (shown, above) = match self.folds.gap_around(line) {
            Some((first, _)) => (first, 0.0),
            None => (line, above),
        };
        let start = self.lines.get(shown).copied().unwrap_or(self.text.len());
        let cursor = CCursor::new(self.text[..start].chars().count());
        let row = drawn.galley.pos_from_cursor(cursor);
        let top = drawn.position.y + row.top() + above;
        let rect = Rect::from_min_size(Pos2::new(drawn.position.x, top), ui.clip_rect().size());
        ui.scroll_to_rect_animation(rect, Some(Align::Min), ScrollAnimation::none());
        ui.ctx()
            .request_discard("the top line of a folded text stays");
    }

    /// Whether a line, or one that is folded into it, is the given one. Both start at 0.
    pub fn has_line(&self, shown: usize, line: usize) -> bool {
        let hidden = self.folds.gap_around(line);
        hidden.map_or(line, |(first, _)| first) == shown
    }
}

/// The text of an editor as it was drawn, with its place.
#[derive(Clone, Copy)]
pub struct Drawn<'a> {
    pub galley: &'a Galley,
    pub position: Pos2,
}

fn line_starts(text: &str) -> Vec<usize> {
    let breaks = text.bytes().enumerate().filter(|(_, byte)| *byte == b'\n');
    std::iter::once(0)
        .chain(breaks.map(|(index, _)| index + 1))
        .collect()
}

fn line_at(lines: &[usize], place: usize) -> usize {
    lines.partition_point(|start| *start <= place) - 1
}

/// The bytes of the old text that are not in the new one, or where something was added.
fn changed_range(old: &str, new: &str) -> Range<usize> {
    let same = |(a, b): &(u8, u8)| a == b;
    let before = old.bytes().zip(new.bytes()).take_while(same).count();
    let rest = old.len().min(new.len()) - before;
    let ends = old.bytes().rev().zip(new.bytes().rev());
    let after = ends.take(rest).take_while(same).count();
    before..old.len() - after
}

/// Hidden rows keep their characters, because the places of the cursor are counted with them.
fn without_hidden(galley: &Galley, folds: &Folds) -> Galley {
    let mut folded = galley.clone();
    folded.mesh_bounds = Rect::NOTHING;
    (folded.num_vertices, folded.num_indices) = (0, 0);
    let mut gaps = folds.gaps().peekable();
    let mut blank = None;
    let (mut line, mut bottom, mut removed) = (0, 0.0, 0.0);
    for row in &mut folded.rows {
        while gaps.next_if(|(_, last)| *last < line).is_some() {}
        if gaps.peek().is_some_and(|(first, _)| *first < line) {
            removed = row.max_y() - bottom;
            row.pos.y = bottom;
            row.row = Arc::new(hide(row, &mut blank));
        } else {
            row.pos.y -= removed;
            bottom = row.max_y();
            let mesh = &row.visuals.mesh;
            folded.num_vertices += mesh.vertices.len();
            folded.num_indices += mesh.indices.len();
            folded.mesh_bounds |= row.visuals.mesh_bounds.translate(row.pos.to_vec2());
        }
        line += usize::from(row.ends_with_newline);
    }
    folded.rect.max.y = bottom;
    folded
}

fn hide(row: &PlacedRow, blank: &mut Option<Row>) -> Row {
    let blank = blank.get_or_insert_with(|| {
        let mut blank = Row::clone(&row.row);
        blank.glyphs = Vec::new();
        blank.size = Vec2::ZERO;
        blank.visuals = RowVisuals::default();
        blank
    });
    let mut hidden = blank.clone();
    hidden.glyphs.clone_from(&row.glyphs);
    for glyph in &mut hidden.glyphs {
        // A selection colors the vertices, and there are none.
        glyph.first_vertex = 0;
    }
    hidden
}
