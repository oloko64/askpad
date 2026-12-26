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
    key_store::MemoryKeyStore,
    local::LocalStore,
    log::State,
    model::{Auth, Body, KeyValue, Request},
    prepare::{PreparedRequest, prepare},
    proxy::{Mode, Proxy, Setting},
    variables::Scopes,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use p12_keystore::{
    Certificate as Chained, EncryptionAlgorithm, KeyStore, KeyStoreEntry, MacAlgorithm, PrivateKey,
    PrivateKeyChain,
};
use pkcs8::{PrivateKeyInfoRef, der::pem::LineEnding};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, SigningKey as _};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    runtime::Runtime,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        CertificateError, DigitallySignedStruct, DistinguishedName, Error, RootCertStore,
        ServerConfig, SignatureScheme, SupportedProtocolVersion,
        client::danger::HandshakeSignatureValid,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, UnixTime},
        server::{
            WebPkiClientVerifier,
            danger::{ClientCertVerified, ClientCertVerifier},
        },
        version::{TLS12, TLS13},
    },
    server::TlsStream,
};
use tokio_tungstenite::tungstenite::http;
use x509_parser::prelude::{FromDer, X509Certificate, X509Version};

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

    /// `rcgen` only writes version 3. The older ones have no extensions.
    fn old_client(&self, name: &str, version: X509Version) -> Client {
        let client = self.client(name);
        let own = parse(&client.der);
        let content = own.tbs_certificate.as_ref();
        let (_, rest) = split_after(content, &[0xa0, 3, 2, 1, 2]);
        let (kept, _) = split_after(rest, own.public_key().raw);
        let content = match version {
            X509Version::V1 => kept.to_vec(),
            version => [&[0xa0, 3, 2, 1, version.0.try_into().unwrap()], kept].concat(),
        };
        let content = element(0x30, &content);
        let (_, rest) = split_after(&client.der, own.tbs_certificate.as_ref());
        let algorithm = &rest[..2 + usize::from(rest[1])];
        let signature = self.issuer.key().sign(&content).unwrap();
        let signature = element(3, &[&[0], &signature[..]].concat());
        let der = element(0x30, &[&content, algorithm, &signature].concat());
        assert_eq!(parse(&der).version(), version);
        assert_eq!(parse(&der).extensions(), []);
        Client {
            pem: pem(&der),
            der,
            key: client.key,
        }
    }

    /// For servers on this computer.
    fn server(&self) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let key = KeyPair::generate().unwrap();
        let params = CertificateParams::new(["127.0.0.1".to_owned()]).unwrap();
        let certificate = params.signed_by(&key, &self.issuer).unwrap();
        let key = PrivateKeyDer::try_from(key.serialize_der()).unwrap();
        (certificate.der().clone(), key)
    }
}

fn parse(der: &[u8]) -> X509Certificate<'_> {
    X509Certificate::from_der(der).unwrap().1
}

fn pem(der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    format!("-----BEGIN CERTIFICATE-----\n{encoded}\n-----END CERTIFICATE-----\n")
}

fn split_after<'a>(data: &'a [u8], part: &[u8]) -> (&'a [u8], &'a [u8]) {
    let mut places = data.windows(part.len());
    let start = places.position(|place| place == part).unwrap();
    data.split_at(start + part.len())
}

/// Writes a part of a certificate in DER.
fn element(tag: u8, content: &[u8]) -> Vec<u8> {
    let [.., high, low] = content.len().to_be_bytes();
    let head = match content.len() {
        0..=0x7f => vec![tag, low],
        0x80..=0xff => vec![tag, 0x81, low],
        _ => vec![tag, 0x82, high, low],
    };
    [&head, content].concat()
}

