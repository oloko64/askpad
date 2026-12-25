//! Turns a stored request into the exact request that is sent. Code export
//! starts from the same value, so exported code matches what the app does.

use std::{fmt, path::PathBuf, sync::Arc};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use url::Url;

use crate::{
    certificates::Candidates,
    model::{ApiKeyPlacement, Auth, Body, KeyValue, OAuth2, Options, PartValue, Request},
    oauth::{PLACEHOLDER, TokenSource},
    sent::hide_pairs,
    sync::leaks::{hide_keys, is_secret_header, is_secret_name},
    url::{encode_pairs, parse},
};

#[derive(Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    pub method: String,
    pub url: Url,
    /// Without the headers that every client adds, such as `Host`.
    pub headers: Vec<(String, String)>,
    /// User name and password when they made the `Authorization` header.
    pub basic_auth: Option<(String, String)>,
    pub body: PreparedBody,
    pub options: Options,
    /// Client certificates that it can use, for this address or after a redirect.
    pub certificates: Candidates,
    /// Where the `Authorization` header gets its token from, which is not known until the
    /// request is sent.
    pub token: Option<TokenSource>,
    /// Names of headers with a secret. Without [`find_secrets`](Self::find_secrets), these
    /// are only the ones that can be recognized.
    pub secret_headers: Vec<String>,
    has_secret_body: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedBody {
    Empty,
    Text(String),
    Multipart(Vec<PreparedPart>),
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPart {
    pub name: String,
    pub value: PreparedPartValue,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedPartValue {
    Text(String),
    File(PathBuf),
}

/// Its values are filled in, so most parts can have secrets.
impl fmt::Debug for PreparedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.headers.iter().map(|(name, _)| name).collect();
        f.debug_struct("PreparedRequest")
            .field("method", &self.method)
            .field("host", &self.url.host_str())
            .field("headers", &names)
            .finish_non_exhaustive()
    }
}

impl PreparedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Finds the parts with secrets by comparing it with the hidden version from
    /// [`trace`](crate::resolve::trace).
    pub fn find_secrets(&mut self, hidden: &Request) {
        let hidden = prepare(hidden).ok();
        let hidden = hidden.filter(|hidden| hidden.headers.len() == self.headers.len());
        let Some(hidden) = hidden else {
            // Nothing is known, so everything counts as secret.
            let names = self.headers.iter().map(|(name, _)| name.clone());
            self.secret_headers = names.collect();
            self.has_secret_body = self.body != PreparedBody::Empty;
            return;
        };
        for (header, hidden) in self.headers.iter().zip(&hidden.headers) {
            if header != hidden {
                self.secret_headers.push(header.0.clone());
            }
        }
        // The path of a file is not sent.
        self.has_secret_body =
            !matches!(self.body, PreparedBody::File(_)) && self.body != hidden.body;
    }

    pub(crate) fn is_secret_header(&self, name: &str) -> bool {
        let mut names = self.secret_headers.iter();
        names.any(|secret| secret.eq_ignore_ascii_case(name))
    }

    /// Takes time for a large body.
    pub(crate) fn has_secret_body(&self) -> bool {
        let is_secret = |text: &str| hide_keys(text) != text;
        self.has_secret_body
            || match &self.body {
                PreparedBody::Empty | PreparedBody::File(_) => false,
                PreparedBody::Text(text) => {
                    let is_form = self.header("content-type").is_some_and(|value| {
                        value.starts_with("application/x-www-form-urlencoded")
                    });
                    is_secret(text) || (is_form && hide_pairs(text) != *text)
                }
                PreparedBody::Multipart(parts) => parts.iter().any(|part| match &part.value {
                    PreparedPartValue::Text(text) => {
                        is_secret(text) || (!text.is_empty() && is_secret_name(&part.name))
                    }
                    PreparedPartValue::File(_) => false,
                }),
            }
    }

    /// Replaces [`PLACEHOLDER`].
    pub fn set_token(&mut self, token: &str) {
        let is_authorization = |name: &str| name.eq_ignore_ascii_case("authorization");
        let mut headers = self.headers.iter_mut();
        if let Some((_, value)) = headers.find(|(name, _)| is_authorization(name)) {
            *value = format!("Bearer {token}");
        }
    }
}

