//! Turns secrets that were typed into a field into secret variables, because the fields
//! are saved in files that others can read.

use std::collections::BTreeSet;

use crate::{
    model::{Auth, Body, KeyValue, PartValue, Request, Variable},
    state::{COLLECTION_SCOPE, State},
    storage::{Node, Store},
    sync::leaks::{has_known_key, is_secret_name},
    variables::references,
};

type Names = BTreeSet<String>;

/// Changes the fields of a request. Returns the names of the variables that hold the
/// secrets now. `others` are names that would mean something else then.
pub fn hide_in_request(request: &mut Request, others: &Names) -> Vec<String> {
    let mut others = others.clone();
    others.extend(request.captures.iter().map(|c| c.variable.trim().into()));
    let used = used_names(request);
    let mut hider = Hider::new(&mut request.variables, others, used);
    hider.auth(&mut request.auth);
    hider.rows(&mut request.headers);
    hider.rows(&mut request.params);
    match &mut request.body {
        Body::Form { fields } => hider.rows(fields),
        Body::Multipart { parts } => {
            for part in parts {
                if let PartValue::Text(text) = &mut part.value {
                    hider.row(&part.name, text);
                }
            }
        }
        _ => {}
    }
    hider.hidden
}

/// Like [`hide_in_request`], for what a collection or a folder adds to requests. A folder has
/// no variables, so its secrets go to those of the collection.
pub fn hide_in_collection(
    variables: &mut Vec<Variable>,
    headers: &mut [KeyValue],
    auth: &mut Auth,
    others: &Names,
) -> Vec<String> {
    let used = used_names(&(&*headers, &*auth));
    let mut hider = Hider::new(variables, others.clone(), used);
    hider.auth(auth);
    hider.rows(headers);
    hider.hidden
}

/// The names that a request gets from its collection and the environments.
pub fn names_around_requests(store: &Store, state: &State) -> Names {
    let mut names = names_of_environments(store, state);
    names.extend(names_of_values(state, |scope| scope == COLLECTION_SCOPE));
    names.extend(names_of(&store.collection().variables));
    names
}

/// The names that win over those of the collection, and those that its fields and folders
/// use without a definition. The values that the collection got from responses are not in it.
pub fn names_inside_collection(store: &Store, state: &State) -> Names {
    let mut names = names_of_environments(store, state);
    let collection = store.collection();
    let mut used = used_names(&(&collection.headers, &collection.auth));
    add_nodes(store.nodes(), &mut names, &mut used);
    for name in names_of(&collection.variables) {
        used.remove(&name);
    }
    names.extend(used);
    names
}

fn names_of_environments(store: &Store, state: &State) -> Names {
    let is_environment = |scope: &str| scope != COLLECTION_SCOPE && !scope.starts_with("requests/");
    let mut names = names_of_values(state, is_environment);
    for file in store.environments() {
        if let Ok(environment) = &file.environment {
            names.extend(names_of(&environment.value.variables));
        }
    }
    names
}

/// The names of secrets and of the values from responses, which are in no file.
fn names_of_values(state: &State, is_wanted: impl Fn(&str) -> bool) -> Names {
    let values = state.values.iter();
    values
        .filter(|(scope, _)| is_wanted(scope))
        .flat_map(|(_, values)| values.keys())
        .filter_map(|key| key.lines().next())
        .map(str::to_owned)
        .collect()
}

pub fn names_of(variables: &[Variable]) -> impl Iterator<Item = String> + '_ {
    variables.iter().map(|v| v.name.trim().to_owned())
}

fn add_nodes(nodes: &[Node], names: &mut Names, used: &mut Names) {
    for node in nodes {
        match node {
            Node::Folder {
                folder, children, ..
            } => {
                if let Ok(folder) = folder {
                    used.extend(used_names(&(&folder.value.headers, &folder.value.auth)));
                }
                add_nodes(children, names, used);
            }
            Node::Request { request, .. } => {
                if let Ok(request) = request {
                    names.extend(names_of(&request.value.variables));
                }
            }
        }
    }
}

pub(crate) fn used_names(value: &impl serde::Serialize) -> Names {
    let text = serde_json::to_string(value).unwrap_or_default();
    let names = references(&text).into_iter();
    names.map(|(_, name)| name.to_owned()).collect()
}

struct Hider<'a> {
    variables: &'a mut Vec<Variable>,
    others: Names,
    /// Names that the fields use already.
    used: Names,
    hidden: Vec<String>,
}

impl<'a> Hider<'a> {
    fn new(variables: &'a mut Vec<Variable>, others: Names, used: Names) -> Self {
        Self {
            variables,
            others,
            used,
            hidden: Vec::new(),
        }
    }

