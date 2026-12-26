//! A body with arrows for folding, in the place of its editor.
//!
//! An editor cannot hide lines, so this is only a view. It never changes the body, and it
//! follows every change that comes from somewhere else.

use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use askpad_core::document::{Document, Syntax};
use eframe::egui::{Frame, Key, Margin, Ui};

use crate::{
    body_search::BodySearch,
    fields::{Code, byte_index, cursor, editor_id},
    viewer::Viewer,
};

/// The parts of a longer text are found in the background.
const SLOW_BYTES: usize = 2_000_000;

#[derive(Default)]
pub struct FoldedBody {
    open: Option<Open>,
}

struct Open {
    editor: &'static str,
    view: View,
    /// Where the view starts, in bytes. `None` until it was drawn.
    place: Option<usize>,
    /// Gives the focus to the view in the next frame. In the same frame, it would also get the
    /// key that opened it.
    take_focus: bool,
    had_focus: bool,
    leaves: bool,
}

enum View {
    /// There is none for the text that the body has now.
    Missing,
    Running(Receiver<Document>),
    Ready(Box<Viewer>),
}

impl FoldedBody {
    /// Whether an editor shows its folded view.
    pub fn is_open(&self, editor: &str) -> bool {
        self.open.as_ref().is_some_and(|open| open.editor == editor)
    }

    /// Goes to the folded view, or back to the editor.
    pub fn toggle(&mut self, editor: &'static str) {
        match &mut self.open {
            Some(open) if open.editor == editor => open.leaves = true,
            _ => {
                self.open = Some(Open {
                    editor,
                    view: View::Missing,
                    place: None,
                    take_focus: true,
                    had_focus: false,
                    leaves: false,
                });
            }
        }
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    /// Closes the view unless it belongs to one of these editors.
    pub fn keep_only(&mut self, editors: &[&str]) {
        self.open.take_if(|open| !editors.contains(&open.editor));
    }

    /// Shows the view if it is open for this editor. Returns whether it is. Without a `syntax`,
    /// the text cannot be folded.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        text: &str,
        search: &mut BodySearch,
        code: Code,
        syntax: Option<Syntax>,
    ) -> bool {
        self.open
            .take_if(|open| open.editor == code.name && syntax.is_none());
        let open = self.open.as_mut().filter(|open| open.editor == code.name);
        let (Some(open), Some(syntax)) = (open, syntax) else {
            return false;
        };
        let id = editor_id(ui, code.name);
        let is_new = open.place.is_none();
        open.place.get_or_insert_with(|| {
            let cursor = || cursor(ui.ctx(), id).map(|cursor| byte_index(text, cursor));
            search.place(code.name).or_else(cursor).unwrap_or(0)
        });
        if is_new {
            ui.ctx().request_repaint();
        }
        open.follow(ui, text, syntax);
        open.ui(ui, search, code, is_new);
        if open.leaves {
            let place = match &open.view {
                View::Ready(viewer) => Some(viewer.visible_place()),
                _ => None,
            };
            search.return_to(ui.ctx(), code.name, id, text, place);
            self.close();
        }
        true
    }
}

impl Open {
    /// Makes a new view if the text is not the one that is shown.
    fn follow(&mut self, ui: &Ui, text: &str, syntax: Syntax) {
        if let View::Running(receiver) = &self.view {
            match receiver.try_recv() {
                Ok(document) if document.text() == text => self.view = self.ready(document),
                Err(TryRecvError::Empty) => return,
                _ => self.view = View::Missing,
            }
        }
        if let View::Ready(viewer) = &self.view {
            if viewer.document().text() == text {
                return;
            }
            self.place = Some(viewer.visible_place());
        }
        self.view = if text.len() < SLOW_BYTES {
            self.ready(Document::foldable(text.to_owned(), syntax))
        } else {
            let (sender, receiver) = mpsc::channel();
            let (text, context) = (text.to_owned(), ui.ctx().clone());
            thread::spawn(move || {
                // The view can be closed by now.
                let _ = sender.send(Document::foldable(text, syntax));
                context.request_repaint();
            });
            View::Running(receiver)
        };
    }

    fn ready(&self, document: Document) -> View {
        let mut viewer = Viewer::new(Arc::new(document));
        viewer.show(self.place.unwrap_or(0));
        View::Ready(Box::new(viewer))
    }

    fn ui(&mut self, ui: &mut Ui, search: &mut BodySearch, code: Code, is_new: bool) {
        let mut has_focus = false;
        let mut clicked = false;
        ui.horizontal_wrapped(|ui| {
            let mut button = |ui: &mut Ui, text: &str, name: &str| {
                let button = ui.button(text);
                has_focus |= button.has_focus();
                clicked |= button.clicked();
                button.accessible_name(name).clicked()
            };
            ui.weak("Read-only. Click to edit.");
            if let View::Ready(viewer) = &mut self.view {
                if !viewer.can_fold() {
                    ui.weak("Nothing to fold.");
                } else if button(ui, "Fold all", "Fold all of the body") {
                    viewer.fold_all();
                }
                if viewer.can_fold() && button(ui, "Unfold all", "Unfold all of the body") {
                    viewer.unfold_all();
                }
            }
            self.leaves |= button(ui, "Edit", "Edit the body");
        });
        let View::Ready(viewer) = &mut self.view else {
            ui.weak("Looking for the parts");
            return;
        };
        if !is_new && std::mem::take(&mut self.take_focus) {
            viewer.take_focus();
        }
        // A click with the mouse takes the focus away, and with it the keys.
        self.take_focus |= clicked && ui.memory(|memory| memory.focused().is_none());
        self.take_focus |= search.view_bar(ui, code.name, viewer);
        if self.take_focus {
            ui.ctx().request_repaint();
        }

        viewer.mark_line(code.problem);
        let response = Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .corner_radius(4)
            .inner_margin(Margin::symmetric(0, 6))
            .show(ui, |ui| {
                ui.push_id((code.name, "folded"), |ui| viewer.ui(ui)).inner
            })
            .inner;
        has_focus |= viewer.has_focus();
        if has_focus {
            search.remember(ui, code.name);
        }
        // With Shift, a click selects text.
        let (escape, shift) =
            ui.input(|input| (input.key_pressed(Key::Escape), input.modifiers.shift));
        self.leaves |= response.clicked() && !shift || escape && self.had_focus;
        self.had_focus = has_focus;
    }
}