pub fn prepare(request: &Request) -> Result<PreparedRequest, String> {
    let method = if request.is_websocket() {
        "GET".to_owned()
    } else {
        request.method.trim().to_owned()
    };
    if method.is_empty() || !method.bytes().all(is_token) {
        return Err(format!("\"{method}\" is not a valid HTTP method"));
    }

    let mut params = active_pairs(&request.params);
    let mut headers = Vec::new();
    for (name, value) in active_pairs(&request.headers) {
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    let has_own_auth = headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
    apply_auth(&request.auth, &mut headers, &mut params);
    let basic_auth = match &request.auth {
        Auth::Basic { username, password } if !has_own_auth => {
            Some((username.clone(), password.clone()))
        }
        _ => None,
    };
    for (name, value) in &headers {
        check_header(name, value)?;
    }

    let url = parse(
        &request.url,
        params.iter().map(|(n, v)| (n.as_str(), v.as_str())),
    )?;
    if matches!(url.scheme(), "ws" | "wss") && !request.is_websocket() {
        return Err("Choose the method WS to open a WebSocket".into());
    }
    let (body, content_type) = prepare_body(&request.body)?;
    if matches!(body, PreparedBody::Multipart(_)) {
        // The value must name the boundary, which is chosen while sending.
        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
    }
    let mut secret_headers: Vec<_> = headers
        .iter()
        .filter(|(name, value)| is_secret_header(name, value))
        .map(|(name, _)| name.clone())
        .collect();
    if let Auth::ApiKey {
        name,
        placement: ApiKeyPlacement::Header,
        ..
    } = &request.auth
    {
        secret_headers.push(name.trim().to_owned());
    }
    let mut prepared = PreparedRequest {
        method,
        url,
        headers,
        basic_auth,
        body,
        options: request.options.clone(),
        certificates: Candidates::default(),
        token: match &request.auth {
            // Nothing is allowed or known yet, so this cannot be sent as it is.
            Auth::OAuth2(settings) if !has_own_auth => {
                let settings = OAuth2::clone(settings);
                Some(TokenSource::new(settings, None, Arc::default()))
            }
            _ => None,
        },
        secret_headers,
        has_secret_body: false,
    };
    if let Some(content_type) = content_type
        && prepared.header("content-type").is_none()
    {
        check_header("Content-Type", &content_type)?;
        prepared.headers.push(("Content-Type".into(), content_type));
    }
    Ok(prepared)
}

fn active_pairs(rows: &[KeyValue]) -> Vec<(String, String)> {
    rows.iter()
        .filter(|row| row.enabled && !row.name.trim().is_empty())
        .map(|row| (row.name.clone(), row.value.clone()))
        .collect()
}

fn apply_auth(
    auth: &Auth,
    headers: &mut Vec<(String, String)>,
    params: &mut Vec<(String, String)>,
) {
    let mut set_header = |name: &str, value: String| {
        // A header typed by hand is more specific than the auth settings.
        if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
            headers.push((name.to_owned(), value));
        }
    };
    match auth {
        Auth::Inherit | Auth::None => {}
        Auth::Bearer { token } => set_header("Authorization", format!("Bearer {}", token.trim())),
        Auth::OAuth2(_) => set_header("Authorization", format!("Bearer {PLACEHOLDER}")),
        Auth::Basic { username, password } => {
            let credentials = BASE64_STANDARD.encode(format!("{username}:{password}"));
            set_header("Authorization", format!("Basic {credentials}"));
        }
        Auth::ApiKey {
            name,
            value,
            placement,
        } => {
            let name = name.trim();
            if name.is_empty() {
                return;
            }
            match placement {
                ApiKeyPlacement::Header => set_header(name, value.trim().to_owned()),
                ApiKeyPlacement::Query => params.push((name.to_owned(), value.clone())),
            }
        }
    }
}

fn prepare_body(body: &Body) -> Result<(PreparedBody, Option<String>), String> {
    let non_empty = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
    Ok(match body {
        Body::None | Body::WebSocket { .. } => (PreparedBody::Empty, None),
        Body::Json { text } => (
            PreparedBody::Text(text.clone()),
            Some("application/json".into()),
        ),
        Body::Text { text, content_type } => {
            (PreparedBody::Text(text.clone()), non_empty(content_type))
        }
        Body::GraphQl { query, variables } => (
            PreparedBody::Text(graphql_json(query, variables)?),
            Some("application/json".into()),
        ),
        Body::Form { fields } => {
            let fields = active_pairs(fields);
            let encoded = encode_pairs(fields.iter().map(|(n, v)| (n.as_str(), v.as_str())));
            (
                PreparedBody::Text(encoded),
                Some("application/x-www-form-urlencoded".into()),
            )
        }
        Body::Multipart { parts } => {
            let parts = parts
                .iter()
                .filter(|part| part.enabled && !part.name.is_empty())
                .map(|part| {
                    let value = match &part.value {
                        PartValue::Text(text) => PreparedPartValue::Text(text.clone()),
                        PartValue::File(path) if path.trim().is_empty() => {
                            return Err(format!("No file is chosen for \"{}\"", part.name));
                        }
                        PartValue::File(path) => PreparedPartValue::File(path.trim().into()),
                    };
                    Ok(PreparedPart {
                        name: part.name.clone(),
                        value,
                        content_type: non_empty(&part.content_type),
                    })
                })
                .collect::<Result<_, String>>()?;
            (PreparedBody::Multipart(parts), None)
        }
        Body::File { path, content_type } => {
            let path = path.trim();
            if path.is_empty() {
                return Err("No file is chosen for the body".into());
            }
            let content_type = non_empty(content_type).unwrap_or_else(|| {
                mime_guess::from_path(path)
                    .first_or_octet_stream()
                    .to_string()
            });
            (PreparedBody::File(path.into()), Some(content_type))
        }
    })
}

