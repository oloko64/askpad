//! Finds values that look like secrets before they are shared.

use std::{fmt, sync::LazyLock};

use regex::Regex;
use zeroize::Zeroizing;

use super::files::is_private;
use crate::{
    bundle::{Bundle, Item},
    model::{Auth, Body, Collection, Environment, Folder, KeyValue, PartValue, Request, Variable},
    storage::{COLLECTION_FILE, ENVIRONMENTS, FOLDER_FILE, REQUESTS},
    variables::{HIDDEN, references},
};

/// Values that can only be secrets.
static PATTERNS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        ("an AWS key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        (
            "a GitHub token",
            r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_\w{60,})",
        ),
        ("a GitLab token", r"\bglpat-[\w-]{20,}"),
        ("a Slack token", r"\bxox[abeoprs]-[A-Za-z0-9-]{10,}"),
        (
            "a Slack webhook",
            r"hooks\.slack\.com/services/[A-Za-z0-9/]{20,}",
        ),
        ("a Stripe key", r"\b(?:[sr]k_live_|whsec_)[A-Za-z0-9]{20,}"),
        ("a Google key", r"\bAIza[\w-]{35}"),
        ("an Anthropic key", r"\bsk-ant-[\w-]{20,}"),
        (
            "an OpenAI key",
            r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}",
        ),
        ("an npm token", r"\bnpm_[A-Za-z0-9]{36}"),
        ("a SendGrid key", r"\bSG\.[\w-]{22}\.[\w-]{43}"),
        (
            "a signed token (JWT)",
            r"\beyJ[\w-]{10,}\.eyJ[\w-]{10,}\.[\w-]{10,}",
        ),
        ("a private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
        (
            "a password in an address",
            r"\b[a-z][a-z0-9+.-]*://[^\s/:@{}]+:[^\s/@{}]+@",
        ),
    ]
    .into_iter()
    .map(|(name, pattern)| (name, Regex::new(pattern).expect("the pattern is valid")))
    .collect()
});

/// Finds pairs also in JSON that is only valid once its variables are filled in.
static JSON_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""((?:[^"\\]|\\.)*)"\s*:\s*"((?:[^"\\]|\\.)*)""#).expect("the pattern is valid")
});

/// Private keys as a whole, and pairs that can be cut off at the end of the text.
static HIDDEN_PARTS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        r#""((?:[^"\\]|\\.)*)"\s*:\s*"((?:[^"\\]|\\.)*)(?:"|\\?\z)"#,
    ]
    .map(|pattern| Regex::new(pattern).expect("the pattern is valid"))
});

/// Where the user can fix a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A variable that can be marked as secret. The file is `None` for the collection.
    Variable {
        file: Option<String>,
        name: String,
    },
    /// Path of a request below `requests`.
    Request(String),
    /// Path of a folder below `requests`.
    Folder(String),
    Elsewhere,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Finding {
    /// Path inside the collections folder.
    pub path: String,
    /// The name of the request, environment or collection.
    pub item: String,
    /// Such as `Header "Authorization"`.
    pub field: String,
    pub reason: String,
    pub place: Place,
    /// The value is only in a commit that was not pushed, and no longer in the file.
    pub is_old: bool,
    value: Zeroizing<String>,
}

impl fmt::Debug for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.path, self.field, self.reason)
    }
}

impl Finding {
    /// Enough to recognize the value, but not to use it.
    pub fn preview(&self) -> String {
        let shown = if self.value.chars().count() < 12 {
            1
        } else {
            4
        };
        let start: String = self.value.chars().take(shown).collect();
        format!("{start}…")
    }

    /// Whether both are about the same value in the same field.
    pub fn is_same(&self, other: &Self) -> bool {
        self.path == other.path && self.field == other.field && self.value == other.value
    }
}

struct Scan {
    path: String,
    item: String,
    place: Place,
    found: Vec<Finding>,
}

