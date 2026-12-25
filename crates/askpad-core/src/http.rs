//! Sends requests on background threads and reports back through a queue, so
//! the UI never waits for the network.

use std::{
    collections::HashMap,
    error::Error as _,
    fmt::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use reqwest::{
    Client, RequestBuilder,
    header::{
        ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName,
        HeaderValue, SEC_WEBSOCKET_PROTOCOL, TRANSFER_ENCODING, USER_AGENT,
    },
    multipart::{Form, Part},
    redirect::Policy,
};
use tokio::{io::AsyncWriteExt, runtime::Runtime, task::AbortHandle};

use crate::{
    VERSION,
    cookies::Jar,
    decode,
    document::{Document, Syntax},
    prepare::{PreparedBody, PreparedPartValue, PreparedRequest},
    socket::Socket,
};

/// Larger bodies are cut here and can be downloaded to a file instead.
pub const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Identifies one send. Every send gets a new one, so a late answer can be told
/// apart from the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SendId(u64);

#[derive(Debug)]
pub enum Event {
    Finished {
        id: SendId,
        result: Result<Box<Response>, String>,
    },
    Downloaded {
        id: SendId,
        result: Result<u64, String>,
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
            "text/plain" => Some("txt"),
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
    follow_redirects: bool,
    verify_certificates: bool,
    /// WebSocket connections do not work over HTTP/2.
    http1_only: bool,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct Engine {
    /// `None` only while dropping.
    runtime: Option<Runtime>,
    clients: HashMap<(ClientOptions, Option<usize>), Client>,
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
            clients: HashMap::new(),
            running: HashMap::new(),
            next_id: 0,
            sender,
            receiver,
            wake: Arc::new(wake),
        })
    }

    /// Cookies are kept in the jar, if there is one.
    pub fn send(&mut self, request: PreparedRequest, jar: Option<&Arc<Jar>>) -> SendId {
        let client = self.client(&request, jar, false);
        self.spawn(move |id| async move {
            let result = match client {
                Ok(client) => fetch(&client, request).await.map(Box::new),
                Err(error) => Err(error),
            };
            Event::Finished { id, result }
        })
    }

    /// Sends the request and writes the body to a file, whatever its size.
    pub fn download(
        &mut self,
        request: PreparedRequest,
        jar: Option<&Arc<Jar>>,
        path: PathBuf,
    ) -> SendId {
        let client = self.client(&request, jar, false);
        self.spawn(move |id| async move {
            let result = match client {
                Ok(client) => download(&client, request, &path).await,
                Err(error) => Err(error),
            };
            Event::Downloaded { id, result }
        })
    }

    /// Opens a WebSocket. The timeout of the request counts until it is open.
    pub fn connect(&mut self, mut request: PreparedRequest, jar: Option<&Arc<Jar>>) -> Socket {
        let client = self.client(&request, jar, true);
        let seconds = std::mem::take(&mut request.options.timeout_seconds);
        let timeout = (seconds > 0).then(|| Duration::from_secs(seconds));
        let is_protocol = |name: &str| name.eq_ignore_ascii_case(SEC_WEBSOCKET_PROTOCOL.as_str());
        let protocols = request
            .headers
            .extract_if(.., |(name, _)| is_protocol(name))
            .flat_map(|(_, value)| {
                let protocols = value.split(',').map(|protocol| protocol.trim().to_owned());
                protocols.collect::<Vec<_>>()
            })
            .collect();
        let request = async move {
            let accepted = HeaderValue::from_static("identity");
            build(&client?, request, accepted).await
        };
        let (socket, task) = Socket::new(request, protocols, timeout, Arc::clone(&self.wake));
        let runtime = self.runtime.as_ref().expect("runtime lives until drop");
        runtime.spawn(task);
        socket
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
            let (Event::Finished { id, .. } | Event::Downloaded { id, .. }) = &event;
            // A canceled send may already have put its event in the queue.
            if self.running.remove(id).is_some() {
                return Some(event);
            }
        }
    }

    fn spawn<F>(&mut self, task: impl FnOnce(SendId) -> F) -> SendId
    where
        F: Future<Output = Event> + Send + 'static,
    {
        self.next_id += 1;
        let id = SendId(self.next_id);
        let task = task(id);
        let sender = self.sender.clone();
        let wake = Arc::clone(&self.wake);
        let runtime = self.runtime.as_ref().expect("runtime lives until drop");
        let handle = runtime.spawn(async move {
            let event = task.await;
            if sender.send(event).is_ok() {
                wake();
            }
        });
        self.running.insert(id, handle.abort_handle());
        id
    }

    fn client(
        &mut self,
        request: &PreparedRequest,
        jar: Option<&Arc<Jar>>,
        http1_only: bool,
    ) -> Result<Client, String> {
        let jar = jar.filter(|_| request.options.use_cookies);
        let options = ClientOptions {
            follow_redirects: request.options.follow_redirects,
            verify_certificates: request.options.verify_certificates,
            http1_only,
        };
        // The client keeps the jar alive, so the address stays its own.
        let key = (options, jar.map(|jar| Arc::as_ptr(jar) as usize));
        if let Some(client) = self.clients.get(&key) {
            return Ok(client.clone());
        }
        let mut builder = Client::builder()
            .redirect(if options.follow_redirects {
                Policy::limited(MAX_REDIRECTS)
            } else {
                Policy::none()
            })
            .referer(false)
            .connect_timeout(CONNECT_TIMEOUT)
            .tls_danger_accept_invalid_certs(!options.verify_certificates);
        if http1_only {
            builder = builder.http1_only();
        }
        if let Some(jar) = jar {
            builder = builder.cookie_provider(Arc::clone(jar));
        }
        let client = builder.build().map_err(|error| describe(&error))?;
        self.clients.insert(key, client.clone());
        Ok(client)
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

async fn fetch(client: &Client, request: PreparedRequest) -> Result<Response, String> {
    let accepted = HeaderValue::from_static(decode::ACCEPT_ENCODING);
    let request = build(client, request, accepted).await?;
    let start = Instant::now();
    let mut response = request.send().await.map_err(|error| describe(&error))?;
    let first_byte = start.elapsed();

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

    let status = response.status();
    let headers = response.headers().clone();
    let http_version = format!("{:?}", response.version());
    let url = response.url().to_string();
    drop(response);
    let body = tokio::task::spawn_blocking(move || read_body(bytes, truncated, &headers))
        .await
        .map_err(|error| format!("Could not read the body: {error}"))?;
    Ok(Response {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        http_version,
        headers: body.1,
        url,
        body: body.0,
        first_byte,
        total,
    })
}

fn read_body(
    bytes: Vec<u8>,
    mut truncated: bool,
    headers: &HeaderMap,
) -> (ResponseBody, Vec<(String, String)>) {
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
    let text = if problem.is_some() {
        None
    } else {
        decode::text(&bytes, content_type, truncated).map(body_text)
    };
    let body = ResponseBody {
        bytes: Arc::new(bytes),
        received,
        truncated,
        text,
        problem,
    };
    (body, header_list(headers))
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

async fn download(client: &Client, request: PreparedRequest, path: &Path) -> Result<u64, String> {
    let file_error = |error: std::io::Error| format!("Could not write {}: {error}", path.display());
    let request = build(client, request, HeaderValue::from_static("identity")).await?;
    let mut response = request.send().await.map_err(|error| describe(&error))?;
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

    let mut builder = client.request(method, request.url).headers(headers);
    if request.options.timeout_seconds > 0 {
        builder = builder.timeout(Duration::from_secs(request.options.timeout_seconds));
    }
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

/// Explains an error in one line, with the original cause at the end.
pub(crate) fn describe(error: &reqwest::Error) -> String {
    let mut cause = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        cause = error.to_string();
        source = error.source();
    }
    let host = error
        .url()
        .and_then(|url| url.host_str())
        .unwrap_or("the server");
    let mut text = if error.is_timeout() {
        return format!("{host} did not answer in time");
    } else if error.is_redirect() {
        format!("Stopped after {MAX_REDIRECTS} redirects")
    } else if error.is_connect() {
        format!("Could not connect to {host}")
    } else if error.is_body() || error.is_decode() {
        format!("The connection to {host} broke while the body was arriving")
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
