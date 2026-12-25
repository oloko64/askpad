//! Writes a request as code. It starts from the prepared request, so the code
//! does what the app does.

mod curl;
mod go;
mod javascript;
mod python;
mod rust;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    model::{Collection, Request},
    prepare::{PreparedBody, PreparedRequest, prepare},
    resolve::{resolve, with_placeholders},
    typed::{hide_in_collection, hide_in_request},
    variables::Scopes,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    #[default]
    Curl,
    JavaScript,
    Python,
    Rust,
    Go,
}

impl Language {
    pub const ALL: [Self; 5] = [
        Self::Curl,
        Self::JavaScript,
        Self::Python,
        Self::Rust,
        Self::Go,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Curl => "curl",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Rust => "Rust",
            Self::Go => "Go",
        }
    }
}

/// Writes the code for a prepared request.
pub fn generate(language: Language, request: &PreparedRequest) -> String {
    match language {
        Language::Curl => curl::generate(request),
        Language::JavaScript => javascript::generate(request),
        Language::Python => python::generate(request),
        Language::Rust => rust::generate(request),
        Language::Go => go::generate(request),
    }
}

/// Writes the code for a request, either with the values of its variables or
/// with the variables as they are written. A token of OAuth 2 is only filled in with the
/// values, and only if it is given.
pub fn export(
    language: Language,
    request: &Request,
    collection: Option<&Collection>,
    scopes: &Scopes,
    with_values: bool,
    token: Option<&str>,
) -> Result<String, String> {
    if request.is_websocket() {
        return Err("There is no code for WebSocket requests yet".into());
    }
    if with_values {
        let resolved = resolve(request, collection, scopes);
        let mut prepared = prepare(&resolved.request)?;
        if prepared.token.is_some()
            && let Some(token) = token
        {
            prepared.set_token(token);
        }
        return Ok(generate(language, &prepared));
    }
    // A typed secret is shown as the variable that it becomes when it is saved.
    let mut request = request.clone();
    let mut collection = collection.cloned();
    let mut names: BTreeSet<_> = scopes.names().into_iter().collect();
    if let Some(Collection {
        variables,
        headers,
        auth,
        ..
    }) = &mut collection
    {
        names.extend(hide_in_collection(variables, headers, auth, &names));
    }
    hide_in_request(&mut request, &names);
    let (request, placeholders) = with_placeholders(&request, collection.as_ref(), scopes);
    let mut code = generate(language, &prepare(&request)?);
    for (placeholder, variable) in placeholders {
        code = code.replace(&placeholder, &variable);
    }
    Ok(code)
}

/// Says in the code that a client certificate is needed. Its files are not known, because
/// askpad only keeps an encrypted copy.
pub fn with_certificate(language: Language, code: &str) -> String {
    let comment = "This server needs a client certificate, which askpad does not copy";
    match language {
        Language::Curl => code.replacen("curl ", "curl --cert client.pem --key client.key ", 1),
        Language::Python => format!("# {comment}\n{code}"),
        Language::JavaScript | Language::Rust | Language::Go => format!("// {comment}\n{code}"),
    }
}

/// Collects lines of code.
#[derive(Default)]
struct Code(String);

impl Code {
    fn line(&mut self, line: impl AsRef<str>) {
        self.0.push_str(line.as_ref());
        self.0.push('\n');
    }
}

/// A string literal that JavaScript, Python and Go read in the same way.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

impl PreparedRequest {
    /// The headers without the one that is written as `basic_auth`.
    fn plain_headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers
            .iter()
            .filter(|(name, _)| {
                self.basic_auth.is_none() || !name.eq_ignore_ascii_case("authorization")
            })
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    fn has_repeated_headers(&self) -> bool {
        self.headers.iter().enumerate().any(|(index, (name, _))| {
            let before = &self.headers[..index];
            before.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
        })
    }

    fn has_body(&self) -> bool {
        self.body != PreparedBody::Empty
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Auth, Body, KeyValue, OAuth2, Options, Part, PartValue, Variable};
    use crate::variables::Source;

    fn show(name: &str, request: &Request) {
        for language in Language::ALL {
            let code = generate(language, &prepare(request).unwrap());
            insta::assert_snapshot!(format!("{name}_{}", language.label()), code);
        }
    }

    #[test]
    fn typed_secrets_are_only_copied_on_request() {
        let request = Request {
            url: "https://a.io".into(),
            headers: vec![KeyValue::new("X-Api-Key", "hush-request")],
            ..Request::default()
        };
        let mut collection = Collection::new("Api");
        collection.auth = Auth::Bearer {
            token: "hush-collection".into(),
        };
        for language in Language::ALL {
            let code = |with_values| {
                let scopes = Scopes::default();
                export(
                    language,
                    &request,
                    Some(&collection),
                    &scopes,
                    with_values,
                    None,
                )
                .unwrap()
            };
            let hidden = code(false);
            assert!(!hidden.contains("hush"), "{hidden}");
            assert!(hidden.contains("{{xApiKey}}") && hidden.contains("{{token}}"));
            assert!(code(true).contains("hush-request"));
        }
    }

    #[test]
    fn a_token_is_only_copied_on_request() {
        let request = Request {
            url: "https://a.io".into(),
            auth: Auth::OAuth2(Box::new(OAuth2 {
                client_secret: "hush-secret".into(),
                ..OAuth2::default()
            })),
            ..Request::default()
        };
        for language in Language::ALL {
            let code = |with_values, token| {
                let scopes = Scopes::default();
                export(language, &request, None, &scopes, with_values, token).unwrap()
            };
            for code in [code(false, Some("hush-token")), code(true, None)] {
                assert!(code.contains("Bearer <access token>"), "{code}");
                assert!(!code.contains("hush"), "{code}");
            }
            let code = code(true, Some("hush-token"));
            assert!(code.contains("Bearer hush-token"), "{code}");
            assert!(!code.contains("hush-secret"), "{code}");
        }
    }