/// Checks the content of a file.
pub fn scan(path: &str, text: &str) -> Vec<Finding> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut scan = Scan {
        path: path.to_owned(),
        item: name.to_owned(),
        place: Place::Elsewhere,
        found: Vec::new(),
    };
    if is_private(path) {
        scan.add("File", "a file that usually holds secrets", text);
        return scan.found;
    }
    if let Ok(bundle) = serde_json::from_str::<Bundle>(text) {
        scan.bundle(&bundle);
        // Files of newer versions can look like an empty bundle.
        if !scan.found.is_empty() {
            return scan.found;
        }
    }
    let parts: Vec<_> = path.splitn(3, '/').collect();
    let is_known = match parts[..] {
        [_, COLLECTION_FILE] => scan.read(text, Scan::collection),
        [_, ENVIRONMENTS, file] => scan.read(text, |scan, value| scan.environment(file, value)),
        [_, REQUESTS, file] if name == FOLDER_FILE && file != name => {
            let folder = file.trim_end_matches(FOLDER_FILE).trim_end_matches('/');
            scan.place = Place::Folder(folder.to_owned());
            scan.read(text, Scan::folder)
        }
        [_, REQUESTS, request] => {
            scan.place = Place::Request(request.to_owned());
            scan.read(text, Scan::request)
        }
        _ => false,
    };
    if !is_known {
        scan.json("Content", text);
    }
    scan.found
}

impl Scan {
    /// Returns whether the file could be read.
    fn read<T: serde::de::DeserializeOwned>(
        &mut self,
        text: &str,
        check: impl FnOnce(&mut Self, &T),
    ) -> bool {
        let value = serde_json::from_str(text);
        if let Ok(value) = &value {
            check(self, value);
        }
        value.is_ok()
    }

    fn add(&mut self, field: &str, reason: &str, value: &str) {
        let is_known = |f: &Finding| f.field == field && f.value.as_str() == value;
        if self.found.iter().any(is_known) {
            return;
        }
        self.found.push(Finding {
            path: self.path.clone(),
            item: self.item.clone(),
            field: field.to_owned(),
            reason: format!("looks like {reason}"),
            place: self.place.clone(),
            is_old: false,
            value: Zeroizing::new(value.to_owned()),
        });
    }

    /// Looks for known kinds of keys. Returns whether there was one.
    fn text(&mut self, field: &str, text: &str) -> bool {
        let mut covered: Vec<std::ops::Range<usize>> = Vec::new();
        for (name, pattern) in PATTERNS.iter() {
            for found in pattern.find_iter(text) {
                // The first pattern is the most specific one.
                if covered.iter().any(|range| range.contains(&found.start())) {
                    continue;
                }
                covered.push(found.range());
                self.add(field, name, found.as_str());
            }
        }
        !covered.is_empty()
    }

    /// A value whose name can say that it is secret.
    fn named(&mut self, field: &str, name: &str, value: &str) {
        if !self.text(field, value) && is_secret_name(name) {
            self.secret(field, value);
        }
    }

    /// A value that is always secret, unless it is a variable.
    fn secret(&mut self, field: &str, value: &str) {
        if self.text(field, value) {
            return;
        }
        let value = value.trim();
        let bare = value
            .split_once(' ')
            .filter(|(scheme, _)| {
                ["bearer", "basic", "token", "digest"].contains(&scheme.to_lowercase().as_str())
            })
            .map_or(value, |(_, rest)| rest.trim());
        if is_literal(bare) {
            self.add(field, "a secret", bare);
        }
    }

    fn json(&mut self, field: &str, text: &str) {
        self.text(field, text);
        for pair in JSON_PAIR.captures_iter(text) {
            self.named(&format!("{field}, \"{}\"", &pair[1]), &pair[1], &pair[2]);
        }
    }

    fn rows(&mut self, kind: &str, rows: &[KeyValue]) {
        for row in rows {
            self.named(&format!("{kind} \"{}\"", row.name), &row.name, &row.value);
        }
    }

    fn auth(&mut self, auth: &Auth) {
        match auth {
            Auth::Inherit | Auth::None => {}
            Auth::Bearer { token } => self.secret("Bearer token", token),
            Auth::Basic { password, .. } => self.secret("Password", password),
            Auth::ApiKey { value, .. } => self.secret("API key", value),
            Auth::OAuth2(settings) => {
                self.secret("Client secret", &settings.client_secret);
                self.text("Token address", &settings.token_url);
                self.text("Login address", &settings.authorization_url);
                self.rows("Token parameter", &settings.extra);
            }
        }
    }

