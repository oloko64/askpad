//! Finds text in the body of a request.
//!
//! A search gives byte offsets, but egui counts characters. Both are kept, and only
//! change with the text, because a body can be large.

use std::ops::Range;

use eframe::egui::{
    Align, Color32, Context, CornerRadius, Galley, Id, Memory, Pos2, Rect, Shape, TextEdit, Ui,
    Vec2,
    style::ScrollAnimation,
    text::{CCursor, CCursorRange, CharIndex},
};

use crate::{
    fields::{byte_index, cursor},
    matches::Matches,
    response_panel::{Bar, Searched, search_bar},
    viewer::Viewer,
};

const BAR_NAME: &str = "Find in the body";

/// The search in the editors of a request. Editors are told apart by their names.
#[derive(Default)]
pub struct BodySearch {
    /// The editor that was used last, and what had the focus: the editor or its search bar.
    last: Option<(&'static str, Id)>,
    open: Option<Open>,
    /// The editor that gets the focus in the next frame. In the same frame, it would also get
    /// the key that closed the bar.
    returns_to: Option<&'static str>,
}

struct Open {
    editor: &'static str,
    typed: String,
    take_focus: bool,
    matches: Found,
}

impl BodySearch {
    /// Opens the search if the cursor is in an editor or in its search bar. Returns whether it
    /// was.
    pub fn open_at_cursor(&mut self, ctx: &Context) -> bool {
        let focused = ctx.memory(Memory::focused);
        match self.last {
            Some((editor, id)) if focused == Some(id) => {
                self.open_in(editor);
                true
            }
            _ => false,
        }
    }

