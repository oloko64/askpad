//! The settings of OAuth 2, and what is known about the token of a request.

use askpad_core::{
    http::SendId,
    model::{Auth, ClientAuth, Grant, OAuth2, Request},
    oauth::{Key, Token},
};
use eframe::egui::{Align, ComboBox, Label, Layout, Response, RichText, Ui, Vec2};
use jiff::Zoned;

use crate::{
    fields::{DOTS, Secrets, reveal_button, secret_field, table, text_field},
    history_window::when,
    tab::Context,
    theme,
};

const LABEL_WIDTH: f32 = 105.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Get,
    Cancel,
    Forget,
    ForgetAll,
}

/// A token that the user asked for and that is not there yet.
#[derive(Debug, Clone)]
pub struct Pending {
    pub id: SendId,
    pub key: Key,
    /// The address of the login, once the browser is needed.
    pub login: Option<String>,
}

fn grant_label(grant: Grant) -> &'static str {
    match grant {
        Grant::ClientCredentials => "Client credentials",
        Grant::AuthorizationCode => "Login in the browser",
    }
}

/// A filled field does not show its hint any more, and two addresses look the same.
fn labeled(ui: &mut Ui, name: &str, field: impl FnOnce(&mut Ui, f32) -> Response) {
    ui.horizontal(|ui| {
        let size = Vec2::new(LABEL_WIDTH, ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(LABEL_WIDTH);
            ui.label(name);
        });
        let width = ui.available_width();
        field(ui, width).accessible_name(name);
    });
}

pub fn editor(ui: &mut Ui, settings: &mut OAuth2) {
    ComboBox::from_id_salt("grant")
        .width(200.0)
        .selected_text(grant_label(settings.grant))
        .show_ui(ui, |ui| {
            for (grant, hint) in [
                (Grant::ClientCredentials, "For programs, without a user"),
                (Grant::AuthorizationCode, "Authorization code with PKCE"),
            ] {
                ui.selectable_value(&mut settings.grant, grant, grant_label(grant))
                    .on_hover_text(hint);
            }
        })
        .response
        .accessible_name("Way to get the token");
    let is_login = settings.grant == Grant::AuthorizationCode;
    let field = |ui: &mut Ui, text: &mut String, name: &str, hint: &str| {
        labeled(ui, name, |ui, width| text_field(ui, text, hint, width));
    };
    if is_login {
        let hint = "https://login.example.com/authorize";
        field(ui, &mut settings.authorization_url, "Login address", hint);
    }
    let hint = "https://login.example.com/token";
    field(ui, &mut settings.token_url, "Token address", hint);
    field(ui, &mut settings.client_id, "Client ID", "");
    let hint = if is_login { "If there is one" } else { "" };
    labeled(ui, "Client secret", |ui, width| {
        secret_field(ui, &mut settings.client_secret, hint, width)
    });
    field(
        ui,
        &mut settings.scope,
        "Scopes",
        "With spaces between them",
    );
    if is_login {
        field(ui, &mut settings.redirect_url, "Redirect address", "");
        ui.weak("The provider must know the redirect address. askpad waits there for the login.");
    }
    ui.horizontal(|ui| {
        ui.label("Send the client secret in");
        ui.radio_value(&mut settings.client_auth, ClientAuth::Basic, "Header");
        ui.radio_value(&mut settings.client_auth, ClientAuth::Body, "Body");
    });
    ui.add_space(4.0);
    ui.weak("More parameters for the provider, such as \"audience\"");
    table(
        ui,
        "token-extra",
        &mut settings.extra,
        "Value",
        Secrets::None,
    );
}

/// Shows the token of a request that uses OAuth 2, also if its settings are inherited.
pub fn status(ui: &mut Ui, context: &Context, request: &Request) -> Option<Action> {
    let (source, _) = context.token_source(request)?;
    ui.add_space(6.0);
    ui.separator();
    if context.scopes.is_locked {
        ui.weak("Unlock your secrets to use access tokens.");
        return None;
    }
    let mut action = None;
    let mut pending = context.pending_tokens.iter();
    if let Some(pending) = pending.find(|pending| pending.key == *source.key()) {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            if let Some(login) = &pending.login {
                ui.label("Log in in your browser");
                let copy = ui.button("Copy address");
                if copy.on_hover_text("If no browser has opened").clicked() {
                    ui.copy_text(login.clone());
                }
            } else {
                ui.label("Waiting for the token server");
            }
            if ui.button("Stop waiting").clicked() {
                action = Some(Action::Cancel);
            }
        });
        return action;
    }
    let token = source.token();
    ui.horizontal_wrapped(|ui| {
        describe(ui, token.as_ref());
        let label = if token.is_some() {
            "Get a new token"
        } else {
            "Get token"
        };
        if ui.button(label).clicked() {
            action = Some(Action::Get);
        }
        if token.is_some() && ui.button("Forget token").clicked() {
            action = Some(Action::Forget);
        }
    });
    if let Some(token) = &token {
        ui.horizontal(|ui| {
            ui.label("Access token");
            let is_shown = reveal_button(ui, "access token", &token.access);
            if is_shown {
                if ui.button("Copy token").clicked() {
                    ui.copy_text(token.access.to_string());
                }
                ui.add(Label::new(RichText::new(&*token.access).monospace()).truncate());
            } else {
                ui.label(DOTS);
            }
        });
    }
    let others = context.tokens.count() - usize::from(token.is_some());
    if others > 0 {
        ui.horizontal_wrapped(|ui| {
            let tokens = crate::modals::count(others, "token");
            ui.weak(format!(
                "{tokens} for other settings or environments of this collection"
            ));
            if ui.button("Forget all tokens").clicked() {
                action = Some(Action::ForgetAll);
            }
        });
    }
    action
}

fn describe(ui: &mut Ui, token: Option<&Token>) {
    let dark = ui.visuals().dark_mode;
    let Some(token) = token else {
        ui.label("No token yet");
        return;
    };
    let Some(expires) = token.expires else {
        ui.colored_label(theme::success(dark), "There is a token")
            .on_hover_text("The server did not say when it expires");
        return;
    };
    let time = when(expires.saturating_mul(1000), &Zoned::now());
    if !token.is_expired() {
        ui.colored_label(
            theme::success(dark),
            format!("The token is valid until {time}"),
        );
    } else if token.can_be_renewed() {
        ui.label(format!("The token expired at {time}. \"Send\" renews it"));
    } else {
        ui.colored_label(theme::warning(dark), format!("The token expired at {time}"));
    }
}

/// Says where the token is, for windows in which it is not known yet.
pub fn hint(ui: &mut Ui, auth: &Auth) {
    if matches!(auth, Auth::OAuth2(_)) {
        ui.add_space(6.0);
        ui.weak("After saving, get the token under \"Auth\" of a request that uses this.");
    }
}
