//! The data that collections, environments and requests are made of, in the
//! shape in which it is written to disk.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{json, sync::leaks::is_secret_name, variables::references};

/// Version of files that every version of askpad can read.
pub const FORMAT_VERSION: u32 = 1;

/// Version of files with settings that older apps do not know. They then refuse to
/// change the file, instead of removing the settings.
pub const EXTENDED_VERSION: u32 = 2;

/// A file with a version. In memory, the version is always [`FORMAT_VERSION`]. The file
/// gets the lowest one that is safe for its content.
pub trait Versioned {
    fn version_mut(&mut self) -> &mut u32;

    fn needed_version(&self) -> u32 {
        FORMAT_VERSION
    }
}

const fn enabled() -> bool {
    true
}

// serde passes the field by reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(value: &bool) -> bool {
    *value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Stands for a secret in debug output.
#[derive(Debug)]
pub(crate) struct Hidden;

/// A row in a table of parameters, headers or form fields.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default = "enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl fmt::Debug for KeyValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let is_secret = is_secret_name(&self.name);
        debug_row(f, "KeyValue", &self.name, &self.value, is_secret)
            .field("enabled", &self.enabled)
            .finish()
    }
}

fn debug_row<'a, 'b>(
    f: &'a mut fmt::Formatter<'b>,
    kind: &str,
    name: &str,
    value: &str,
    is_secret: bool,
) -> fmt::DebugStruct<'a, 'b> {
    let mut debug = f.debug_struct(kind);
    debug.field("name", &name);
    if is_secret && !value.is_empty() {
        debug.field("value", &Hidden);
    } else {
        debug.field("value", &value);
    }
    debug
}

impl KeyValue {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            enabled: true,
        }
    }
}

impl Default for KeyValue {
    fn default() -> Self {
        Self::new("", "")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    /// Always empty in files when `secret` is set.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    #[serde(default = "enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
}

impl fmt::Debug for Variable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        debug_row(f, "Variable", &self.name, &self.value, self.secret)
            .field("enabled", &self.enabled)
            .field("secret", &self.secret)
            .finish()
    }
}

impl Variable {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            enabled: true,
            secret: false,
        }
    }

    /// The variable as others may see it.
    #[must_use]
    pub fn without_secret(&self) -> Self {
        let mut variable = self.clone();
        if variable.secret {
            variable.value.clear();
        }
        variable
    }
}

impl Default for Variable {
    fn default() -> Self {
        Self::new("", "")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiKeyPlacement {
    #[default]
    Header,
    Query,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Auth {
    /// Use the auth of the folder or collection around it. Means "no auth" on the
    /// collection itself.
    #[default]
    Inherit,
    None,
    Bearer {
        token: String,
    },
    Basic {
        username: String,
        password: String,
    },
    ApiKey {
        name: String,
        value: String,
        #[serde(default)]
        placement: ApiKeyPlacement,
    },
    #[serde(rename = "oauth2")]
    OAuth2(Box<OAuth2>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Grant {
    #[default]
    ClientCredentials,
    /// With PKCE. The user logs in with the browser.
    AuthorizationCode,
}

/// How the client ID and the client secret are sent to the token server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientAuth {
    #[default]
    Basic,
    Body,
}

/// How to get a token. The tokens themselves are in [`crate::oauth::Tokens`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OAuth2 {
    pub grant: Grant,
    pub token_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub authorization_url: String,
    pub client_id: String,
    /// Empty for clients that have none, which is common with PKCE.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client_secret: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(skip_serializing_if = "is_default")]
    pub client_auth: ClientAuth,
    /// An address on this computer, where askpad waits for the end of the login.
    pub redirect_url: String,
    /// Such as `audience` or `resource`, which some servers need.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<KeyValue>,
}

impl Default for OAuth2 {
    fn default() -> Self {
        Self {
            grant: Grant::default(),
            token_url: String::new(),
            authorization_url: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            scope: String::new(),
            client_auth: ClientAuth::default(),
            redirect_url: "http://127.0.0.1:9876/callback".into(),
            extra: Vec::new(),
        }
    }
}

impl fmt::Debug for OAuth2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuth2")
            .field("grant", &self.grant)
            .field("client_id", &self.client_id)
            .field("client_secret", &shown(&self.client_secret))
            .field("extra", &self.extra)
            .finish_non_exhaustive()
    }
}

/// A text that can be a secret, for debug output. A variable is fine, and helps to find a
/// mistake.
fn shown(text: &str) -> &str {
    if !text.is_empty() && references(text).is_empty() {
        "Hidden"
    } else {
        text
    }
}

impl Auth {
    fn needed_version(&self) -> u32 {
        match self {
            Self::OAuth2(_) => EXTENDED_VERSION,
            _ => FORMAT_VERSION,
        }
    }

