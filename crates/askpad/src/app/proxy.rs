//! The proxy setting, which counts for everything that the engine sends.

use askpad_core::proxy::{Login, Proxy};
use eframe::egui::Context;

use super::App;
use crate::proxy_window::{Choice, Outcome, ProxyWindow};

impl App {
    /// Must be called again when the secrets are opened, because the login is one of them.
    pub(super) fn use_proxy(&mut self) {
        let proxy = Proxy::new(&self.basics.proxy, &self.local);
        self.engine.set_proxy(proxy);
    }

    pub(super) fn open_proxy_window(&mut self) {
        let setting = &self.basics.proxy;
        let login = setting.has_login.then(|| Login::load(&self.local));
        let window = ProxyWindow::new(setting, login.flatten(), self.local.is_locked());
        self.proxy = Some(window);
    }

    pub(super) fn show_proxy_window(&mut self, ctx: &Context) {
        let Some(window) = &mut self.proxy else {
            return;
        };
        match window.show(ctx) {
            Some(Outcome::Use(Choice { setting, login })) => {
                if let Some(login) = login.as_ref().filter(|login| !login.is_empty())
                    && let Err(error) = login.save(&self.local)
                {
                    window.error = Some(format!("Could not save the login: {error}"));
                    return;
                }
                self.basics.proxy = setting;
                self.save_session();
                if login.is_some_and(|login| login.is_empty()) {
                    Login::remove(&self.local);
                }
                self.use_proxy();
            }
            Some(Outcome::Close) => {}
            None => return,
        }
        self.proxy = None;
    }
}
