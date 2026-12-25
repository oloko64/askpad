//! Sends client certificates to real servers.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use askpad_core::{
    certificates::{Candidates, Certificate, Files, Identity, read},
    cookies::Jar,
    http::{Engine, Event, Response},
    log::State,
    model::{Auth, Body, KeyValue, Request},
    prepare::{PreparedRequest, prepare},
    variables::Scopes,
};
use futures_util::StreamExt;
use p12_keystore::{
    Certificate as Chained, EncryptionAlgorithm, KeyStore, KeyStoreEntry, MacAlgorithm, PrivateKey,
    PrivateKeyChain,
};
use pkcs8::{PrivateKeyInfoRef, der::pem::LineEnding};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Runtime,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer},
        server::WebPkiClientVerifier,
    },
    server::TlsStream,
};
use x509_parser::prelude::{FromDer, X509Certificate};

const PASSPHRASE: &str = "hush-passphrase";

struct Authority {
    issuer: Issuer<'static, KeyPair>,
    der: CertificateDer<'static>,
    pem: String,
}

struct Client {
    pem: String,
    der: Vec<u8>,
    key: KeyPair,
}

impl Authority {
    fn new() -> Self {
        let mut params = CertificateParams::new([]).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "Test authority");
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        Self {
            der: certificate.der().clone(),
            pem: certificate.pem(),
            issuer: Issuer::new(params, key),
        }
    }

    fn client(&self, name: &str) -> Client {
        let mut params = CertificateParams::new([]).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, name);
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &self.issuer).unwrap();
        Client {
            pem: certificate.pem(),
            der: certificate.der().to_vec(),
            key,
        }
    }
}

struct Folder(TempDir);

impl Folder {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.path().join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn one(&self, content: impl AsRef<[u8]>, passphrase: &str) -> Result<Identity, String> {
        let certificate = self.write("one", content);
        read(
            &Files {
                certificate,
                key: None,
            },
            passphrase,
        )
    }

    fn pair(
        &self,
        certificate: impl AsRef<[u8]>,
        key: impl AsRef<[u8]>,
        passphrase: &str,
    ) -> Result<Identity, String> {
        let certificate = self.write("client.pem", certificate);
        let key = Some(self.write("client.key", key));
        read(&Files { certificate, key }, passphrase)
    }

    fn identity(&self, client: &Client) -> Identity {
        self.pair(&client.pem, client.key.serialize_pem(), "")
            .unwrap()
    }
}

fn pkcs12(authority: &Authority, client: &Client, is_old: bool, passphrase: &str) -> Vec<u8> {
    let key = PrivateKey::from_der(&client.key.serialize_der()).unwrap();
    let certificates = [
        Chained::from_der(&client.der).unwrap(),
        Chained::from_der(&authority.der).unwrap(),
    ];
    let mut store = KeyStore::new();
    let chain = PrivateKeyChain::new(vec![1], key, certificates);
    store.add_entry("client", KeyStoreEntry::PrivateKeyChain(chain));
    let writer = store.writer(passphrase);
    let writer = if is_old {
        writer
            .encryption_algorithm(EncryptionAlgorithm::PbeWithShaAnd3KeyTripleDesCbc)
            .mac_algorithm(MacAlgorithm::HmacSha1)
    } else {
        writer
    };
    writer.write().unwrap()
}

fn encrypted_key(client: &Client) -> pkcs8::SecretDocument {
    let der = client.key.serialize_der();
    let key = PrivateKeyInfoRef::try_from(der.as_slice()).unwrap();
    key.encrypt(PASSPHRASE).unwrap()
}

#[derive(Debug, Clone)]
struct Seen {
    /// The name on the certificate that the client showed.
    client: Option<String>,
    head: String,
    body: String,
}

/// Answers every request with what the function returns for its path.
struct Server {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    _runtime: Runtime,
}

