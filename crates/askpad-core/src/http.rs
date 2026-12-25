//! Sends requests on background threads and reports back through a queue, so
//! the UI never waits for the network.

use std::{
    collections::HashMap,
    error::Error as _,
    fmt::{self, Write as _},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use reqwest::{
    Client, RequestBuilder, StatusCode,
    cookie::CookieStore as _,
    header::{
        ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE,
        COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, PROXY_AUTHORIZATION,
        SEC_WEBSOCKET_PROTOCOL, TRANSFER_ENCODING, USER_AGENT,
    },
    multipart::{Form, Part},
    redirect::Policy,
};
use tokio::{io::AsyncWriteExt, runtime::Runtime, task::AbortHandle};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    VERSION,
    certificates::{Candidates, Identity},
    cookies::Jar,
    decode,
    document::{Document, Syntax},
    model::Options,
    oauth::TokenSource,
    picture::{self, Picture},
    prepare::{PreparedBody, PreparedPartValue, PreparedRequest},
    proxy::Proxy,
    sent::FinalRequest,
    socket::Socket,
    stream::Stream,
    updates::{self, Version},
};

/// Larger bodies are cut here and can be downloaded to a file instead.
pub const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const EVENT_STREAM: &str = "text/event-stream";
/// How errors are worded that a client certificate can solve.
pub const NEEDS_CERTIFICATE: &str = "requires a client certificate";
pub const MAY_NEED_CERTIFICATE: &str = "may require a client certificate that it accepts";
pub const REFUSES_CERTIFICATE: &str = "does not accept the client certificate";
/// A server only sends these about the certificate of the client.
const CERTIFICATE_ALERTS: [&str; 9] = [
    "AccessDenied",
    "DecryptError",
    "CertificateRequired",
    "BadCertificate",
    "UnsupportedCertificate",
    "CertificateRevoked",
    "CertificateExpired",
    "CertificateUnknown",
    "UnknownCA",
];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TOKEN_BYTES: usize = 1024 * 1024;

/// Identifies one send. Every send gets a new one, so a late answer can be told
/// apart from the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SendId(u64);

#[derive(Debug)]
pub enum Event {
    /// Comes right before a request is given to the connection, and again for each redirect.
    /// Not for downloads and connections of a WebSocket.
    Sending { id: SendId, request: FinalRequest },
    /// The headers of the answer to the last [`Event::Sending`] arrived.
    Answered { id: SendId, status: u16 },
    Finished {
        id: SendId,
        result: Result<Box<Response>, String>,
    },
    /// Instead of `Finished`, for a response with server-sent events.
    Streaming { id: SendId, stream: Box<Stream> },
    Downloaded {
        id: SendId,
        result: Result<u64, String>,
    },
    /// The address that must be opened in the browser for [`Engine::get_token`].
    LoginStarted { id: SendId, url: String },
    /// The end of [`Engine::get_token`].
    TokenReceived {
        id: SendId,
        result: Result<(), String>,
    },
    /// Tokens changed as a part of a send and must be saved. Can arrive after it was
    /// canceled.
    TokensChanged,
    /// The end of [`Engine::check_for_updates`], with the version if there is a newer one.
    UpdatesChecked {
        id: SendId,
        result: Result<Option<Version>, String>,
    },
}

#[derive(Clone)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub http_version: String,
    pub headers: Vec<(String, String)>,
    /// Where the response came from, after redirects.
    pub url: String,
    pub body: ResponseBody,
    /// Time until the headers arrived.
    pub first_byte: Duration,
    pub total: Duration,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("size", &self.body.bytes.len())
            .finish_non_exhaustive()
    }
}

impl Response {
    /// The number of errors in a reply of a GraphQL server, which reports them with
    /// the status 200.
    pub fn graphql_errors(&self) -> usize {
        #[derive(serde::Deserialize)]
        struct Reply {
            errors: Option<Vec<serde::de::IgnoredAny>>,
        }
        let reply = serde_json::from_slice::<Reply>(&self.body.bytes);
        let errors = reply.ok().and_then(|reply| reply.errors);
        errors.map_or(0, |errors| errors.len())
    }

