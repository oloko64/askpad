use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use askpad_core::{
    cookies::Jar,
    http::Engine,
    log::{Content, Kind, MAX_ENTRIES, State},
    model::{Auth, Body, KeyValue, Request},
    prepare::prepare,
    socket::Socket,
};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request as Handshake, Response},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

type Stream = WebSocketStream<TcpStream>;

/// Starts a server that handles every connection with a function.
fn serve<F>(handle: impl Fn(Stream) -> F + Send + 'static) -> (tokio::runtime::Runtime, String)
where
    F: Future<Output = ()> + Send + 'static,
{
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            if let Ok(socket) = accept_hdr_async(stream, check).await {
                tokio::spawn(handle(socket));
            }
        }
    });
    (runtime, format!("ws://{address}/live"))
}

/// Asks for a token and picks the second protocol.
#[allow(clippy::result_large_err, clippy::unnecessary_wraps)]
fn check(request: &Handshake, mut response: Response) -> Result<Response, ErrorResponse> {
    if request.headers().get("authorization").is_none() {
        let mut error = ErrorResponse::new(Some("no token".to_owned()));
        *error.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED;
        return Err(error);
    }
    let headers = response.headers_mut();
    if let Some(protocols) = request.headers().get("sec-websocket-protocol") {
        let last = protocols.to_str().unwrap().split(", ").last().unwrap();
        headers.insert("sec-websocket-protocol", last.parse().unwrap());
    }
    headers.insert("set-cookie", "sid=1".parse().unwrap());
    Ok(response)
}

fn request(url: &str) -> Request {
    Request {
        url: url.into(),
        auth: Auth::Bearer { token: "t".into() },
        body: Body::WebSocket {
            messages: Vec::new(),
        },
        ..Request::default()
    }
}

fn connect(engine: &mut Engine, request: &Request) -> Socket {
    engine.connect(prepare(request).unwrap(), None)
}

fn wait(socket: &Socket, what: &str, is_done: impl Fn(&askpad_core::log::Log) -> bool) {
    let start = Instant::now();
    while !is_done(&socket.log()) {
        assert!(start.elapsed() < Duration::from_secs(15), "waiting: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn entries(socket: &Socket) -> Vec<(Kind, String)> {
    let log = socket.log();
    log.entries
        .iter()
        .map(|entry| {
            let text = match &entry.content {
                Content::Text(text) => text.to_string(),
                Content::Binary(bytes) => format!("{bytes:?}"),
            };
            (entry.kind, text)
        })
        .collect()
}

async fn echo(mut socket: Stream) {
    while let Some(Ok(message)) = socket.next().await {
        if message.is_text() || message.is_binary() {
            socket.send(message).await.unwrap();
        }
    }
}

#[test]
fn messages_go_both_ways() {
    let (_runtime, url) = serve(echo);
    let mut engine = Engine::new(|| {}).unwrap();
    let mut request = request(&url);
    request.headers = vec![KeyValue::new("Sec-WebSocket-Protocol", "one, two")];
    let jar = Arc::new(Jar::default());
    let socket = engine.connect(prepare(&request).unwrap(), Some(&jar));
    wait(&socket, "open", |log| {
        matches!(log.state, State::Open { .. })
    });
    assert_eq!(socket.log().handshake.as_ref().unwrap().status, 101);
    assert_eq!(jar.list().len(), 1);
    socket.send(Content::text("héllo"));
    wait(&socket, "text", |log| log.entries.len() == 3);
    socket.send(Content::Binary(vec![1, 2].into()));
    wait(&socket, "binary", |log| log.entries.len() == 5);
    socket.ping();
    wait(&socket, "pong", |log| log.entries.len() == 6);
    socket.close(1000, "bye");
    wait(&socket, "end", |log| matches!(log.state, State::Closed));
    let expected = [
        (Kind::Note, "Connected, protocol two"),
        (Kind::Sent, "héllo"),
        (Kind::Received, "héllo"),
        (Kind::Sent, "[1, 2]"),
        (Kind::Received, "[1, 2]"),
        (Kind::Note, "Pong from the server"),
        (Kind::Note, "Closing: 1000 bye"),
    ];
    let entries = entries(&socket);
    let start: Vec<_> = entries.iter().map(|(k, t)| (*k, t.as_str())).collect();
    assert_eq!(start[..expected.len()], expected);
}

#[test]
fn the_end_of_a_connection_is_explained() {
    let (_runtime, url) = serve(|mut socket: Stream| async move {
        let frame = CloseFrame {
            code: CloseCode::Restart,
            reason: "update".into(),
        };
        socket.close(Some(frame)).await.unwrap();
        while socket.next().await.is_some() {}
    });
    let mut engine = Engine::new(|| {}).unwrap();
    let socket = connect(&mut engine, &request(&url));
    wait(&socket, "close", |log| matches!(log.state, State::Closed));
    assert_eq!(entries(&socket)[1].1, "Closed by the server: 1012 update");

    let (_runtime, url) = serve(|socket: Stream| async move { drop(socket) });
    let socket = connect(&mut engine, &request(&url));
    wait(&socket, "loss", |log| matches!(log.state, State::Closed));
    let text = &entries(&socket)[1].1;
    assert!(text.starts_with("The connection was lost: "), "{text}");
}

#[test]
fn a_refused_connection_is_explained() {
    let (_runtime, url) = serve(echo);
    let mut engine = Engine::new(|| {}).unwrap();
    let mut failure = |request: &Request| {
        let socket = connect(&mut engine, request);
        wait(&socket, "failure", |log| !log.is_running());
        let State::Failed(error) = socket.log().state.clone() else {
            panic!("connected");
        };
        error
    };
    let mut without_token = request(&url);
    without_token.auth = Auth::None;
    assert_eq!(
        failure(&without_token),
        "The server did not open a WebSocket. It answered 401 Unauthorized\n\nno token"
    );
    let error = failure(&request("ws://127.0.0.1:1/"));
    assert!(
        error.starts_with("Could not connect to 127.0.0.1"),
        "{error}"
    );

    // Accepts the connection but never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut slow = request(&format!("ws://{}", silent.local_addr().unwrap()));
    slow.options.timeout_seconds = 1;
    assert_eq!(failure(&slow), "The server did not answer in time");
    let socket = connect(&mut engine, &request(&slow.url));
    socket.close(1000, "");
    wait(&socket, "cancel", |log| !log.is_running());
}

#[test]
fn a_flood_stays_small_and_wakes_the_ui_once() {
    const COUNT: usize = MAX_ENTRIES * 3;
    let (_runtime, url) = serve(|mut socket: Stream| async move {
        for number in 0..COUNT {
            socket
                .feed(Message::text(number.to_string()))
                .await
                .unwrap();
        }
        socket.flush().await.unwrap();
        while socket.next().await.is_some() {}
    });
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&wakes);
    let mut engine = Engine::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    })
    .unwrap();
    let socket = connect(&mut engine, &request(&url));
    let start = Instant::now();
    // Nobody reads the log meanwhile, so there is only one reason to wake up.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    wait(&socket, "all messages", |log| {
        log.dropped + log.entries.len() as u64 == COUNT as u64 + 1
    });
    let log = socket.log();
    assert_eq!(log.entries.len(), MAX_ENTRIES);
    assert_eq!(log.entries.back().unwrap().number, COUNT as u64 + 1);
    assert!(start.elapsed() < Duration::from_secs(15));
}

