//! Lists the cookies of a collection.

use std::sync::Arc;

use askpad_core::cookies::Jar;
use eframe::egui::{Align, Context, Grid, Id, Label, Layout, Modal, RichText, ScrollArea};

use crate::{
    fields::{DOTS, reveal_button},
    theme,
};

pub struct CookieWindow {
    pub jar: Arc<Jar>,
    pub collection: String,
}

/// Shows the window. Returns whether it stays open.
pub fn show(ctx: &Context, window: &CookieWindow) -> bool {
    let mut open = true;
    let screen = ctx.content_rect().size();
    let response = Modal::new(Id::unique("cookies")).show(ctx, |ui| {
        ui.set_width((screen.x - 80.0).min(700.0));
        ui.strong(format!("Cookies of {}", window.collection));
        ui.weak(
            "Servers set them. They are sent back to the same server and stay on this computer.",
        );
        ui.add_space(8.0);
        let cookies = window.jar.list();
        if cookies.is_empty() {
            ui.weak("No cookies yet");
        }
        ScrollArea::vertical()
            .max_height((screen.y - 220.0).max(100.0))
            .show(ui, |ui| {
                Grid::new("list")
                    .num_columns(6)
                    .striped(true)
                    .show(ui, |ui| {
                        for cookie in &cookies {
                            ui.label(&cookie.domain);
                            ui.weak(&cookie.path);
                            ui.label(
                                RichText::new(&cookie.name)
                                    .color(theme::variable(ui.visuals().dark_mode)),
                            );
                            let end = cookie.expires.and_then(|seconds| {
                                let time = jiff::Timestamp::from_second(seconds).ok()?;
                                let time = time.to_zoned(jiff::tz::TimeZone::system());
                                Some(time.strftime("%Y-%m-%d %H:%M").to_string())
                            });
                            let label = format!("{} of {}", cookie.name, cookie.domain);
                            let shown = reveal_button(ui, &label, &cookie.value);
                            let value = if shown { &*cookie.value } else { DOTS };
                            let end = end.map_or("No end date".into(), |end| format!("Ends {end}"));
                            ui.scope(|ui| {
                                ui.set_max_width(260.0);
                                ui.add(Label::new(RichText::new(value).monospace()).truncate())
                                    .on_hover_text(format!("{value}\n\n{end}"));
                            });
                            if ui
                                .small_button("Delete")
                                .on_hover_text(format!("Delete {}", cookie.name))
                                .clicked()
                            {
                                window.jar.remove(cookie);
                            }
                            ui.end_row();
                        }
                    });
            });
        ui.add_space(8.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            open &= !ui.button("Close").clicked();
            if !cookies.is_empty() && ui.button("Delete all").clicked() {
                window.jar.clear();
            }
        });
    });
    open && !response.should_close()
}
