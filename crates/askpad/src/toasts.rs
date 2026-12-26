//! Short messages in the corner of the window.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use askpad_core::{state::RequestValues, storage::Deleted};
use eframe::egui::{Align2, Area, Context, Frame, Id, Order, RichText, Vec2};

use crate::theme;

const VISIBLE: Duration = Duration::from_secs(5);

/// A deleted item that can be put back.
pub struct Undo {
    pub root: PathBuf,
    pub deleted: Deleted,
    /// They are only kept here, so that they are gone when the message is.
    pub secrets: RequestValues,
}

struct Toast {
    text: String,
    is_error: bool,
    undo: Option<Undo>,
    until: Instant,
}

#[derive(Default)]
pub struct Toasts(Vec<Toast>);

impl Toasts {
    pub fn info(&mut self, text: impl Into<String>) {
        self.push(text.into(), false, None);
    }

    pub fn undoable(&mut self, text: impl Into<String>, undo: Undo) {
        self.push(text.into(), false, Some(undo));
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push(text.into(), true, None);
    }

    /// For a text that takes longer to read.
    pub fn long(&mut self, text: impl Into<String>, is_error: bool) {
        self.push(text.into(), is_error, None);
        if let Some(toast) = self.0.last_mut() {
            toast.until += VISIBLE;
        }
    }

    fn push(&mut self, text: String, is_error: bool, undo: Option<Undo>) {
        let visible = if undo.is_some() { VISIBLE * 2 } else { VISIBLE };
        self.0.push(Toast {
            text,
            is_error,
            undo,
            until: Instant::now() + visible,
        });
    }

    /// Returns what the user wants to undo.
    pub fn show(&mut self, ctx: &Context) -> Option<Undo> {
        let now = Instant::now();
        self.0.retain(|toast| toast.until > now);
        let next = self.0.iter().map(|toast| toast.until).min()?;
        let mut undo = None;
        ctx.request_repaint_after(next - now);
        Area::new(Id::unique("toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::splat(-16.0))
            .show(ctx, |ui| {
                ui.set_max_width(420.0);
                let mut dismissed = None;
                for (index, toast) in self.0.iter().enumerate() {
                    let mut text = RichText::new(&toast.text);
                    if toast.is_error {
                        text = text.color(theme::error(ui.visuals().dark_mode));
                    }
                    let frame = Frame::popup(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(text);
                            toast.undo.is_some() && ui.button("Undo").clicked()
                        })
                        .inner
                    });
                    if frame.inner {
                        undo = Some(index);
                        continue;
                    }
                    // Undo must not be lost by a click next to the button.
                    if toast.undo.is_none()
                        && frame
                            .response
                            .interact(eframe::egui::Sense::click())
                            .clicked()
                    {
                        dismissed = Some(index);
                    }
                }
                if let Some(index) = dismissed
                    && undo.is_none()
                {
                    self.0.remove(index);
                }
            });
        self.0.remove(undo?).undo
    }
}