    /// Whether the body is a stream of server-sent events, which has no end to wait for.
    pub fn is_event_stream(&self) -> bool {
        self.header("content-type").is_some_and(|value| {
            let kind = value.split(';').next().unwrap_or_default().trim();
            kind.eq_ignore_ascii_case(EVENT_STREAM)
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// A file name for saving the body, taken from the URL and the content type.
    pub fn suggested_file_name(&self) -> String {
        let content_type = self.header("content-type").unwrap_or_default();
        let content_type = content_type.split(';').next().unwrap_or_default().trim();
        let extension = match content_type {
            "application/json" => Some("json"),
            "text/html" => Some("html"),
            "text/plain" | EVENT_STREAM => Some("txt"),
            "image/jpeg" => Some("jpg"),
            _ => mime_guess::get_mime_extensions_str(content_type)
                .and_then(|extensions| extensions.first().copied()),
        };
        let name = url::Url::parse(&self.url)
            .ok()
            .and_then(|url| url.path_segments()?.next_back().map(str::to_owned))
            .map(|name| name.replace(['%', '\\', ':'], "_"))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "response".into());
        if name.contains('.') {
            return name;
        }
        format!("{name}.{}", extension.unwrap_or("bin"))
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[derive(Debug, Clone)]
pub struct ResponseBody {
    /// After decompression.
    pub bytes: Arc<Vec<u8>>,
    /// Bytes received, before decompression.
    pub received: usize,
    /// The body is longer than [`MAX_BODY_BYTES`].
    pub truncated: bool,
    /// `None` for binary data.
    pub text: Option<BodyText>,
    /// `None` if the body is not an image. An error says why it cannot be shown.
    pub image: Option<Result<Picture, String>>,
    /// Why the body could not be decompressed.
    pub problem: Option<String>,
}

impl ResponseBody {
    pub(crate) fn empty() -> Self {
        Self {
            bytes: Arc::default(),
            received: 0,
            truncated: false,
            text: None,
            image: None,
            problem: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BodyText {
    pub raw: Arc<Document>,
    /// The same as `raw` if there is nothing to format.
    pub pretty: Arc<Document>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ClientOptions {
    verify_certificates: bool,
    /// WebSocket connections do not work over HTTP/2.
    http1_only: bool,
    /// The address of the cookies. The client keeps them alive, so it stays their own.
    jar: Option<usize>,
    certificate: Option<Uuid>,
}

/// Clients that are kept, because each has its own open connections.
#[derive(Clone, Default)]
struct Clients {
    kept: Arc<Mutex<HashMap<ClientOptions, Client>>>,
    /// The same for all of them.
    proxy: Arc<Proxy>,
}

impl Clients {
    fn lock(&self) -> MutexGuard<'_, HashMap<ClientOptions, Client>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(
        &self,
        url: &Url,
        options: ClientOptions,
        jar: Option<&Arc<Jar>>,
        certificate: Option<&Identity>,
    ) -> Result<Client, String> {
        self.proxy.check(url)?;
        if let Some(client) = self.lock().get(&options) {
            return Ok(client.clone());
        }
        let mut builder = Client::builder()
            // `Trip::follow` does it.
            .redirect(Policy::none())
            .referer(false)
            .connect_timeout(CONNECT_TIMEOUT)
            .tls_danger_accept_invalid_certs(!options.verify_certificates);
        if options.http1_only {
            builder = builder.http1_only();
        }
        if let Some(jar) = jar {
            builder = builder.cookie_provider(Arc::clone(jar));
        }
        if let Some(certificate) = certificate {
            let tls = certificate.tls().map_err(|error| describe(&error))?;
            builder = builder.identity(tls);
        }
        let client = self
            .proxy
            .apply(builder)?
            .build()
            .map_err(|error| describe(&error))?;
        self.lock().insert(options, client.clone());
        Ok(client)
    }

    /// Like [`describe`], but also says if the proxy is the problem.
    fn describe(&self, error: &reqwest::Error) -> String {
        let explained = self.proxy.explain(error);
        explained.unwrap_or_else(|| describe(error))
    }
}

pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct Engine {
    /// `None` only while dropping.
    runtime: Option<Runtime>,
    clients: Clients,
    running: HashMap<SendId, AbortHandle>,
    next_id: u64,
    sender: Sender<Event>,
    receiver: Receiver<Event>,
    wake: Wake,
}

impl Engine {
    /// `wake` is called from another thread whenever an event is ready.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("askpad-http")
            .enable_all()
            .build()?;
        let (sender, receiver) = channel();
        Ok(Self {
            runtime: Some(runtime),
            clients: Clients::default(),
            running: HashMap::new(),
            next_id: 0,
            sender,
            receiver,
            wake: Arc::new(wake),
        })
    }

    /// Cookies are kept in the jar, if there is one.
    pub fn send(&mut self, request: PreparedRequest, jar: Option<&Arc<Jar>>) -> SendId {
        let accepted = HeaderValue::from_static(decode::ACCEPT_ENCODING);
        let limit = Limit::new(&request, &self.clients.proxy);
        let mut trip = self.trip(request, jar, accepted, false);
        self.spawn(move |id, reporter| async move {
            trip.announced = Some(id);
            match limit.wait(fetch(trip)).await {
                Ok(Answer::Whole(response)) => reporter.send(Event::Finished {
                    id,
                    result: Ok(response),
                }),
                Ok(Answer::Stream(response, body)) => {
                    let encoding = joined(body.headers(), &CONTENT_ENCODING);
                    let wake = Arc::clone(&reporter.wake);
                    let (stream, task) = Stream::new(*response, *body, &encoding, wake);
                    let stream = Box::new(stream);
                    reporter.send(Event::Streaming { id, stream });
                    task.await;
                }
                Err(error) => reporter.send(Event::Finished {
                    id,
                    result: Err(error),
                }),
            }
        })
    }

    /// Sends the request and writes the body to a file, whatever its size.
    pub fn download(
        &mut self,
        request: PreparedRequest,
        jar: Option<&Arc<Jar>>,
        path: PathBuf,
    ) -> SendId {
        let limit = Limit::new(&request, &self.clients.proxy);
        let trip = self.trip(request, jar, HeaderValue::from_static("identity"), false);
        self.spawn(move |id, reporter| async move {
            let result = limit.wait(download(trip, &path)).await;
            reporter.send(Event::Downloaded { id, result });
        })
    }

    /// Opens a WebSocket. The timeout of the request counts until it is open.
    pub fn connect(&mut self, request: PreparedRequest, jar: Option<&Arc<Jar>>) -> Socket {
        let mut request = request;
        let timeout = Limit::new(&request, &self.clients.proxy).time;
        let is_protocol = |name: &str| name.eq_ignore_ascii_case(SEC_WEBSOCKET_PROTOCOL.as_str());
        let has_secret_protocol = request.is_secret_header(SEC_WEBSOCKET_PROTOCOL.as_str());
        let protocols = request
            .headers
            .extract_if(.., |(name, _)| is_protocol(name))
            .flat_map(|(_, value)| {
                let protocols = value.split(',').map(|protocol| protocol.trim().to_owned());
                protocols.collect::<Vec<_>>()
            })
            .collect();
        let mut trip = self.trip(request, jar, HeaderValue::from_static("identity"), true);
        trip.protocols = protocols;
        trip.has_secret_protocol = has_secret_protocol;
        let (socket, task) = Socket::new(trip, timeout, Arc::clone(&self.wake));
        let runtime = self.runtime.as_ref().expect("runtime lives until drop");
        runtime.spawn(task);
        socket
    }

    /// Gets a new token, whether there is one or not. The login in the browser is a part of
    /// it, if the settings ask for one.
    pub fn get_token(
        &mut self,
        source: TokenSource,
        options: &Options,
        certificates: Candidates,
    ) -> SendId {
        let connection = Connection {
            clients: self.clients.clone(),
            verify_certificates: options.verify_certificates,
            certificates,
        };
        self.spawn(move |id, reporter| async move {
            let open = |url| reporter.send(Event::LoginStarted { id, url });
            let result = source.obtain(connection, open).await;
            reporter.send(Event::TokenReceived { id, result });
        })
    }

    /// Asks for the newest release at [`updates::LATEST_RELEASE`], or at another address in tests.
    pub fn check_for_updates(&mut self, address: &str) -> SendId {
        let address = address.to_owned();
        let proxy = Arc::clone(&self.clients.proxy);
        self.spawn(move |id, reporter| async move {
            let result = updates::check(&address, updates::TIMEOUT, &proxy).await;
            reporter.send(Event::UpdatesChecked { id, result });
        })
    }

    /// Closes kept connections and forgets their certificates. Running requests go on.
    pub fn forget_clients(&mut self) {
        self.clients.kept = Arc::default();
    }

    /// Counts for everything that starts from now on.
    pub fn set_proxy(&mut self, proxy: Proxy) {
        self.clients = Clients {
            proxy: Arc::new(proxy),
            ..Clients::default()
        };
    }

    fn trip(
        &self,
        request: PreparedRequest,
        jar: Option<&Arc<Jar>>,
        accept_encoding: HeaderValue,
        http1_only: bool,
    ) -> Trip {
        Trip {
            clients: self.clients.clone(),
            jar: jar.filter(|_| request.options.use_cookies).cloned(),
            accept_encoding,
            http1_only,
            redirects: 0,
            protocols: Vec::new(),
            has_secret_protocol: false,
            announced: None,
            request,
            reporter: self.reporter(),
        }
    }

    /// Stops a send. Its event will not arrive.
    pub fn cancel(&mut self, id: SendId) {
        if let Some(task) = self.running.remove(&id) {
            task.abort();
        }
    }

    pub fn is_running(&self, id: SendId) -> bool {
        self.running.contains_key(&id)
    }

    /// The next finished send, if there is one. Never waits.
    pub fn poll(&mut self) -> Option<Event> {
        loop {
            let event = self.receiver.try_recv().ok()?;
            // A canceled send may already have put its event in the queue.
            let is_wanted = match &event {
                Event::TokensChanged => true,
                Event::Sending { id, .. }
                | Event::Answered { id, .. }
                | Event::LoginStarted { id, .. } => self.is_running(*id),
                // A stream is stopped with its handle from now on.
                Event::Finished { id, .. }
                | Event::Streaming { id, .. }
                | Event::Downloaded { id, .. }
                | Event::TokenReceived { id, .. }
                | Event::UpdatesChecked { id, .. } => self.running.remove(id).is_some(),
            };
            if is_wanted {
                return Some(event);
            }
        }
    }

    fn spawn<F>(&mut self, task: impl FnOnce(SendId, Reporter) -> F) -> SendId
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.next_id += 1;
        let id = SendId(self.next_id);
        let runtime = self.runtime.as_ref().expect("runtime lives until drop");
        let handle = runtime.spawn(task(id, self.reporter()));
        self.running.insert(id, handle.abort_handle());
        id
    }

    fn reporter(&self) -> Reporter {
        Reporter {
            sender: self.sender.clone(),
            wake: Arc::clone(&self.wake),
        }
    }
}

/// Puts events into the queue of the engine.
#[derive(Clone)]
struct Reporter {
    sender: Sender<Event>,
    wake: Wake,
}

impl Reporter {
    fn send(&self, event: Event) {
        if self.sender.send(event).is_ok() {
            (self.wake)();
        }
    }
}

/// How long a request may take.
struct Limit {
    time: Option<Duration>,
    url: Url,
    proxy: Arc<Proxy>,
}

impl Limit {
    fn new(request: &PreparedRequest, proxy: &Arc<Proxy>) -> Self {
        let seconds = request.options.timeout_seconds;
        Self {
            time: (seconds > 0).then(|| Duration::from_secs(seconds)),
            url: request.url.clone(),
            proxy: Arc::clone(proxy),
        }
    }

    async fn wait<T>(&self, task: impl Future<Output = Result<T, String>>) -> Result<T, String> {
        match self.time {
            Some(time) => tokio::time::timeout(time, task)
                .await
                .unwrap_or_else(|_| Err(self.exceeded())),
            None => task.await,
        }
    }

    fn exceeded(&self) -> String {
        let host = self.url.host_str().unwrap_or("The server");
        match self.proxy.name_for(&self.url) {
            Some(proxy) => format!("{host} did not answer in time through the proxy {proxy}"),
            None => format!("{host} did not answer in time"),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            // Do not make the user wait for a slow server when closing the app.
            runtime.shutdown_background();
        }
    }
}

/// A request on its way through redirects.
///
/// The HTTP library could follow them too, but it would show a client certificate to every
/// host on the way, and not say what it changed.
pub(crate) struct Trip {
    clients: Clients,
    jar: Option<Arc<Jar>>,
    /// Changes with every redirect.
    request: PreparedRequest,
    accept_encoding: HeaderValue,
    http1_only: bool,
    redirects: usize,
    /// Those of a WebSocket. Some servers take a token there.
    pub protocols: Vec<String>,
    has_secret_protocol: bool,
    /// The send whose requests are reported.
    announced: Option<SendId>,
    reporter: Reporter,
}

impl Trip {
    /// Puts the token into the request, if it needs one. This can take a call to the token
    /// server.
    pub async fn authorize(&mut self) -> Result<(), String> {
        let Some(source) = self.request.token.take() else {
            return Ok(());
        };
        let connection = Connection {
            clients: self.clients.clone(),
            verify_certificates: self.request.options.verify_certificates,
            certificates: self.request.certificates.clone(),
        };
        let reporter = self.reporter.clone();
        let changed = move || reporter.send(Event::TokensChanged);
        let token = source.access(connection, changed).await?;
        self.request.set_token(&token);
        Ok(())
    }

    /// The request for the current address.
    pub async fn request(&self) -> Result<RequestBuilder, String> {
        let options = &self.request.options;
        let certificate = self.request.certificates.choose(&self.request.url);
        let options = ClientOptions {
            verify_certificates: options.verify_certificates,
            http1_only: self.http1_only,
            jar: self.jar.as_ref().map(|jar| Arc::as_ptr(jar) as usize),
            certificate: certificate.map(Identity::id),
        };
        let url = &self.request.url;
        let jar = self.jar.as_ref();
        let client = self.clients.get(url, options, jar, certificate)?;
        build(&client, self.request.clone(), self.accept_encoding.clone()).await
    }

    /// Why the proxy did not pass the request on, if that is what the status means.
    pub fn refusal(&self, status: u16) -> Option<String> {
        self.clients.proxy.refusal(&self.request.url, status)
    }

    /// Like [`describe`], but also says if the proxy is the problem.
    pub fn describe(&self, error: &reqwest::Error) -> String {
        self.clients.describe(error)
    }

    /// Goes to the next address, if the answer is a redirect that must be followed here.
    /// The rules are those of browsers.
    pub fn follow(&mut self, status: StatusCode, headers: &HeaderMap) -> Result<bool, String> {
        let is_redirect = matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308);
        if !is_redirect || !self.request.options.follow_redirects {
            return Ok(false);
        }
        let next = headers.get(LOCATION).and_then(|location| {
            let location = str::from_utf8(location.as_bytes()).ok()?;
            self.request.url.join(location).ok()
        });
        let Some(mut next) = next else {
            return Ok(false);
        };
        next.set_fragment(None);
        if !matches!(next.scheme(), "http" | "https" | "ws" | "wss") {
            return Err(format!(
                "askpad cannot follow a redirect to {}:",
                next.scheme()
            ));
        }
        self.redirects += 1;
        if self.redirects > MAX_REDIRECTS {
            return Err(format!("Stopped after {MAX_REDIRECTS} redirects"));
        }
        let request = &mut self.request;
        let drops_body = match status.as_u16() {
            301 | 302 => request.method == "POST",
            303 => request.method != "HEAD",
            _ => false,
        };
        let mut dropped: Vec<HeaderName> = Vec::new();
        if drops_body {
            request.method = "GET".into();
            request.body = PreparedBody::Empty;
            dropped.extend([CONTENT_TYPE, CONTENT_ENCODING]);
        }
        let origin = |url: &Url| {
            let is_encrypted = matches!(url.scheme(), "https" | "wss");
            let host = url.host_str().map(str::to_owned);
            (is_encrypted, host, url.port_or_known_default())
        };
        let is_same_server = origin(&next) == origin(&request.url);
        let keeps_secrets = is_same_server || request.options.redirect_secrets;
        if !keeps_secrets {
            if request.has_secret_body() {
                let host = next.host_str().unwrap_or_default();
                return Err(format!(
                    "The body has a secret, and a redirect leads to another server: {host}\n\n\
                     askpad did not send it there. You can allow this in the options of the request"
                ));
            }
            dropped.extend([AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION]);
            if self.has_secret_protocol {
                self.protocols.clear();
            }
        } else if next.username().is_empty() && next.password().is_none() {
            // A login in the address is sent as a header, so it belongs to the same rule.
            let _ = next.set_username(request.url.username());
            let _ = next.set_password(request.url.password());
        }
        let mut headers = std::mem::take(&mut request.headers);
        headers.retain(|(name, _)| {
            let mut dropped = dropped.iter();
            let is_dropped = dropped.any(|dropped| name.eq_ignore_ascii_case(dropped.as_str()));
            !is_dropped && (keeps_secrets || !request.is_secret_header(name))
        });
        request.headers = headers;
        request.url = next;
        Ok(true)
    }

    /// Adds what the HTTP library adds while sending.
    fn final_request(&self, request: &reqwest::Request) -> FinalRequest {
        let mut headers = request.headers().clone();
        let any = HeaderValue::from_static("*/*");
        headers.entry(ACCEPT).or_insert(any);
        if !headers.contains_key(COOKIE)
            && let Some(cookies) = self.jar.as_ref().and_then(|jar| jar.cookies(request.url()))
        {
            headers.insert(COOKIE, cookies);
        }
        FinalRequest {
            method: request.method().to_string(),
            url: request.url().clone(),
            headers: header_list(&headers),
            has_body: request.body().is_some(),
        }
    }

    async fn send(&mut self) -> Result<reqwest::Response, String> {
        loop {
            let (client, request) = self.request().await?.build_split();
            let request = request.map_err(|error| describe(&error))?;
            if let Some(id) = self.announced {
                let request = self.final_request(&request);
                self.reporter.send(Event::Sending { id, request });
            }
            let response = client.execute(request).await;
            let response = response.map_err(|error| self.clients.describe(&error))?;
            let status = response.status().as_u16();
            if let Some(id) = self.announced {
                self.reporter.send(Event::Answered { id, status });
            }
            if let Some(error) = self.refusal(status) {
                return Err(error);
            }
            if !self.follow(response.status(), response.headers())? {
                return Ok(response);
            }
        }
    }
}

/// The way to a token server. It has no cookies, and follows no redirect, which would take
/// the login to another server.
pub(crate) struct Connection {
    clients: Clients,
    verify_certificates: bool,
    certificates: Candidates,
}

pub(crate) struct FormAnswer {
    pub status: u16,
    pub body: Zeroizing<Vec<u8>>,
}

impl Connection {
    pub async fn post_form(
        &self,
        url: Url,
        authorization: Option<Zeroizing<String>>,
        body: Zeroizing<String>,
    ) -> Result<FormAnswer, String> {
        let certificate = self.certificates.choose(&url);
        let options = ClientOptions {
            verify_certificates: self.verify_certificates,
            http1_only: false,
            jar: None,
            certificate: certificate.map(Identity::id),
        };
        let client = self.clients.get(&url, options, None, certificate)?;
        let mut request = client
            .post(url.clone())
            .timeout(TOKEN_TIMEOUT)
            .header(USER_AGENT, format!("askpad/{VERSION}"))
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "identity")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body.as_bytes().to_vec());
        if let Some(authorization) = authorization {
            request = request.header(AUTHORIZATION, authorization.as_str());
        }
        let answer = request.send().await;
        let mut answer = answer.map_err(|error| self.clients.describe(&error))?;
        let status = answer.status().as_u16();
        if let Some(error) = self.clients.proxy.refusal(&url, status) {
            return Err(error);
        }
        let mut body = Zeroizing::new(Vec::new());
        while let Some(chunk) = answer.chunk().await.map_err(|error| describe(&error))? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_TOKEN_BYTES {
                return Err("The answer of the token server is too long".into());
            }
        }
        Ok(FormAnswer { status, body })
    }
}

enum Answer {
    Whole(Box<Response>),
    /// The response without its body, which follows.
    Stream(Box<Response>, Box<reqwest::Response>),
}

async fn fetch(mut trip: Trip) -> Result<Answer, String> {
    trip.authorize().await?;
    let start = Instant::now();
    let mut response = trip.send().await?;
    let first_byte = start.elapsed();
    let head = Response {
        status: response.status().as_u16(),
        reason: response
            .status()
            .canonical_reason()
            .unwrap_or_default()
            .to_owned(),
        http_version: format!("{:?}", response.version()),
        headers: header_list(response.headers()),
        url: response.url().to_string(),
        body: ResponseBody::empty(),
        first_byte,
        total: first_byte,
    };
    if head.is_event_stream() {
        return Ok(Answer::Stream(Box::new(head), Box::new(response)));
    }

    let mut bytes = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response.chunk().await.map_err(|error| describe(&error))? {
        let room = MAX_BODY_BYTES - bytes.len();
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() > room {
            truncated = true;
            break;
        }
    }
    let total = start.elapsed();

    let headers = response.headers().clone();
    drop(response);
    let body = tokio::task::spawn_blocking(move || read_body(bytes, truncated, &headers))
        .await
        .map_err(|error| format!("Could not read the body: {error}"))?;
    Ok(Answer::Whole(Box::new(Response {
        body,
        total,
        ..head
    })))
}

fn read_body(bytes: Vec<u8>, mut truncated: bool, headers: &HeaderMap) -> ResponseBody {
    let received = bytes.len();
    let encoding = joined(headers, &CONTENT_ENCODING);
    let mut problem = None;
    let bytes = if encoding.is_empty() || bytes.is_empty() {
        bytes
    } else if truncated {
        problem = Some("The compressed body is too large to show".into());
        bytes
    } else {
        match decode::decompress(bytes.clone(), &encoding, MAX_BODY_BYTES) {
            Ok(result) => {
                truncated = result.truncated;
                result.bytes
            }
            Err(error) => {
                problem = Some(error);
                bytes
            }
        }
    };
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let mut image = if problem.is_some() || truncated {
        None
    } else {
        picture::read(&bytes, content_type)
    };
    let text = if problem.is_some() || matches!(image, Some(Ok(_))) {
        None
    } else {
        decode::text(&bytes, content_type, truncated).map(body_text)
    };
    if text.is_some() {
        image = None;
    }
    ResponseBody {
        bytes: Arc::new(bytes),
        received,
        truncated,
        text,
        image,
        problem,
    }
}

pub(crate) fn header_list(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
            (name.to_string(), value)
        })
        .collect()
}

