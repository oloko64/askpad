use std::{
    io::{Read, Write},
    sync::Arc,
    time::{Duration, Instant},
};

use askpad_core::{
    cookies::Jar,
    http::{Engine, Event, MAX_BODY_BYTES, Response, SendId},
    log::{Content, Kind, State},
    model::{
        ApiKeyPlacement, Auth, Body, Capture, CaptureSource, KeyValue, Options, Part, PartValue,
        Request, Variable,
    },
    prepare::{PreparedRequest, prepare},
    resolve::trace,
    sent::FinalRequest,
    stream::Stream,
    variables::{Scopes, Source},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

struct Server {
    // Fields drop in this order: the server needs the runtime to shut down.
    mock: MockServer,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    fn new() -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockServer::start());
        Self { mock, runtime }
    }

    fn on(&self, route: &str, response: ResponseTemplate) {
        self.runtime.block_on(
            Mock::given(path(route))
                .respond_with(response)
                .mount(&self.mock),
        );
    }

    fn request(&self, route: &str) -> Request {
        Request {
            url: format!("{}{route}", self.mock.uri()),
            ..Request::default()
        }
    }

    fn received(&self) -> wiremock::Request {
        let mut requests = self
            .runtime
            .block_on(self.mock.received_requests())
            .unwrap();
        requests.pop().expect("nothing was received")
    }
}

fn engine() -> Engine {
    Engine::new(|| {}).unwrap()
}

/// Leaves out what is reported about the requests.
fn wait(engine: &mut Engine) -> Event {
    wait_with_steps(engine).0
}