#[test]
fn dropping_the_socket_closes_it() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let (_runtime, url) = serve(move |mut socket: Stream| {
        let sender = sender.clone();
        async move {
            while let Some(Ok(message)) = socket.next().await {
                if let Message::Close(frame) = message {
                    sender.send(frame.unwrap().code).unwrap();
                }
            }
        }
    });
    let mut engine = Engine::new(|| {}).unwrap();
    let socket = connect(&mut engine, &request(&url));
    wait(&socket, "open", |log| {
        matches!(log.state, State::Open { .. })
    });
    drop(socket);
    let code = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(code, CloseCode::Normal);
}

#[test]
fn encrypted_connections_avoid_http2() {
    let key = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let private = PrivateKeyDer::try_from(key.signing_key.serialize_der()).unwrap();
    let mut config = ServerConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![key.cert.der().clone()], private)
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(stream) = acceptor.accept(stream).await else {
                continue;
            };
            let mut socket = accept_hdr_async(stream, check).await.unwrap();
            socket.send(Message::text("safe")).await.unwrap();
            while socket.next().await.is_some() {}
        }
    });
    let mut engine = Engine::new(|| {}).unwrap();
    let mut request = request(&format!("wss://localhost:{port}/"));
    let socket = connect(&mut engine, &request);
    wait(&socket, "refusal", |log| !log.is_running());
    assert!(matches!(socket.log().state, State::Failed(_)));
    request.options.verify_certificates = false;
    let socket = connect(&mut engine, &request);
    wait(&socket, "message", |log| log.entries.len() == 2);
    assert_eq!(entries(&socket)[1].1, "safe");
}

#[test]
fn a_redirect_of_the_handshake_is_followed() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    runtime.spawn(async move {
        let (mut first, _) = listener.accept().await.unwrap();
        let _ = first.read(&mut [0; 4096]).await.unwrap();
        let answer = "HTTP/1.1 302 Found\r\nLocation: /live\r\nContent-Length: 0\r\n\
                      Connection: close\r\n\r\n";
        first.write_all(answer.as_bytes()).await.unwrap();
        drop(first);
        let (second, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(second, check).await.unwrap();
        socket.send(Message::text("moved")).await.unwrap();
        std::future::pending::<()>().await;
    });
    let mut engine = Engine::new(|| {}).unwrap();
    let socket = connect(&mut engine, &request(&format!("ws://{address}/old")));
    wait(&socket, "the message", |log| {
        log.entries
            .iter()
            .any(|entry| entry.kind == Kind::Received && entry.content == Content::text("moved"))
    });
}

#[test]
fn another_server_gets_no_secrets_of_the_handshake() {
    for is_allowed in [false, true] {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listen = || runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let (first, last) = (listen(), listen());
        let address = first.local_addr().unwrap();
        let target = last.local_addr().unwrap();
        let (sender, seen) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let (mut stream, _) = first.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await.unwrap();
            let answer = format!(
                "HTTP/1.1 302 Found\r\nLocation: ws://{target}/live\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
            drop(stream);
            let (mut stream, _) = last.accept().await.unwrap();
            let mut head = vec![0; 4096];
            let length = stream.read(&mut head).await.unwrap();
            let head = String::from_utf8_lossy(&head[..length]).to_lowercase();
            sender.send(head).unwrap();
        });
        let mut request = request(&format!("ws://{address}/old"));
        request.options.redirect_secrets = is_allowed;
        request.headers = vec![
            KeyValue::new("X-Plain", "1"),
            KeyValue::new("Sec-WebSocket-Protocol", "live, hush-token"),
        ];
        let mut prepared = prepare(&request).unwrap();
        prepared
            .secret_headers
            .push("Sec-WebSocket-Protocol".into());
        let mut engine = Engine::new(|| {}).unwrap();
        let _socket = engine.connect(prepared, None);
        let head = seen.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(head.contains("x-plain: 1"), "{head}");
        assert_eq!(head.contains("hush-token"), is_allowed, "{head}");
        assert_eq!(head.contains("authorization"), is_allowed, "{head}");
    }
}
