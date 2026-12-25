//! The window that opens the encrypted secrets and changes what protects them.

use std::{
    fmt,
    sync::mpsc::{Receiver, TryRecvError, channel},
    time::{Duration, Instant},
};

use askpad_core::{
    key_store::Failure,
    local::{Failed, LocalStore, Note, Opened, Protection},
    vault::{Error, password_problem},
};
use eframe::egui::{
    self, Align, Button, Context, Id, Key, Layout, RichText, Spinner, TextEdit, Ui,
};
use zeroize::Zeroizing;

use crate::theme;

/// Usually, the key store answers faster than this, and then nothing is shown.
const PATIENCE: Duration = Duration::from_millis(400);

const MOVING: &str = "Another computer cannot open them, and neither can this one after its \
     system was installed again, not even with the password. To move them, export your \
     collections with their secrets. That file gets its own password.";
const FORGETTING: &str =
    "If you forget the password, your secrets are lost. Nobody can restore them.";

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Password(Zeroizing<String>);

impl Password {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(…)")
    }
}

/// Why a new password cannot be used yet.
pub fn new_password_problem(new: &Password, repeated: &Password) -> Option<String> {
    password_problem(new.as_str())
        .or_else(|| (new != repeated).then(|| "The two passwords are different".to_owned()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    /// Asks the key store, without a question for the user.
    Opening,
    /// The key store did not give the key.
    Problem,
    /// There is no key store, so a password is needed.
    Create,
    Unlock,
    Forgotten,
    Overview,
    Set,
    Change,
    Remove,
    AddKeyStore,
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
    running: Option<(Instant, Receiver<Finished>)>,
    must_focus: bool,
}

struct Finished {
    store: LocalStore,
    result: Result<Option<Note>, Error>,
}

pub enum Outcome {
    /// Use this from now on, and say this to the user.
    Changed(LocalStore, &'static str),
    /// The files must be opened again.
    Failed(LocalStore, String),
    Unlocked(LocalStore, Option<Note>),
    ContinueLocked,
    Quit,
    Close,
}

fn opened(before: LocalStore, result: Result<Opened, Error>) -> Finished {
    match result {
        Ok(Opened { store, note }) => Finished {
            store,
            result: Ok(note),
        },
        Err(error) => Finished {
            store: before,
            result: Err(error),
        },
    }
}

fn changed(result: Result<LocalStore, Failed>) -> Finished {
    match result {
        Ok(store) => Finished {
            store,
            result: Ok(None),
        },
        Err(Failed { error, store }) => Finished {
            store,
            result: Err(error),
        },
    }
}

impl PasswordWindow {
    pub fn new(local: &LocalStore, is_start: bool) -> Self {
        Self::on(
            if !local.is_locked() {
                Page::Overview
            } else if local.protection().has_password() {
                Page::Unlock
            } else {
                Page::Opening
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
        new_password_problem(&self.new, &self.repeated)
    }

    fn is_complete(&self) -> bool {
        match self.page {
            Page::Opening | Page::Overview => false,
            Page::Problem => true,
            Page::Unlock | Page::Remove | Page::AddKeyStore => !self.current.as_str().is_empty(),
            Page::Forgotten => self.is_confirmed,
            Page::Create | Page::Set => self.problem().is_none(),
            Page::Change => !self.current.as_str().is_empty() && self.problem().is_none(),
        }
    }

    fn start(&mut self, ctx: &Context, local: &LocalStore) {
        let (sender, receiver) = channel();
        let (page, store, ctx) = (self.page, local.clone(), ctx.clone());
        let (current, new) = (self.current.clone(), self.new.clone());
        std::thread::spawn(move || {
            let finished = match page {
                Page::Opening | Page::Problem | Page::Overview => {
                    let result = store.open();
                    opened(store, result)
                }
                Page::Create => {
                    let result = store.create_with_password(new.as_str());
                    opened(store, result)
                }
                Page::Unlock => {
                    let result = store.unlock(current.as_str());
                    opened(store, result)
                }
                Page::Forgotten => match store.forget_encrypted() {
                    Ok(store) => {
                        let result = store.open();
                        opened(store, result)
                    }
                    Err(error) => opened(store, Err(Error::Other(error.to_string()))),
                },
                Page::Set => changed(store.set_password(new.as_str())),
                Page::Change => changed(store.change_password(current.as_str(), new.as_str())),
                Page::Remove => changed(store.remove_password(current.as_str())),
                Page::AddKeyStore => changed(store.add_key_store(current.as_str())),
            };
            if sender.send(finished).is_ok() {
                ctx.request_repaint();
            }
        });
        self.error = None;
        self.running = Some((Instant::now(), receiver));
    }

    fn poll(&mut self, local: &LocalStore) -> Option<Outcome> {
        let finished = match self.running.as_ref()?.1.try_recv() {
            Ok(finished) => finished,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                self.running = None;
                self.error = Some("This did not work. Restart askpad".into());
                return None;
            }
        };
        self.running = None;
        let store = finished.store;
        let note = match finished.result {
            Ok(note) => note,
            Err(error) => {
                if store.is_locked() && !local.is_locked() {
                    return Some(Outcome::Failed(store, error.to_string()));
                }
                self.show_error(&store, &error);
                return None;
            }
        };
        Some(match self.page {
            Page::Set => Outcome::Changed(store, "askpad now asks for the password at every start"),
            Page::Change => Outcome::Changed(store, "The password was changed"),
            Page::Remove => Outcome::Changed(
                store,
                "The password was removed. Your secrets are still encrypted, \
                 now with the key store only",
            ),
            Page::AddKeyStore => {
                Outcome::Changed(store, "The key store now protects your secrets too")
            }
            _ => Outcome::Unlocked(store, note),
        })
    }

    fn show_error(&mut self, store: &LocalStore, error: &Error) {
        let is_opening = matches!(self.page, Page::Opening | Page::Problem | Page::Forgotten);
        if is_opening {
            let is_new = store.protection() == Protection::New;
            if is_new && *error == Error::KeyStore(Failure::Missing) {
                *self = Self::on(Page::Create, self.is_start);
                return;
            }
            self.page = Page::Problem;
        }
        self.error = Some(error.to_string());
        self.must_focus = true;
    }

    fn title(&self, local: &LocalStore) -> &'static str {
        match self.page {
            Page::Opening => "Opening your secrets",
            Page::Problem => "Your secrets cannot be opened",
            Page::Create | Page::Set => "Set a password for secrets",
            Page::Unlock => "Unlock your secrets",
            Page::Forgotten if local.protection().has_password() => "Forgot the password?",
            Page::Forgotten => "Is the key lost?",
            Page::Overview => "Protection of secrets",
            Page::Change => "Change the password",
            Page::Remove => "Remove the password",
            Page::AddKeyStore => "Use the key store too",
        }
    }

    fn confirm_label(&self) -> Option<&'static str> {
        Some(match self.page {
            Page::Opening | Page::Overview => return None,
            Page::Problem => "Try again",
            Page::Create | Page::Set => "Set password",
            Page::Unlock => "Unlock",
            Page::Forgotten => "Delete the encrypted data",
            Page::Change => "Change password",
            Page::Remove => "Remove password",
            Page::AddKeyStore => "Use the key store",
        })
    }

    pub fn show(&mut self, ctx: &Context, local: &LocalStore) -> Option<Outcome> {
        if self.page == Page::Opening && !self.is_running() && self.error.is_none() {
            self.start(ctx, local);
        }
        if let Some(outcome) = self.poll(local) {
            return Some(outcome);
        }
        if let (Page::Opening, Some((since, _))) = (self.page, &self.running)
            && let Some(rest) = PATIENCE.checked_sub(since.elapsed())
        {
            ctx.request_repaint_after(rest);
            return None;
        }
        let mut outcome = None;
        let response = egui::Modal::new(Id::unique("password")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(self.title(local));
            ui.add_space(6.0);
            let is_running = self.is_running();
            let mut submitted = false;
            ui.add_enabled_ui(!is_running, |ui| submitted = self.content(ui, local));
            if let Some(error) = &self.error {
                ui.add_space(4.0);
                ui.colored_label(theme::error(ui.visuals().dark_mode), error);
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if is_running {
                    ui.add(Spinner::new());
                    ui.weak("Please wait");
                    if self.page == Page::Opening && self.is_start && ui.button("Quit").clicked() {
                        outcome = Some(Outcome::Quit);
                    }
                    return;
                }
                if let Some(label) = self.confirm_label() {
                    let mut button = Button::new(RichText::new(label).strong());
                    if self.page != Page::Forgotten {
                        button = button.fill(ui.visuals().selection.bg_fill);
                    }
                    let is_complete = self.is_complete();
                    let is_confirmed = ui.add_enabled(is_complete, button).clicked();
                    if is_confirmed || (is_complete && submitted) {
                        self.start(ctx, local);
                    }
                }
                outcome = self.other_buttons(ui, local);
            });
        });
        if self.is_start || self.is_running() {
            return outcome;
        }
        // A click next to the window must not throw away what was typed.
        let escaped = response.should_close() && !response.backdrop_response.clicked();
        outcome.or(escaped.then_some(Outcome::Close))
    }

    fn other_buttons(&mut self, ui: &mut Ui, local: &LocalStore) -> Option<Outcome> {
        let back = match self.page {
            Page::Unlock | Page::Problem | Page::Create | Page::Opening if self.is_start => {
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
                return ui.button("Quit").clicked().then_some(Outcome::Quit);
            }
            Page::Unlock | Page::Problem | Page::Create | Page::Opening => {
                return ui.button("Cancel").clicked().then_some(Outcome::Close);
            }
            Page::Overview => {
                return ui.button("Close").clicked().then_some(Outcome::Close);
            }
            Page::Forgotten if local.protection().has_password() => Page::Unlock,
            Page::Forgotten => Page::Opening,
            Page::Set | Page::Change | Page::Remove | Page::AddKeyStore => Page::Overview,
        };
        if ui.button("Back").clicked() {
            *self = Self::on(back, self.is_start);
        }
        None
    }

    /// Returns whether Enter was pressed in a field.
    fn content(&mut self, ui: &mut Ui, local: &LocalStore) -> bool {
        match self.page {
            Page::Opening => {
                ui.label("Waiting for the key store of your system.");
                ui.weak("If it is locked, your system asks for its password.");
            }
            Page::Problem => {
                ui.label(
                    "askpad did not change anything. Unlock the key store of your system \
                     and try again.",
                );
                if ui.link("The key is lost…").clicked() {
                    *self = Self::on(Page::Forgotten, self.is_start);
                }
            }
            Page::Unlock => {
                let submitted = self.password_field(ui);
                if !self.is_start {
                    ui.weak(
                        "Cookies and values from responses that arrived \
                         while the secrets were locked are dropped.",
                    );
                }
                if ui.link("Forgot password…").clicked() {
                    *self = Self::on(Page::Forgotten, self.is_start);
                }
                return submitted;
            }
            Page::Forgotten => self.forgotten(ui, local),
            Page::Overview => self.overview(ui, local),
            Page::Create => {
                ui.label(
                    "This computer has no key store, so only a password can protect your \
                     secrets, cookies, history and open tabs. askpad asks for it at every start.",
                );
                return self.new_password(ui, false);
            }
            Page::Set => {
                ui.label(
                    "askpad then asks for the password at every start. Your secrets need both \
                     the password and the key store of your system.",
                );
                return self.new_password(ui, false);
            }
            Page::Change => return self.new_password(ui, true),
            Page::Remove => {
                ui.label(
                    "askpad then opens without a question. Your secrets stay encrypted with a \
                     key in the key store of your system. Other programs that you run can ask \
                     the key store for it.",
                );
                return self.password_field(ui);
            }
            Page::AddKeyStore => {
                ui.label("Your secrets then need both the password and the key store.");
                ui.colored_label(theme::warning(ui.visuals().dark_mode), MOVING);
                return self.password_field(ui);
            }
        }
        false
    }

    fn overview(&mut self, ui: &mut Ui, local: &LocalStore) {
        let protection = local.protection();
        ui.label("Your secrets, cookies, history and open tabs are encrypted.");
        ui.label(match protection {
            Protection::New | Protection::KeyStore => {
                "The key is in the key store of your system, so there is nothing to type."
            }
            Protection::Password => "Only your password protects them.",
            Protection::Both => {
                "They need both the key in the key store of your system and your password."
            }
        });
        ui.add_space(4.0);
        if protection != Protection::Password {
            ui.colored_label(theme::warning(ui.visuals().dark_mode), MOVING);
        }
        ui.weak(
            "Files of collections are not encrypted. Older copies of your secrets, \
             for example in a backup, may not be encrypted either.",
        );
        ui.add_space(6.0);
        let mut next = None;
        ui.horizontal(|ui| {
            let mut button = |ui: &mut Ui, label: &str, page| {
                if ui.button(label).clicked() {
                    next = Some(page);
                }
            };
            if !protection.has_password() {
                button(ui, "Set a password…", Page::Set);
                return;
            }
            button(ui, "Change password…", Page::Change);
            if protection == Protection::Password {
                button(ui, "Use the key store too…", Page::AddKeyStore);
            }
            ui.add_enabled_ui(protection == Protection::Both, |ui| {
                button(ui, "Remove password…", Page::Remove);
            });
        });
        if protection == Protection::Password {
            ui.label(
                "The password cannot be removed, because nothing else protects your secrets. \
                 If this computer has a key store now, add it first.",
            );
        }
        if let Some(page) = next {
            *self = Self::on(page, self.is_start);
        }
    }

    fn forgotten(&mut self, ui: &mut Ui, local: &LocalStore) {
        ui.label(if local.protection().has_password() {
            "Nobody can restore the password. To use askpad without it, \
             this data must be deleted:"
        } else {
            "Nobody can restore a lost key. If the key store of your system is only locked, \
             go back and try again. Otherwise, this data must be deleted:"
        });
        for item in [
            "the values of secrets and values from responses",
            "cookies, client certificates, access tokens, the login of the proxy, the history \
             and deleted items",
            "open tabs and changes that are not saved in a collection",
        ] {
            ui.label(format!("• {item}"));
        }
        ui.label("Your collections stay as they are.");
        ui.add_space(4.0);
        ui.checkbox(&mut self.is_confirmed, "Delete this data permanently");
    }

    /// The password that is used now.
    fn password_field(&mut self, ui: &mut Ui) -> bool {
        let name = if self.page == Page::Unlock {
            "Password"
        } else {
            "Current password"
        };
        let focus = std::mem::take(&mut self.must_focus);
        field(ui, &mut self.current, name, focus)
    }

    fn new_password(&mut self, ui: &mut Ui, has_old: bool) -> bool {
        ui.add_space(4.0);
        let mut submitted = has_old && self.password_field(ui);
        let focus = std::mem::take(&mut self.must_focus);
        submitted |= field(ui, &mut self.new, "New password", focus);
        submitted |= field(ui, &mut self.repeated, "Repeat the new password", false);
        if !self.new.as_str().is_empty()
            && let Some(problem) = self.problem()
        {
            ui.weak(problem);
        }
        ui.add_space(4.0);
        ui.colored_label(theme::warning(ui.visuals().dark_mode), FORGETTING);
        submitted
    }
}

/// Returns whether Enter was pressed.
pub fn field(ui: &mut Ui, text: &mut Password, name: &str, focus: bool) -> bool {
    let response = ui
        .add(
            TextEdit::singleline(&mut *text.0)
                .password(true)
                .hint_text(name)
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(7, 5)),
        )
        .accessible_name(name);
    if focus {
        response.request_focus();
    }
    response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter))
}
