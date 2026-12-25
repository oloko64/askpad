//! Getting tokens of OAuth 2 from a server on this computer.

use std::{
    collections::HashMap,
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use askpad_core::{
    certificates::Candidates,
    http::{Engine, Event, Response},
    key_store::MemoryKeyStore,
    local::LocalStore,
    model::{Auth, ClientAuth, Grant, KeyValue, OAuth2, Options, Request},
    oauth::{NEEDS_LOGIN, TokenSource, Tokens},
    prepare::prepare,
};
use url::Url;
use uuid::Uuid;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

type Form = HashMap<String, String>;

struct Server {
    // Fields drop in this order: the server needs the runtime to shut down.
    mock: MockServer,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    fn new() -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockServer::start());
        let server = Self { mock, runtime };
        server.on("/api", |_| ResponseTemplate::new(200).set_body_string("ok"));
        server
    }

    fn on(
        &self,
        route: &str,
        answer: impl Fn(&wiremock::Request) -> ResponseTemplate + Send + Sync + 'static,
    ) {
        let mock = Mock::given(path(route)).respond_with(answer);
        self.runtime.block_on(mock.mount(&self.mock));
    }

    /// Gives the tokens `access-1`, `access-2` and so on.
    fn on_token(&self, seconds: u64) {
        let count = AtomicUsize::new(0);
        self.on("/token", move |_| {
            let number = count.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(100))
                .set_body_json(serde_json::json!({
                    "access_token": format!("access-{number}"),
                    "refresh_token": format!("refresh-{number}"),
                    "token_type": "Bearer",
                    "expires_in": seconds,
                }))
        });
    }

    fn received(&self, route: &str) -> Vec<wiremock::Request> {
        let requests = self.runtime.block_on(self.mock.received_requests());
        let requests = requests.unwrap().into_iter();
        requests.filter(|r| r.url.path() == route).collect()
    }

    fn forms(&self) -> Vec<Form> {
        let forms = self.received("/token").into_iter();
        forms.map(|request| form(&request.body)).collect()
    }

    fn settings(&self, grant: Grant) -> OAuth2 {
        OAuth2 {
            grant,
            token_url: format!("{}/token", self.mock.uri()),
            authorization_url: "https://login.example.com/authorize?tenant=a".into(),
            client_id: "my client".into(),
            client_secret: "hush/secret".into(),
            scope: "read write".into(),
            redirect_url: "http://127.0.0.1:0/callback".into(),
            extra: vec![
                KeyValue::new("audience", "https://api"),
                KeyValue::new("grant_type", "other"),
            ],
            ..OAuth2::default()
        }
    }

    /// The headers with which the API was called.
    fn tokens(&self) -> Vec<String> {
        let requests = self.received("/api").into_iter();
        requests
            .map(|r| r.headers["authorization"].to_str().unwrap().to_owned())
            .collect()
    }
}

fn form(body: &[u8]) -> Form {
    url::form_urlencoded::parse(body).into_owned().collect()
}

struct Client<'a> {
    server: &'a Server,
    engine: Engine,
    tokens: Arc<Tokens>,
}

impl<'a> Client<'a> {
    fn new(server: &'a Server) -> Self {
        let client = Self {
            server,
            engine: Engine::new(|| {}).unwrap(),
            tokens: Arc::default(),
        };
        // The address of the login in these tests is not on this computer.
        let settings = server.settings(Grant::AuthorizationCode);
        client.tokens.allow(&client.source(&settings).unconfirmed());
        client
    }

    fn source(&self, settings: &OAuth2) -> TokenSource {
        TokenSource::new(settings.clone(), None, Arc::clone(&self.tokens))
    }

    fn start(&mut self, settings: &OAuth2, headers: Vec<KeyValue>) {
        let mut prepared = prepare(&Request {
            url: format!("{}/api", self.server.mock.uri()),
            headers,
            auth: Auth::OAuth2(Box::new(settings.clone())),
            ..Request::default()
        })
        .unwrap();
        prepared.token = prepared.token.map(|_| self.source(settings));
        self.engine.send(prepared, None);
    }

    fn send(&mut self, settings: &OAuth2) -> Result<Response, String> {
        self.start(settings, Vec::new());
        self.finished()
    }

    fn finished(&mut self) -> Result<Response, String> {
        loop {
            if let Event::Finished { result, .. } = self.wait() {
                return result.map(|response| *response);
            }
        }
    }