    #[test]
    fn a_client_certificate_is_only_mentioned() {
        let request = prepare(&Request {
            url: "https://a.io".into(),
            ..Request::default()
        });
        let request = request.unwrap();
        for language in Language::ALL {
            let code = with_certificate(language, &generate(language, &request));
            let start = match language {
                Language::Curl => "curl --cert client.pem --key client.key",
                Language::Python => "# This server needs a client certificate",
                _ => "// This server needs a client certificate",
            };
            assert!(code.starts_with(start), "{code}");
        }
    }

    #[test]
    fn json_body() {
        let request = Request {
            method: "POST".into(),
            url: "https://a.io/users".into(),
            params: vec![KeyValue::new("q", "a b&c")],
            headers: vec![KeyValue::new("X-Quote", "it's \"$HOME\" \\ `x`")],
            auth: Auth::Bearer {
                token: "abc".into(),
            },
            body: Body::Json {
                text: "{\n  \"name\": \"O'Neil \\\"x\\\" ${y} `z` \\\\ ação\"\n}".into(),
            },
            ..Request::default()
        };
        show("json", &request);
    }

    #[test]
    fn plain_get() {
        let request = Request {
            url: "https://a.io/".into(),
            ..Request::default()
        };
        show("get", &request);
    }

    #[test]
    fn every_option() {
        let request = Request {
            method: "DELETE".into(),
            url: "https://a.io/[1]".into(),
            headers: vec![
                KeyValue::new("X-A", "1"),
                KeyValue::new("x-a", "2"),
                KeyValue::new("X-Empty", ""),
            ],
            auth: Auth::Basic {
                username: "me".into(),
                password: "p'w".into(),
            },
            options: Options {
                follow_redirects: false,
                verify_certificates: false,
                timeout_seconds: 5,
                ..Options::default()
            },
            ..Request::default()
        };
        show("options", &request);
    }

    #[test]
    fn multipart_body() {
        let part = |name: &str, value| Part {
            name: name.into(),
            value,
            ..Part::default()
        };
        let request = Request {
            method: "POST".into(),
            url: "https://a.io/".into(),
            body: Body::Multipart {
                parts: vec![
                    part("text", PartValue::Text("@a;b\"c\"".into())),
                    Part {
                        content_type: "application/json".into(),
                        ..part("json", PartValue::Text("{\"a\": 1}".into()))
                    },
                    part("file", PartValue::File("/tmp/a b.png".into())),
                    Part {
                        content_type: "text/csv".into(),
                        ..part("typed", PartValue::File("/tmp/x.dat".into()))
                    },
                ],
            },
            ..Request::default()
        };
        show("multipart", &request);
    }

    #[test]
    fn file_body() {
        let request = Request {
            method: "PUT".into(),
            url: "https://a.io/".into(),
            body: Body::File {
                path: "/tmp/data.bin".into(),
                content_type: String::new(),
            },
            ..Request::default()
        };
        show("file", &request);
    }

    #[test]
    fn variables_can_stay_in_the_code() {
        let mut scopes = Scopes::default();
        let variables = [
            Variable::new("base", "https://a.io/v1"),
            Variable::new("host", "a.io"),
            Variable::new("password", "hunter2"),
        ];
        scopes.add(Source::Collection, &variables);
        let request = |url: &str| Request {
            method: "POST".into(),
            url: url.into(),
            params: vec![KeyValue::new("q", "{{q}} x")],
            auth: Auth::Basic {
                username: "me".into(),
                password: "{{password}}".into(),
            },
            body: Body::GraphQl {
                query: "{ me }".into(),
                variables: "{\"id\": {{id}}, \"name\": \"{{name}}\"}".into(),
            },
            ..Request::default()
        };
        let url = |url: &str| {
            let request = Request {
                params: Vec::new(),
                auth: Auth::None,
                body: Body::None,
                method: "GET".into(),
                ..request(url)
            };
            export(Language::Curl, &request, None, &scopes, false, None).unwrap()
        };
        assert_eq!(url("{{base}}/x"), "curl -L '{{base}}/x'\n");
        assert_eq!(url("{{base}}"), "curl -L '{{base}}'\n");
        assert_eq!(url("{{host}}/x"), "curl -L 'https://{{host}}/x'\n");
        assert_eq!(url("{{ host }}"), "curl -L 'https://{{ host }}/'\n");
        assert_eq!(
            url("http://localhost:{{port}}/a/{{id}}"),
            "curl -L 'http://localhost:{{port}}/a/{{id}}'\n"
        );

        let code = export(
            Language::Python,
            &request("{{base}}/x"),
            None,
            &scopes,
            false,
            None,
        );
        let code = code.unwrap();
        assert!(code.contains("{{base}}/x?q={{q}}%20x"), "{code}");
        assert!(code.contains(r#"auth=("me", "{{password}}")"#), "{code}");
        assert!(
            code.contains(r#"\"id\": {{id}}, \"name\": \"{{name}}\""#),
            "{code}"
        );
        assert!(!code.contains("hunter2"));

        let known = Request {
            params: Vec::new(),
            body: Body::None,
            ..request("{{base}}/x")
        };
        let code = export(Language::Curl, &known, None, &scopes, true, None).unwrap();
        assert!(code.contains("'me:hunter2'") && code.contains("https://a.io/v1/x"));
    }
}
