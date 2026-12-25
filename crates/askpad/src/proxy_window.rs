//! The window for choosing how askpad reaches servers.

use askpad_core::proxy::{Address, Login, Mode, Setting};
use eframe::egui::{
    Align, Button, Context, Grid, Id, Layout, Margin, Modal, RichText, TextEdit, Ui,
};

use crate::theme;

const FIELD_WIDTH: f32 = 330.0;

/// What the library reads depends on the system.
const SYSTEM: &str = if cfg!(any(windows, target_os = "macos")) {
    "Uses the proxy in the settings of your system. Variables such as HTTPS_PROXY come first."
} else {
    "Reads the variables HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and NO_PROXY. askpad does not see \
     a proxy that is only set in the settings of your desktop, such as GNOME or KDE."
};

pub struct ProxyWindow {
    /// As it was saved.
    old: Setting,
    setting: Setting,
    login: Login,
    is_locked: bool,
    is_shown: bool,
    pub error: Option<String>,
}

pub struct Choice {
    pub setting: Setting,
    /// `None` if it is locked and must stay as it is.
    pub login: Option<Login>,
}

pub enum Outcome {
    Use(Choice),
    Close,
}

impl ProxyWindow {
    pub fn new(setting: &Setting, login: Option<Login>, is_locked: bool) -> Self {
        let is_missing = setting.has_login && login.is_none() && !is_locked;
        Self {
            old: setting.clone(),
            setting: setting.clone(),
            login: login.unwrap_or_default(),
            is_locked,
            is_shown: false,
            error: is_missing.then(|| "The saved login cannot be read. Enter it again.".into()),
        }
    }

    /// Moves a login from the address into its fields, so it never gets into a readable file.
    fn split_address(&mut self) -> Result<Address, String> {
        let (address, login) = Address::parse(&self.setting.address)?;
        if !login.is_empty() {
            if self.is_locked {
                return Err("Unlock your secrets first to save a login".into());
            }
            self.login = login;
        }
        self.setting.address = address.to_string();
        Ok(address)
    }

    fn choice(&mut self) -> Result<Choice, String> {
        let address = self.split_address();
        if self.setting.mode == Mode::Own {
            if let Some(problem) = self.login.problem(&address?) {
                return Err(problem.into());
            }
        } else if address.is_err() {
            self.setting.address.clone_from(&self.old.address);
        }
        if !self.is_locked {
            self.setting.has_login = !self.login.is_empty();
        }
        Ok(Choice {
            setting: self.setting.clone(),
            login: (!self.is_locked).then(|| self.login.clone()),
        })
    }

    pub fn show(&mut self, ctx: &Context) -> Option<Outcome> {
        let mut outcome = None;
        let response = Modal::new(Id::unique("proxy")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Proxy");
            ui.add_space(6.0);
            let mode = &mut self.setting.mode;
            ui.radio_value(mode, Mode::System, "Same as the system");
            ui.radio_value(mode, Mode::Off, "No proxy");
            ui.radio_value(mode, Mode::Own, "Own proxy");
            ui.add_space(6.0);
            match self.setting.mode {
                Mode::System => {
                    ui.weak(SYSTEM);
                }
                Mode::Off => {
                    ui.weak("askpad connects to every server directly.");
                }
                Mode::Own => self.fields(ui),
            }
            ui.add_space(6.0);
            ui.weak(
                "This counts for all collections on this computer. \
                 Pull and push use the proxy settings of Git.",
            );
            if let Some(error) = &self.error {
                ui.colored_label(theme::error(ui.visuals().dark_mode), error);
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = Button::new(RichText::new("Use this setting").strong())
                    .fill(ui.visuals().selection.bg_fill);
                let is_complete =
                    self.setting.mode != Mode::Own || !self.setting.address.trim().is_empty();
                if ui.add_enabled(is_complete, button).clicked() {
                    match self.choice() {
                        Ok(choice) => outcome = Some(Outcome::Use(choice)),
                        Err(error) => self.error = Some(error),
                    }
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(Outcome::Close);
                }
            });
        });
        outcome.or(response.should_close().then_some(Outcome::Close))
    }

    fn fields(&mut self, ui: &mut Ui) {
        let mut is_changed = false;
        // Another address would get the login that is saved.
        let is_fixed = self.is_locked && self.old.has_login;
        Grid::new("proxy").num_columns(2).show(ui, |ui| {
            ui.label("Address");
            let field = field(&mut self.setting.address, "http://proxy.example.com:8080");
            let response = ui
                .add_enabled(!is_fixed, field)
                .on_hover_text(
                    "http, https, socks5 or socks5h. With socks5h, the proxy also looks up \
                     the names of the servers.",
                )
                .accessible_name("Address");
            is_changed |= response.changed();
            if response.lost_focus() {
                let _ = self.split_address();
            }
            ui.end_row();

            ui.label("User name");
            let user = field_unless(ui, self.is_locked, field_of(&mut self.login.user));
            is_changed |= user.accessible_name("User name").changed();
            ui.end_row();

            ui.label("Password");
            ui.horizontal(|ui| {
                let gap = ui.spacing().item_spacing.x;
                let password = field_of(&mut self.login.password)
                    .password(!self.is_shown)
                    .desired_width(FIELD_WIDTH - 50.0 - gap);
                let password = field_unless(ui, self.is_locked, password);
                is_changed |= password.accessible_name("Password").changed();
                let button = Button::selectable(self.is_shown, "Show");
                if ui
                    .add_enabled(!self.is_locked, button)
                    .accessible_name("Show the password")
                    .clicked()
                {
                    self.is_shown = !self.is_shown;
                }
            });
            ui.end_row();

            ui.label("Reached directly");
            ui.add(field_of(&mut self.setting.direct))
                .on_hover_text(
                    "Hosts that do not use the proxy, separated by commas. example.com also \
                     covers its subdomains, and 10.0.0.0/8 is a range of addresses. Remove \
                     localhost to see your own servers in a debugging proxy.",
                )
                .accessible_name("Reached directly");
            ui.end_row();
        });
        if is_changed {
            self.error = None;
        }
        if self.is_locked {
            ui.weak(if self.old.has_login {
                "Unlock your secrets first to change the address or the login."
            } else {
                "Unlock your secrets first to add a login."
            });
        }
        if self.setting.address.trim().is_empty() {
            return;
        }
        match Address::parse(&self.setting.address) {
            Ok((address, login)) => {
                // Also while the login is still in the address. Otherwise the window grows
                // during the click on the button, which then misses.
                let has_login = !login.is_empty() || !self.login.is_empty() || is_fixed;
                if has_login && address.is_readable() {
                    ui.weak(
                        "The login is not encrypted on its way to this proxy. \
                         Only an https:// address protects it.",
                    );
                }
            }
            Err(error) => {
                ui.colored_label(theme::error(ui.visuals().dark_mode), error);
            }
        }
    }
}

fn field<'a>(text: &'a mut String, hint: &str) -> TextEdit<'a> {
    TextEdit::singleline(text)
        .hint_text(RichText::new(hint).weak())
        .desired_width(FIELD_WIDTH)
        .margin(Margin::symmetric(7, 5))
}

fn field_of(text: &mut String) -> TextEdit<'_> {
    field(text, "")
}

fn field_unless(ui: &mut Ui, is_locked: bool, field: TextEdit<'_>) -> eframe::egui::Response {
    ui.add_enabled(!is_locked, field)
        .on_disabled_hover_text("Unlock your secrets first")
}