/// Windows throws away an alert that the client has not read yet when the connection is
/// reset. A refused client is therefore the one who closes it.
async fn accept(acceptor: &TlsAcceptor, stream: TcpStream) -> Option<TlsStream<TcpStream>> {
    match acceptor.accept(stream).into_fallible().await {
        Ok(stream) => Some(stream),
        Err((_, mut stream)) => {
            let _ = stream.read_to_end(&mut Vec::new()).await;
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Asks {
    Required,
    Optional,
}

impl Server {
    fn new(
        authority: &Authority,
        asks: Asks,
        answer: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
        let own = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
        let private = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut roots = RootCertStore::empty();
        roots.add(authority.der.clone()).unwrap();
        let verifier =
            WebPkiClientVerifier::builder_with_provider(roots.into(), Arc::clone(&provider));
        let verifier = match asks {
            Asks::Required => verifier,
            Asks::Optional => verifier.allow_unauthenticated(),
        };
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier.build().unwrap())
            .with_single_cert(vec![own.cert.der().clone()], private)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let runtime = Runtime::new().unwrap();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (all, answer) = (Arc::clone(&seen), Arc::new(answer));
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (acceptor, all) = (acceptor.clone(), Arc::clone(&all));
                let answer = Arc::clone(&answer);
                tokio::spawn(async move {
                    let Some(mut stream) = accept(&acceptor, stream).await else {
                        return;
                    };
                    let shown = stream.get_ref().1.peer_certificates();
                    let client = shown.map(|chain| {
                        let (_, own) = X509Certificate::from_der(&chain[0]).unwrap();
                        let name = own.subject().iter_common_name().next().unwrap();
                        name.as_str().unwrap().to_owned()
                    });
                    let mut data = Vec::new();
                    let (head, length) = loop {
                        let mut buffer = [0; 4096];
                        let count = stream.read(&mut buffer).await.unwrap_or(0);
                        if count == 0 {
                            return;
                        }
                        data.extend_from_slice(&buffer[..count]);
                        let text = String::from_utf8_lossy(&data).into_owned();
                        if let Some((head, body)) = text.split_once("\r\n\r\n") {
                            let head = head.to_ascii_lowercase();
                            let length = head.split_once("content-length: ").map_or(0, |(_, v)| {
                                v.lines().next().unwrap().parse::<usize>().unwrap()
                            });
                            break (head, (length, body.len()));
                        }
                    };
                    let mut rest = vec![0; length.0 - length.1];
                    stream.read_exact(&mut rest).await.unwrap();
                    data.extend(rest);
                    let text = String::from_utf8(data).unwrap();
                    let (_, body) = text.split_once("\r\n\r\n").unwrap();
                    let path = head.split(' ').nth(1).unwrap().to_owned();
                    all.lock().unwrap().push(Seen {
                        client,
                        head,
                        body: body.to_owned(),
                    });
                    let answer = answer(&path);
                    stream.write_all(answer.as_bytes()).await.unwrap();
                    let _ = stream.shutdown().await;
                    let _ = stream.read(&mut [0; 16]).await;
                });
            }
        });
        Self {
            port,
            seen,
            _runtime: runtime,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.port)
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    /// The names on the certificates of all requests.
    fn clients(&self) -> Vec<Option<String>> {
        self.seen().into_iter().map(|seen| seen.client).collect()
    }
}

fn ok(_: &str) -> String {
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into()
}