    pub fn is_inherited(&self) -> bool {
        *self == Self::Inherit
    }
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inherit => f.write_str("Inherit"),
            Self::None => f.write_str("None"),
            Self::Bearer { token } => f.debug_tuple("Bearer").field(&shown(token)).finish(),
            Self::Basic { username, password } => f
                .debug_tuple("Basic")
                .field(&shown(username))
                .field(&shown(password))
                .finish(),
            Self::ApiKey {
                name,
                value,
                placement,
            } => f
                .debug_tuple("ApiKey")
                .field(name)
                .field(&shown(value))
                .field(placement)
                .finish(),
            Self::OAuth2(settings) => settings.fmt(f),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartValue {
    Text(#[serde(with = "text_lines")] String),
    File(String),
}

/// One field of a multipart body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub name: String,
    #[serde(flatten)]
    pub value: PartValue,
    /// Chosen from the file name when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_type: String,
    #[serde(default = "enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl Default for Part {
    fn default() -> Self {
        Self {
            name: String::new(),
            value: PartValue::Text(String::new()),
            content_type: String::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Body {
    #[default]
    None,
    Json {
        #[serde(with = "text_lines")]
        text: String,
    },
    Text {
        #[serde(with = "text_lines")]
        text: String,
        content_type: String,
    },
    #[serde(rename = "graphql")]
    GraphQl {
        #[serde(with = "text_lines")]
        query: String,
        #[serde(default, with = "text_lines", skip_serializing_if = "String::is_empty")]
        variables: String,
    },
    Form {
        fields: Vec<KeyValue>,
    },
    Multipart {
        parts: Vec<Part>,
    },
    File {
        path: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        content_type: String,
    },
    /// Makes the request open a connection instead of sending a body.
    #[serde(rename = "websocket")]
    WebSocket {
        #[serde(default)]
        messages: Vec<Message>,
    },
}

/// A message that is kept for sending it over a WebSocket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(with = "text_lines")]
    pub text: String,
    /// The text is Base64 and is sent as binary data.
    #[serde(default, skip_serializing_if = "is_default")]
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Options {
    pub follow_redirects: bool,
    /// Also give the secrets of the request to other servers that a redirect leads to.
    #[serde(skip_serializing_if = "is_false")]
    pub redirect_secrets: bool,
    pub verify_certificates: bool,
    /// 0 means no limit.
    pub timeout_seconds: u64,
    /// Send the cookies of the collection and keep new ones.
    pub use_cookies: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            follow_redirects: true,
            redirect_secrets: false,
            verify_certificates: true,
            timeout_seconds: 0,
            use_cookies: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureSource {
    /// A `JSONPath`, with or without `$.` at the start.
    Body(String),
    Header(String),
}

/// Puts a part of a successful response into a variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capture {
    pub variable: String,
    #[serde(flatten)]
    pub source: CaptureSource,
    #[serde(default = "enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            variable: String::new(),
            source: CaptureSource::Body(String::new()),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    pub name: String,
    pub method: String,
    /// Without the query, which is in `params`.
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub auth: Auth,
    #[serde(default, skip_serializing_if = "is_default")]
    pub body: Body,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<Capture>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub options: Options,
}

impl Body {
    /// The text of a body that must be JSON.
    pub fn json(&self) -> Option<&str> {
        match self {
            Self::Json { text } => Some(text),
            Self::Text { text, content_type } if json::is_content_type(content_type) => Some(text),
            _ => None,
        }
    }
}

impl Request {
    pub fn is_websocket(&self) -> bool {
        matches!(self.body, Body::WebSocket { .. })
    }

    /// The method as it is shown in lists.
    pub fn method_label(&self) -> &str {
        if self.is_websocket() {
            "WS"
        } else {
            &self.method
        }
    }

    /// The request as it is written to its file.
    #[must_use]
    pub fn without_secrets(&self) -> Self {
        let mut request = self.clone();
        for variable in request.variables.iter_mut().filter(|v| v.secret) {
            variable.value.clear();
        }
        request
    }
}

impl Versioned for Request {
    fn version_mut(&mut self) -> &mut u32 {
        &mut self.version
    }

    fn needed_version(&self) -> u32 {
        self.auth.needed_version()
    }
}

impl Default for Request {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            name: "New request".into(),
            method: "GET".into(),
            url: String::new(),
            params: Vec::new(),
            headers: Vec::new(),
            auth: Auth::default(),
            body: Body::default(),
            variables: Vec::new(),
            captures: Vec::new(),
            options: Options::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub variables: Vec<Variable>,
}

impl Versioned for Environment {
    fn version_mut(&mut self) -> &mut u32 {
        &mut self.version
    }
}

impl Environment {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
            variables: Vec::new(),
        }
    }
}

/// Settings shared by all requests of a collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub version: u32,
    /// Links the collection to data that stays on this computer, such as secrets.
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub auth: Auth,
    /// File and folder names in the order in which they are shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

impl Versioned for Collection {
    fn version_mut(&mut self) -> &mut u32 {
        &mut self.version
    }

    fn needed_version(&self) -> u32 {
        self.auth.needed_version()
    }
}

impl Collection {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: FORMAT_VERSION,
            id: Uuid::new_v4(),
            name: name.into(),
            variables: Vec::new(),
            headers: Vec::new(),
            auth: Auth::default(),
            order: Vec::new(),
        }
    }
}

/// Settings of a folder inside a collection. They win over the ones from outside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub version: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub auth: Auth,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

impl Versioned for Folder {
    fn version_mut(&mut self) -> &mut u32 {
        &mut self.version
    }

