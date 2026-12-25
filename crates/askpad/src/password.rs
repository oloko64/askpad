//! The window for unlocking the secrets and for setting their password.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use askpad_core::{
    local::LocalStore,
    vault::{Error, MIN_PASSWORD_CHARS},
};
use eframe::egui::{
    self, Align, Button, Context, Id, Key, Layout, RichText, Spinner, TextEdit, Ui,
};
use zeroize::Zeroizing;

use crate::theme;

type Password = Zeroizing<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Unlock,
    Forgotten,
    Set,
    Change,
    Remove,
}

pub struct PasswordWindow {
    page: Page,
    /// Nothing is loaded yet, so the window cannot be closed without a choice.
    is_start: bool,
    current: Password,
    new: Password,
    repeated: Password,
    is_confirmed: bool,
    error: Option<String>,
    running: Option<Receiver<Finished>>,
    must_focus: bool,
}

struct Finished {
    store: LocalStore,
    error: Option<Error>,
}

pub enum Outcome {
    /// Use this from now on, and say this to the user.
    Changed(LocalStore, &'static str),
    /// The files are in a state that needs the password again.
    Failed(LocalStore, String),
    Unlocked(LocalStore),
    ContinueLocked,
    Quit,
    Close,
}

impl PasswordWindow {
    pub fn new(local: &LocalStore, is_start: bool) -> Self {
        Self::on(
            if local.is_locked() {
                Page::Unlock
            } else if local.has_password() {
                Page::Change
            } else {
                Page::Set
            },
            is_start,
        )
    }

    fn on(page: Page, is_start: bool) -> Self {
        Self {
            page,
            is_start,
            current: Password::default(),
            new: Password::default(),
            repeated: Password::default(),
            is_confirmed: false,
            error: None,
            running: None,
            must_focus: true,
        }
    }

    /// While this is true, nothing else may be saved.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    fn problem(&self) -> Option<String> {
        if self.new.chars().count() < MIN_PASSWORD_CHARS {
            return Some(format!("Use at least {MIN_PASSWORD_CHARS} characters"));
        }
        (self.new != self.repeated).then(|| "The two passwords are different".to_owned())
    }

    fn is_complete(&self) -> bool {
        match self.page {
            Page::Unlock | Page::Remove => !self.current.is_empty(),
            Page::Forgotten => self.is_confirmed,
            Page::Set => self.problem().is_none(),
            Page::Change => !self.current.is_empty() && self.problem().is_none(),
        }
    }

    fn start(&mut self, ctx: &Context, local: &LocalStore) {
        let (sender, receiver) = channel();
        let (page, store, ctx) = (self.page, local.clone(), ctx.clone());
        let (current, new) = (self.current.clone(), self.new.clone());
        std::thread::spawn(move || {
            let result = match page {
                Page::Unlock => store.unlock(&current).map_err(|error| (error, store)),
                Page::Set => store
                    .set_password(&new)
                    .map_err(|failed| (failed.error, failed.store)),
                Page::Remove => store
                    .remove_password(&current)
                    .map_err(|failed| (failed.error, failed.store)),
                Page::Change => match store.change_password(&current, &new) {
                    Ok(()) => Ok(store),
                    Err(error) => Err((error, store)),
                },
                Page::Forgotten => store
                    .forget_encrypted()
                    .map_err(|error| (Error::Other(error.to_string()), store)),
            };
            let (store, error) = match result {
                Ok(store) => (store, None),
                Err((error, store)) => (store, Some(error)),
            };
            if sender.send(Finished { store, error }).is_ok() {
                ctx.request_repaint();
            }
        });
        self.error = None;
        self.running = Some(receiver);
    }

