//! Shows a request as code.

use std::sync::Arc;

use askpad_core::{
    codegen::{Language, export, with_certificate},
    document::{Document, Syntax},
    model::Request,
};
use eframe::egui::{self, Align, Button, Context, Id, Layout, RichText};

use crate::{tab, viewer::Viewer};

pub struct CodeWindow {
    request: Request,
    context: tab::Context,
    pub language: Language,
    with_values: bool,
    code: Result<Viewer, String>,
}

impl CodeWindow {
    pub fn new(request: Request, context: tab::Context, language: Language) -> Self {
        let mut window = Self {
            request,
            context,
            language,
            with_values: false,
            code: Err(String::new()),
        };
        window.update();
        window
    }

    fn update(&mut self) {
        if let Some(problem) = &self.context.problem {
            self.code = Err(problem.clone());
            return;
        }
        let source = self.context.token_source(&self.request);
        let token = source.and_then(|(source, _)| source.token());
        let token = token.filter(|token| !token.is_expired());
        let code = export(
            self.language,
            &self.request,
            self.context.collection.as_ref(),
            &self.context.scopes,
            self.with_values,
            token.as_ref().map(|token| token.access.as_str()),
        );
        let needs_certificate = self.context.needs_certificate(&self.request);
        let code = code.map(|code| {
            if needs_certificate {
                with_certificate(self.language, &code)
            } else {
                code
            }
        });
        self.code = code.map(|code| Viewer::new(Arc::new(Document::new(code, Syntax::Plain))));
    }
}

/// Shows the window. Returns whether it stays open.
pub fn show(ctx: &Context, window: &mut CodeWindow) -> bool {
    let mut open = true;
    let screen = ctx.content_rect().size();
    let response = egui::Modal::new(Id::unique("code")).show(ctx, |ui| {
        ui.set_width((screen.x - 80.0).min(780.0));
        ui.set_height((screen.y - 100.0).min(480.0));
        ui.horizontal(|ui| {
            let old = (window.language, window.with_values);
            for language in Language::ALL {
                ui.selectable_value(&mut window.language, language, language.label());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.checkbox(&mut window.with_values, "Fill in variables")
                    .on_hover_text("The code then contains secrets, such as tokens");
            });
            if old != (window.language, window.with_values) {
                window.update();
            }
        });
        egui::Panel::bottom("code-buttons")
            .frame(egui::Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Ok(viewer) = &window.code {
                        let button = Button::new(RichText::new("Copy code").strong())
                            .fill(ui.visuals().selection.bg_fill);
                        if ui.add(button).clicked() {
                            ui.copy_text(viewer.document().text().to_owned());
                            open = false;
                        }
                    }
                    open &= !ui.button("Close").clicked();
                });
            });
        match &mut window.code {
            Ok(viewer) => {
                egui::Frame::new()
                    .fill(ui.visuals().extreme_bg_color)
                    .corner_radius(4)
                    .inner_margin(egui::Margin::symmetric(0, 6))
                    .show(ui, |ui| {
                        viewer.ui(ui);
                    });
            }
            Err(error) => {
                ui.add_space(12.0);
                ui.colored_label(
                    crate::theme::warning(ui.visuals().dark_mode),
                    error.as_str(),
                );
            }
        }
    });
    open && !response.should_close()
}