    fn variables(&mut self, file: Option<&str>, variables: &[Variable]) {
        for variable in variables {
            self.place = Place::Variable {
                file: file.map(str::to_owned),
                name: variable.name.clone(),
            };
            let field = format!("Variable \"{}\"", variable.name);
            if variable.secret && !variable.value.is_empty() {
                self.add(&field, "a secret", &variable.value);
            } else {
                self.named(&field, &variable.name, &variable.value);
            }
        }
        self.place = Place::Elsewhere;
    }

    /// An export that was copied into a collection. Its values cannot be corrected in the app.
    fn bundle(&mut self, bundle: &Bundle) {
        let file = self.item.clone();
        if let Some(settings) = &bundle.collection {
            self.variables(None, &settings.variables);
            self.rows("Header", &settings.headers);
            self.auth(&settings.auth);
        }
        for environment in &bundle.environments {
            self.variables(None, &environment.variables);
        }
        self.items(&bundle.items);
        self.item = file;
        for finding in &mut self.found {
            finding.item.clone_from(&self.item);
            finding.place = Place::Elsewhere;
        }
    }

    fn items(&mut self, items: &[Item]) {
        for item in items {
            match item {
                Item::Request(request) => self.request(request),
                Item::Folder {
                    headers,
                    auth,
                    items,
                    ..
                } => {
                    self.rows("Header", headers);
                    self.auth(auth);
                    self.items(items);
                }
            }
        }
    }

    fn collection(&mut self, collection: &Collection) {
        self.item.clone_from(&collection.name);
        self.variables(None, &collection.variables);
        self.rows("Header", &collection.headers);
        self.auth(&collection.auth);
    }

    fn folder(&mut self, folder: &Folder) {
        self.item.clone_from(&folder.name);
        self.rows("Header", &folder.headers);
        self.auth(&folder.auth);
    }

    fn environment(&mut self, file: &str, environment: &Environment) {
        self.item.clone_from(&environment.name);
        self.variables(Some(file), &environment.variables);
    }

    fn request(&mut self, request: &Request) {
        self.item.clone_from(&request.name);
        self.text("Address", &request.url);
        self.rows("Parameter", &request.params);
        self.rows("Header", &request.headers);
        self.auth(&request.auth);
        for variable in &request.variables {
            let field = format!("Variable \"{}\"", variable.name);
            let is_captured = request
                .captures
                .iter()
                .any(|capture| capture.enabled && capture.variable.trim() == variable.name.trim());
            if variable.secret && !variable.value.is_empty() {
                self.add(&field, "a secret", &variable.value);
            } else if is_captured && is_literal(&variable.value) {
                self.add(&field, "a value from a response", &variable.value);
            } else {
                self.named(&field, &variable.name, &variable.value);
            }
        }
        match &request.body {
            Body::None | Body::File { .. } => {}
            Body::Json { text } | Body::Text { text, .. } => self.json("Body", text),
            Body::GraphQl { query, variables } => {
                self.text("Query", query);
                self.json("GraphQL variables", variables);
            }
            Body::Form { fields } => self.rows("Field", fields),
            Body::Multipart { parts } => {
                for part in parts {
                    if let PartValue::Text(text) = &part.value {
                        self.named(&format!("Field \"{}\"", part.name), &part.name, text);
                    }
                }
            }
            Body::WebSocket { messages } => {
                for message in messages {
                    self.json(&format!("Message \"{}\"", message.name), &message.text);
                }
            }
        }
    }
}

/// Whether a text has the form of a key that some service gives out.
pub(crate) fn has_known_key(text: &str) -> bool {
    PATTERNS.iter().any(|(_, pattern)| pattern.is_match(text))
}

/// Puts [`HIDDEN`] in the place of everything that looks like a secret.
pub(crate) fn hide_keys(text: &str) -> String {
    let [private_key, pair] = &*HIDDEN_PARTS;
    let mut ranges: Vec<_> = PATTERNS
        .iter()
        .flat_map(|(_, pattern)| pattern.find_iter(text))
        .chain(private_key.find_iter(text))
        .map(|found| found.range())
        .collect();
    for found in pair.captures_iter(text) {
        let value = found.get(2).filter(|value| !value.is_empty());
        if let Some(value) = value.filter(|_| is_secret_name(&found[1])) {
            ranges.push(value.range());
        }
    }
    ranges.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for range in ranges {
        if range.start >= copied {
            out.push_str(&text[copied..range.start]);
            out.push_str(HIDDEN);
        }
        copied = copied.max(range.end);
    }
    out.push_str(&text[copied..]);
    out
}

