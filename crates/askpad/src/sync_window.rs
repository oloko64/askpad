//! The windows for connecting to a remote and for looking at changes before a push.

use askpad_core::sync::{
    leaks::{Finding, Place},
    repository::{Repository, Review},
};
use eframe::egui::{
    self, Align, Button, Context, Id, Layout, RichText, ScrollArea, TextEdit, Ui, Vec2,
};

use crate::{
    modals::count,
    sync_panel::{Job, Push},
    theme,
};

pub enum Window {
    Connect(ConnectWindow),
    Review(ReviewWindow),
}

pub enum Outcome {
    Close,
    Run(Job),
    /// Show where the value is.
    Open(Finding),
    MarkSecret(Finding),
}

impl Window {
    pub fn set_error(&mut self, error: Option<String>) {
        match self {
            Self::Connect(window) => window.error = error,
            Self::Review(window) => window.error = error,
        }
    }
}

pub struct ConnectWindow {
    address: String,
    has_repository: bool,
    error: Option<String>,
}

#[derive(Default)]
pub struct ReviewWindow {
    review: Option<Review>,
    message: String,
    name: String,
    email: String,
    error: Option<String>,
    size: Vec2,
}

fn field(ui: &mut Ui, label: &str, text: &mut String) {
    ui.label(label);
    let field = TextEdit::singleline(text)
        .desired_width(f32::INFINITY)
        .margin(egui::Margin::symmetric(7, 5));
    ui.add(field).accessible_name(label);
}

fn show_error(ui: &mut Ui, error: Option<&str>) {
    if let Some(error) = error {
        ui.add_space(4.0);
        ui.colored_label(theme::error(ui.visuals().dark_mode), error);
    }
}

impl ConnectWindow {
    pub fn new(has_repository: bool) -> Self {
        Self {
            address: String::new(),
            has_repository,
            error: None,
        }
    }

    pub fn show(&mut self, ctx: &Context, is_busy: bool) -> Option<Outcome> {
        let mut outcome = None;
        let (title, confirm, label) = if self.has_repository {
            ("Add a remote", "Add remote", "Address")
        } else {
            ("Start Git", "Start", "Address of the remote (optional)")
        };
        let response = egui::Modal::new(Id::unique("connect")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(title);
            ui.add_space(6.0);
            if !self.has_repository {
                ui.label(
                    "This creates a Git repository in your collections folder. \
                     Nothing is sent until you push.",
                );
                ui.add_space(4.0);
            }
            ui.add_enabled_ui(!is_busy, |ui| field(ui, label, &mut self.address));
            ui.weak(
                "Create an empty repository, for example on GitHub or GitLab, and copy its \
                 address here. If it has collections already, you can pull them.",
            );
            show_error(ui, self.error.as_deref());
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if is_busy {
                    ui.weak("Connecting…");
                    return;
                }
                let address = self.address.trim().to_owned();
                let is_complete = !self.has_repository || !address.is_empty();
                let button = Button::new(RichText::new(confirm).strong())
                    .fill(ui.visuals().selection.bg_fill);
                if ui.add_enabled(is_complete, button).clicked() {
                    self.error = None;
                    outcome = Some(Outcome::Run(if self.has_repository {
                        Job::AddRemote(address)
                    } else {
                        Job::Start(Some(address).filter(|address| !address.is_empty()))
                    }));
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(Outcome::Close);
                }
            });
        });
        let is_closed = response.should_close() && !is_busy;
        outcome.or(is_closed.then_some(Outcome::Close))
    }
}

