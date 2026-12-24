//! Short messages in the corner of the window.

use std::time::{Duration, Instant};

use eframe::egui::{Align2, Area, Context, Frame, Id, Order, RichText, Vec2};

use crate::theme;

const VISIBLE: Duration = Duration::from_secs(5);

struct Toast {
    text: String,
    is_error: bool,
    until: Instant,
}

#[derive(Default)]
pub struct Toasts(Vec<Toast>);

impl Toasts {
    pub fn info(&mut self, text: impl Into<String>) {
        self.push(text.into(), false);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push(text.into(), true);
    }

    fn push(&mut self, text: String, is_error: bool) {
        self.0.push(Toast {
            text,
            is_error,
            until: Instant::now() + VISIBLE,
        });
    }

    pub fn show(&mut self, ctx: &Context) {
        let now = Instant::now();
        self.0.retain(|toast| toast.until > now);
        let Some(next) = self.0.iter().map(|toast| toast.until).min() else {
            return;
        };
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
                    let frame = Frame::popup(ui.style()).show(ui, |ui| ui.label(text));
                    if frame
                        .response
                        .interact(eframe::egui::Sense::click())
                        .clicked()
                    {
                        dismissed = Some(index);
                    }
                }
                if let Some(index) = dismissed {
                    self.0.remove(index);
                }
            });
    }
}
