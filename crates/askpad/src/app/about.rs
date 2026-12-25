//! The window about askpad, and its check for updates.

use askpad_core::{http::SendId, updates::Version};
use eframe::egui::Context;

use super::App;
use crate::about_window::{AboutWindow, Check, Outcome};

impl App {
    pub(super) fn show_about_window(&mut self, ctx: &Context) {
        let Some(window) = &mut self.about else {
            return;
        };
        match window.show(ctx) {
            Some(Outcome::Check) => {
                let id = self.engine.check_for_updates(&self.latest_release);
                window.check = Check::Running(id);
            }
            Some(Outcome::Close) => {
                if let Check::Running(id) = window.check {
                    self.engine.cancel(id);
                }
                self.about = None;
            }
            None => {}
        }
    }

    pub(super) fn finish_check(&mut self, id: SendId, result: Result<Option<Version>, String>) {
        if let Some(AboutWindow { check, .. }) = &mut self.about
            && matches!(check, Check::Running(running) if *running == id)
        {
            *check = Check::Done(result);
        }
    }

    /// Tests ask their own server instead of GitHub.
    pub fn look_for_updates_at(&mut self, address: String) {
        self.latest_release = address;
    }
}