impl ReviewWindow {
    pub fn set_review(&mut self, review: Review) {
        // The user may have changed it already.
        if self.message.trim().is_empty() {
            self.message.clone_from(&review.message);
        }
        self.review = Some(review);
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        repository: &Repository,
        unsaved: usize,
        is_locked: bool,
        is_busy: bool,
    ) -> Option<Outcome> {
        let mut outcome = None;
        let height = ctx.content_rect().height() - 220.0;
        let response = egui::Modal::new(Id::unique("review")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading("Push your changes");
            ui.weak(format!(
                "To {} on {}",
                repository.branch,
                repository.remote.as_deref().unwrap_or_default()
            ));
            ui.add_space(6.0);
            let is_ready = self.review.is_some();
            if is_ready {
                ScrollArea::vertical()
                    .max_height(height.max(120.0))
                    .show(ui, |ui| {
                        outcome = self.content(ui, repository, unsaved, is_locked, is_busy);
                    });
            }
            show_error(ui, self.error.as_deref());
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(chosen) = self.buttons(ui, repository, is_busy) {
                    outcome = Some(chosen);
                }
            });
        });
        // egui centers the window by its last size, so it would jump later.
        let size = response.response.rect.size();
        if std::mem::replace(&mut self.size, size) != size {
            ctx.request_repaint();
        }
        // A click next to the window must not throw the message away.
        let escaped = response.should_close() && !response.backdrop_response.clicked();
        outcome.or((escaped && !is_busy).then_some(Outcome::Close))
    }

    fn buttons(&mut self, ui: &mut Ui, repository: &Repository, is_busy: bool) -> Option<Outcome> {
        if is_busy {
            ui.weak("Please wait…");
            return None;
        }
        let mut outcome = None;
        if let Some(review) = &self.review {
            let has_identity = !self.name.trim().is_empty() && !self.email.trim().is_empty();
            let is_complete =
                !self.message.trim().is_empty() && (repository.has_identity || has_identity);
            // Never the highlighted choice if there may be secrets.
            let button = if review.findings.is_empty() {
                Button::new(RichText::new("Push now").strong()).fill(ui.visuals().selection.bg_fill)
            } else {
                Button::new("Push anyway")
            };
            if ui.add_enabled(is_complete, button).clicked() {
                let identity = (self.name.trim().to_owned(), self.email.trim().to_owned());
                self.error = None;
                outcome = Some(Outcome::Run(Job::Push(Push {
                    message: self.message.trim().to_owned(),
                    review: review.clone(),
                    identity: (!repository.has_identity).then_some(identity),
                })));
            }
        }
        if ui.button("Cancel").clicked() {
            outcome = Some(Outcome::Close);
        }
        outcome
    }

    fn content(
        &mut self,
        ui: &mut Ui,
        repository: &Repository,
        unsaved: usize,
        is_locked: bool,
        is_busy: bool,
    ) -> Option<Outcome> {
        let mut outcome = None;
        let warning = theme::warning(ui.visuals().dark_mode);
        let findings = self.review.iter().flat_map(|review| &review.findings);
        let mut findings = findings.peekable();
        if findings.peek().is_some() {
            ui.colored_label(
                warning,
                RichText::new("These values look like secrets").strong(),
            );
            ui.label(
                "Everyone who can read the repository could see them. Put them into a secret \
                 variable and use its name instead, such as {{token}}.",
            );
            for (index, finding) in findings.enumerate() {
                ui.push_id(index, |ui| {
                    if let Some(chosen) = finding_row(ui, finding, is_locked, is_busy) {
                        outcome = Some(chosen);
                    }
                });
            }
            ui.add_space(8.0);
        }
        if !repository.private.is_empty() {
            ui.colored_label(warning, "Git shares files that usually hold secrets:");
            files(ui, &repository.private);
            let button = Button::new("Stop sharing them");
            if ui
                .add_enabled(!is_busy, button)
                .on_hover_text("The files stay on this computer, and in older commits")
                .clicked()
            {
                outcome = Some(Outcome::Run(Job::StopSharing));
            }
            ui.add_space(8.0);
        }
        if !repository.changed.is_empty() {
            let title = count(repository.changed.len(), "changed file");
            section(ui, &title, &repository.changed);
        }
        if repository.ahead > 0 {
            let commits = count(repository.ahead, "commit");
            ui.label(format!("{commits} that you did not push yet"));
        }
        if unsaved > 0 {
            let requests = count(unsaved, "open request");
            ui.colored_label(
                warning,
                format!("{requests} with changes that are not saved, so they are not included"),
            );
        }
        if !repository.others.is_empty() {
            let title = format!("Not included ({})", repository.others.len());
            section(ui, &title, &repository.others);
        }
        if !repository.nested.is_empty() {
            let names = repository.nested.join(", ");
            ui.weak(format!(
                "Not included, since they have their own Git repository: {names}"
            ));
        }
        ui.add_space(8.0);
        ui.add_enabled_ui(!is_busy, |ui| {
            field(ui, "Message", &mut self.message);
            if !repository.has_identity {
                ui.add_space(4.0);
                ui.weak("Git puts your name and email address into every commit.");
                field(ui, "Your name", &mut self.name);
                field(ui, "Your email address", &mut self.email);
            }
        });
        outcome
    }
}

fn finding_row(ui: &mut Ui, finding: &Finding, is_locked: bool, is_busy: bool) -> Option<Outcome> {
    let mut outcome = None;
    ui.add_space(6.0);
    ui.strong(format!("{}: {}", finding.item, finding.field))
        .on_hover_text(&finding.path);
    ui.weak(format!("{} {}", finding.preview(), finding.reason));
    if finding.is_old {
        ui.label(
            "It is in a commit that was not pushed yet, so changing the file is not enough. \
             Remove that commit with a Git tool, or make the secret invalid.",
        );
        return None;
    }
    ui.horizontal(|ui| {
        let is_collection = finding.path.ends_with("/collection.json");
        let has_place = finding.place != Place::Elsewhere || is_collection;
        if has_place && ui.add_enabled(!is_busy, Button::new("Open")).clicked() {
            outcome = Some(Outcome::Open(finding.clone()));
        }
        if matches!(finding.place, Place::Variable { .. })
            && ui
                .add_enabled(!is_busy && !is_locked, Button::new("Mark as secret"))
                .on_hover_text("Its value stays on this computer and leaves the file")
                .on_disabled_hover_text("Unlock your secrets first")
                .clicked()
        {
            outcome = Some(Outcome::MarkSecret(finding.clone()));
        }
    });
    outcome
}

fn section(ui: &mut Ui, title: &str, paths: &[String]) {
    egui::CollapsingHeader::new(title)
        .id_salt(title)
        .show(ui, |ui| files(ui, paths));
}

fn files(ui: &mut Ui, paths: &[String]) {
    for path in paths {
        ui.weak(path);
    }
}