    fn wait(&mut self) -> Event {
        let start = Instant::now();
        loop {
            match self.engine.poll() {
                None | Some(Event::Sending { .. } | Event::Answered { .. }) => {}
                Some(event) => return event,
            }
            assert!(start.elapsed() < Duration::from_secs(20), "no event");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn get_token(&mut self, settings: &OAuth2) -> askpad_core::http::SendId {
        let source = self.source(settings);
        let options = Options::default();
        self.engine
            .get_token(source, &options, Candidates::default())
    }

    /// Starts a login and returns the address for the browser.
    fn log_in(&mut self, settings: &OAuth2) -> Url {
        self.get_token(settings);
        match self.wait() {
            Event::LoginStarted { url, .. } => Url::parse(&url).unwrap(),
            event => panic!("unexpected event {event:?}"),
        }
    }

    fn received(&mut self) -> Result<(), String> {
        match self.wait() {
            Event::TokenReceived { result, .. } => result,
            event => panic!("unexpected event {event:?}"),
        }
    }
}

/// What the browser does at the end of a login.
fn call_back(server: &Server, login: &Url, pairs: &[(&str, &str)]) -> Option<(u16, String)> {
    let pairs_of_login: Form = login.query_pairs().into_owned().collect();
    let mut url = Url::parse(&pairs_of_login["redirect_uri"]).unwrap();
    url.query_pairs_mut().extend_pairs(pairs);
    let call = async {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client.get(url).send().await.ok()?;
        Some((response.status().as_u16(), response.text().await.unwrap()))
    };
    server.runtime.block_on(call)
}

fn state(login: &Url) -> String {
    let mut pairs = login.query_pairs();
    pairs.find(|(name, _)| name == "state").unwrap().1.into()
}

#[test]
fn the_client_is_sent_in_a_header_or_in_the_body() {
    let server = Server::new();
    server.on_token(3600);
    let mut client = Client::new(&server);
    let mut settings = server.settings(Grant::ClientCredentials);
    assert_eq!(client.send(&settings).unwrap().status, 200);

    let request = &server.received("/token")[0];
    // "my+client:hush%2Fsecret", because the standard wants both parts encoded.
    let expected = "Basic bXkrY2xpZW50Omh1c2glMkZzZWNyZXQ=";
    assert_eq!(request.headers["authorization"], expected);
    let form = &server.forms()[0];
    assert_eq!(form["grant_type"], "client_credentials");
    assert_eq!(form["scope"], "read write");
    assert_eq!(form["audience"], "https://api");
    assert!(!form.contains_key("client_secret") && !form.contains_key("client_id"));

    // Another setting needs another token.
    settings.client_auth = ClientAuth::Body;
    client.send(&settings).unwrap();
    let request = &server.received("/token")[1];
    assert!(!request.headers.contains_key("authorization"));
    let form = &server.forms()[1];
    assert_eq!(form["client_id"], "my client");
    assert_eq!(form["client_secret"], "hush/secret");

    // Now both are known.
    client.send(&settings).unwrap();
    assert_eq!(server.forms().len(), 2);
    let used = ["Bearer access-1", "Bearer access-2", "Bearer access-2"];
    assert_eq!(server.tokens(), used);
}

#[test]
fn a_typed_header_wins_and_needs_no_token() {
    let server = Server::new();
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::ClientCredentials);
    client.start(
        &settings,
        vec![KeyValue::new("authorization", "Bearer own")],
    );
    client.finished().unwrap();
    assert_eq!(server.tokens(), ["Bearer own"]);
    assert_eq!(server.forms(), []);
}

#[test]
fn an_environment_has_its_own_token() {
    let server = Server::new();
    server.on_token(3600);
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::ClientCredentials);
    client.send(&settings).unwrap();
    let source = |name| TokenSource::new(settings.clone(), name, Arc::clone(&client.tokens));
    assert!(source(None).token().is_some());
    assert!(source(Some("live.json")).token().is_none());
}

#[test]
fn a_login_in_the_browser_gives_a_token() {
    let server = Server::new();
    server.on_token(3600);
    let mut client = Client::new(&server);
    let settings = OAuth2 {
        client_secret: String::new(),
        ..server.settings(Grant::AuthorizationCode)
    };
    let error = client.send(&settings).unwrap_err();
    assert!(error.contains(NEEDS_LOGIN), "{error}");
    assert_eq!(server.forms(), []);

    let login = client.log_in(&settings);
    assert_eq!(login.host_str(), Some("login.example.com"));
    let asked: Form = login.query_pairs().into_owned().collect();
    let expected = [
        ("tenant", "a"),
        ("response_type", "code"),
        ("client_id", "my client"),
        ("scope", "read write"),
        ("audience", "https://api"),
        ("code_challenge_method", "S256"),
    ];
    for (name, value) in expected {
        assert_eq!(asked[name], value, "{name}");
    }
    let state = state(&login);
    // Somebody else, or a page that the browser asks for by itself, does not end the login.
    let wrong = call_back(&server, &login, &[("code", "evil"), ("state", "guess")]);
    assert_eq!(wrong.unwrap().0, 400);
    let (status, page) =
        call_back(&server, &login, &[("code", "the code"), ("state", &state)]).unwrap();
    assert_eq!(status, 200);
    assert!(page.contains("You can close this window"), "{page}");
    assert_eq!(client.received(), Ok(()));
    // askpad does not listen anymore.
    assert_eq!(call_back(&server, &login, &[("state", &state)]), None);

    let form = &server.forms()[0];
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "the code");
    assert_eq!(form["client_id"], "my client");
    assert_eq!(form["redirect_uri"], asked["redirect_uri"]);
    assert_eq!(form["code_verifier"].len(), 64);
    assert!(!form.contains_key("client_secret"));

    client.send(&settings).unwrap();
    assert_eq!(server.tokens(), ["Bearer access-1"]);
}