    fn auth(&mut self, auth: &mut Auth) {
        match auth {
            Auth::Inherit | Auth::None => {}
            Auth::Bearer { token } => self.secret("token", token),
            Auth::Basic { username, password } => {
                self.secret("password", password);
                // Some services take a key as the user name.
                if has_known_key(username) {
                    self.secret("username", username);
                }
            }
            Auth::ApiKey { value, .. } => self.secret("apiKey", value),
            Auth::OAuth2(settings) => {
                self.secret("clientSecret", &mut settings.client_secret);
                self.rows(&mut settings.extra);
            }
        }
    }

    fn rows(&mut self, rows: &mut [KeyValue]) {
        for row in rows {
            self.row(&row.name, &mut row.value);
        }
    }

    fn row(&mut self, name: &str, value: &mut String) {
        if !is_secret_name(name) && !has_known_key(value) {
            return;
        }
        // The scheme stays readable, as in `Bearer {{token}}`.
        if let Some((scheme, rest)) = value.split_once(' ') {
            let lower = scheme.to_lowercase();
            if ["bearer", "basic", "token", "digest"].contains(&&*lower) {
                let variable = match &*lower {
                    "bearer" | "token" => "token".to_owned(),
                    _ => variable_name(name),
                };
                let mut rest = rest.trim().to_owned();
                self.secret(&variable, &mut rest);
                *value = format!("{scheme} {rest}");
                return;
            }
        }
        self.secret(&variable_name(name), value);
    }

    /// Moves a value into a variable, unless it uses one already.
    fn secret(&mut self, name: &str, value: &mut String) {
        let text = value.trim();
        let is_placeholder = text.starts_with('<') && text.ends_with('>');
        if text.is_empty() || is_placeholder || !references(text).is_empty() {
            return;
        }
        let name = self.existing(value).unwrap_or_else(|| {
            let name = self.free_name(name);
            self.variables.push(Variable {
                secret: true,
                ..Variable::new(&name, &*value)
            });
            name
        });
        *value = format!("{{{{{name}}}}}");
        if !self.hidden.contains(&name) {
            self.hidden.push(name);
        }
    }

    /// A secret variable that has this value already.
    fn existing(&self, value: &str) -> Option<String> {
        let is_same = |v: &&Variable| v.enabled && v.secret && v.value == value;
        let name = self.variables.iter().find(is_same)?.name.trim();
        let is_unique = names_of(self.variables).filter(|n| n == name).count() == 1;
        let is_usable = is_unique && !self.others.contains(name) && !references_none(name);
        is_usable.then(|| name.to_owned())
    }

    fn free_name(&self, name: &str) -> String {
        let is_free = |name: &String| {
            !self.others.contains(name)
                && !self.used.contains(name)
                && !names_of(self.variables).any(|n| n == *name)
        };
        let numbered = (2..).map(|number| format!("{name}{number}"));
        let mut names = std::iter::once(name.to_owned()).chain(numbered);
        names.find(is_free).unwrap_or_default()
    }
}

/// Whether a name cannot be used in `{{…}}`.
fn references_none(name: &str) -> bool {
    references(&format!("{{{{{name}}}}}")).is_empty()
}