/// Accepts what an authority signed, like `WebPkiClientVerifier`, which only knows version 3.
#[derive(Debug)]
struct AnyVersion(CertificateDer<'static>);

impl AnyVersion {
    fn new(authority: &Authority) -> Arc<Self> {
        Arc::new(Self(authority.der.clone()))
    }
}

fn check_signature(
    signer: &[u8],
    scheme: SignatureScheme,
    message: &[u8],
    signature: &[u8],
) -> Result<(), Error> {
    let known = aws_lc_rs::default_provider().signature_verification_algorithms;
    let signer = parse(signer);
    let key = &signer.public_key().subject_public_key.data;
    known
        .mapping
        .iter()
        .filter(|(known, _)| *known == scheme)
        .flat_map(|(_, algorithms)| *algorithms)
        .any(|algorithm| algorithm.verify_signature(key, message, signature).is_ok())
        .then_some(())
        .ok_or(Error::InvalidCertificate(CertificateError::BadSignature))
}

impl ClientCertVerifier for AnyVersion {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        own: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let own = parse(own);
        // What `KeyPair::generate` uses.
        let scheme = SignatureScheme::ECDSA_NISTP384_SHA384;
        let (content, signature) = (&own.tbs_certificate, &own.signature_value.data);
        check_signature(&self.0, scheme, content.as_ref(), signature)
            .map(|()| ClientCertVerified::assertion())
            .map_err(|_| Error::InvalidCertificate(CertificateError::UnknownIssuer))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        own: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_signature(own, signed.scheme, message, signed.signature())
            .map(|()| HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        own: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.verify_tls12_signature(message, own, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Requires a certificate of any version, and shows one of the authority itself.
fn config(
    authority: &Authority,
    versions: &[&'static SupportedProtocolVersion],
    protocols: &[&str],
) -> ServerConfig {
    let (own, key) = authority.server();
    let mut config = ServerConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_protocol_versions(versions)
        .unwrap()
        .with_client_cert_verifier(AnyVersion::new(authority))
        .with_single_cert(vec![own], key)
        .unwrap();
    config.alpn_protocols = protocols.iter().map(|&name| name.into()).collect();
    config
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
        Self::start(config, answer)
    }

    fn start(
        config: ServerConfig,
        answer: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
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
                        let own = parse(&chain[0]);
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

/// With "Check certificates", which [`with`] turns off.
fn checked(request: &Request, rows: &[Certificate]) -> PreparedRequest {
    let mut prepared = with(request, rows, None);
    prepared.options.verify_certificates = true;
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

fn socket_server(config: ServerConfig) -> (u16, Runtime) {
    let runtime = Runtime::new().unwrap();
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
    (port, runtime)
}

fn socket(url: &str) -> Request {
    Request {
        body: Body::WebSocket {
            messages: Vec::new(),
        },
        ..get(url)
    }
}

fn open_socket(engine: &mut Engine, request: PreparedRequest) -> Result<(), String> {
    let socket = engine.connect(request, None);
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
}

#[test]
fn websockets_use_certificates() {
    let authority = Authority::new();
    let identity = Folder::new().identity(&authority.client("Anna"));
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
    let (port, _runtime) = socket_server(config);
    let target = format!("wss://127.0.0.1:{port}/");
    let to = target.clone();
    let first = Server::new(&authority, Asks::Required, move |_| redirect(302, &to));
    let rows = [row("127.0.0.1", &identity)];
    let mut engine = engine();
    let mut open =
        |url: &str, rows: &[Certificate]| open_socket(&mut engine, with(&socket(url), rows, None));
    assert_eq!(open(&target, &rows), Ok(()));
    assert_eq!(open(&first.url("/").replace("https", "wss"), &rows), Ok(()));
    assert_eq!(first.clients(), [Some("Anna".into())]);
    let error = open(&target, &[]).unwrap_err();
    assert_eq!(error, "127.0.0.1 requires a client certificate");
}

#[test]
fn old_certificates_are_sent_too() {
    let authority = Authority::new();
    let folder = Folder::new();
    for (tls, version) in [
        (&TLS12, X509Version::V1),
        (&TLS13, X509Version::V1),
        (&TLS13, X509Version::V2),
    ] {
        let server = Server::start(config(&authority, &[tls], &[]), ok);
        let client = authority.old_client("Anna", version);
        let key = client.key.serialize_pem();
        let chain = format!("{}{}", client.pem, authority.pem);
        let identities = [
            ("PEM", folder.pair(&client.pem, &key, "")),
            ("chain", folder.one(format!("{key}{chain}"), "")),
            (
                "DER",
                folder.pair(&client.der, client.key.serialize_der(), ""),
            ),
            (
                "PFX",
                folder.one(pkcs12(&authority, &client, false, PASSPHRASE), PASSPHRASE),
            ),
        ];
        for (kind, identity) in identities {
            let identity = identity.unwrap_or_else(|error| panic!("{kind}: {error}"));
            assert_eq!(identity.name, "Anna");
            let request = with(&get(&server.url("/")), &[row("127.0.0.1", &identity)], None);
            let response = send(request).unwrap_or_else(|error| panic!("{kind}: {error}"));
            assert_eq!(response.status, 200);
            assert_eq!(server.clients(), [Some("Anna".into())], "{kind}");
        }
        let stranger = folder.identity(&Authority::new().old_client("Eve", version));
        let rows = [row("127.0.0.1", &stranger)];
        let error = send(with(&get(&server.url("/")), &rows, None)).unwrap_err();
        assert!(error.contains("does not accept the client"), "{error}");
    }
}

#[test]
fn an_old_certificate_with_the_wrong_key_is_refused() {
    let authority = Authority::new();
    let client = authority.old_client("Anna", X509Version::V1);
    let other = authority.old_client("Ben", X509Version::V1);
    let folder = Folder::new();
    let error = folder.pair(&client.pem, other.key.serialize_pem(), "");
    assert_eq!(
        error.unwrap_err(),
        "The key does not belong to the first certificate in the file"
    );
    let chain = format!("{}{}", other.pem, client.pem);
    let error = folder.pair(&chain, client.key.serialize_pem(), "");
    assert!(error.unwrap_err().contains("does not belong to"));
}

/// The setup for old certificates does not get the check from the HTTP library, so without
/// this test nobody would notice that it is missing.
#[test]
fn a_server_with_an_unknown_authority_is_refused_with_every_certificate() {
    let authority = Authority::new();
    let folder = Folder::new();
    let server = Server::start(config(&authority, &[&TLS12, &TLS13], &[]), ok);
    let (port, _runtime) = socket_server(config(&authority, &[&TLS13], &[]));
    let address = format!("wss://127.0.0.1:{port}/");
    for client in [
        authority.client("Anna"),
        authority.old_client("Anna", X509Version::V1),
        authority.old_client("Anna", X509Version::V2),
    ] {
        let version = parse(&client.der).version();
        let rows = [row("127.0.0.1", &folder.identity(&client))];
        let mut engine = engine();
        let request = get(&server.url("/"));
        for _ in 0..2 {
            let error = send_with(&mut engine, checked(&request, &rows), None).unwrap_err();
            let expected = "Could not connect to 127.0.0.1: invalid peer certificate";
            assert!(error.starts_with(expected), "{version}: {error}");
            assert_eq!(server.clients(), [], "{version}");
            let error = open_socket(&mut engine, checked(&socket(&address), &rows)).unwrap_err();
            assert!(error.starts_with(expected), "{version}: {error}");
            // A client without the check is kept, but must not be used for the next round.
            send_with(&mut engine, with(&request, &rows, None), None).unwrap();
            assert_eq!(server.clients(), [Some("Anna".into())], "{version}");
            assert_eq!(
                open_socket(&mut engine, with(&socket(&address), &rows, None)),
                Ok(())
            );
        }
    }
}

/// Only Linux takes the authorities from a variable.
#[cfg(target_os = "linux")]
#[test]
fn a_server_with_a_known_authority_is_accepted_with_an_old_certificate() {
    let authority = Authority::new();
    let folder = Folder::new();
    let server = Server::start(config(&authority, &[&TLS12, &TLS13], &[]), ok);
    let client = authority.old_client("Anna", X509Version::V1);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_checked_request_of_another_process",
            "--ignored",
        ])
        .env("SSL_CERT_FILE", folder.write("roots.pem", &authority.pem))
        .env_remove("SSL_CERT_DIR")
        .env("CLIENT", folder.write("client.pem", &client.pem))
        .env(
            "KEY",
            folder.write("client.key", client.key.serialize_pem()),
        )
        .env("PORT", server.port.to_string())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.clients(), [Some("Anna".into())]);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "started by the test above"]
fn a_checked_request_of_another_process() {
    let Some(certificate) = std::env::var_os("CLIENT") else {
        return;
    };
    let files = Files {
        certificate: certificate.into(),
        key: std::env::var_os("KEY").map(Into::into),
    };
    let identity = read(&files, "").unwrap();
    let port = std::env::var("PORT").unwrap();
    let send = |host: &str| {
        let request = get(&format!("https://{host}:{port}/"));
        send(checked(&request, &[row(host, &identity)]))
    };
    assert_eq!(send("127.0.0.1").unwrap().status, 200);
    let error = send("localhost").unwrap_err();
    assert!(error.contains("not valid for name"), "{error}");
}

#[test]
fn old_certificates_work_over_http_2() {
    let authority = Authority::new();
    let acceptor = config(&authority, &[&TLS12, &TLS13], &["h2", "http/1.1"]);
    let acceptor = TlsAcceptor::from(Arc::new(acceptor));
    let runtime = Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let stream = acceptor.accept(stream).await.unwrap();
            let mut connection = h2::server::handshake(stream).await.unwrap();
            while let Some(Ok((_, mut answer))) = connection.accept().await {
                let mut body = answer
                    .send_response(http::Response::new(()), false)
                    .unwrap();
                body.send_data("ok".into(), true).unwrap();
            }
        }
    });
    let client = authority.old_client("Anna", X509Version::V1);
    let rows = [row("127.0.0.1", &Folder::new().identity(&client))];
    let request = get(&format!("https://127.0.0.1:{port}/"));
    let response = send(with(&request, &rows, None)).unwrap();
    assert_eq!(
        (response.status, response.http_version.as_str()),
        (200, "HTTP/2.0")
    );
}

#[test]
fn old_certificates_work_with_redirects_and_websockets() {
    let authority = Authority::new();
    let folder = Folder::new();
    let identity = |name| folder.identity(&authority.old_client(name, X509Version::V1));
    let (anna, ben) = (identity("Anna"), identity("Ben"));
    let all = [&TLS12, &TLS13];
    let last = Server::start(config(&authority, &all, &[]), ok);
    // It prefers HTTP/2, which does not work for WebSocket.
    let (port, _runtime) = socket_server(config(&authority, &all, &["h2", "http/1.1"]));
    let (target, socket_target) = (last.url("/"), format!("wss://127.0.0.1:{port}/"));
    let first = Server::start(config(&authority, &all, &[]), move |path| match path {
        "/socket" => redirect(302, &socket_target),
        _ => redirect(302, &target),
    });
    let rows = [
        row(&first.host(), &anna),
        row(&last.host(), &ben),
        row(&format!("127.0.0.1:{port}"), &ben),
    ];
    let response = send(with(&get(&first.url("/")), &rows, None)).unwrap();
    assert_eq!((response.status, response.url), (200, last.url("/")));
    assert_eq!(first.clients(), [Some("Anna".into())]);
    assert_eq!(last.clients(), [Some("Ben".into())]);

    let request = socket(&first.url("/socket").replace("https", "wss"));
    assert_eq!(
        open_socket(&mut engine(), with(&request, &rows, None)),
        Ok(())
    );
    assert_eq!(first.clients(), [Some("Anna".into())]);
}

#[test]
fn old_certificates_work_through_a_proxy() {
    let authority = Authority::new();
    let folder = Folder::new();
    let server = Server::start(config(&authority, &[&TLS12, &TLS13], &[]), ok);
    let runtime = Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let to = server.host();
    runtime.spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(client.read_u8().await.unwrap());
            }
            assert!(head.starts_with(b"CONNECT api.invalid:443 "));
            let mut server = TcpStream::connect(&to).await.unwrap();
            client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            let _ = copy_bidirectional(&mut client, &mut server).await;
        }
    });
    let keys = Arc::<MemoryKeyStore>::default();
    let local = LocalStore::new(&folder.0.path().join("data"), keys).unwrap();
    let setting = Setting {
        mode: Mode::Own,
        address,
        ..Setting::default()
    };
    let client = authority.old_client("Anna", X509Version::V1);
    let rows = [row("api.invalid", &folder.identity(&client))];
    let mut engine = engine();
    engine.set_proxy(Proxy::new(&setting, &local));
    // Only the proxy knows this name.
    let request = get("https://api.invalid/");
    let response = send_with(&mut engine, with(&request, &rows, None), None).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(server.clients(), [Some("Anna".into())]);
    let error = send_with(&mut engine, checked(&request, &rows), None).unwrap_err();
    assert!(error.contains("invalid peer certificate"), "{error}");
    assert_eq!(server.clients(), []);
}