    fn poll(&mut self, local: &LocalStore) -> Option<Outcome> {
        let finished = match self.running.as_ref()?.try_recv() {
            Ok(finished) => finished,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                self.running = None;
                self.error = Some("This did not work. Restart askpad".into());
                return None;
            }
        };
        self.running = None;
        if let Some(error) = finished.error {
            if finished.store.is_locked() && !local.is_locked() {
                return Some(Outcome::Failed(finished.store, error.to_string()));
            }
            self.error = Some(error.to_string());
            self.must_focus = true;
            return None;
        }
        let store = finished.store;
        Some(match self.page {
            Page::Unlock | Page::Forgotten => Outcome::Unlocked(store),
            Page::Set => Outcome::Changed(store, "Your secrets are encrypted now"),
            Page::Change => Outcome::Changed(store, "The password was changed"),
            Page::Remove => Outcome::Changed(store, "Your secrets are no longer encrypted"),
        })
    }

    fn title(&self) -> &'static str {
        match self.page {
            Page::Unlock => "Unlock your secrets",
            Page::Forgotten => "Forgot the password?",
            Page::Set => "Set a password for secrets",
            Page::Change => "Change the password",
            Page::Remove => "Remove the password",
        }
    }

    fn confirm_label(&self) -> &'static str {
        match self.page {
            Page::Unlock => "Unlock",
            Page::Forgotten => "Delete the encrypted data",
            Page::Set => "Set password",
            Page::Change => "Change password",
            Page::Remove => "Remove password",
        }
    }

    pub fn show(&mut self, ctx: &Context, local: &LocalStore) -> Option<Outcome> {
        if let Some(outcome) = self.poll(local) {
            return Some(outcome);
        }
        let mut outcome = None;
        let response = egui::Modal::new(Id::unique("password")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading(self.title());
            ui.add_space(6.0);
            let is_running = self.is_running();
            let mut submitted = false;
            ui.add_enabled_ui(!is_running, |ui| submitted = self.fields(ui));
            if let Some(error) = &self.error {
                ui.add_space(4.0);
                ui.colored_label(theme::error(ui.visuals().dark_mode), error);
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if is_running {
                    ui.add(Spinner::new());
                    ui.weak("Please wait");
                    return;
                }
                let label = RichText::new(self.confirm_label()).strong();
                let mut button = Button::new(label);
                if self.page != Page::Forgotten {
                    button = button.fill(ui.visuals().selection.bg_fill);
                }
                let is_complete = self.is_complete();
                let is_confirmed = ui.add_enabled(is_complete, button).clicked();
                if is_confirmed || (is_complete && submitted) {
                    self.start(ctx, local);
                }
                outcome = self.other_buttons(ui);
            });
        });
        if self.is_start || self.is_running() {
            return outcome;
        }
        // A click next to the window must not throw away what was typed.
        let escaped = response.should_close() && !response.backdrop_response.clicked();
        outcome.or(escaped.then_some(Outcome::Close))
    }

    fn other_buttons(&mut self, ui: &mut Ui) -> Option<Outcome> {
        match self.page {
            Page::Unlock if self.is_start => {
                if ui
                    .button("Continue without secrets")
                    .on_hover_text(
                        "Secrets, cookies, history and drafts are missing, \
                         and new ones are not saved.",
                    )
                    .clicked()
                {
                    return Some(Outcome::ContinueLocked);
                }
                if ui.button("Quit").clicked() {
                    return Some(Outcome::Quit);
                }
            }
            Page::Forgotten => {
                if ui.button("Back").clicked() {
                    *self = Self::on(Page::Unlock, self.is_start);
                }
            }
            Page::Remove => {
                if ui.button("Back").clicked() {
                    *self = Self::on(Page::Change, self.is_start);
                }
            }
            Page::Unlock | Page::Set | Page::Change => {
                if ui.button("Cancel").clicked() {
                    return Some(Outcome::Close);
                }
            }
        }
        None
    }

    /// Returns whether Enter was pressed in a field.
    fn fields(&mut self, ui: &mut Ui) -> bool {
        let mut focus = std::mem::take(&mut self.must_focus);
        let mut submitted = false;
        let mut field = |ui: &mut Ui, text: &mut Password, name: &str| {
            let response = ui
                .add(
                    TextEdit::singleline(&mut **text)
                        .password(true)
                        .hint_text(name)
                        .desired_width(f32::INFINITY)
                        .margin(egui::Margin::symmetric(7, 5)),
                )
                .accessible_name(name);
            if std::mem::take(&mut focus) {
                response.request_focus();
            }
            submitted |= response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
        };
        match self.page {
            Page::Unlock => {
                field(ui, &mut self.current, "Password");
                if !self.is_start {
                    ui.weak(
                        "Cookies and values from responses that arrived \
                         while the secrets were locked are dropped.",
                    );
                }
                if ui.link("Forgot password…").clicked() {
                    *self = Self::on(Page::Forgotten, self.is_start);
                }
            }
            Page::Forgotten => {
                ui.label(
                    "Nobody can restore the password. To use askpad without it, \
                     this data must be deleted:",
                );
                for item in [
                    "the values of secrets and values from responses",
                    "cookies and the history",
                    "open tabs and changes that are not saved in a collection",
                ] {
                    ui.label(format!("• {item}"));
                }
                ui.label("Your collections stay as they are.");
                ui.add_space(4.0);
                ui.checkbox(&mut self.is_confirmed, "Delete this data permanently");
            }
            Page::Set | Page::Change => {
                if self.page == Page::Change {
                    field(ui, &mut self.current, "Current password");
                } else {
                    ui.label(
                        "askpad encrypts secrets, cookies, the history and open tabs, \
                         and asks for the password when it starts.",
                    );
                    ui.add_space(4.0);
                }
                field(ui, &mut self.new, "New password");
                field(ui, &mut self.repeated, "Repeat the new password");
                if !self.new.is_empty()
                    && let Some(problem) = self.problem()
                {
                    ui.weak(problem);
                }
                ui.add_space(4.0);
                ui.colored_label(
                    theme::warning(ui.visuals().dark_mode),
                    "If you forget the password, your secrets are lost. Nobody can restore them.",
                );
                if self.page == Page::Set {
                    ui.weak(
                        "Files of collections are not encrypted. Older copies, for example \
                         in a backup, are not encrypted either.",
                    );
                } else if ui.link("Remove password…").clicked() {
                    *self = Self::on(Page::Remove, self.is_start);
                }
            }
            Page::Remove => {
                ui.label("Every program that runs as your user can read your secrets then.");
                field(ui, &mut self.current, "Current password");
            }
        }
        submitted
    }
}