    /// Opens the search in the one of these editors that was used last, or in the first one.
    pub fn open(&mut self, editors: &[&'static str]) {
        let last = self.last.map(|(editor, _)| editor);
        let last = last.filter(|editor| editors.contains(editor));
        if let Some(editor) = last.or(editors.first().copied()) {
            self.open_in(editor);
        }
    }

    fn open_in(&mut self, editor: &'static str) {
        let open = self.open.take_if(|open| open.editor == editor);
        let mut open = open.unwrap_or_else(|| Open {
            editor,
            typed: String::new(),
            take_focus: true,
            matches: Found::default(),
        });
        open.take_focus = true;
        self.open = Some(open);
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    /// Shows the bar above an editor, if it is open there. `id` is the one of the editor.
    /// Returns whether the editor got the focus back.
    pub fn bar(&mut self, ui: &mut Ui, editor: &'static str, id: Id, text: &str) -> bool {
        let returns = self.returns_to.take_if(|name| *name == editor).is_some();
        if returns {
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        let Some(open) = self.open.as_mut().filter(|open| open.editor == editor) else {
            return returns;
        };
        let mut searched = InEditor {
            matches: &mut open.matches,
            text,
            ctx: ui.ctx().clone(),
            id,
        };
        let focus = std::mem::take(&mut open.take_focus);
        let bar = search_bar(ui, &mut open.typed, &mut searched, BAR_NAME, focus);
        if bar.is_open {
            self.keep_focus(ui, editor, &bar);
            return returns;
        }
        if let Some(found) = open.matches.current() {
            set_cursor(ui.ctx(), id, found.end);
        }
        self.close();
        self.returns_to = Some(editor);
        ui.ctx().request_repaint();
        returns
    }

    /// Shows the bar above the folded view of an editor, if it is open there. Returns whether
    /// it was closed.
    pub fn view_bar(&mut self, ui: &mut Ui, editor: &'static str, viewer: &mut Viewer) -> bool {
        let Some(open) = self.open.as_mut().filter(|open| open.editor == editor) else {
            viewer.find("");
            return false;
        };
        let focus = std::mem::take(&mut open.take_focus);
        let bar = search_bar(ui, &mut open.typed, viewer, BAR_NAME, focus);
        if bar.is_open {
            self.keep_focus(ui, editor, &bar);
        } else {
            self.close();
        }
        !bar.is_open
    }

    fn keep_focus(&mut self, ui: &Ui, editor: &'static str, bar: &Bar) {
        // A click with the mouse takes the focus away, and with it the keys.
        if bar.clicked && ui.memory(|memory| memory.focused().is_none()) {
            ui.memory_mut(|memory| memory.request_focus(bar.field));
        }
        if bar.has_focus || bar.clicked {
            self.remember(ui, editor);
        }
    }

    /// The byte where the current match of an editor starts.
    pub fn place(&self, editor: &str) -> Option<usize> {
        let open = self.open.as_ref().filter(|open| open.editor == editor)?;
        Some(open.matches.matches.current()?.start)
    }

    /// Goes from the folded view back to the editor, with the cursor at a byte of the text.
    pub fn return_to(
        &mut self,
        ctx: &Context,
        editor: &'static str,
        id: Id,
        text: &str,
        place: Option<usize>,
    ) {
        if let Some(place) = place {
            set_cursor(ctx, id, text[..place].chars().count());
            if let Some(open) = self.open.as_mut().filter(|open| open.editor == editor) {
                open.matches.find(&open.typed, text, place);
                // The cursor is what must be visible.
                open.matches.matches.reveal = false;
            }
        }
        self.returns_to = Some(editor);
        ctx.request_repaint();
    }

    /// Call it when a part of this editor has the focus.
    pub fn remember(&mut self, ui: &Ui, editor: &'static str) {
        if let Some(focused) = ui.memory(Memory::focused) {
            self.last = Some((editor, focused));
        }
    }

    /// The marks behind the text. Call it after the editor was drawn, because the text can be
    /// a new one.
    pub fn marks(
        &mut self,
        ui: &Ui,
        editor: &str,
        text: &str,
        galley: &Galley,
        position: Pos2,
    ) -> Vec<Shape> {
        let Some(open) = self.open.as_mut().filter(|open| open.editor == editor) else {
            return Vec::new();
        };
        let matches = &mut open.matches;
        if matches.follow(text) {
            // The bar was drawn with the old count.
            ui.ctx().request_repaint();
        }
        if std::mem::take(&mut matches.matches.reveal)
            && let Some(found) = matches.current()
        {
            scroll_to(ui, galley, position, found.start);
        }
        matches.marks(ui, galley, position)
    }
}

fn set_cursor(ctx: &Context, id: Id, character: usize) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    let cursor = CCursorRange::one(CCursor::new(character));
    state.cursor.set_char_range(Some(cursor));
    TextEdit::store_state(ctx, id, state);
}

/// Scrolls to a character if it is not visible.
pub fn scroll_to(ui: &Ui, galley: &Galley, position: Pos2, character: usize) {
    let place = galley.pos_from_cursor(CCursor::new(character));
    let place = place.translate(position.to_vec2());
    let visible = ui.clip_rect().y_range();
    if place.top() < visible.min || place.bottom() > visible.max {
        ui.scroll_to_rect_animation(place, Some(Align::Center), ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
}

/// The matches together with the text of an editor.
struct InEditor<'a> {
    matches: &'a mut Found,
    text: &'a str,
    ctx: Context,
    id: Id,
}

impl Searched for InEditor<'_> {
    fn find(&mut self, needle: &str) {
        if self.matches.matches.needle() == needle {
            self.matches.follow(self.text);
            return;
        }
        let cursor = cursor(&self.ctx, self.id);
        let cursor = cursor.map_or(0, |cursor| byte_index(self.text, cursor));
        self.matches.find(needle, self.text, cursor);
    }

    fn step(&mut self, forward: bool) {
        self.matches.matches.step(forward);
    }

    fn position(&self) -> String {
        self.matches.matches.position()
    }
}

/// The matches in the text of an editor.
#[derive(Default)]
struct Found {
    matches: Matches,
    /// The text that was searched.
    text: String,
    /// The places of the matches, counted in characters.
    characters: Vec<Range<usize>>,
}

impl Found {
    /// Goes to the first match after the cursor, or to the first one of the text.
    fn find(&mut self, needle: &str, text: &str, cursor: usize) {
        self.matches.find(needle, text, cursor);
        self.take_places(text);
    }

    /// Searches again if the text is a new one, and stays at the same match, or at the next one
    /// if it is gone. Returns whether the text is new.
    fn follow(&mut self, text: &str) -> bool {
        if self.matches.needle().is_empty() || self.text == text {
            return false;
        }
        let count = self.characters.len();
        let current = self.matches.current();
        let place = current.map(|found| moved(&self.text, text, &found));
        self.matches.search(text);
        self.take_places(text);
        match place {
            // Such as the same text with other spaces.
            Some(Err(_)) if self.characters.len() == count => {}
            Some(Ok(place) | Err(place)) => self.matches.select(place),
            None => self.matches.select(0),
        }
        true
    }

    fn take_places(&mut self, text: &str) {
        text.clone_into(&mut self.text);
        let (mut at, mut count) = (0, 0);
        let mut characters_before = |offset: usize| {
            count += text[at..offset].chars().count();
            at = offset;
            count
        };
        let places = self.matches.places().iter();
        let places = places
            .map(|found| characters_before(found.start)..characters_before(found.end))
            .collect();
        self.characters = places;
    }

    /// The current match in characters.
    fn current(&self) -> Option<Range<usize>> {
        self.characters.get(self.matches.index()).cloned()
    }

    fn marks(&self, ui: &Ui, galley: &Galley, position: Pos2) -> Vec<Shape> {
        let mut marks = Vec::new();
        if self.characters.is_empty() {
            return marks;
        }
        let visible = ui.clip_rect().y_range();
        let mut start = 0;
        for row in &galley.rows {
            let origin = position + row.pos.to_vec2();
            if origin.y > visible.max {
                break;
            }
            let end = start + row.glyphs.len();
            let next = start + row.char_count_including_newline().0;
            if origin.y + row.height() >= visible.min {
                let from = self.characters.partition_point(|found| found.end <= start);
                for (index, found) in self.characters.iter().enumerate().skip(from) {
                    if found.start >= next {
                        break;
                    }
                    let x_of = |at: usize| row.x_offset(CharIndex(at - start));
                    let left = x_of(found.start.max(start));
                    let right = x_of(found.end.min(end));
                    marks.push(mark(
                        Rect::from_min_max(
                            origin + Vec2::new(left, 0.0),
                            origin + Vec2::new(right, row.height()),
                        ),
                        self.matches.color(ui, index),
                    ));
                }
            }
            start = next;
        }
        marks
    }
}

fn mark(rect: Rect, color: Color32) -> Shape {
    Shape::rect_filled(rect, CornerRadius::ZERO, color)
}

/// Where a place of the old text starts in the new one. If it is in the part that changed, the
/// error is the start of what is left.
fn moved(old: &str, new: &str, place: &Range<usize>) -> Result<usize, usize> {
    let same = |(a, b): &(u8, u8)| a == b;
    let before = old.bytes().zip(new.bytes()).take_while(same).count();
    if place.end <= before {
        return Ok(place.start);
    }
    let rest = old.len().min(new.len()) - before;
    let ends = old.bytes().rev().zip(new.bytes().rev());
    let after = ends.take(rest).take_while(same).count();
    if place.start >= old.len() - after {
        Ok(place.start + new.len() - old.len())
    } else {
        Err(place.start.min(before))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(needle: &str, text: &str, cursor: usize) -> Found {
        let mut matches = Found::default();
        matches.find(needle, text, cursor);
        matches
    }

    #[test]
    fn a_search_starts_at_the_cursor_and_goes_around() {
        let mut matches = search("ab", "ab AB ab", 1);
        assert_eq!(matches.matches.position(), "2 of 3");
        matches.matches.step(true);
        matches.matches.step(true);
        assert_eq!(matches.matches.position(), "1 of 3");
        matches.matches.step(false);
        assert_eq!(matches.matches.position(), "3 of 3");
        assert_eq!(search("ab", "ab AB x", 6).matches.position(), "1 of 2");

        let mut nothing = search("z", "ab", 0);
        nothing.matches.step(true);
        assert_eq!(nothing.matches.position(), "Not found");
        assert_eq!(nothing.current(), None);
    }

    #[test]
    fn matches_are_counted_in_characters() {
        let matches = search("ü", "👩‍💻ä ü\r\nÜ", 0);
        assert_eq!(matches.characters, [5..6, 8..9]);
    }

    #[test]
    fn a_change_of_the_text_keeps_the_match() {
        let mut matches = search("ab", "ab ab ab", 3);
        assert!(!matches.follow("ab ab ab"));
        for (text, position) in [
            ("ab x ab ab", "2 of 3"),
            ("ab ab x ab ab", "3 of 4"),
            ("ab ab x ab ab ab", "3 of 5"),
            // Without the match, the next one is the current one.
            ("ab ab x a ab ab", "3 of 4"),
            ("ab  ab  x  a  ab  ab", "3 of 4"),
            ("ab", "1 of 1"),
            ("", "Not found"),
            ("ab", "1 of 1"),
        ] {
            assert!(matches.follow(text));
            assert_eq!(matches.matches.position(), position, "{text}");
        }
    }
}