pub fn body_text(text: String) -> BodyText {
    if let Some(formatted) = crate::json::format(&text) {
        return BodyText {
            raw: Arc::new(Document::new(text, Syntax::Json)),
            pretty: Arc::new(Document::new(formatted, Syntax::Json)),
        };
    }
    let raw = Arc::new(Document::new(text, Syntax::Plain));
    BodyText {
        pretty: Arc::clone(&raw),
        raw,
    }
}

fn joined(headers: &HeaderMap, name: &HeaderName) -> String {
    let values: Vec<_> = headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    values.join(",")
}

async fn download(mut trip: Trip, path: &Path) -> Result<u64, String> {
    let file_error = |error: std::io::Error| format!("Could not write {}: {error}", path.display());
    trip.authorize().await?;
    let mut response = trip.send().await?;
    let mut file = tokio::fs::File::create(path).await.map_err(file_error)?;
    let mut written = 0;
    while let Some(chunk) = response.chunk().await.map_err(|error| describe(&error))? {
        file.write_all(&chunk).await.map_err(file_error)?;
        written += chunk.len() as u64;
    }
    file.flush().await.map_err(file_error)?;
    Ok(written)
}

async fn build(
    client: &Client,
    request: PreparedRequest,
    accept_encoding: HeaderValue,
) -> Result<RequestBuilder, String> {
    let method = request
        .method
        .parse::<reqwest::Method>()
        .map_err(|error| error.to_string())?;
    let mut headers = HeaderMap::new();
    for (name, value) in &request.headers {
        let header = HeaderName::try_from(name.as_str())
            .map_err(|_| format!("\"{name}\" is not a valid header name"))?;
        // The HTTP library sets these. A second, wrong value breaks the request.
        if header == CONTENT_LENGTH || header == TRANSFER_ENCODING {
            continue;
        }
        let value = HeaderValue::try_from(value.as_str())
            .map_err(|_| format!("The value of the header {name} is not valid"))?;
        headers.append(header, value);
    }
    if !headers.contains_key(USER_AGENT) {
        let agent = format!("askpad/{VERSION}");
        headers.insert(
            USER_AGENT,
            HeaderValue::try_from(agent).expect("a version is a valid header value"),
        );
    }
    headers.entry(ACCEPT_ENCODING).or_insert(accept_encoding);

    let builder = client.request(method, request.url).headers(headers);
    Ok(match request.body {
        PreparedBody::Empty => builder,
        PreparedBody::Text(text) => builder.body(text),
        PreparedBody::File(path) => {
            let file = open(&path).await?;
            let length = file
                .metadata()
                .await
                .map_err(|error| read_error(&path, &error))?
                .len();
            builder.header(CONTENT_LENGTH, length).body(file)
        }
        PreparedBody::Multipart(parts) => {
            let mut form = Form::new();
            for part in parts {
                let mut content = match part.value {
                    PreparedPartValue::Text(text) => Part::text(text),
                    PreparedPartValue::File(path) => Part::file(&path)
                        .await
                        .map_err(|error| read_error(&path, &error))?,
                };
                if let Some(content_type) = part.content_type {
                    content = content
                        .mime_str(&content_type)
                        .map_err(|_| format!("\"{content_type}\" is not a valid content type"))?;
                }
                form = form.part(part.name, content);
            }
            builder.multipart(form)
        }
    })
}

