//! Says what askpad is, and looks for a newer version after a click.

use std::env::consts::{ARCH, OS};

use askpad_core::{VERSION, http::SendId, updates::Version};
use eframe::egui::{
    Align, Button, ColorImage, Context, Grid, Id, Image, Layout, Modal, TextureHandle,
    TextureOptions, Ui,
};

use crate::{ICON, theme};

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const ISSUES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/issues");
const ICON_SIZE: f32 = 64.0;

pub enum Check {
    NotStarted,
    Running(SendId),
    /// With the version, if there is a newer one.
    Done(Result<Option<Version>, String>),
}

pub struct AboutWindow {
    icon: Option<TextureHandle>,
    pub check: Check,
}

pub enum Outcome {
    Check,
    Close,
}

impl AboutWindow {
    pub fn new(ctx: &Context) -> Self {
        let icon = eframe::icon_data::from_png_bytes(ICON).ok().map(|icon| {
            let size = [icon.width as usize, icon.height as usize];
            let image = ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
            let options = TextureOptions {
                mipmap_mode: Some(TextureOptions::LINEAR.minification),
                ..TextureOptions::LINEAR
            };
            ctx.load_texture("icon", image, options)
        });
        Self {
            icon,
            check: Check::NotStarted,
        }
    }

    pub fn show(&self, ctx: &Context) -> Option<Outcome> {
        let mut outcome = None;
        let response = Modal::new(Id::unique("about")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                if let Some(icon) = &self.icon {
                    ui.add(Image::new(icon).fit_to_exact_size([ICON_SIZE; 2].into()));
                    ui.add_space(6.0);
                }
                ui.vertical(|ui| {
                    ui.add_space(6.0);
                    ui.heading("askpad");
                    ui.label(format!("Version {VERSION}"));
                });
            });
            ui.add_space(8.0);
            ui.label("A small desktop API client for HTTP, GraphQL and WebSocket.");
            ui.add_space(8.0);
            Grid::new("facts").num_columns(2).show(ui, |ui| {
                ui.weak("System");
                ui.label(format!("{OS} {ARCH}"));
                ui.end_row();
                ui.weak("License");
                ui.label(env!("CARGO_PKG_LICENSE"));
                ui.end_row();
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.hyperlink_to("Source code", REPOSITORY)
                    .on_hover_text(REPOSITORY);
                ui.weak("·");
                ui.hyperlink_to("Report a problem", ISSUES)
                    .on_hover_text(ISSUES);
            });
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(4.0);
            if self.updates(ui) {
                outcome = Some(Outcome::Check);
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    outcome = Some(Outcome::Close);
                }
            });
        });
        outcome.or(response.should_close().then_some(Outcome::Close))
    }

    /// Returns whether a check should start.
    fn updates(&self, ui: &mut Ui) -> bool {
        let is_running = matches!(self.check, Check::Running(_));
        let button = ui
            .add_enabled(!is_running, Button::new("Check for updates"))
            .on_hover_text("Asks GitHub for the newest version. askpad never does this by itself.");
        match &self.check {
            Check::NotStarted => {}
            Check::Running(_) => {
                ui.weak("Checking…");
            }
            Check::Done(Ok(None)) => {
                ui.label("askpad is up to date.");
            }
            Check::Done(Ok(Some(version))) => {
                let page = version.page();
                ui.hyperlink_to(format!("Version {version} is available"), &page)
                    .on_hover_text(&page);
            }
            Check::Done(Err(error)) => {
                ui.colored_label(theme::error(ui.visuals().dark_mode), error);
            }
        }
        button.clicked()
    }
}
