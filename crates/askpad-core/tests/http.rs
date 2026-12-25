use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};

use askpad_core::{
    cookies::Jar,
    http::{Engine, Event, MAX_BODY_BYTES, Response, SendId},
    model::{Body, KeyValue, Options, Part, PartValue, Request},
    prepare::prepare,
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

fn wait(engine: &mut Engine) -> Event {
    let start = Instant::now();
    loop {
        if let Some(event) = engine.poll() {
            return event;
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
        Event::Downloaded { .. } => panic!("unexpected event"),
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
        Event::Downloaded { .. } => panic!("unexpected event"),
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
        Event::Finished { .. } => panic!("unexpected event"),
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