async fn open(path: &Path) -> Result<tokio::fs::File, String> {
    tokio::fs::File::open(path)
        .await
        .map_err(|error| read_error(path, &error))
}

fn read_error(path: &Path, error: &std::io::Error) -> String {
    format!("Could not read {}: {error}", path.display())
}

/// The innermost error, which says the most.
pub(crate) fn cause(error: &reqwest::Error) -> String {
    let mut cause = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        cause = error.to_string();
        source = error.source();
    }
    cause
}

/// Whether the server ended the connection instead of answering.
fn is_cut_off(error: &reqwest::Error) -> bool {
    let mut source = error.source();
    while let Some(error) = source {
        let kind = error.downcast_ref::<io::Error>().map(io::Error::kind);
        if matches!(
            kind,
            Some(
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            )
        ) || error
            .to_string()
            .contains("closed before message completed")
        {
            return true;
        }
        source = error.source();
    }
    false
}

/// Explains an error in one line, with the original cause at the end.
pub(crate) fn describe(error: &reqwest::Error) -> String {
    let mut cause = cause(error);
    let host = error
        .url()
        .and_then(|url| url.host_str())
        .unwrap_or("the server");
    let mut text = if error.is_timeout() {
        return format!("{host} did not answer in time");
    } else if let Some((_, alert)) = cause.split_once("received fatal alert: ")
        && CERTIFICATE_ALERTS.contains(&alert)
    {
        return match alert {
            "CertificateRequired" => format!("{host} {NEEDS_CERTIFICATE}"),
            alert => format!("{host} {REFUSES_CERTIFICATE}: {alert}"),
        };
    } else if error.is_connect() {
        format!("Could not connect to {host}")
    } else if error.is_body() || error.is_decode() {
        format!("The connection to {host} broke while the body was arriving")
    } else if is_cut_off(error) {
        // Windows drops the alert about a missing certificate if the server closes the
        // connection at once, so this can be all that is left of it.
        let is_encrypted = error.url().is_some_and(|url| url.scheme() == "https");
        let hint = if is_encrypted {
            format!(". It {MAY_NEED_CERTIFICATE}")
        } else {
            String::new()
        };
        return format!("{host} closed the connection without an answer{hint}");
    } else {
        "The request failed".to_owned()
    };
    // The address can contain a key.
    if let Some(url) = error.url() {
        cause = cause.replace(url.as_str(), host);
    }
    let _ = write!(text, ": {cause}");
    text
}
