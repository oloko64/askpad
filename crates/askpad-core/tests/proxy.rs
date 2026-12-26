//! Sends requests through real HTTP and SOCKS5 proxies on this computer.

use std::{
    net::SocketAddr,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use askpad_core::{
    certificates::Candidates,
    http::{Engine, Event},
    key_store::MemoryKeyStore,
    local::LocalStore,
    log::State,
    model::{Grant, OAuth2, Options, Request},
    oauth::{TokenSource, Tokens},
    prepare::prepare,
    proxy::{Login, Mode, Proxy, Setting},
};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use rustls_pki_types::PrivateKeyDer;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    runtime::Runtime,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs},
};

const USER: &str = "me@work";
/// Has everything that an address would change.
const PASSWORD: &str = "hush:%41 /@é";
/// Nobody knows this name, so only the proxy can lead there.
const HOST: &str = "api.invalid";

type Seen = Arc<Mutex<Vec<String>>>;

/// A server, and a proxy that leads every name to it.
struct Net {
    runtime: Runtime,
    seen: Seen,
    http: SocketAddr,
    socks: SocketAddr,
    /// Answers with and without TLS.
    server: SocketAddr,
    dir: TempDir,
}

async fn head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => break,
        }
    }
    String::from_utf8(head).unwrap()
}

async fn http_proxy(mut client: TcpStream, server: SocketAddr, login: Option<String>, seen: Seen) {
    let head = head(&mut client).await;
    if head.is_empty() {
        return;
    }
    seen.lock().unwrap().push(head.clone());
    let sent = head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case("proxy-authorization")
            .then(|| value.to_owned())
    });
    let refusal = if login.is_some() && sent != login {
        Some("407 Proxy Authentication Required")
    } else if head.contains("blocked.invalid") {
        Some("403 Forbidden")
    } else {
        None
    };
    if let Some(status) = refusal {
        let answer = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        let _ = client.write_all(answer.as_bytes()).await;
        let _ = client.read_to_end(&mut Vec::new()).await;
        return;
    }
    let mut server = TcpStream::connect(server).await.unwrap();
    if head.starts_with("CONNECT ") {
        client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
    } else {
        server.write_all(head.as_bytes()).await.unwrap();
    }
    let _ = copy_bidirectional(&mut client, &mut server).await;
}

async fn socks_proxy(
    mut client: TcpStream,
    server: SocketAddr,
    login: Option<(String, String)>,
    seen: Seen,
) -> std::io::Result<()> {
    async fn text(client: &mut TcpStream) -> std::io::Result<String> {
        let mut text = vec![0; client.read_u8().await?.into()];
        client.read_exact(&mut text).await?;
        Ok(String::from_utf8(text).unwrap())
    }
    client.read_u8().await?;
    let mut methods = vec![0; client.read_u8().await?.into()];
    client.read_exact(&mut methods).await?;
    let method = if login.is_some() { 2 } else { 0 };
    if !methods.contains(&method) {
        client.write_all(&[5, 255]).await?;
        client.read_to_end(&mut Vec::new()).await?;
        return Ok(());
    }
    client.write_all(&[5, method]).await?;
    if let Some(login) = login {
        client.read_u8().await?;
        let sent = (text(&mut client).await?, text(&mut client).await?);
        let is_right = sent == login;
        client.write_all(&[1, u8::from(!is_right)]).await?;
        if !is_right {
            client.read_to_end(&mut Vec::new()).await?;
            return Ok(());
        }
    }
    let mut start = [0; 4];
    client.read_exact(&mut start).await?;
    let host = if start[3] == 3 {
        text(&mut client).await?
    } else {
        let mut address = [0; 4];
        client.read_exact(&mut address).await?;
        std::net::Ipv4Addr::from(address).to_string()
    };
    let port = client.read_u16().await?;
    seen.lock().unwrap().push(format!("{host}:{port}"));
    let status = if host == "blocked.invalid" { 2 } else { 0 };
    client
        .write_all(&[5, status, 0, 1, 0, 0, 0, 0, 0, 0])
        .await?;
    if status == 0 {
        let mut server = TcpStream::connect(server).await?;
        copy_bidirectional(&mut client, &mut server).await?;
    }
    Ok(())
}