#[test]
fn a_login_can_fail_or_be_canceled() {
    let server = Server::new();
    let mut client = Client::new(&server);
    let mut settings = server.settings(Grant::AuthorizationCode);
    let login = client.log_in(&settings);
    let state = state(&login);
    let pairs = [
        ("error", "access_denied"),
        ("error_description", "Not today"),
        ("state", &state),
    ];
    assert_eq!(call_back(&server, &login, &pairs).unwrap().0, 200);
    let error = client.received().unwrap_err();
    assert!(error.contains("access_denied: Not today"), "{error}");

    let id = client.get_token(&settings);
    let Event::LoginStarted { url, .. } = client.wait() else {
        panic!("no login");
    };
    let login = Url::parse(&url).unwrap();
    client.engine.cancel(id);
    let start = Instant::now();
    while call_back(&server, &login, &[]).is_some() {
        assert!(start.elapsed() < Duration::from_secs(10), "still listens");
    }

    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    settings.redirect_url = format!("http://127.0.0.1:{port}/callback");
    client.get_token(&settings);
    let error = client.received().unwrap_err();
    assert!(error.contains("is in use"), "{error}");

    settings.redirect_url = "http://192.168.0.7:9876/callback".into();
    client.get_token(&settings);
    let error = client.received().unwrap_err();
    assert!(error.contains("must be on this computer"), "{error}");

    settings.redirect_url = "http://127.0.0.1:0/callback".into();
    settings.authorization_url = "file:///usr/bin/true".into();
    client.get_token(&settings);
    let error = client.received().unwrap_err();
    assert!(error.contains("must start with https://"), "{error}");
}

/// Gets a token with a login.
fn log_in(client: &mut Client, settings: &OAuth2) {
    let login = client.log_in(settings);
    let state = state(&login);
    let pairs = [("code", "c"), ("state", &*state)];
    call_back(client.server, &login, &pairs).unwrap();
    client.received().unwrap();
}

#[test]
fn two_requests_share_one_refresh() {
    let server = Server::new();
    let count = AtomicUsize::new(0);
    server.on("/token", move |_| {
        // The first token is too old at once.
        let number = count.fetch_add(1, Ordering::SeqCst) + 1;
        ResponseTemplate::new(200)
            .set_delay(Duration::from_millis(300))
            .set_body_json(serde_json::json!({
                "access_token": format!("access-{number}"),
                "refresh_token": format!("refresh-{number}"),
                "expires_in": if number == 1 { "10" } else { "3600" },
            }))
    });
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::AuthorizationCode);
    log_in(&mut client, &settings);

    client.start(&settings, Vec::new());
    client.start(&settings, Vec::new());
    client.finished().unwrap();
    client.finished().unwrap();
    let forms = server.forms();
    assert_eq!(forms.len(), 2);
    assert_eq!(forms[1]["grant_type"], "refresh_token");
    assert_eq!(forms[1]["refresh_token"], "refresh-1");
    assert!(!forms[1].contains_key("scope"));
    assert_eq!(server.tokens(), ["Bearer access-2", "Bearer access-2"]);
}

#[test]
fn a_new_refresh_token_replaces_the_old_one() {
    let server = Server::new();
    server.on_token(10);
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::AuthorizationCode);
    log_in(&mut client, &settings);
    client.send(&settings).unwrap();
    client.send(&settings).unwrap();
    let used: Vec<_> = server.forms()[1..]
        .iter()
        .map(|form| form["refresh_token"].clone())
        .collect();
    assert_eq!(used, ["refresh-1", "refresh-2"]);
}