fn redirect(status: u16, to: &str) -> String {
    format!(
        "HTTP/1.1 {status} Moved\r\nLocation: {to}\r\nSet-Cookie: seen=yes; Path=/\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn row(host: &str, identity: &Identity) -> Certificate {
    Certificate {
        host: host.into(),
        environment: None,
        enabled: true,
        identity: identity.clone(),
    }
}

fn with(request: &Request, rows: &[Certificate], environment: Option<&str>) -> PreparedRequest {
    let mut request = request.clone();
    request.options.verify_certificates = false;
    let mut prepared = prepare(&request).unwrap();
    prepared.certificates = Candidates::new(rows, environment, &Scopes::default());
    prepared
}

fn get(url: &str) -> Request {
    Request {
        url: url.into(),
        ..Request::default()
    }
}

fn engine() -> Engine {
    Engine::new(|| {}).unwrap()
}

fn wait(engine: &mut Engine) -> Event {
    let start = Instant::now();
    loop {
        match engine.poll() {
            None | Some(Event::Sending { .. } | Event::Answered { .. }) => {}
            Some(event) => return event,
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no event");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send_with(
    engine: &mut Engine,
    request: PreparedRequest,
    jar: Option<&Arc<Jar>>,
) -> Result<Response, String> {
    engine.send(request, jar);
    match wait(engine) {
        Event::Finished { result, .. } => result.map(|response| *response),
        event => panic!("unexpected event {event:?}"),
    }
}

fn send(request: PreparedRequest) -> Result<Response, String> {
    send_with(&mut engine(), request, None)
}

#[test]
fn servers_accept_every_kind_of_file() {
    let authority = Authority::new();
    let server = Server::new(&authority, Asks::Required, ok);
    let client = authority.client("Anna");
    let key = client.key.serialize_pem();
    let folder = Folder::new();
    let encrypted = encrypted_key(&client);
    let encrypted_pem = encrypted
        .to_pem("ENCRYPTED PRIVATE KEY", LineEnding::CRLF)
        .unwrap();
    let chain = format!("Some text\n{}{}", client.pem, authority.pem);
    let identities = [
        ("pair", folder.pair(&client.pem, &key, "")),
        ("one file", folder.one(format!("{key}{}", client.pem), "")),
        ("chain", folder.pair(&chain, &key, "")),
        (
            "DER",
            folder.pair(&client.der, client.key.serialize_der(), ""),
        ),
        (
            "encrypted",
            folder.pair(&client.pem, &*encrypted_pem, PASSPHRASE),
        ),
        (
            "encrypted DER",
            folder.pair(&client.pem, encrypted.as_bytes(), PASSPHRASE),
        ),
        (
            "PFX",
            folder.one(pkcs12(&authority, &client, false, PASSPHRASE), PASSPHRASE),
        ),
        (
            "old PFX",
            folder.one(pkcs12(&authority, &client, true, PASSPHRASE), PASSPHRASE),
        ),
        (
            "PFX without a passphrase",
            folder.one(pkcs12(&authority, &client, false, ""), ""),
        ),
    ];
    for (kind, identity) in identities {
        let identity = identity.unwrap_or_else(|error| panic!("{kind}: {error}"));
        assert_eq!(identity.name, "Anna");
        assert!(!identity.is_expired());
        let request = with(&get(&server.url("/")), &[row("127.0.0.1", &identity)], None);
        let response = send(request).unwrap_or_else(|error| panic!("{kind}: {error}"));
        assert_eq!(response.status, 200);
        assert_eq!(server.clients(), [Some("Anna".into())], "{kind}");
    }
}

#[test]
fn files_that_do_not_work_say_why() {
    let authority = Authority::new();
    let (client, other) = (authority.client("Anna"), authority.client("Ben"));
    let folder = Folder::new();
    let key = client.key.serialize_pem();
    let encrypted = encrypted_key(&client);
    let pfx = pkcs12(&authority, &client, false, PASSPHRASE);
    let old_pfx = pkcs12(&authority, &client, true, PASSPHRASE);
    let old_key = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\
                   DEK-Info: AES-128-CBC,00\n\nAAAA\n-----END RSA PRIVATE KEY-----\n";
    for (result, expected) in [
        (folder.one(&client.pem, ""), "There is no private key"),
        (folder.one(&key, ""), "There is no certificate"),
        (folder.pair(&other.pem, &key, ""), "does not belong to"),
        (
            folder.pair(&client.pem, encrypted.as_bytes(), ""),
            "Enter its passphrase",
        ),
        (
            folder.pair(&client.pem, encrypted.as_bytes(), "no"),
            "The passphrase is wrong",
        ),
        (
            folder.pair(&client.pem, old_key, "x"),
            "openssl pkcs8 -topk8",
        ),
        (
            folder.pair(
                &client.pem,
                "-----BEGIN ENCRYPTED PRIVATE KEY-----\nMAA=\n-----END ENCRYPTED PRIVATE KEY-----",
                "x",
            ),
            "openssl pkcs8 -topk8",
        ),
        (folder.one(&pfx, ""), "Enter its passphrase"),
        (folder.one(&pfx, "no"), "The passphrase is wrong"),
        (folder.one(&old_pfx, "no"), "The passphrase is wrong"),
        (folder.one(&pfx[..200], PASSPHRASE), "not a certificate"),
        (folder.one("hello", ""), "not a certificate"),
        (folder.one("", ""), "not a certificate"),
        (
            folder.pair(&client.pem, format!("{key}{key}"), ""),
            "more than one",
        ),
        (folder.pair(&client.pem, &key[..100], ""), "is damaged"),
        (folder.one(vec![0; 2_000_000], ""), "too large"),
    ] {
        let error = result.expect_err(expected);
        assert!(
            error.contains(expected),
            "{error:?} instead of {expected:?}"
        );
        assert!(!error.contains(PASSPHRASE));
    }
    let missing = Files {
        certificate: folder.0.path().join("missing"),
        key: None,
    };
    assert!(read(&missing, "").unwrap_err().contains("Could not read"));
}

#[test]
fn only_matching_rows_that_are_on_are_used() {
    let authority = Authority::new();
    let server = Server::new(&authority, Asks::Optional, ok);
    let folder = Folder::new();
    let anna = folder.identity(&authority.client("Anna"));
    let ben = folder.identity(&authority.client("Ben"));
    let off = Certificate {
        enabled: false,
        ..row("127.0.0.1", &anna)
    };
    let dev = Certificate {
        environment: Some("dev.json".into()),
        ..row("127.0.0.1", &ben)
    };
    let request = get(&server.url("/"));
    let mut engine = engine();
    let mut sent = |rows: &[Certificate], environment| {
        send_with(&mut engine, with(&request, rows, environment), None).unwrap();
        server.clients().remove(0)
    };
    assert_eq!(sent(&[], None), None);
    assert_eq!(sent(&[off], None), None);
    assert_eq!(sent(&[row("other.io", &anna)], None), None);
    assert_eq!(sent(std::slice::from_ref(&dev), None), None);
    let all = [row("127.0.0.1", &anna), dev];
    assert_eq!(sent(&all, None), Some("Anna".into()));
    assert_eq!(sent(&all, Some("dev.json")), Some("Ben".into()));
    // A replaced certificate has the same row, but not the same connection.
    assert_eq!(sent(&[row("127.0.0.1", &ben)], None), Some("Ben".into()));
}

#[test]
fn a_missing_certificate_is_explained() {
    let authority = Authority::new();
    let server = Server::new(&authority, Asks::Required, ok);
    let stranger = Folder::new().identity(&Authority::new().client("Eve"));
    for _ in 0..5 {
        let error = send(with(&get(&server.url("/")), &[], None)).unwrap_err();
        assert_eq!(error, "127.0.0.1 requires a client certificate");
        let rows = [row("127.0.0.1", &stranger)];
        let error = send(with(&get(&server.url("/")), &rows, None)).unwrap_err();
        assert!(
            error.starts_with("127.0.0.1 does not accept the client certificate"),
            "{error}"
        );
    }
}

/// All that is left of a refusal if the alert got lost, as on Windows.
#[test]
fn a_connection_that_is_cut_off_hints_at_certificates() {
    let own = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    let private = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
    let config = ServerConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![own.cert.der().clone()], private)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let runtime = Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime.spawn(async move {
        let mut waits = [0, 200].into_iter().cycle().map(Duration::from_millis);
        while let Ok((stream, _)) = listener.accept().await {
            let stream = acceptor.accept(stream).await.unwrap();
            // With a request that nobody read, closing resets the connection.
            tokio::time::sleep(waits.next().unwrap()).await;
            drop(stream);
        }
    });
    for _ in 0..4 {
        let request = with(&get(&format!("https://127.0.0.1:{port}/")), &[], None);
        assert_eq!(
            send(request).unwrap_err(),
            "127.0.0.1 closed the connection without an answer. \
             It may require a client certificate that it accepts"
        );
    }
}

#[test]
fn redirects_show_each_host_only_its_own_certificate() {
    let authority = Authority::new();
    let folder = Folder::new();
    let anna = folder.identity(&authority.client("Anna"));
    let ben = folder.identity(&authority.client("Ben"));
    let last = Server::new(&authority, Asks::Optional, ok);
    let target = last.url("/end");
    let first = Server::new(&authority, Asks::Optional, move |path| match path {
        "/again" => redirect(302, "../other"),
        "/loop" => redirect(302, "/loop"),
        _ => redirect(302, &target),
    });
    let anna_only = [row(&first.host(), &anna)];
    let request = get(&first.url("/again"));
    let response = send(with(&request, &anna_only, None)).unwrap();
    assert_eq!((response.status, response.url), (200, last.url("/end")));
    let twice = [Some("Anna".into()), Some("Anna".into())];
    assert_eq!(first.clients(), twice);
    assert_eq!(last.clients(), [None]);

    let both = [row(&first.host(), &anna), row(&last.host(), &ben)];
    send(with(&request, &both, None)).unwrap();
    assert_eq!(first.clients(), twice);
    assert_eq!(last.clients(), [Some("Ben".into())]);

    send(with(&request, &[row(&last.host(), &ben)], None)).unwrap();
    assert_eq!(first.clients(), [None, None]);
    assert_eq!(last.clients(), [Some("Ben".into())]);

    let error = send(with(&get(&first.url("/loop")), &anna_only, None)).unwrap_err();
    assert_eq!(error, "Stopped after 10 redirects");
    let mut request = request;
    request.options.follow_redirects = false;
    let response = send(with(&request, &anna_only, None)).unwrap();
    assert_eq!(response.status, 302);
}

/// What the HTTP library does without certificates must also happen with them.
#[test]
fn redirects_change_the_request_like_browsers_do() {
    let authority = Authority::new();
    let identity = Folder::new().identity(&authority.client("Anna"));
    let last = Server::new(&authority, Asks::Optional, ok);
    let target = last.url("/end?x=1");
    let first = Server::new(&authority, Asks::Optional, move |path| {
        let mut parts = path.trim_start_matches('/').split('/');
        let status = parts.next().unwrap().parse().unwrap();
        match parts.next() {
            Some("same") => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".into(),
            Some("near") => redirect(status, &format!("/{status}/same")),
            _ => redirect(status, &target),
        }
    });
    let shape = |seen: &Seen| {
        let mut lines: Vec<_> = seen.head.lines().map(str::to_owned).collect();
        lines[1..].sort();
        (lines, seen.body.clone())
    };
    for method in ["GET", "POST", "PUT", "DELETE", "HEAD"] {
        for status in [301, 302, 303, 307, 308] {
            for place in ["near", "far"] {
                let mut request = get(&first.url(&format!("/{status}/{place}")));
                request.method = method.into();
                request.auth = Auth::Basic {
                    username: "me".into(),
                    password: "hush".into(),
                };
                request.headers = vec![KeyValue::new("X-Own", "1")];
                if !matches!(method, "GET" | "HEAD") {
                    request.body = Body::Json {
                        text: "{\"a\":1}".into(),
                    };
                }
                let run = |rows: &[Certificate]| {
                    let jar = Arc::new(Jar::default());
                    let request = with(&request, rows, None);
                    send_with(&mut engine(), request, Some(&jar)).unwrap();
                    let mut seen = first.seen();
                    seen.extend(last.seen());
                    seen.iter().map(shape).collect::<Vec<_>>()
                };
                let without = run(&[]);
                assert_eq!(without.len(), 2);
                let (head, body) = &without[1];
                let case = format!("{method} {status} {place}");
                let becomes_get = match status {
                    301 | 302 => method == "POST",
                    303 => method != "HEAD",
                    _ => false,
                };
                let expected = if becomes_get { "GET" } else { method };
                let expected = expected.to_lowercase();
                assert!(head[0].starts_with(&format!("{expected} ")), "{case}");
                let has = |name: &str| {
                    head.iter()
                        .any(|line| line.starts_with(&format!("{name}:")))
                };
                let keeps_body = !becomes_get && !matches!(method, "GET" | "HEAD");
                assert_eq!(!body.is_empty(), keeps_body, "{case}");
                assert_eq!(has("content-type"), keeps_body, "{case}");
                assert_eq!(has("authorization"), place == "near", "{case}");
                assert!(has("x-own"), "{case}");
                let with = run(&[row("127.0.0.1", &identity)]);
                assert_eq!(with, without, "{method} {status} {place}");
            }
        }
    }
}

#[test]
fn redirects_send_a_file_again_and_share_the_time() {
    let authority = Authority::new();
    let folder = Folder::new();
    let identity = folder.identity(&authority.client("Anna"));
    let server = Server::new(&authority, Asks::Required, |path| match path {
        "/slow" => {
            std::thread::sleep(Duration::from_millis(700));
            redirect(307, "/slow")
        }
        "/start" => redirect(307, "/end"),
        _ => ok(path),
    });
    let rows = [row("127.0.0.1", &identity)];
    let mut request = get(&server.url("/start"));
    request.method = "PUT".into();
    request.body = Body::File {
        path: folder.write("body", "content").display().to_string(),
        content_type: String::new(),
    };
    send(with(&request, &rows, None)).unwrap();
    let bodies: Vec<_> = server.seen().into_iter().map(|seen| seen.body).collect();
    assert_eq!(bodies, ["content", "content"]);

    let mut request = get(&server.url("/slow"));
    request.options.timeout_seconds = 1;
    let start = Instant::now();
    let error = send(with(&request, &rows, None)).unwrap_err();
    assert_eq!(error, "127.0.0.1 did not answer in time");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn downloads_use_certificates() {
    let authority = Authority::new();
    let folder = Folder::new();
    let identity = folder.identity(&authority.client("Anna"));
    let server = Server::new(&authority, Asks::Required, |path| match path {
        "/start" => redirect(302, "/end"),
        _ => ok(path),
    });
    let target = folder.0.path().join("download");
    let request = with(
        &get(&server.url("/start")),
        &[row("127.0.0.1", &identity)],
        None,
    );
    let mut engine = engine();
    engine.download(request, None, target.clone());
    let Event::Downloaded { result, .. } = wait(&mut engine) else {
        panic!("unexpected event");
    };
    assert_eq!(result, Ok(2));
    assert_eq!(fs::read_to_string(target).unwrap(), "ok");
}

#[test]
fn websockets_use_certificates() {
    let authority = Authority::new();
    let identity = Folder::new().identity(&authority.client("Anna"));
    let runtime = Runtime::new().unwrap();
    let own = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    let private = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(authority.der.clone()).unwrap();
    let verifier = WebPkiClientVerifier::builder_with_provider(roots.into(), Arc::clone(&provider));
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier.build().unwrap())
        .with_single_cert(vec![own.cert.der().clone()], private)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Some(stream) = accept(&acceptor, stream).await else {
                    return;
                };
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                while socket.next().await.is_some() {}
            });
        }
    });
    let target = format!("wss://127.0.0.1:{port}/");
    let to = target.clone();
    let first = Server::new(&authority, Asks::Required, move |_| redirect(302, &to));
    let rows = [row("127.0.0.1", &identity)];
    let mut engine = engine();
    let mut open = |url: &str, rows: &[Certificate]| {
        let request = Request {
            body: Body::WebSocket {
                messages: Vec::new(),
            },
            ..get(url)
        };
        let socket = engine.connect(with(&request, rows, None), None);
        let start = Instant::now();
        loop {
            match &socket.log().state {
                State::Connecting => {}
                State::Failed(error) => return Err(error.clone()),
                _ => return Ok(()),
            }
            assert!(start.elapsed() < Duration::from_secs(20), "no answer");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert_eq!(open(&target, &rows), Ok(()));
    assert_eq!(open(&first.url("/").replace("https", "wss"), &rows), Ok(()));
    assert_eq!(first.clients(), [Some("Anna".into())]);
    let error = open(&target, &[]).unwrap_err();
    assert_eq!(error, "127.0.0.1 requires a client certificate");
}