/// Whether a header of a response is hidden until the user wants to see it.
pub fn is_secret_header(name: &str, value: &str) -> bool {
    let is_address = value.contains("://") || name.eq_ignore_ascii_case("location");
    is_secret_name(name) || has_known_key(value) || (is_address && value.contains(['?', '#']))
}

pub(crate) fn is_secret_name(name: &str) -> bool {
    const PARTS: [&str; 12] = [
        "token",
        "password",
        "passwd",
        "passphrase",
        "secret",
        "apikey",
        "accesskey",
        "privatekey",
        "credential",
        "authorization",
        "sessionid",
        "cookie",
    ];
    // Such as `token_type`, `max_tokens` and `password_url`.
    const ENDS: [&str; 10] = [
        "type", "url", "uri", "endpoint", "name", "tokens", "count", "limit", "expires", "length",
    ];
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    PARTS.iter().any(|part| name.contains(part)) && !ENDS.iter().any(|end| name.ends_with(end))
}

/// Whether a value is written out, and is not a variable or a placeholder.
fn is_literal(value: &str) -> bool {
    let value = value.trim();
    let is_placeholder = (value.starts_with('<') && value.ends_with('>'))
        || value
            .chars()
            .all(|c| matches!(c, '*' | 'x' | 'X' | '.' | '…'))
        || value.to_lowercase().starts_with("your");
    let is_plain = value.parse::<f64>().is_ok() || matches!(value, "true" | "false" | "null");
    !value.is_empty() && references(value).is_empty() && !is_placeholder && !is_plain
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Capture, CaptureSource, Message, OAuth2, Part};

    fn fields(path: &str, value: &impl serde::Serialize) -> Vec<String> {
        let text = serde_json::to_string_pretty(value).unwrap();
        scan(path, &text).into_iter().map(|f| f.field).collect()
    }

    fn in_request(change: impl FnOnce(&mut Request)) -> Vec<String> {
        let mut request = Request::default();
        change(&mut request);
        fields("api/requests/a.json", &request)
    }

    fn json(text: &str) -> Vec<String> {
        in_request(|request| request.body = Body::Json { text: text.into() })
    }

    #[test]
    fn secrets_of_a_folder_are_found() {
        let folder = Folder {
            headers: vec![
                KeyValue::new("X-Api-Key", "abc"),
                KeyValue::new("X-Team", "a"),
            ],
            auth: Auth::Bearer {
                token: "abc".into(),
            },
            ..Folder::new("Admin")
        };
        let text = serde_json::to_string_pretty(&folder).unwrap();
        let found = scan("api/requests/users/admin/folder.json", &text);
        let fields: Vec<_> = found.iter().map(|f| f.field.as_str()).collect();
        assert_eq!(fields, ["Header \"X-Api-Key\"", "Bearer token"]);
        assert_eq!(found[0].place, Place::Folder("users/admin".into()));
        assert_eq!(found[0].item, "Admin");
    }

    #[test]
    fn known_keys_are_found_and_similar_text_is_not() {
        let long = "a1B2".repeat(20);
        let cases = [
            ("AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7"),
            (&*format!("ghp_{}", &long[..36]), "ghp_short"),
            (&*format!("github_pat_{long}"), "github_pat_x"),
            (&*format!("glpat-{}", &long[..20]), "glpat-x"),
            (&*format!("xoxb-{}", &long[..12]), "xoxb-"),
            (
                &*format!("https://hooks.slack.com/services/{}", &long[..24]),
                "https://hooks.slack.com/services/",
            ),
            (&*format!("sk_live_{}", &long[..24]), "sk_test_abc"),
            (&*format!("AIza{}", &long[..35]), "AIzaShort"),
            (&*format!("sk-ant-api03-{}", &long[..30]), "sk-ant-"),
            (&*format!("sk-proj-{}", &long[..40]), "sk-learn"),
            (&*format!("npm_{}", &long[..36]), "npm_install"),
            (
                &*format!("SG.{}.{}", &long[..22], &long[..43]),
                "SG.short.key",
            ),
            (
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dozjgNryP4J3jVmN",
                "eyJhbGciOiJIUzI1NiJ9",
            ),
            (
                "-----BEGIN RSA PRIVATE KEY-----",
                "-----BEGIN PUBLIC KEY-----",
            ),
            ("postgres://admin:hunter2@db/app", "https://host:8080/a@b"),
            (
                "https://me:hunter2@host/",
                "https://{{user}}:{{pass}}@host/",
            ),
        ];
        assert!(cases.len() >= PATTERNS.len());
        for (secret, harmless) in cases {
            let text = |text: &str| json(&format!("{{ \"note\": \"see {text} here\" }}"));
            assert_ne!(text(secret), [""; 0], "{secret}");
            assert_eq!(text(harmless), [""; 0], "{harmless}");
        }
    }

    #[test]
    fn headers_that_can_hold_a_secret_are_known() {
        for (name, value) in [
            ("Set-Cookie", "a=b"),
            ("X-Auth-Token", "a"),
            ("Location", "/callback?code=a"),
            ("Link", "<https://a.io/?page=2&key=a>"),
        ] {
            assert!(is_secret_header(name, value), "{name}");
        }
        for (name, value) in [
            ("Content-Type", "text/html"),
            ("Location", "https://a.io/users/1"),
            ("Accept-CH", "what?"),
        ] {
            assert!(!is_secret_header(name, value), "{name}");
        }
    }

    #[test]
    fn every_field_of_a_request_is_checked() {
        let bearer = |token: &str| {
            let token = token.to_owned();
            in_request(|request| request.auth = Auth::Bearer { token })
        };
        assert_eq!(bearer("abc123"), ["Bearer token"]);
        for harmless in [
            "",
            "{{token}}",
            " {{ token }} ",
            "<token>",
            "xxxx",
            "your-token",
        ] {
            assert_eq!(bearer(harmless), [""; 0], "{harmless}");
        }
        let found = in_request(|request| {
            request.url = "https://me:pw@host".into();
            request.params = vec![KeyValue::new("api_key", "k1"), KeyValue::new("page", "k1")];
            request.headers = vec![
                KeyValue::new("Authorization", "Bearer abc"),
                KeyValue::new("X-Api-Key", "abc"),
                KeyValue::new("Cookie", "sid=1"),
                KeyValue::new("Authorization", "Bearer {{token}}"),
                KeyValue::new("Accept", "abc"),
            ];
            request.variables = vec![
                Variable::new("password", "pw"),
                Variable::new("filled", "from a response"),
                Variable::new("host", "a.io"),
                Variable {
                    secret: true,
                    ..Variable::new("edited", "by hand")
                },
            ];
            request.captures = vec![Capture {
                variable: "filled".into(),
                source: CaptureSource::Body("x".into()),
                enabled: true,
            }];
            request.body = Body::Form {
                fields: vec![KeyValue::new("client_secret", "s")],
            };
        });
        assert_eq!(
            found,
            [
                "Address",
                "Parameter \"api_key\"",
                "Header \"Authorization\"",
                "Header \"X-Api-Key\"",
                "Header \"Cookie\"",
                "Variable \"password\"",
                "Variable \"filled\"",
                "Variable \"edited\"",
                "Field \"client_secret\"",
            ]
        );
    }

    #[test]
    fn bodies_are_checked() {
        assert_eq!(
            json("{ \"id\": {{id}}, \"user\": { \"password\": \"hunter2\" } }"),
            ["Body, \"password\""]
        );
        for harmless in [
            r#"{ "password": "{{password}}" }"#,
            r#"{ "grant_type": "password", "token_type": "bearer" }"#,
            r#"{ "max_tokens": 100, "token_count": "5", "is_secret": "true" }"#,
        ] {
            assert_eq!(json(harmless), [""; 0], "{harmless}");
        }
        let found = in_request(|request| {
            request.body = Body::Multipart {
                parts: vec![Part {
                    name: "token".into(),
                    value: PartValue::Text("abc".into()),
                    ..Part::default()
                }],
            };
        });
        assert_eq!(found, ["Field \"token\""]);
        let found = in_request(|request| {
            request.body = Body::WebSocket {
                messages: vec![Message {
                    name: "login".into(),
                    text: r#"{"token":"abc"}"#.into(),
                    binary: false,
                }],
            };
        });
        assert_eq!(found, ["Message \"login\", \"token\""]);
    }

    #[test]
    fn variables_say_how_to_fix_them() {
        let mut environment = Environment::new("Dev");
        environment.variables = vec![
            Variable::new("api_key", "abc"),
            Variable::new("host", "a.io"),
            Variable {
                secret: true,
                ..Variable::new("safe", "")
            },
            Variable {
                secret: true,
                ..Variable::new("edited", "by hand")
            },
        ];
        let text = serde_json::to_string(&environment).unwrap();
        let found = scan("api/environments/dev.json", &text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].item, "Dev");
        assert_eq!(
            found[0].place,
            Place::Variable {
                file: Some("dev.json".into()),
                name: "api_key".into()
            }
        );
        assert!(found[1].field.contains("edited"));

        let mut collection = Collection::new("Api");
        collection.auth = Auth::Basic {
            username: "me".into(),
            password: "hunter2".into(),
        };
        assert_eq!(fields("api/collection.json", &collection), ["Password"]);
    }

    #[test]
    fn a_client_secret_is_found() {
        let auth = |secret: &str, key: &str| {
            in_request(|request| {
                request.auth = Auth::OAuth2(Box::new(OAuth2 {
                    client_secret: secret.into(),
                    extra: vec![KeyValue::new("api_key", key)],
                    ..OAuth2::default()
                }));
            })
        };
        assert_eq!(auth("{{secret}}", "{{key}}"), [""; 0]);
        let found = ["Client secret", "Token parameter \"api_key\""];
        assert_eq!(auth("hunter2", "hunter3"), found);
    }

    #[test]
    fn an_export_with_secrets_is_found_under_every_name() {
        let secret = |name: &str, value: &str| Variable {
            secret: true,
            ..Variable::new(name, value)
        };
        let request = Request {
            variables: vec![secret("c", "hush-3")],
            ..Request::default()
        };
        let mut environment = Environment::new("Dev");
        environment.variables = vec![secret("b", "hush-2")];
        let bundle = Bundle {
            collection: Some(crate::bundle::Settings {
                variables: vec![secret("a", "hush-1")],
                ..Default::default()
            }),
            environments: vec![environment],
            items: vec![Item::Folder {
                name: "Users".into(),
                headers: Vec::new(),
                auth: Auth::Bearer {
                    token: "hush-4".into(),
                },
                items: vec![Item::Request(Box::new(request))],
            }],
            ..Bundle::default()
        };
        for path in ["api/requests/a.json", "api/environments/a.json", "a.json"] {
            let found = scan(path, &bundle.to_json());
            let fields: Vec<_> = found.iter().map(|f| f.field.as_str()).collect();
            let expected = [
                "Variable \"a\"",
                "Variable \"b\"",
                "Bearer token",
                "Variable \"c\"",
            ];
            assert_eq!(fields, expected, "{path}");
            assert!(found.iter().all(|f| f.place == Place::Elsewhere));
            assert!(found.iter().all(|f| f.item == "a.json"));
            assert_eq!(scan(path, &bundle.clone().without_secrets().to_json()), []);
        }
    }

    #[test]
    fn other_files_are_checked_as_text() {
        let broken = "<<<<<<< HEAD\n  \"password\": \"hunter2\",\n";
        let found = scan("api/requests/a.json", broken);
        assert_eq!(found[0].field, "Content, \"password\"");
        assert_eq!(scan("notes.md", "nothing here"), []);
        assert_eq!(scan(".env", "A=1").len(), 1);
        assert_eq!(scan("keys.pem", "-----BEGIN PRIVATE KEY-----").len(), 1);
    }

    #[test]
    fn values_are_never_shown() {
        let request = Request {
            auth: Auth::Bearer {
                token: "abcdefghijklmnop".into(),
            },
            ..Request::default()
        };
        let text = serde_json::to_string(&request).unwrap();
        let found = &scan("api/requests/a.json", &text)[0];
        assert_eq!(found.preview(), "abcd…");
        assert!(!format!("{found:?}").contains("abcd"));
    }
}