async fn serve(stream: TcpStream, acceptor: TlsAcceptor) {
    let mut first = [0];
    stream.peek(&mut first).await.unwrap_or_default();
    if first[0] == 22 {
        if let Ok(stream) = acceptor.accept(stream).await {
            answer(stream).await;
        }
    } else {
        answer(stream).await;
    }
}

/// Echoes over a WebSocket, gives tokens, and otherwise says hello.
async fn answer(mut stream: impl AsyncReadExt + AsyncWriteExt + Unpin) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => return,
        }
    }
    let head = String::from_utf8(head).unwrap();
    let key = head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case("sec-websocket-key")
            .then_some(value)
    });
    if let Some(key) = key {
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
        let answer = format!(
            "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: websocket\r\n\
             sec-websocket-accept: {accept}\r\n\r\n"
        );
        stream.write_all(answer.as_bytes()).await.unwrap();
        let _ = stream.read_to_end(&mut Vec::new()).await;
        return;
    }
    let body = r#"{"access_token":"t","token_type":"bearer","tag_name":"v999.0.0"}"#;
    let answer = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
    let _ = stream.read_to_end(&mut Vec::new()).await;
}

impl Net {
    fn new(asks_for_login: bool) -> Self {
        let runtime = Runtime::new().unwrap();
        let seen = Seen::default();
        let bind = || runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let (http, socks, server) = (bind(), bind(), bind());
        let address = |listener: &TcpListener| listener.local_addr().unwrap();
        let addresses = (address(&http), address(&socks), address(&server));
        let target = addresses.2;

        let own = rcgen::generate_simple_self_signed([HOST.to_owned()]).unwrap();
        let key = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![own.cert.der().clone()], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        runtime.spawn(async move {
            while let Ok((stream, _)) = server.accept().await {
                tokio::spawn(serve(stream, acceptor.clone()));
            }
        });
        let header = asks_for_login.then(|| {
            let login = BASE64_STANDARD.encode(format!("{USER}:{PASSWORD}"));
            format!("Basic {login}")
        });
        let log = Arc::clone(&seen);
        runtime.spawn(async move {
            while let Ok((stream, _)) = http.accept().await {
                tokio::spawn(http_proxy(stream, target, header.clone(), Arc::clone(&log)));
            }
        });
        let login = asks_for_login.then(|| (USER.to_owned(), PASSWORD.to_owned()));
        let log = Arc::clone(&seen);
        runtime.spawn(async move {
            while let Ok((stream, _)) = socks.accept().await {
                tokio::spawn(socks_proxy(stream, target, login.clone(), Arc::clone(&log)));
            }
        });
        Self {
            runtime,
            seen,
            http: addresses.0,
            socks: addresses.1,
            server: addresses.2,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn proxies(&self) -> [String; 2] {
        [
            format!("http://{}", self.http),
            format!("socks5h://{}", self.socks),
        ]
    }

    fn proxy(&self, address: &str, password: Option<&str>) -> Proxy {
        let local = LocalStore::new(self.dir.path(), Arc::<MemoryKeyStore>::default()).unwrap();
        let local = local.open().unwrap().store;
        if let Some(password) = password {
            let login = Login {
                user: USER.into(),
                password: password.into(),
            };
            login.save(&local).unwrap();
        }
        let setting = Setting {
            mode: Mode::Own,
            address: address.into(),
            has_login: password.is_some(),
            ..Setting::default()
        };
        let proxy = Proxy::new(&setting, &local);
        std::fs::remove_dir_all(self.dir.path()).unwrap();
        proxy
    }

    fn engine(&self, address: &str, password: Option<&str>) -> Engine {
        let mut engine = Engine::new(|| {}).unwrap();
        engine.set_proxy(self.proxy(address, password));
        engine
    }

    fn take_seen(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

fn wait(engine: &mut Engine) -> Event {
    let start = Instant::now();
    loop {
        match engine.poll() {
            Some(Event::Sending { request, .. }) => {
                assert!(!format!("{request:?}").to_lowercase().contains("proxy"));
            }
            Some(Event::Answered { .. } | Event::TokensChanged) => {}
            Some(event) => return event,
            None => std::thread::sleep(Duration::from_millis(5)),
        }
        assert!(start.elapsed() < Duration::from_secs(30), "no event");
    }
}

fn request(url: &str) -> Request {
    Request {
        url: url.into(),
        options: Options {
            verify_certificates: false,
            ..Options::default()
        },
        ..Request::default()
    }
}

fn send(engine: &mut Engine, url: &str) -> Result<u16, String> {
    engine.send(prepare(&request(url)).unwrap(), None);
    match wait(engine) {
        Event::Finished { result, .. } => result.map(|response| response.status),
        event => panic!("unexpected event {event:?}"),
    }
}

fn open_socket(engine: &mut Engine, url: &str) -> Result<(), String> {
    let mut request = request(url);
    request.body = askpad_core::model::Body::WebSocket { messages: vec![] };
    let socket = engine.connect(prepare(&request).unwrap(), None);
    let start = Instant::now();
    loop {
        match &socket.log().state {
            State::Open { .. } => return Ok(()),
            State::Failed(error) => return Err(error.clone()),
            _ => {}
        }
        assert!(start.elapsed() < Duration::from_secs(30), "no connection");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn everything_goes_through_the_proxy() {
    for (asks, password) in [(false, None), (true, Some(PASSWORD))] {
        let net = Net::new(asks);
        for address in net.proxies() {
            let mut engine = net.engine(&address, password);
            for scheme in ["http", "https"] {
                let url = format!("{scheme}://{HOST}/a");
                assert_eq!(send(&mut engine, &url), Ok(200), "{address} {url}");
                let seen = net.take_seen();
                assert!(seen.len() == 1 && seen[0].contains(HOST), "{seen:?}");
            }
            for scheme in ["ws", "wss"] {
                let url = format!("{scheme}://{HOST}/live");
                assert_eq!(open_socket(&mut engine, &url), Ok(()), "{address} {url}");
                assert_eq!(net.take_seen().len(), 1);
            }

            engine.check_for_updates(&format!("http://{HOST}/latest"));
            let Event::UpdatesChecked { result, .. } = wait(&mut engine) else {
                panic!("no check")
            };
            assert_eq!(result.unwrap().unwrap().to_string(), "999.0.0");
            assert_eq!(net.take_seen().len(), 1);

            let settings = OAuth2 {
                grant: Grant::ClientCredentials,
                token_url: format!("http://{HOST}/token"),
                client_id: "me".into(),
                ..OAuth2::default()
            };
            let tokens = Arc::<Tokens>::default();
            let source = TokenSource::new(settings, None, Arc::clone(&tokens));
            tokens.allow(&source.unconfirmed());
            engine.get_token(source, &Options::default(), Candidates::default());
            let Event::TokenReceived { result, .. } = wait(&mut engine) else {
                panic!("no token")
            };
            assert_eq!(result, Ok(()));
            assert_eq!(net.take_seen().len(), 1);
        }
    }
}

#[test]
fn a_refused_login_is_explained() {
    let net = Net::new(true);
    for address in net.proxies() {
        for (password, expected) in [
            (None, "needs a user name and a password"),
            (
                Some("wrong-hush"),
                "does not accept the user name and the password",
            ),
        ] {
            let mut engine = net.engine(&address, password);
            let expected = format!("The proxy {address} {expected}");
            for scheme in ["http", "https"] {
                let error = send(&mut engine, &format!("{scheme}://{HOST}")).unwrap_err();
                assert_eq!(error, expected);
            }
            for scheme in ["ws", "wss"] {
                let error = open_socket(&mut engine, &format!("{scheme}://{HOST}")).unwrap_err();
                assert_eq!(error, expected);
            }
            engine.check_for_updates(&format!("https://{HOST}"));
            let Event::UpdatesChecked { result, .. } = wait(&mut engine) else {
                panic!("no check")
            };
            assert_eq!(
                result.unwrap_err(),
                format!("Could not reach GitHub: {expected}")
            );
        }
    }
}

#[test]
fn errors_say_whether_the_proxy_or_the_server_is_the_problem() {
    let net = Net::new(false);
    let [http, socks] = net.proxies();
    let mut engine = net.engine(&http, None);
    assert_eq!(
        send(&mut engine, "https://blocked.invalid").unwrap_err(),
        format!("The proxy {http} did not connect to blocked.invalid")
    );
    // The server only has a certificate that nobody knows.
    let mut strict = request(&format!("https://{HOST}"));
    strict.options.verify_certificates = true;
    for address in [&http, &socks] {
        let mut engine = net.engine(address, None);
        engine.send(prepare(&strict).unwrap(), None);
        let Event::Finished { result, .. } = wait(&mut engine) else {
            panic!("no answer")
        };
        let error = result.unwrap_err();
        assert!(!error.contains("proxy"), "{error}");
        assert!(error.contains(HOST), "{error}");
    }
    let mut engine = net.engine(&socks, None);
    assert_eq!(
        send(&mut engine, "http://blocked.invalid").unwrap_err(),
        format!("The proxy {socks} did not connect to blocked.invalid: connection not allowed")
    );
    let mut engine = net.engine(&socks, Some(PASSWORD));
    assert_eq!(
        send(&mut engine, &format!("http://{HOST}")).unwrap_err(),
        format!("The proxy {socks} does not take a user name and a password")
    );

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = free.local_addr().unwrap();
    drop(free);
    for scheme in ["http", "https", "socks5h"] {
        let address = format!("{scheme}://{nobody}");
        let mut engine = net.engine(&address, Some(PASSWORD));
        for target in ["http", "https"] {
            let error = send(&mut engine, &format!("{target}://{HOST}")).unwrap_err();
            let expected = format!("Could not connect to the proxy {address}");
            assert!(error.starts_with(&expected), "{error}");
            assert!(!error.contains("hush"), "{error}");
        }
    }
}

#[test]
fn a_silent_proxy_is_named() {
    let net = Net::new(false);
    let listener = net
        .runtime
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let mut engine = net.engine(&address, None);
    let mut request = request(&format!("https://{HOST}"));
    request.options.timeout_seconds = 1;
    engine.send(prepare(&request).unwrap(), None);
    let Event::Finished { result, .. } = wait(&mut engine) else {
        panic!("no answer")
    };
    assert_eq!(
        result.unwrap_err(),
        format!("{HOST} did not answer in time through the proxy {address}")
    );
}

#[test]
fn a_change_counts_for_the_next_request() {
    let net = Net::new(false);
    let direct = format!("http://{}", net.server);
    let [http, socks] = net.proxies();
    let mut engine = net.engine(&http, None);
    assert_eq!(send(&mut engine, &direct), Ok(200));
    assert!(
        net.take_seen().is_empty(),
        "this computer is reached directly"
    );

    assert_eq!(send(&mut engine, &format!("http://{HOST}")), Ok(200));
    assert!(net.take_seen()[0].starts_with(&format!("GET http://{HOST}/")));
    engine.set_proxy(net.proxy(&socks, None));
    assert_eq!(send(&mut engine, &format!("http://{HOST}")), Ok(200));
    assert_eq!(net.take_seen(), [format!("{HOST}:80")]);
    // Certificates changed, but the proxy stays.
    engine.forget_clients();
    assert_eq!(send(&mut engine, &format!("http://{HOST}")), Ok(200));
    assert_eq!(net.take_seen().len(), 1);
}

const CHILD: &str = "ASKPAD_TEST_PROXY_MODE";

/// The variables of a process count for all of its tests, so this one gets its own.
#[test]
fn the_variables_of_the_system_count_unless_the_proxy_is_off() {
    let net = Net::new(true);
    for (mode, expected) in [("system", 1), ("off", 0)] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_request_of_another_process", "--ignored"])
            .env(CHILD, mode)
            .env("TARGET", format!("http://{}", net.server))
            .env("ALL_PROXY", format!("http://me:wrong-hush@{}", net.http))
            .env_remove("HTTP_PROXY")
            .env_remove("http_proxy")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("REQUEST_METHOD")
            .output()
            .unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        assert_eq!(net.take_seen().len(), expected, "{mode}");
    }
}

#[test]
#[ignore = "started by the test above"]
fn a_request_of_another_process() {
    let Ok(mode) = std::env::var(CHILD) else {
        return;
    };
    let target = std::env::var("TARGET").unwrap();
    let mut engine = Engine::new(|| {}).unwrap();
    if mode == "off" {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::new(dir.path(), Arc::<MemoryKeyStore>::default()).unwrap();
        let setting = Setting {
            mode: Mode::Off,
            ..Setting::default()
        };
        engine.set_proxy(Proxy::new(&setting, &local));
        assert_eq!(send(&mut engine, &target), Ok(200));
    } else {
        let error = send(&mut engine, &target).unwrap_err();
        assert!(error.contains("does not accept"), "{error}");
        assert!(!error.contains("hush"), "{error}");
    }
}
