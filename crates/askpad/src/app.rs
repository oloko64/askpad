//! Ties the panels, the HTTP engine and the dialogs together.

use std::path::PathBuf;

use askpad_core::{
    http::{Engine, Event},
    model::{Body, PartValue, Request},
    prepare::prepare,
};
use eframe::egui::{self, CentralPanel, Context, Frame, Key, Margin, Modifiers, Panel, Ui};

use crate::{
    dialogs::Dialogs,
    request_panel, response_panel,
    response_panel::Shown,
    tab::{ResponseState, Tab},
    theme,
    toasts::Toasts,
};

/// Below this width, the response goes under the request.
const SIDE_BY_SIDE_WIDTH: f32 = 820.0;

enum Purpose {
    BodyFile { tab: u64 },
    PartFile { tab: u64, part: usize },
    SaveBody { tab: u64 },
    Download { tab: u64 },
}

pub struct App {
    engine: Engine,
    dialogs: Dialogs<Purpose>,
    toasts: Toasts,
    tab: Tab,
}

impl App {
    pub fn new(ctx: &Context) -> std::io::Result<Self> {
        theme::install(ctx);
        let wake = ctx.clone();
        Ok(Self {
            engine: Engine::new(move || wake.request_repaint())?,
            dialogs: Dialogs::default(),
            toasts: Toasts::default(),
            tab: Tab::new(0, Request::default()),
        })
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        self.receive_responses();
        self.receive_paths();
        if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Enter)) {
            self.tab.send(&mut self.engine);
        }

        let frame = Frame::central_panel(ui.style()).inner_margin(Margin::same(10));
        CentralPanel::default().frame(frame).show(ui, |ui| {
            let action = request_panel::url_bar(ui, &mut self.tab);
            self.request_action(ui, action);
            ui.add_space(4.0);

            let frame = Frame::new();
            if ui.available_width() >= SIDE_BY_SIDE_WIDTH {
                let width = ui.available_width();
                Panel::right("response")
                    .resizable(true)
                    .default_size(width * 0.5)
                    .size_range(260.0..=(width - 300.0))
                    .frame(frame.inner_margin(Margin {
                        left: 10,
                        ..Margin::ZERO
                    }))
                    .show(ui, |ui| self.response(ui));
            } else {
                let height = ui.available_height();
                Panel::bottom("response-below")
                    .resizable(true)
                    .default_size(height * 0.55)
                    .size_range(100.0..=(height - 100.0).max(101.0))
                    .frame(frame.inner_margin(Margin {
                        top: 10,
                        ..Margin::ZERO
                    }))
                    .show(ui, |ui| self.response(ui));
            }
            CentralPanel::default()
                .frame(frame.inner_margin(Margin {
                    right: 10,
                    ..Margin::ZERO
                }))
                .show(ui, |ui| {
                    let action = request_panel::sections(ui, &mut self.tab);
                    self.request_action(ui, action);
                });
        });
        self.toasts.show(ui.ctx());
    }

    fn response(&mut self, ui: &mut Ui) {
        let tab = self.tab.id;
        match response_panel::ui(ui, &mut self.tab) {
            Some(response_panel::Action::Save) => {
                self.choose_target(ui, Purpose::SaveBody { tab });
            }
            Some(response_panel::Action::Download) => {
                self.choose_target(ui, Purpose::Download { tab });
            }
            None => {}
        }
    }

    fn choose_target(&mut self, ui: &Ui, purpose: Purpose) {
        if let ResponseState::Done(shown) = &self.tab.response {
            let name = shown.response.suggested_file_name();
            self.dialogs.save_file(ui.ctx(), purpose, &name);
        }
    }

    fn request_action(&mut self, ui: &Ui, action: Option<request_panel::Action>) {
        let tab = self.tab.id;
        match action {
            Some(request_panel::Action::Send) => self.tab.send(&mut self.engine),
            Some(request_panel::Action::Cancel) => self.tab.cancel(&mut self.engine),
            Some(request_panel::Action::ChooseBodyFile) => {
                self.dialogs.pick_file(ui.ctx(), Purpose::BodyFile { tab });
            }
            Some(request_panel::Action::ChoosePartFile(part)) => {
                self.dialogs
                    .pick_file(ui.ctx(), Purpose::PartFile { tab, part });
            }
            None => {}
        }
    }

    fn receive_responses(&mut self) {
        while let Some(event) = self.engine.poll() {
            match event {
                Event::Finished { id, result } => {
                    if matches!(self.tab.response, ResponseState::Loading { id: current, .. } if current == id)
                    {
                        self.tab.response = match result {
                            Ok(response) => ResponseState::Done(Box::new(Shown::new(*response))),
                            Err(error) => ResponseState::Failed(error),
                        };
                    }
                }
                Event::Downloaded { id, result } => {
                    if self.tab.download == Some(id) {
                        self.tab.download = None;
                    }
                    match result {
                        Ok(bytes) => self
                            .toasts
                            .info(format!("Saved {}", response_panel::size(bytes))),
                        Err(error) => self.toasts.error(error),
                    }
                }
            }
        }
    }

    fn receive_paths(&mut self) {
        for (purpose, path) in self.dialogs.poll() {
            match purpose {
                Purpose::BodyFile { tab } if tab == self.tab.id => {
                    if let Body::File { path: target, .. } = &mut self.tab.request.body {
                        *target = path.display().to_string();
                    }
                }
                Purpose::PartFile { tab, part } if tab == self.tab.id => {
                    if let Body::Multipart { parts } = &mut self.tab.request.body
                        && let Some(part) = parts.get_mut(part)
                    {
                        part.value = PartValue::File(path.display().to_string());
                    }
                }
                Purpose::SaveBody { tab } if tab == self.tab.id => self.save_body(&path),
                Purpose::Download { tab } if tab == self.tab.id => self.download(path),
                _ => {}
            }
        }
    }

    fn save_body(&mut self, path: &PathBuf) {
        let ResponseState::Done(shown) = &self.tab.response else {
            return;
        };
        match std::fs::write(path, shown.response.body.bytes.as_slice()) {
            Ok(()) => self.toasts.info(format!("Saved to {}", path.display())),
            Err(error) => self
                .toasts
                .error(format!("Could not write {}: {error}", path.display())),
        }
    }

    fn download(&mut self, path: PathBuf) {
        match prepare(&self.tab.request) {
            Ok(request) => self.tab.download = Some(self.engine.download(request, path)),
            Err(error) => self.toasts.error(error),
        }
    }

    pub fn request_mut(&mut self) -> &mut Request {
        &mut self.tab.request
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        App::ui(self, ui);
    }
}