fn graphql_json(query: &str, variables: &str) -> Result<String, String> {
    let query = serde_json::Value::from(query);
    let variables = variables.trim();
    if variables.is_empty() {
        return Ok(format!("{{\"query\":{query}}}"));
    }
    serde_json::from_str::<serde_json::Map<_, _>>(variables)
        .map_err(|error| format!("The GraphQL variables are not a JSON object: {error}"))?;
    Ok(format!("{{\"query\":{query},\"variables\":{variables}}}"))
}

fn check_header(name: &str, value: &str) -> Result<(), String> {
    if !name.bytes().all(is_token) {
        return Err(format!("\"{name}\" is not a valid header name"));
    }
    if value.contains(['\r', '\n']) {
        return Err(format!("The value of the header {name} has a line break"));
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(format!(
            "The value of the header {name} has a control character"
        ));
    }
    Ok(())
}

/// Characters that HTTP allows in methods and header names.
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Part;

    fn request() -> Request {
        Request {
            url: "https://a.io/x".into(),
            ..Request::default()
        }
    }

    #[test]
    fn disabled_and_unnamed_rows_are_left_out() {
        let off = KeyValue {
            enabled: false,
            ..KeyValue::new("off", "1")
        };
        let rows = vec![KeyValue::new("a", "1"), off, KeyValue::new(" ", "2")];
        let prepared = prepare(&Request {
            params: rows.clone(),
            headers: rows,
            ..request()
        })
        .unwrap();
        assert_eq!(prepared.url.query(), Some("a=1"));
        assert_eq!(prepared.headers, [("a".into(), "1".into())]);
    }

    #[test]
    fn auth_becomes_a_header_or_a_parameter() {
        let header = |auth| {
            prepare(&Request { auth, ..request() })
                .unwrap()
                .header("authorization")
                .map(str::to_owned)
        };
        let bearer = Auth::Bearer {
            token: "abc\n".into(),
        };
        assert_eq!(header(bearer).as_deref(), Some("Bearer abc"));
        let basic = Auth::Basic {
            username: "user".into(),
            password: "pass".into(),
        };
        assert_eq!(header(basic).as_deref(), Some("Basic dXNlcjpwYXNz"));
        assert_eq!(header(Auth::Inherit), None);

        let key = Auth::ApiKey {
            name: "key".into(),
            value: "a b".into(),
            placement: ApiKeyPlacement::Query,
        };
        let prepared = prepare(&Request {
            auth: key,
            ..request()
        })
        .unwrap();
        assert_eq!(prepared.url.query(), Some("key=a%20b"));
    }

    #[test]
    fn a_typed_header_wins_over_auth_and_body() {
        let prepared = prepare(&Request {
            headers: vec![
                KeyValue::new("authorization", "Custom"),
                KeyValue::new("content-type", "application/vnd.api+json"),
            ],
            auth: Auth::Bearer { token: "x".into() },
            body: Body::Json { text: "{}".into() },
            ..request()
        })
        .unwrap();
        assert_eq!(prepared.headers.len(), 2);
        assert_eq!(
            prepared.header("Content-Type"),
            Some("application/vnd.api+json")
        );
    }

    #[test]
    fn line_breaks_in_headers_are_explained() {
        let error = prepare(&Request {
            headers: vec![KeyValue::new("X-Token", "a\nb")],
            ..request()
        })
        .unwrap_err();
        assert!(error.contains("X-Token") && error.contains("line break"));
    }

    #[test]
    fn graphql_becomes_json() {
        let body = |variables: &str| {
            prepare(&Request {
                body: Body::GraphQl {
                    query: "query($id: ID) {\n  me \"x\"\n}".into(),
                    variables: variables.into(),
                },
                ..request()
            })
        };
        let PreparedBody::Text(text) = body(" {\"id\": 1.0} ").unwrap().body else {
            panic!("not text")
        };
        assert_eq!(
            text,
            r#"{"query":"query($id: ID) {\n  me \"x\"\n}","variables":{"id": 1.0}}"#
        );
        assert!(body("[1]").unwrap_err().contains("variables"));
        assert!(body("").is_ok());
    }

    #[test]
    fn multipart_drops_a_typed_content_type() {
        let prepared = prepare(&Request {
            headers: vec![KeyValue::new("Content-Type", "multipart/form-data")],
            body: Body::Multipart {
                parts: vec![Part {
                    name: "a".into(),
                    ..Part::default()
                }],
            },
            ..request()
        })
        .unwrap();
        assert_eq!(prepared.header("content-type"), None);
    }

    #[test]
    fn a_missing_file_is_reported() {
        let body = Body::Multipart {
            parts: vec![Part {
                name: "avatar".into(),
                value: PartValue::File(String::new()),
                ..Part::default()
            }],
        };
        let error = prepare(&Request { body, ..request() }).unwrap_err();
        assert!(error.contains("avatar"));
    }

    #[test]
    fn bad_methods_are_rejected() {
        for method in ["", "GE T", "GET\n/"] {
            let method = method.to_owned();
            assert!(
                prepare(&Request {
                    method,
                    ..request()
                })
                .is_err()
            );
        }
    }
}
