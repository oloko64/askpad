//! Runs the generated code and compares what arrives with what the app sends.
//! Languages that are not installed are skipped.

use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use askpad_core::{
    codegen::{Language, generate},
    http::{Engine, Event},
    model::{Auth, Body, KeyValue, Part, PartValue, Request},
    prepare::prepare,
};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

const TRICKY: &str =
    "{\n  \"a\": \"it's \\\"x\\\" ${y} `z` \\\\ %s ação 日本\",\n\t\"b\": '\"\"\"'\n}\"";

fn cases(dir: &Path) -> Vec<Request> {
    // Windows does not allow quotation marks in names.
    let quote = if cfg!(windows) { "" } else { "\"" };
    let file = dir.join(format!("it's a {quote}file{quote}.txt"));
    fs::write(&file, "file\ncontent \u{1F600}").unwrap();
    let file = file.display().to_string();
    let part = |name: &str, value, content_type: &str| Part {
        name: name.into(),
        value,
        content_type: content_type.into(),
        enabled: true,
    };
    let base = Request {
        method: "POST".into(),
        url: "/a b/[1]/ação".into(),
        params: vec![KeyValue::new("q", "a&b=c d'\"$x"), KeyValue::new("q", "2")],
        headers: vec![
            KeyValue::new("X-Quote", "it's \"$HOME\" \\n `x` %d"),
            KeyValue::new("X-Empty", ""),
        ],
        ..Request::default()
    };
    vec![
        Request {
            method: "GET".into(),
            auth: Auth::Basic {
                username: "me".into(),
                password: "p'\"$w:".into(),
            },
            ..base.clone()
        },
        Request {
            method: "PATCH".into(),
            body: Body::Json {
                text: TRICKY.into(),
            },
            auth: Auth::Bearer {
                token: "abc".into(),
            },
            ..base.clone()
        },
        Request {
            method: "DELETE".into(),
            body: Body::Text {
                text: "one\r\ntwo\u{1}".into(),
                content_type: "text/x-test".into(),
            },
            ..base.clone()
        },
        Request {
            body: Body::Form {
                fields: vec![KeyValue::new("a", "1 + 1 & more"), KeyValue::new("ç", "é")],
            },
            ..base.clone()
        },
        Request {
            method: "PUT".into(),
            body: Body::File {
                path: file.clone(),
                content_type: String::new(),
            },
            ..base.clone()
        },
        Request {
            body: Body::Multipart {
                parts: vec![
                    part("text", PartValue::Text("@a;b=\"c\"\nnext <x".into()), ""),
                    part("json", PartValue::Text(TRICKY.into()), "application/json"),
                    part("file", PartValue::File(file.clone()), ""),
                    part("typed", PartValue::File(file), "text/csv"),
                ],
            },
            ..base
        },
    ]
}

/// The parts of a request that every client must send in the same way.
#[derive(Debug, PartialEq, Eq)]
struct Received {
    method: String,
    target: String,
    headers: Vec<(String, Option<String>)>,
    parts: Vec<Vec<String>>,
}

impl Received {
    fn new(request: &wiremock::Request) -> Self {
        let header = |name: &str| {
            let value = request.headers.get(name)?;
            Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
        };
        let content_type = header("content-type").unwrap_or_default();
        let body = String::from_utf8_lossy(&request.body).into_owned();
        let mut parts = vec![vec![body.clone()]];
        let mut kind = Some(content_type.to_lowercase());
        if let Some((_, boundary)) = content_type.split_once("boundary=") {
            let boundary = format!("--{}", boundary.trim_matches('"'));
            parts = body
                .split(&boundary)
                .filter(|part| part.contains("\r\n\r\n"))
                .map(part)
                .collect();
            kind = Some("multipart".into());
        }
        Self {
            method: request.method.to_string(),
            // Both spellings mean the same, and Python prefers the first one.
            target: request.url[url::Position::BeforePath..]
                .replace("%5B", "[")
                .replace("%5D", "]"),
            headers: ["x-quote", "x-empty", "authorization"]
                .map(|name| (name.to_owned(), header(name)))
                .into_iter()
                .chain([("content-type".to_owned(), kind)])
                .collect(),
            parts,
        }
    }
}