/// Turns the name of a field, such as `X-Api-Key`, into `xApiKey`.
fn variable_name(field: &str) -> String {
    let words = field.split(|c: char| !c.is_ascii_alphanumeric());
    let mut name = String::new();
    for word in words.filter(|word| !word.is_empty()) {
        let is_shouted = !word.chars().any(|c| c.is_ascii_lowercase());
        let word = if is_shouted {
            word.to_lowercase()
        } else {
            word.to_owned()
        };
        let (first, rest) = word.split_at(1);
        if name.is_empty() {
            name.push_str(&first.to_lowercase());
        } else {
            name.push_str(&first.to_uppercase());
        }
        name.push_str(rest);
    }
    if name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name
    } else {
        "secret".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Capture, CaptureSource, OAuth2, Part};

    fn bearer(token: &str) -> Auth {
        Auth::Bearer {
            token: token.into(),
        }
    }

    fn hide(request: &mut Request) -> Vec<String> {
        let hidden = hide_in_request(request, &Names::new());
        let public = serde_json::to_string(&request.without_secrets()).unwrap();
        assert!(!public.contains("hush"), "{public}");
        hidden
    }

    #[test]
    fn typed_secrets_become_variables() {
        let known = format!("ghp_{}hush", "a1B2".repeat(9));
        let mut request = Request {
            auth: bearer("hush-1"),
            headers: vec![
                KeyValue::new("X-API-Key", "hush-2"),
                KeyValue::new("Authorization", "Bearer hush-3"),
                KeyValue::new("X-Other", &known),
                KeyValue::new("Accept", "text/html"),
            ],
            params: vec![
                KeyValue::new("access_token", "hush-4"),
                KeyValue::new("page", "2"),
            ],
            body: Body::Multipart {
                parts: vec![Part {
                    name: "password".into(),
                    value: PartValue::Text("hush-5".into()),
                    ..Part::default()
                }],
            },
            ..Request::default()
        };
        let names = [
            "token",
            "xApiKey",
            "token2",
            "xOther",
            "accessToken",
            "password",
        ];
        assert_eq!(hide(&mut request), names);
        assert_eq!(request.auth, bearer("{{token}}"));
        let values = |rows: &[KeyValue]| rows.iter().map(|r| r.value.clone()).collect::<Vec<_>>();
        let headers = [
            "{{xApiKey}}",
            "Bearer {{token2}}",
            "{{xOther}}",
            "text/html",
        ];
        assert_eq!(values(&request.headers), headers);
        assert_eq!(values(&request.params), ["{{accessToken}}", "2"]);
        assert!(request.variables.iter().all(|v| v.secret && v.enabled));
        assert_eq!(request.variables[3].value, known);

        // The second time, there is nothing left to do.
        let before = request.clone();
        assert_eq!(hide(&mut request), [""; 0]);
        assert_eq!(request, before);
    }

    #[test]
    fn a_typed_client_secret_becomes_a_variable() {
        let mut request = Request {
            auth: Auth::OAuth2(Box::new(OAuth2 {
                client_id: "me".into(),
                client_secret: "hush-1".into(),
                extra: vec![KeyValue::new("api_key", "hush-2")],
                ..OAuth2::default()
            })),
            ..Request::default()
        };
        assert_eq!(hide(&mut request), ["clientSecret", "apiKey"]);
        let Auth::OAuth2(settings) = &request.auth else {
            panic!("other auth");
        };
        assert_eq!(settings.client_id, "me");
        assert_eq!(settings.client_secret, "{{clientSecret}}");
    }

    #[test]
    fn numbers_are_secrets_too_but_placeholders_are_not() {
        let basic = |password: &str| Request {
            auth: Auth::Basic {
                username: "me".into(),
                password: password.into(),
            },
            ..Request::default()
        };
        assert_eq!(hide(&mut basic("123456")), ["password"]);
        for harmless in ["", " ", "{{pass}}", "a{{pass}}", "<password>"] {
            assert_eq!(hide(&mut basic(harmless)), [""; 0], "{harmless}");
        }
    }

    #[test]
    fn a_name_never_changes_the_meaning_of_another_field() {
        let mut request = Request {
            url: "{{token2}}".into(),
            auth: bearer("hush"),
            variables: vec![Variable::new("token", "shared")],
            captures: vec![Capture {
                variable: "token3".into(),
                source: CaptureSource::Body("$.a".into()),
                enabled: true,
            }],
            ..Request::default()
        };
        let others = Names::from(["token4".to_owned()]);
        assert_eq!(hide_in_request(&mut request, &others), ["token5"]);
    }

    #[test]
    fn the_same_secret_gets_one_variable() {
        let mut request = Request {
            auth: bearer("hush"),
            headers: vec![KeyValue::new("X-Token", "hush")],
            variables: vec![Variable {
                secret: true,
                ..Variable::new("mine", "hush")
            }],
            ..Request::default()
        };
        assert_eq!(hide(&mut request), ["mine"]);
        assert_eq!(request.variables.len(), 1);
        assert_eq!(request.headers[0].value, "{{mine}}");
    }

    #[test]
    fn a_collection_keeps_its_secrets_too() {
        let mut variables = Vec::new();
        let mut headers = [KeyValue::new("Cookie", "id=hush")];
        let mut auth = bearer("hush");
        let others = Names::from(["token".to_owned()]);
        let hidden = hide_in_collection(&mut variables, &mut headers, &mut auth, &others);
        assert_eq!(hidden, ["token2", "cookie"]);
        assert_eq!(auth, bearer("{{token2}}"));
        assert_eq!(headers[0].value, "{{cookie}}");
        assert_eq!(variables.len(), 2);
    }

    #[test]
    fn debug_output_has_no_secrets() {
        let request = Request {
            auth: bearer("hush"),
            headers: vec![KeyValue::new("X-Token", "hush")],
            variables: vec![Variable {
                secret: true,
                ..Variable::new("mine", "hush")
            }],
            ..Request::default()
        };
        let mut state = State::default();
        state.store_request("a.json".as_ref(), &request);
        let scopes = state.scopes(&request, None);
        let mut sent = request.clone();
        sent.url = "https://a.io/hush?key=hush".into();
        let sent = crate::prepare::prepare(&sent).unwrap();
        let text = format!("{request:?} {state:?} {scopes:?} {sent:?}");
        assert!(text.contains("mine") && !text.contains("hush"), "{text}");
    }
}
