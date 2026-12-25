//! The data that collections, environments and requests are made of, in the
//! shape in which it is written to disk.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Version of the file format. Raise it when an older app could not read, or
/// would damage, a file written by this version.
pub const FORMAT_VERSION: u32 = 1;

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

/// A row in a table of parameters, headers or form fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default = "enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Auth {
    /// Use the auth of the collection. Means "no auth" on the collection itself.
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
pub struct Options {
    pub follow_redirects: bool,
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

/// Settings of a folder inside a collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub version: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

impl Folder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: FORMAT_VERSION,
            name: name.into(),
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
        assert_eq!(request.options.timeout_seconds, 5);
        assert_eq!(request.auth, Auth::Inherit);
    }
}