#[test]
fn a_canceled_send_keeps_its_new_token() {
    let server = Server::new();
    server.on_token(3600);
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::ClientCredentials);
    let mut prepared = prepare(&Request {
        url: format!("{}/api", server.mock.uri()),
        auth: Auth::OAuth2(Box::new(settings.clone())),
        ..Request::default()
    })
    .unwrap();
    prepared.token = Some(client.source(&settings));
    let id = client.engine.send(prepared, None);
    let start = Instant::now();
    while server.forms().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no request");
    }
    client.engine.cancel(id);
    assert!(matches!(client.wait(), Event::TokensChanged));
    assert!(client.source(&settings).token().is_some());
    assert_eq!(server.tokens(), [""; 0]);
}

#[test]
fn a_refused_refresh_needs_a_new_login() {
    let server = Server::new();
    server.on("/token", |request| {
        if form(&request.body)["grant_type"] == "authorization_code" {
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "a", "refresh_token": "hush-refresh", "expires_in": 1,
            }));
        }
        ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": "invalid_grant",
            "error_description": "hush-refresh of hush/secret\nis too old",
            "debug": "internal",
        }))
    });
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::AuthorizationCode);
    log_in(&mut client, &settings);
    let error = client.send(&settings).unwrap_err();
    assert!(
        error.contains("invalid_grant: ••• of ••• is too old"),
        "{error}"
    );
    assert!(error.contains(NEEDS_LOGIN), "{error}");
    assert!(!error.contains("hush") && !error.contains("internal"));
    assert!(client.source(&settings).token().is_none());
    assert_eq!(server.tokens(), [""; 0]);
}

#[test]
fn unusable_answers_are_explained() {
    let server = Server::new();
    let answers = [
        (200, r#"{"error":"bad_client"}"#, "bad_client"),
        (200, "<html>hush</html>", "is not JSON"),
        (302, "", "redirect"),
        (200, "{}", "no access token"),
        (500, "{}", "status 500"),
        (200, r#"{"access_token":"a\nb"}"#, "cannot be sent"),
        (200, r#"{"access_token":"a","token_type":"DPoP"}"#, "dpop"),
    ];
    let count = AtomicUsize::new(0);
    server.on("/token", move |_| {
        let (status, body, _) = answers[count.fetch_add(1, Ordering::SeqCst)];
        ResponseTemplate::new(status)
            .insert_header("location", "/elsewhere")
            .set_body_string(body)
    });
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::ClientCredentials);
    for (_, _, expected) in answers {
        let error = client.send(&settings).unwrap_err();
        assert!(error.contains(expected), "{expected}: {error}");
        assert!(!error.contains("hush"), "{error}");
    }
    assert!(server.received("/elsewhere").is_empty());
    assert_eq!(server.tokens(), [""; 0]);
}

#[test]
fn other_servers_must_be_confirmed_first() {
    let server = Server::new();
    let mut client = Client::new(&server);
    let settings = OAuth2 {
        token_url: "http://login.internal:8080/token".into(),
        ..server.settings(Grant::ClientCredentials)
    };
    let servers = client.source(&settings).unconfirmed();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].origin, "http://login.internal:8080");
    assert!(!servers[0].is_encrypted);
    let error = client.send(&settings).unwrap_err();
    assert!(error.contains("not allowed"), "{error}");
    client.get_token(&settings);
    assert!(client.received().unwrap_err().contains("not allowed"));

    client.tokens.allow(&servers);
    assert_eq!(client.source(&settings).unconfirmed(), []);
    let other = OAuth2 {
        token_url: "https://login.internal:8080/token".into(),
        ..settings
    };
    assert_eq!(client.source(&other).unconfirmed().len(), 1);
}

#[test]
fn tokens_are_encrypted_on_the_disk() {
    let server = Server::new();
    server.on_token(3600);
    let mut client = Client::new(&server);
    let settings = server.settings(Grant::ClientCredentials);
    client.send(&settings).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = LocalStore::new(dir.path(), Arc::new(MemoryKeyStore::default())).unwrap();
    let id = Uuid::new_v4();
    assert!(client.tokens.save(&store, id).is_err(), "locked");
    let store = store
        .create_with_password("correct horse battery")
        .unwrap()
        .store;
    client.tokens.save(&store, id).unwrap();
    let files = fs::read_dir(dir.path().join("tokens")).unwrap();
    let files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
    assert_eq!(files.len(), 1);
    let file = fs::read(&files[0]).unwrap();
    let file = String::from_utf8_lossy(&file);
    for secret in ["access-1", "refresh-1", "hush", "login.example.com"] {
        assert!(!file.contains(secret), "{secret} in {file}");
    }

    let loaded = Arc::new(Tokens::load(&store, id));
    let source = TokenSource::new(settings, None, loaded);
    let token = source.token().unwrap();
    assert_eq!(*token.access, "access-1");
    let debug = format!("{token:?} {source:?}");
    assert!(
        !debug.contains("access-1") && !debug.contains("hush"),
        "{debug}"
    );
    source.forget();
    assert!(source.token().is_none());
}