/// Name, file name, type if it matters, and content.
fn part(text: &str) -> Vec<String> {
    let (head, content) = text.split_once("\r\n\r\n").unwrap();
    let field = |name: &str| {
        let start = head.find(&format!(" {name}=\""))? + name.len() + 3;
        let mut value = String::new();
        let mut chars = head[start..].chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => value.extend(chars.next()),
                c => value.push(c),
            }
        }
        Some(value.replace("%22", "\""))
    };
    let name = field("name").unwrap();
    let kind = ["application/json", "text/csv"]
        .into_iter()
        .find(|kind| head.contains(kind));
    vec![
        name,
        // The browser standard gives this name to typed text.
        field("filename")
            .filter(|name| name != "blob")
            .unwrap_or_default(),
        kind.unwrap_or_default().to_owned(),
        // The browser standard changes line breaks in fields.
        content.trim_end_matches("\r\n").replace("\r\n", "\n"),
    ]
}

fn succeeds(program: &str, arguments: &[&str]) -> bool {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.status().is_ok_and(|status| status.success())
}

fn is_installed(language: Language) -> bool {
    match language {
        // The code is for the shells of Linux and macOS.
        Language::Curl => cfg!(unix) && succeeds("curl", &["--version"]),
        Language::Python => succeeds("python3", &["-c", "import requests"]),
        // Older versions have no `openAsBlob`.
        Language::JavaScript => succeeds(
            "node",
            &["-e", "if (!require('fs').openAsBlob) process.exit(1)"],
        ),
        Language::Go => succeeds("go", &["version"]),
        Language::Rust => false,
    }
}

fn command(language: Language, dir: &Path, code: &str) -> Command {
    let (program, arguments, file): (_, &[&str], _) = match language {
        Language::Curl => ("sh", &[], "run.sh"),
        Language::Python => ("python3", &[], "run.py"),
        Language::JavaScript => ("node", &[], "run.mjs"),
        Language::Go => ("go", &["run"], "run.go"),
        Language::Rust => (
            "cargo",
            &["run", "--quiet", "--manifest-path"],
            "Cargo.toml",
        ),
    };
    let file = dir.join(file);
    if language == Language::Rust {
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/main.rs"), code).unwrap();
        let manifest = "[package]\nname = \"generated\"\nedition = \"2024\"\n[workspace]\n\
                        [dependencies]\nreqwest = { version = \"0.13\", features = [\"multipart\"] }\n\
                        tokio = { version = \"1\", features = [\"full\"] }\n";
        fs::write(&file, manifest).unwrap();
    } else {
        fs::write(&file, code).unwrap();
    }
    let mut command = Command::new(program);
    command.args(arguments).arg(file).stdout(Stdio::null());
    command
}

fn check(languages: &[Language]) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let start_server = || {
        runtime.block_on(async {
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            server
        })
    };
    let received = |server: &MockServer| {
        let requests = runtime.block_on(server.received_requests()).unwrap();
        assert_eq!(requests.len(), 1);
        Received::new(&requests[0])
    };
    let mut engine = Engine::new(|| {}).unwrap();
    for (index, case) in cases(dir.path()).into_iter().enumerate() {
        let request_to = |server: &MockServer| {
            let request = Request {
                url: format!("{}{}", server.uri(), case.url),
                ..case.clone()
            };
            prepare(&request).unwrap()
        };
        let server = start_server();
        engine.send(request_to(&server), None);
        let start = Instant::now();
        let result = loop {
            if let Some(Event::Finished { result, .. }) = engine.poll() {
                break result;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        };
        result.unwrap();
        let expected = received(&server);

        for &language in languages {
            let server = start_server();
            let code = generate(language, &request_to(&server));
            let output = command(language, dir.path(), &code)
                .stderr(Stdio::piped())
                .output()
                .unwrap();
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "{index} {language:?}\n{code}\n{errors}"
            );
            assert_eq!(received(&server), expected, "{index} {language:?}\n{code}");
        }
    }
}

fn check_installed(language: Language) {
    if is_installed(language) {
        check(&[language]);
    } else {
        eprintln!("skipped, {} is not installed", language.label());
    }
}

#[test]
fn curl_sends_the_same_request() {
    check_installed(Language::Curl);
}

#[test]
fn python_sends_the_same_request() {
    check_installed(Language::Python);
}

#[test]
fn javascript_sends_the_same_request() {
    check_installed(Language::JavaScript);
}

#[test]
fn go_sends_the_same_request() {
    check_installed(Language::Go);
}

#[test]
#[ignore = "builds a project with its dependencies"]
fn rust_sends_the_same_request() {
    check(&[Language::Rust]);
}
