//! Access tokens of OAuth 2: getting them, asking before a login goes to a new server, and
//! keeping them.

use askpad_core::http::SendId;
use eframe::egui::{OpenUrl, Ui};

use super::App;
use crate::{
    modals::{Modal, NextStep},
    token_panel::{Action, Pending},
};

impl App {
    pub(super) fn save_tokens(&mut self) {
        if self.local.is_locked() {
            return;
        }
        for entry in &self.workspace.entries {
            if let Err(error) = entry.save_tokens(&self.local) {
                self.toasts
                    .error(format!("Could not save the access tokens: {error}"));
            }
        }
    }

    pub(super) fn token_action(&mut self, action: Action) {
        if action != Action::Cancel && self.needs_password() {
            return;
        }
        let context = self.context(self.active);
        let Some((source, _)) = context.token_source(&self.tab().request) else {
            return;
        };
        match action {
            Action::Get => self.get_token(),
            Action::Cancel => {
                let is_same = |pending: &mut Pending| pending.key == *source.key();
                for pending in self.pending_tokens.extract_if(.., is_same) {
                    self.engine.cancel(pending.id);
                }
            }
            Action::Forget => source.forget(),
            Action::ForgetAll => context.tokens.clear(),
        }
        self.save_tokens();
    }

    /// Gets a new token for the active tab.
    fn get_token(&mut self) {
        let context = self.context(self.active);
        let tab = self.tab();
        let Some((source, problems)) = context.token_source(&tab.request) else {
            return;
        };
        let problem = context.problem.clone();
        let problem = problem.or_else(|| problems.first().map(ToString::to_string));
        if let Some(problem) = problem {
            self.toasts.error(problem);
            return;
        }
        let servers = source.unconfirmed();
        // The click is enough for the first server, which the user has just entered.
        let is_first =
            !context.tokens.knows_servers() && servers.iter().all(|server| server.is_encrypted);
        if is_first {
            context.tokens.allow(&servers);
        } else if !servers.is_empty() {
            self.modal = Some(Modal::TokenServers {
                tab: tab.id,
                servers,
                next: NextStep::GetToken,
            });
            return;
        }
        let key = source.key().clone();
        let options = tab.request.options.clone();
        let id = self
            .engine
            .get_token(source, &options, context.certificates);
        self.pending_tokens.push(Pending {
            id,
            key,
            login: None,
        });
    }

    /// Asks before a send gives the login to a server for the first time. Returns whether
    /// the send must wait for the answer.
    pub(super) fn asks_for_servers(&mut self, force: bool) -> bool {
        let context = self.context(self.active);
        let tab = self.tab();
        if context.token_source(&tab.request).is_none() {
            return false;
        }
        let prepared = tab.prepare(&context, force).ok();
        let Some(source) = prepared.and_then(|request| request.token) else {
            return false;
        };
        let servers = source.unconfirmed();
        if servers.is_empty() {
            return false;
        }
        self.modal = Some(Modal::TokenServers {
            tab: tab.id,
            servers,
            next: NextStep::Send { force },
        });
        true
    }

    pub(super) fn servers_confirmed(
        &mut self,
        tab: u64,
        servers: &[askpad_core::oauth::Server],
        next: NextStep,
    ) {
        let Some(index) = self.index_of(tab) else {
            return;
        };
        self.active = index;
        self.context(index).tokens.allow(servers);
        self.save_tokens();
        match next {
            NextStep::Send { force } => self.send(force),
            NextStep::GetToken => self.get_token(),
        }
    }

    pub(super) fn login_started(&mut self, ui: &Ui, id: SendId, url: &str) {
        ui.ctx().open_url(OpenUrl::new_tab(url));
        self.toasts.info("Log in in your browser");
        for pending in &mut self.pending_tokens {
            if pending.id == id {
                pending.login = Some(url.to_owned());
            }
        }
    }

    pub(super) fn token_received(&mut self, id: SendId, result: Result<(), String>) {
        self.pending_tokens.retain(|pending| pending.id != id);
        self.save_tokens();
        match result {
            Ok(()) => self.toasts.info("Got a new token"),
            Err(error) => self.toasts.error(error),
        }
    }
}
