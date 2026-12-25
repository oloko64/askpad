//! Asks a token server for a token and reads its answer.

use base64::{Engine as _, prelude::BASE64_STANDARD};
use reqwest::header::HeaderValue;
use serde_json::{Map, Value};
use url::form_urlencoded::{Serializer, byte_serialize};
use zeroize::Zeroizing;

use super::{TOKEN_ADDRESS, Token, address, now};
use crate::{
    http::Connection,
    model::{ClientAuth, Grant, OAuth2},
    resolve::active_rows,
};

const MAX_MESSAGE_LENGTH: usize = 300;
/// Parts of a text that are shorter say nothing about a secret.
const MIN_SECRET_LENGTH: usize = 4;

pub(super) struct Failure {
    pub message: String,
    /// The server does not accept the grant, so the same one will not work later either.
    pub is_refused: bool,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            is_refused: false,
        }
    }
}

/// `grant` has the parameters of the way to get the token.
pub(super) async fn exchange(
    settings: &OAuth2,
    connection: &Connection,
    grant: &[(&str, &str)],
) -> Result<Token, Failure> {
    let url = address(&settings.token_url, TOKEN_ADDRESS)?;
    let host = url.host_str().unwrap_or("The token server").to_owned();
    let (authorization, body) = request(settings, grant);
    let start = now();
    let answer = connection.post_form(url, authorization, body).await?;
    let secrets = grant
        .iter()
        .filter(|(name, _)| matches!(*name, "code" | "refresh_token" | "code_verifier"))
        .map(|(_, value)| *value)
        .chain([settings.client_secret.as_str()])
        .collect::<Vec<_>>();
    read(answer.status, &answer.body, start, &host, &secrets)
}

/// The `Authorization` header, if there is one, and the body.
fn request(
    settings: &OAuth2,
    grant: &[(&str, &str)],
) -> (Option<Zeroizing<String>>, Zeroizing<String>) {
    let (id, secret) = (settings.client_id.trim(), settings.client_secret.trim());
    let mut pairs = grant.to_vec();
    // A login has its scope already, and the server may have given less than that.
    if !settings.scope.trim().is_empty() && settings.grant == Grant::ClientCredentials {
        pairs.push(("scope", settings.scope.trim()));
    }
    let mut authorization = None;
    if secret.is_empty() {
        pairs.push(("client_id", id));
    } else if settings.client_auth == ClientAuth::Body {
        pairs.extend([("client_id", id), ("client_secret", secret)]);
    } else {
        // The standard wants both parts encoded before they are joined.
        let encoded = |text: &str| byte_serialize(text.as_bytes()).collect::<String>();
        let pair = Zeroizing::new(format!("{}:{}", encoded(id), encoded(secret)));
        let header = format!("Basic {}", BASE64_STANDARD.encode(pair.as_bytes()));
        authorization = Some(Zeroizing::new(header));
    }
    add_extra(&mut pairs, settings);
    let mut body = Serializer::new(String::new());
    body.extend_pairs(pairs);
    (authorization, Zeroizing::new(body.finish()))
}

/// Adds the parameters of the user, which cannot replace the ones of the protocol.
pub(super) fn add_extra<'a>(pairs: &mut Vec<(&'a str, &'a str)>, settings: &'a OAuth2) {
    let own = pairs.len();
    for row in active_rows(&settings.extra) {
        let name = row.name.trim();
        if !pairs[..own].iter().any(|(own, _)| *own == name) {
            pairs.push((name, &row.value));
        }
    }
}

fn read(
    status: u16,
    body: &[u8],
    start: i64,
    host: &str,
    secrets: &[&str],
) -> Result<Token, Failure> {
    let is_success = (200..300).contains(&status);
    let Ok(answer) = serde_json::from_slice::<Map<String, Value>>(body) else {
        let problem = match status {
            300..400 => "It answered with a redirect, which askpad does not follow with a login",
            _ => "Its answer is not JSON. Check the token address",
        };
        return Err(format!("{host} gave no token (status {status}). {problem}").into());
    };
    let text = |name: &str| answer.get(name).and_then(Value::as_str).unwrap_or_default();
    // Some servers report errors with the status 200.
    let error = text("error");
    if !error.is_empty() || !is_success {
        let description = text("error_description");
        let mut message = format!("{host} gave no token");
        for part in [error, description] {
            let part = readable(part, secrets);
            if !part.is_empty() {
                message.push_str(": ");
                message.push_str(&part);
            }
        }
        if error.is_empty() && description.is_empty() {
            message = format!("{message} (status {status})");
        }
        return Err(Failure {
            message,
            is_refused: error == "invalid_grant",
        });
    }
    let access = text("access_token");
    if access.is_empty() {
        return Err(format!("The answer of {host} has no access token").into());
    }
    if !HeaderValue::from_str(access).is_ok_and(|value| value.to_str().is_ok()) {
        return Err(format!("The token of {host} cannot be sent in a header").into());
    }
    let kind = text("token_type").to_ascii_lowercase();
    if matches!(&*kind, "mac" | "dpop") {
        return Err(
            format!("{host} gave a token of the type {kind}, which askpad cannot use").into(),
        );
    }
    let seconds = answer.get("expires_in").and_then(|value| match value {
        Value::String(text) => text.trim().parse::<f64>().ok(),
        value => value.as_f64(),
    });
    let refresh = text("refresh_token");
    Ok(Token {
        access: Zeroizing::new(access.to_owned()),
        refresh: (!refresh.is_empty()).then(|| Zeroizing::new(refresh.to_owned())),
        expires: seconds.map(|seconds| start.saturating_add(seconds as i64)),
    })
}

/// A message of the server in one line. Servers can repeat what was sent.
pub(super) fn readable(text: &str, secrets: &[&str]) -> String {
    let mut text = text.to_owned();
    for secret in secrets {
        if secret.len() >= MIN_SECRET_LENGTH {
            text = text.replace(secret, "•••");
        }
    }
    let words: Vec<_> = text.split_whitespace().collect();
    let line = words.join(" ");
    let mut short: String = line
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_MESSAGE_LENGTH)
        .collect();
    if line.chars().count() > MAX_MESSAGE_LENGTH {
        short.push('…');
    }
    short
}
