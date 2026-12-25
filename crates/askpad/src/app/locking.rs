//! Starting with a password, and working without it.

use askpad_core::model::Request;
use eframe::egui::{CentralPanel, Panel, Ui, ViewportCommand};

use super::{App, SESSION_FILE, Session};
use crate::{
    modals::Modal,
    password::{Outcome, PasswordWindow},
    tab::Tab,
    theme,
    workspace::Entry,
};

impl App {
    /// Loads the collections, and the tabs unless they are locked.
    pub(super) fn start(&mut self) {
        self.is_started = true;
        let folder = &self.basics.collections_dir;
        let folder = std::path::absolute(folder).unwrap_or_else(|_| folder.clone());
        self.basics.collections_dir = folder.components().collect();
        let roots = self.basics.collections.iter().cloned();
        self.workspace.entries = roots.map(|root| Entry::load(root, &self.local)).collect();
        self.scan_folder();
        self.restore_session();
    }

    fn restore_session(&mut self) {
        let session: Session = self.local.load(SESSION_FILE).unwrap_or_default();
        let mut active = None;
        for (index, saved) in session.tabs.iter().cloned().enumerate() {
            let workspace = &self.workspace;
            let find = |source: &crate::tab::Source| {
                let stored = workspace.store(&source.root)?.request(&source.path)?;
                Some(stored.value.clone())
            };
            let Some(tab) = saved.restore(self.next_tab, find) else {
                continue;
            };
            let is_open = tab.source.as_ref().is_some_and(|source| {
                let mut sources = self.tabs.iter().filter_map(|tab| tab.source.as_ref());
                sources.any(|other| other == source)
            });
            if is_open && !tab.is_changed() {
                continue;
            }
            self.next_tab += 1;
            if index == session.active {
                active = Some(tab.id);
            }
            self.tabs.push(tab);
        }
        let current = active.unwrap_or(self.tab().id);
        if self.tabs.iter().any(|tab| !tab.is_blank()) {
            self.tabs.retain(|tab| !tab.is_blank());
        }
        self.active = self.index_of(current).unwrap_or(0);
        self.saved_session = session.clone();
        self.session = session;
    }

    /// Shows only the window for the password. Returns whether that is all there is.
    pub(super) fn is_waiting_for_password(&mut self, ui: &mut Ui) -> bool {
        let is_running = self
            .password
            .as_ref()
            .is_some_and(PasswordWindow::is_running);
        if self.is_started && !is_running {
            return false;
        }
        CentralPanel::default().show(ui, |_| {});
        self.show_password_window(ui);
        true
    }

    pub(super) fn show_password_window(&mut self, ui: &Ui) {
        let Some(window) = &mut self.password else {
            return;
        };
        let Some(outcome) = window.show(ui.ctx(), &self.local) else {
            return;
        };
        ui.ctx().request_repaint();
        match outcome {
            Outcome::Quit => {
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            Outcome::Close => {}
            Outcome::ContinueLocked => self.start(),
            Outcome::Changed(store, message) => {
                self.local = store;
                self.toasts.info(message);
            }
            Outcome::Failed(store, error) => {
                self.local = store;
                self.toasts.error(error);
            }
            Outcome::Unlocked(store) => {
                self.local = store;
                if self.is_started {
                    for entry in &mut self.workspace.entries {
                        entry.load_local(&self.local);
                    }
                    self.restore_session();
                } else {
                    self.start();
                }
            }
        }
        self.password = None;
    }

    pub(super) fn open_password_window(&mut self) {
        // Everything must be on disk before the files are converted.
        self.save_cookies();
        self.save_session();
        self.password = Some(PasswordWindow::new(&self.local, false));
    }

    pub(super) fn locked_bar(&mut self, ui: &mut Ui) {
        if !self.local.is_locked() {
            return;
        }
        let mut unlock = false;
        Panel::top("locked").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(theme::warning(ui.visuals().dark_mode), "Secrets are locked")
                    .on_hover_text(
                        "Secrets, cookies, history and drafts are missing, \
                         and new ones are not saved.",
                    );
                unlock = ui.button("Unlock…").clicked();
            });
        });
        if unlock {
            self.open_password_window();
        }
    }

    /// Whether something has to wait for the password. Says so to the user.
    pub(super) fn needs_password(&mut self) -> bool {
        if self.local.is_locked() {
            self.toasts.error("Unlock your secrets first");
        }
        self.local.is_locked()
    }

    /// Drafts cannot be saved while they are locked, so closing would lose them.
    pub(super) fn guard_drafts(&mut self, ui: &Ui) {
        if !ui.input(|input| input.viewport().close_requested())
            || self.may_quit
            || !self.local.is_locked()
        {
            return;
        }
        let changed = self.tabs.iter().filter(|tab| tab.is_changed()).count();
        if changed > 0 {
            ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
            self.modal = Some(Modal::QuitLocked { changed });
        }
    }

    pub(super) fn first_tab() -> Tab {
        Tab::new(0, Request::default())
    }
}