    fn needed_version(&self) -> u32 {
        if self.headers.is_empty() && self.auth == Auth::Inherit {
            FORMAT_VERSION
        } else {
            EXTENDED_VERSION
        }
    }
}

impl Folder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
            headers: Vec::new(),
            auth: Auth::default(),
            order: Vec::new(),
        }
    }
}

/// Writes text with several lines as an array of lines, which gives readable
/// diffs. Reads both forms.
mod text_lines {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Text {
        Line(String),
        Lines(Vec<String>),
    }

    pub fn serialize<S: Serializer>(text: &str, serializer: S) -> Result<S::Ok, S::Error> {
        if text.contains('\n') {
            serializer.collect_seq(text.split('\n'))
        } else {
            text.serialize(serializer)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        Ok(match Text::deserialize(deserializer)? {
            Text::Line(line) => line,
            Text::Lines(lines) => lines.join("\n"),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::json;

    use super::*;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
        let text = serde_json::to_string_pretty(value).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&text).unwrap(), value, "{text}");
    }

    fn with_body(body: Body) -> Request {
        Request {
            body,
            ..Request::default()
        }
    }

    #[test]
    fn every_body_type_round_trips() {
        let disabled = KeyValue {
            enabled: false,
            ..KeyValue::new("b", "2")
        };
        for body in [
            Body::None,
            Body::Json {
                text: "{\n  \"id\": {{id}}\n}\n".into(),
            },
            Body::Text {
                text: "a\r\nb".into(),
                content_type: "text/plain".into(),
            },
            Body::GraphQl {
                query: "{ me { id } }".into(),
                variables: String::new(),
            },
            Body::Form {
                fields: vec![KeyValue::new("a", ""), disabled],
            },
            Body::Multipart {
                parts: vec![
                    Part {
                        name: "note".into(),
                        value: PartValue::Text("one\ntwo".into()),
                        ..Part::default()
                    },
                    Part {
                        name: "file".into(),
                        value: PartValue::File("photo.png".into()),
                        content_type: "image/png".into(),
                        enabled: false,
                    },
                ],
            },
            Body::File {
                path: "data.bin".into(),
                content_type: String::new(),
            },
        ] {
            round_trip(&with_body(body));
        }
    }

    #[test]
    fn every_auth_type_round_trips() {
        for auth in [
            Auth::Inherit,
            Auth::None,
            Auth::Bearer {
                token: "{{bearer}}".into(),
            },
            Auth::Basic {
                username: "a".into(),
                password: "b".into(),
            },
            Auth::ApiKey {
                name: "X-Key".into(),
                value: "v".into(),
                placement: ApiKeyPlacement::Query,
            },
        ] {
            round_trip(&Request {
                auth,
                ..Request::default()
            });
        }
    }

    #[test]
    fn collection_environment_and_folder_round_trip() {
        let mut collection = Collection::new("My API");
        collection.variables = vec![Variable {
            secret: true,
            ..Variable::new("token", "")
        }];
        collection.order = vec!["users".into(), "login.json".into()];
        round_trip(&collection);
        round_trip(&Environment {
            variables: vec![Variable::new("host", "localhost")],
            ..Environment::new("dev")
        });
        round_trip(&Folder::new("Users"));
    }

    #[test]
    fn a_plain_request_stays_short() {
        let request = Request {
            name: "Health".into(),
            url: "{{host}}/health".into(),
            ..Request::default()
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({ "version": 1, "name": "Health", "method": "GET", "url": "{{host}}/health" })
        );
    }

    #[test]
    fn long_text_is_stored_as_lines() {
        let request = with_body(Body::Json {
            text: "{\n}".into(),
        });
        assert_eq!(
            serde_json::to_value(&request).unwrap()["body"],
            json!({ "type": "json", "text": ["{", "}"] })
        );
    }

    #[test]
    fn missing_fields_get_defaults() {
        let request: Request = serde_json::from_value(json!({
            "version": 1, "name": "x", "method": "GET", "url": "y",
            "headers": [{ "name": "A" }],
            "options": { "timeout_seconds": 5 },
        }))
        .unwrap();
        assert!(request.headers[0].enabled);
        assert!(request.options.follow_redirects);
        assert!(!request.options.redirect_secrets);
        assert_eq!(request.options.timeout_seconds, 5);
        assert_eq!(request.auth, Auth::Inherit);
    }
}