/// Also returns the requests that were sent, with the status of their answers.
fn wait_with_steps(engine: &mut Engine) -> (Event, Vec<(FinalRequest, Option<u16>)>) {
    let start = Instant::now();
    let mut steps = Vec::new();
    loop {
        match engine.poll() {
            Some(Event::Sending { request, .. }) => steps.push((request, None)),
            Some(Event::Answered { status, .. }) => steps.last_mut().unwrap().1 = Some(status),
            Some(event) => return (event, steps),
            None => {}
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no event");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send(request: &Request) -> Result<Response, String> {
    let mut engine = engine();
    engine.send(prepare(request)?, None);
    match wait(&mut engine) {
        Event::Finished { result, .. } => result.map(|response| *response),
        event => panic!("unexpected event {event:?}"),
    }
}

fn text(response: &Response) -> &str {
    response.body.text.as_ref().unwrap().raw.text()
}

#[test]
fn sends_method_query_headers_and_body() {
    let server = Server::new();
    server.on("/items", ResponseTemplate::new(201).set_body_string("ok"));
    let response = send(&Request {
        method: "PATCH".into(),
        params: vec![KeyValue::new("q", "a b&c")],
        headers: vec![
            KeyValue::new("X-Test", "1"),
            KeyValue::new("X-Test", "2"),
            KeyValue::new("Content-Length", "999"),
        ],
        body: Body::Json {
            text: r#"{"a":1}"#.into(),
        },
        ..server.request("/items")
    })
    .unwrap();
    assert_eq!((response.status, text(&response)), (201, "ok"));

    let received = server.received();
    assert_eq!(received.method.as_str(), "PATCH");
    assert_eq!(received.url.query(), Some("q=a%20b%26c"));
    assert_eq!(received.body, br#"{"a":1}"#);
    assert_eq!(received.headers["content-type"], "application/json");
    assert_eq!(received.headers["content-length"], "7");
    assert_eq!(received.headers.get_all("x-test").iter().count(), 2);
    assert!(
        received.headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("askpad/")
    );
}

#[test]
fn sends_forms_files_and_multipart() {
    let server = Server::new();
    server.on("/", ResponseTemplate::new(200));
    let mut file = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
    file.write_all(b"\x89PNG").unwrap();
    let file_path = file.path().to_str().unwrap().to_owned();
    let post = |body| {
        send(&Request {
            method: "POST".into(),
            body,
            ..server.request("/")
        })
        .unwrap();
        server.received()
    };

    let form = post(Body::Form {
        fields: vec![KeyValue::new("a", "1 é"), KeyValue::new("b", "")],
    });
    assert_eq!(form.body, b"a=1%20%C3%A9&b=");
    assert_eq!(
        form.headers["content-type"],
        "application/x-www-form-urlencoded"
    );

    let binary = post(Body::File {
        path: file_path.clone(),
        content_type: String::new(),
    });
    assert_eq!(binary.body, b"\x89PNG");
    assert_eq!(binary.headers["content-type"], "image/png");
    assert_eq!(binary.headers["content-length"], "4");

    let multipart = post(Body::Multipart {
        parts: vec![
            Part {
                name: "note".into(),
                value: PartValue::Text("hello".into()),
                ..Part::default()
            },
            Part {
                name: "photo".into(),
                value: PartValue::File(file_path),
                ..Part::default()
            },
        ],
    });
    let content_type = multipart.headers["content-type"].to_str().unwrap();
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let body = String::from_utf8_lossy(&multipart.body);
    assert!(body.contains("name=\"note\"\r\n\r\nhello\r\n"), "{body}");
    assert!(body.contains("Content-Type: image/png"), "{body}");
}

#[test]
fn decompresses_and_keeps_the_original_headers() {
    let json = r#"{"message":"hello"}"#;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(json.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    let server = Server::new();
    server.on(
        "/",
        ResponseTemplate::new(200)
            .set_body_bytes(compressed.clone())
            .insert_header("content-encoding", "gzip"),
    );
    let response = send(&server.request("/")).unwrap();
    assert_eq!(text(&response), json);
    assert_eq!(response.header("Content-Encoding"), Some("gzip"));
    assert_eq!(
        response.header("content-length"),
        Some(compressed.len().to_string().as_str())
    );
    assert_eq!(response.body.received, compressed.len());
    let pretty = &response.body.text.unwrap().pretty;
    assert_eq!(pretty.line_count(), 3);
}

#[test]
fn follows_redirects_only_when_asked() {
    let server = Server::new();
    server.on(
        "/old",
        ResponseTemplate::new(302).insert_header("location", "/new"),
    );
    server.on("/new", ResponseTemplate::new(200).set_body_string("new"));

    let followed = send(&server.request("/old")).unwrap();
    assert_eq!(followed.status, 200);
    assert!(followed.url.ends_with("/new"));

    let stopped = send(&Request {
        options: Options {
            follow_redirects: false,
            ..Options::default()
        },
        ..server.request("/old")
    })
    .unwrap();
    assert_eq!(stopped.status, 302);
}

#[test]
fn stops_at_a_redirect_loop() {
    let server = Server::new();
    server.on(
        "/",
        ResponseTemplate::new(302).insert_header("location", "/"),
    );
    let error = send(&server.request("/")).unwrap_err();
    assert!(error.contains("10 redirects"), "{error}");
}

#[test]
fn reports_a_timeout() {
    let server = Server::new();
    server.on(
        "/",
        ResponseTemplate::new(200).set_delay(Duration::from_secs(10)),
    );
    let error = send(&Request {
        options: Options {
            timeout_seconds: 1,
            ..Options::default()
        },
        ..server.request("/")
    })
    .unwrap_err();
    assert!(error.contains("did not answer in time"), "{error}");
}

#[test]
fn reports_a_refused_connection_and_a_missing_file() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = send(&Request {
        url: format!("localhost:{port}"),
        ..Request::default()
    })
    .unwrap_err();
    assert!(
        error.contains("Could not connect to localhost") && error.contains("refused"),
        "{error}"
    );

    let error = send(&Request {
        url: "localhost".into(),
        body: Body::File {
            path: "/does/not/exist".into(),
            content_type: String::new(),
        },
        ..Request::default()
    })
    .unwrap_err();
    assert!(error.contains("/does/not/exist"), "{error}");
}

#[test]
fn a_canceled_send_never_reports() {
    let server = Server::new();
    server.on("/slow", {
        ResponseTemplate::new(200)
            .set_body_string("slow")
            .set_delay(Duration::from_millis(300))
    });
    server.on("/fast", ResponseTemplate::new(200).set_body_string("fast"));
    let mut engine = engine();

    let canceled = engine.send(prepare(&server.request("/slow")).unwrap(), None);
    engine.cancel(canceled);
    assert!(!engine.is_running(canceled));

    // This one has finished, but its event is still in the queue.
    let late: SendId = engine.send(prepare(&server.request("/fast")).unwrap(), None);
    std::thread::sleep(Duration::from_millis(200));
    engine.cancel(late);

    let current = engine.send(prepare(&server.request("/fast")).unwrap(), None);
    match wait(&mut engine) {
        Event::Finished { id, .. } => assert_eq!(id, current),
        event => panic!("unexpected event {event:?}"),
    }
    std::thread::sleep(Duration::from_millis(400));
    assert!(engine.poll().is_none());
}

#[test]
fn large_bodies_are_cut_and_can_be_downloaded() {
    let size = MAX_BODY_BYTES + 1000;
    let server = Server::new();
    server.on(
        "/",
        ResponseTemplate::new(200).set_body_bytes(vec![b'a'; size]),
    );
    let response = send(&server.request("/")).unwrap();
    assert!(response.body.truncated);
    assert_eq!(response.body.bytes.len(), MAX_BODY_BYTES);

    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("body.bin");
    let mut engine = engine();
    engine.download(prepare(&server.request("/")).unwrap(), None, target.clone());
    match wait(&mut engine) {
        Event::Downloaded { result, .. } => assert_eq!(result, Ok(size as u64)),
        event => panic!("unexpected event {event:?}"),
    }
    assert_eq!(std::fs::metadata(target).unwrap().len(), size as u64);
}

#[test]
fn binary_bodies_have_no_text() {
    let server = Server::new();
    server.runtime.block_on(
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(b"\x89PNG\0".to_vec(), "image/png"),
            )
            .mount(&server.mock),
    );
    let response = send(&server.request("/")).unwrap();
    assert!(response.body.text.is_none());
    assert_eq!(response.body.bytes.len(), 5);
}

/// Answers one request with this head, and sends every part that the test asks for.
struct Parts {
    url: String,
    sender: std::sync::mpsc::Sender<Vec<u8>>,
    /// Returns when the client closed the connection.
    closed: std::sync::mpsc::Receiver<()>,
}

fn parts(headers: &'static str) -> Parts {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (sender, receiver) = std::sync::mpsc::channel::<Vec<u8>>();
    let (report, closed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        let mut buffer = [0; 4096];
        let _ = connection.read(&mut buffer).unwrap();
        write!(
            connection,
            "HTTP/1.1 200 OK\r\n{headers}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut reader = connection.try_clone().unwrap();
        std::thread::spawn(move || {
            while matches!(reader.read(&mut buffer), Ok(count) if count > 0) {}
            let _ = report.send(());
        });
        for part in receiver {
            if connection.write_all(&part).is_err() {
                return;
            }
        }
        let _ = connection.shutdown(std::net::Shutdown::Write);
    });
    Parts {
        url,
        sender,
        closed,
    }
}

impl Parts {
    fn send(&self, part: impl Into<Vec<u8>>) {
        self.sender.send(part.into()).unwrap();
    }

    fn open(&self, engine: &mut Engine) -> Stream {
        let request = Request {
            url: self.url.clone(),
            options: Options {
                timeout_seconds: 1,
                ..Options::default()
            },
            ..Request::default()
        };
        engine.send(prepare(&request).unwrap(), None);
        match wait(engine) {
            Event::Streaming { stream, .. } => *stream,
            event => panic!("unexpected event {event:?}"),
        }
    }
}

const EVENTS: &str = "Content-Type: Text/Event-Stream; charset=utf-8";

fn entries(stream: &Stream) -> Vec<(Kind, String)> {
    let log = stream.log();
    let entries = log.entries.iter().map(|entry| match &entry.content {
        Content::Text(text) => (entry.kind, text.to_string()),
        Content::Binary(_) => panic!("binary"),
    });
    entries.collect()
}

fn wait_for_entries(stream: &Stream, count: usize) -> Vec<(Kind, String)> {
    let start = Instant::now();
    while stream.log().entries.len() < count {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{:?}",
            entries(stream)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    entries(stream)
}

#[test]
fn events_are_there_before_the_response_ends() {
    let server = parts(EVENTS);
    let mut engine = engine();
    let stream = server.open(&mut engine);
    assert_eq!(stream.response.status, 200);
    assert!(stream.log().is_running());
    server.send("event: tick\nid: 1\ndata: {\"a\":\n");
    server.send("data: 1}\n\n");
    let expected = (Kind::Received, "{\"a\":\n1}".to_owned());
    assert_eq!(wait_for_entries(&stream, 1), [expected]);

    // The timeout only counts until the headers are there.
    std::thread::sleep(Duration::from_millis(1300));
    server.send("data: late\n\ndata: unfinished");
    assert_eq!(wait_for_entries(&stream, 2)[1].1, "late");
    assert_eq!(
        stream.text(),
        "event: tick\nid: 1\ndata: {\"a\":\ndata: 1}\n\ndata: late\n\n"
    );
    drop(server.sender);
    let entries = wait_for_entries(&stream, 4);
    let note = |text: &str| (Kind::Note, text.to_owned());
    assert_eq!(
        entries[2],
        note("The last event was not finished: unfinished")
    );
    assert_eq!(entries[3], note("Closed by the server"));
    let start = Instant::now();
    while !matches!(stream.log().state, State::Closed) {
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn compressed_events_are_not_late() {
    let server = parts("Content-Type: text/event-stream\r\nContent-Encoding: gzip");
    let mut engine = engine();
    let stream = server.open(&mut engine);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    for (index, text) in ["one", "two"].into_iter().enumerate() {
        write!(encoder, "data: {text}\n\n").unwrap();
        encoder.flush().unwrap();
        server.send(std::mem::take(encoder.get_mut()));
        assert_eq!(wait_for_entries(&stream, index + 1)[index].1, text);
    }
}

#[test]
fn a_stopped_stream_keeps_its_events_and_closes_the_connection() {
    let server = parts(EVENTS);
    let mut engine = engine();
    let mut stream = server.open(&mut engine);
    server.send("data: kept\n\n");
    wait_for_entries(&stream, 1);
    stream.stop();
    server.closed.recv_timeout(Duration::from_secs(10)).unwrap();
    let entries = wait_for_entries(&stream, 2);
    assert_eq!(entries[0].1, "kept");
    assert_eq!(entries[1], (Kind::Note, "Stopped".into()));

    let server = parts(EVENTS);
    drop(server.open(&mut engine));
    server.closed.recv_timeout(Duration::from_secs(10)).unwrap();
}

#[test]
fn only_the_headers_of_a_stream_can_be_captured() {
    let server = parts("X-Id: 7\r\nContent-Type: text/event-stream");
    let stream = server.open(&mut engine());
    let rule = |source| Capture {
        variable: "a".into(),
        source,
        enabled: true,
    };
    let rules = [
        rule(CaptureSource::Header("x-id".into())),
        rule(CaptureSource::Body("a".into())),
    ];
    let results = askpad_core::capture::run(&rules, &stream.response);
    assert_eq!(results[0].1, Ok("7".into()));
    let error = results[1].1.as_ref().unwrap_err();
    assert!(error.contains("stream of events"), "{error}");
}

fn png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(3, 2)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn images_are_read_also_with_a_wrong_type() {
    let server = Server::new();
    let bytes = png();
    let types = [
        "image/png",
        "image/jpeg",
        "text/plain",
        "text/html; charset=iso-8859-1",
        "application/json",
    ];
    for (index, content_type) in types.into_iter().enumerate() {
        let route = format!("/{index}");
        let answer = ResponseTemplate::new(200).set_body_raw(bytes.clone(), content_type);
        server.on(&route, answer);
        let body = send(&server.request(&route)).unwrap().body;
        let picture = body.image.unwrap().unwrap();
        assert_eq!((picture.width, picture.height), (3, 2), "{content_type}");
        assert!(body.text.is_none(), "{content_type}");
        // "Save" writes these.
        assert_eq!(*body.bytes, bytes);
    }
}

#[test]
fn text_that_starts_like_an_image_stays_text() {
    let server = Server::new();
    for (route, content) in [("/a", "GIF89a is a format"), ("/b", "BMW"), ("/c", "{}")] {
        server.on(route, ResponseTemplate::new(200).set_body_string(content));
        let response = send(&server.request(route)).unwrap();
        assert_eq!(text(&response), content);
        assert!(response.body.image.is_none());
    }
}

#[test]
fn a_damaged_image_keeps_its_response() {
    let server = Server::new();
    let bytes = png()[..40].to_vec();
    server.on(
        "/",
        ResponseTemplate::new(200).set_body_raw(bytes.clone(), "image/png"),
    );
    let response = send(&server.request("/")).unwrap();
    let error = response.body.image.unwrap().unwrap_err();
    assert!(error.starts_with("The PNG image cannot be read"), "{error}");
    assert_eq!(*response.body.bytes, bytes);
}

#[test]
fn cookies_are_kept_and_sent_again() {
    let server = Server::new();
    let login = ResponseTemplate::new(302)
        .insert_header("set-cookie", "sid=abc; Path=/; HttpOnly")
        .insert_header("location", "/home");
    server.on("/login", login);
    server.on("/home", ResponseTemplate::new(200));
    let jar = Arc::new(Jar::default());
    let mut engine = engine();
    let mut cookie_of = |request: &Request| {
        engine.send(prepare(request).unwrap(), Some(&jar));
        wait(&mut engine);
        let received = server.received();
        received
            .headers
            .get("cookie")
            .map(|value| value.to_str().unwrap().to_owned())
    };
    // The page behind the redirect already gets the cookie.
    assert_eq!(
        cookie_of(&server.request("/login")).as_deref(),
        Some("sid=abc")
    );
    let mut request = server.request("/home");
    assert_eq!(cookie_of(&request).as_deref(), Some("sid=abc"));
    request.headers = vec![KeyValue::new("Cookie", "own=1")];
    assert_eq!(cookie_of(&request).as_deref(), Some("own=1"));
    request.headers.clear();
    request.options.use_cookies = false;
    assert_eq!(cookie_of(&request), None);
    assert_eq!(jar.list().len(), 1);
}

/// Compares what was reported with what the server got.
fn check_reported(server: &Server, steps: &[(FinalRequest, Option<u16>)]) {
    let received = server.runtime.block_on(server.mock.received_requests());
    let received = received.unwrap();
    assert!(!steps.is_empty() && received.len() >= steps.len());
    for (received, (step, _)) in received[received.len() - steps.len()..].iter().zip(steps) {
        let sort = |mut rows: Vec<(String, String)>| {
            rows.retain(|(name, _)| name != "host" && name != "content-length");
            rows.sort();
            rows
        };
        let headers = received.headers.iter();
        let headers = headers.map(|(name, value)| {
            let value = value.to_str().unwrap().to_owned();
            (name.to_string(), value)
        });
        assert_eq!(sort(step.headers.clone()), sort(headers.collect()));
        assert_eq!(step.method, received.method.as_str());
        assert_eq!(step.url.path(), received.url.path());
        assert_eq!(step.url.query(), received.url.query());
        assert_eq!(step.has_body, !received.body.is_empty());
    }
}

#[test]
fn the_reported_requests_are_those_that_arrive() {
    let server = Server::new();
    let login = ResponseTemplate::new(200).insert_header("set-cookie", "sid=abc; Path=/");
    server.on("/", login);
    let jar = Arc::new(Jar::default());
    let mut engine = engine();
    let mut check = |request: &Request| {
        engine.send(prepare(request).unwrap(), Some(&jar));
        let steps = wait_with_steps(&mut engine).1;
        check_reported(&server, &steps);
        let [(step, Some(200))] = &steps[..] else {
            panic!("unexpected {steps:?}")
        };
        step.clone()
    };
    let has = |step: &FinalRequest, name: &str| step.headers.iter().any(|(n, _)| n == name);
    let mut request = server.request("/");
    let step = check(&request);
    assert!(has(&step, "user-agent") && has(&step, "accept") && !has(&step, "cookie"));
    assert!(has(&check(&request), "cookie"));

    request.headers = vec![
        KeyValue::new("Cookie", "own=1"),
        KeyValue::new("X-Test", "1"),
        KeyValue::new("X-Test", "2"),
        KeyValue::new("Accept", "text/plain"),
    ];
    request.method = "POST".into();
    request.body = Body::Multipart {
        parts: vec![Part {
            name: "a".into(),
            value: PartValue::Text("1".into()),
            ..Part::default()
        }],
    };
    let step = check(&request);
    let content_type = step.headers.iter().find(|(name, _)| name == "content-type");
    assert!(content_type.unwrap().1.contains("boundary="));
    assert!(!format!("{step:?}").contains("own=1"));
}

#[test]
fn every_redirect_is_reported() {
    let server = Server::new();
    let to =
        |status, address: &str| ResponseTemplate::new(status).insert_header("location", address);
    server.on(
        "/start",
        to(307, "/middle").insert_header("set-cookie", "sid=abc; Path=/"),
    );
    server.on("/middle", to(302, "/end?x=1#part"));
    server.on("/end", ResponseTemplate::new(200));
    server.on("/loop", to(302, "/loop"));
    server.on("/away", to(302, "ftp://a.io/x"));
    let jar = Arc::new(Jar::default());
    let mut engine = engine();
    let request = Request {
        method: "POST".into(),
        body: Body::Json { text: "{}".into() },
        ..server.request("/start")
    };
    engine.send(prepare(&request).unwrap(), Some(&jar));
    let steps = wait_with_steps(&mut engine).1;
    check_reported(&server, &steps);
    let short: Vec<_> = steps
        .iter()
        .map(|(step, status)| {
            (
                step.method.as_str(),
                step.url.path(),
                step.has_body,
                *status,
            )
        })
        .collect();
    let expected = [
        ("POST", "/start", true, Some(307)),
        ("POST", "/middle", true, Some(302)),
        ("GET", "/end", false, Some(200)),
    ];
    assert_eq!(short, expected);
    assert!(steps[2].0.url.fragment().is_none());

    engine.send(prepare(&server.request("/loop")).unwrap(), None);
    let steps = wait_with_steps(&mut engine).1;
    assert_eq!(steps.len(), 11);
    assert!(steps.iter().all(|(_, status)| *status == Some(302)));

    engine.send(prepare(&server.request("/away")).unwrap(), None);
    let (event, steps) = wait_with_steps(&mut engine);
    assert_eq!(steps.len(), 1);
    let Event::Finished { result, .. } = event else {
        panic!("unexpected {event:?}")
    };
    assert!(result.unwrap_err().contains("ftp:"));
}

/// The request as the app prepares it, with what is known about its secrets.
fn prepared_with_secrets(request: &Request) -> PreparedRequest {
    let secrets = [
        ("id", "tiny"),
        ("key", "hush-key"),
        ("text", "say \"hush\""),
        ("number", "42"),
    ];
    let secrets = secrets.map(|(name, value)| Variable {
        secret: true,
        ..Variable::new(name, value)
    });
    let mut scopes = Scopes::default();
    scopes.add(Source::Collection, &secrets);
    let traced = trace(request, None, &scopes);
    let mut prepared = prepare(&traced.resolved.request).unwrap();
    prepared.find_secrets(&traced.hidden);
    prepared
}

fn text_field(name: &str, value: &str) -> Part {
    Part {
        name: name.into(),
        value: PartValue::Text(value.into()),
        ..Part::default()
    }
}

#[test]
fn another_server_gets_no_secrets_unless_the_request_allows_it() {
    let first = Server::new();
    let last = Server::new();
    last.on("/end", ResponseTemplate::new(200));
    let end = format!("{}/end", last.mock.uri());
    let away = ResponseTemplate::new(307).insert_header("location", end.as_str());
    first.on("/away", away);
    let near = ResponseTemplate::new(307).insert_header("location", "/end");
    first.on("/near", near);
    first.on("/end", ResponseTemplate::new(200));
    let auth = Auth::ApiKey {
        name: "X-Mine".into(),
        value: "hush-typed".into(),
        placement: ApiKeyPlacement::Header,
    };
    let request = |route: &str, is_allowed: bool| {
        let mut request = Request {
            method: "POST".into(),
            headers: vec![
                KeyValue::new("X-Id", "{{id}}"),
                KeyValue::new("X-Session-Token", "hush-session"),
                KeyValue::new("Authorization", "Custom hush"),
                KeyValue::new("Cookie", "sid=hush"),
                KeyValue::new("X-Plain", "{{$uuid}}"),
            ],
            auth: auth.clone(),
            body: Body::Json { text: "{}".into() },
            ..first.request(route)
        };
        request.options.redirect_secrets = is_allowed;
        prepared_with_secrets(&request)
    };
    let secret = [
        "x-id",
        "x-session-token",
        "authorization",
        "cookie",
        "x-mine",
    ];
    let run = |request: PreparedRequest| {
        let mut engine = engine();
        engine.send(request, None);
        match wait(&mut engine) {
            Event::Finished { result, .. } => result.map(|response| response.status),
            event => panic!("unexpected {event:?}"),
        }
    };
    for (server, route, is_allowed) in [
        (&last, "/away", false),
        (&last, "/away", true),
        (&first, "/near", false),
    ] {
        run(request(route, is_allowed)).unwrap();
        let received = server.received();
        assert_eq!(received.url.path(), "/end");
        assert_eq!(received.body, b"{}");
        assert!(received.headers.contains_key("x-plain"));
        for name in secret {
            let is_sent = is_allowed || route == "/near";
            let has = received.headers.contains_key(name);
            assert_eq!(has, is_sent, "{name} {route} {is_allowed}");
        }
    }

    // Without the hidden version, a login and an API key are still recognized.
    let plain = Request {
        auth: auth.clone(),
        headers: vec![KeyValue::new("X-Session-Token", "hush-session")],
        ..first.request("/away")
    };
    run(prepare(&plain).unwrap()).unwrap();
    let received = last.received();
    assert!(
        secret
            .iter()
            .all(|name| !received.headers.contains_key(*name))
    );

    let count = |server: &Server| {
        let received = server.mock.received_requests();
        server.runtime.block_on(received).unwrap().len()
    };
    let form = |name: &str, value: &str| Body::Form {
        fields: vec![KeyValue::new(name, value)],
    };
    let json = |text: &str| Body::Json { text: text.into() };
    let bodies = [
        json("{\"id\":\"{{id}}\"}"),
        json("{\"password\":\"typed\"}"),
        Body::GraphQl {
            query: "{ a }".into(),
            variables: "{\"n\": {{number}}}".into(),
        },
        form("a", "{{text}}"),
        form("password", "typed"),
        Body::Text {
            text: "a=1&password=typed".into(),
            content_type: "application/x-www-form-urlencoded".into(),
        },
        Body::Multipart {
            parts: vec![text_field("a", "{{key}}")],
        },
        Body::Multipart {
            parts: vec![text_field("password", "typed")],
        },
    ];
    for (index, body) in bodies.into_iter().enumerate() {
        let mut request = Request {
            method: "POST".into(),
            body,
            ..first.request("/away")
        };
        let before = count(&last);
        let error = run(prepared_with_secrets(&request)).unwrap_err();
        assert!(error.contains("another server: 127.0.0.1"), "{index}");
        assert!(!error.contains("hush") && !error.contains("typed"));
        assert_eq!(count(&last), before, "{index}");
        request.options.redirect_secrets = true;
        run(prepared_with_secrets(&request)).unwrap();
        assert_eq!(count(&last), before + 1, "{index}");
    }
}

#[test]
fn a_download_gives_no_secrets_to_another_server() {
    let first = Server::new();
    let last = Server::new();
    last.on("/end", ResponseTemplate::new(200).set_body_string("file"));
    let end = format!("{}/end", last.mock.uri());
    let away = ResponseTemplate::new(302).insert_header("location", end.as_str());
    first.on("/away", away);
    let request = Request {
        headers: vec![KeyValue::new("X-Id", "{{id}}")],
        ..first.request("/away")
    };
    let folder = tempfile::tempdir().unwrap();
    let mut engine = engine();
    let target = folder.path().join("file");
    engine.download(prepared_with_secrets(&request), None, target.clone());
    wait(&mut engine);
    assert_eq!(std::fs::read(target).unwrap(), b"file");
    assert!(first.received().headers.contains_key("x-id"));
    assert!(!last.received().headers.contains_key("x-id"));
}

#[test]
fn a_request_is_reported_only_if_it_is_sent() {
    let mut engine = engine();
    let missing = Request {
        url: "http://127.0.0.1:1/".into(),
        body: Body::File {
            path: "/does/not/exist".into(),
            content_type: String::new(),
        },
        ..Request::default()
    };
    engine.send(prepare(&missing).unwrap(), None);
    let steps = wait_with_steps(&mut engine).1;
    assert_eq!(steps.len(), 0);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let refused = Request {
        url,
        ..Request::default()
    };
    engine.send(prepare(&refused).unwrap(), None);
    let steps = wait_with_steps(&mut engine).1;
    assert!(matches!(&steps[..], [(_, None)]), "{steps:?}");
}

#[test]
fn a_login_in_the_address_is_kept_only_on_the_same_server() {
    let (server, other) = (Server::new(), Server::new());
    let to =
        |address: String| ResponseTemplate::new(302).insert_header("location", address.as_str());
    server.on("/near", to(format!("{}/end#part", server.mock.uri())));
    server.on("/far", to(format!("{}/end", other.mock.uri())));
    for server in [&server, &other] {
        server.on("/end", ResponseTemplate::new(200));
    }
    let address = server.mock.uri().replace("://", "://me:a%20b@");
    let get = |route: &str| {
        let request = Request {
            url: format!("{address}{route}"),
            ..Request::default()
        };
        send(&request).unwrap()
    };
    let near = get("/near");
    assert_eq!(near.url, format!("{}/end", server.mock.uri()));
    let received = server.received();
    assert_eq!(received.url.path(), "/end");
    assert_eq!(received.headers["authorization"], "Basic bWU6YSBi");
    get("/far");
    assert!(!other.received().headers.contains_key("authorization"));
}
