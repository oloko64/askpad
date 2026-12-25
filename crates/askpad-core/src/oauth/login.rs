//! The login in the browser. askpad waits on an address of this computer, to which the
//! server sends the browser at the end (RFC 8252 and RFC 7636).

use std::{
    borrow::Cow,
    future::pending,
    io::{self, ErrorKind},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use base64::{Engine as _, prelude::BASE64_URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
};
use url::{Host, Url};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    LOGIN_ADDRESS, address,
    exchange::{add_extra, readable},
    is_loopback,
};
use crate::model::OAuth2;

const LOGIN_TIMEOUT: Duration = Duration::from_mins(5);
/// Browsers open connections that they do not use, so none may block the others.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 32;
const MAX_REQUEST_BYTES: usize = 64 * 1024;

const DONE: &str = "askpad got the answer. You can close this window.";
const REFUSED: &str = "The login did not work. askpad shows why. You can close this window.";

pub(super) struct Login {
    ipv4: Option<TcpListener>,
    ipv6: Option<TcpListener>,
    expected: Arc<Expected>,
    verifier: Zeroizing<String>,
}

struct Expected {
    redirect_url: Url,
    /// As it is written in the settings, because servers compare it as text.
    redirect_text: String,
    state: String,
}

pub(super) struct Answer {
    pub code: Zeroizing<String>,
    pub redirect_url: String,
    pub verifier: Zeroizing<String>,
}

type Outcome = Result<Zeroizing<String>, String>;

impl Login {
    /// Starts to listen, but only for programs on this computer.
    pub async fn start(settings: &OAuth2) -> Result<Self, String> {
        let mut redirect_url = address(&settings.redirect_url, "redirect address")?;
        if redirect_url.scheme() != "http" || !is_loopback(&redirect_url) {
            return Err(format!(
                "The redirect address must be on this computer, such as {}",
                OAuth2::default().redirect_url
            ));
        }
        let port = redirect_url.port_or_known_default().unwrap_or_default();
        let listen = async |address: SocketAddr| {
            let listener = TcpListener::bind(address).await;
            listener.map_err(|error| explain(&error, address.port()))
        };
        let (ipv4, ipv6) = match redirect_url.host() {
            Some(Host::Ipv4(ip)) => (Some(listen((ip, port).into()).await?), None),
            Some(Host::Ipv6(ip)) => (None, Some(listen((ip, port).into()).await?)),
            _ => {
                let ipv4 = listen((Ipv4Addr::LOCALHOST, port).into()).await?;
                let port = ipv4.local_addr().map_or(port, |address| address.port());
                // Not every computer has IPv6, but the browser may try it first.
                let ipv6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
                    Err(error) if error.kind() == ErrorKind::AddrInUse => {
                        return Err(explain(&error, port));
                    }
                    ipv6 => ipv6.ok(),
                };
                (Some(ipv4), ipv6)
            }
        };
        // With the port 0, the system chooses one.
        let mut redirect_text = settings.redirect_url.trim().to_owned();
        let listener = ipv4.as_ref().or(ipv6.as_ref());
        if port == 0
            && let Some(Ok(address)) = listener.map(TcpListener::local_addr)
        {
            let _ = redirect_url.set_port(Some(address.port()));
            redirect_text = redirect_url.to_string();
        }
        Ok(Self {
            ipv4,
            ipv6,
            expected: Arc::new(Expected {
                redirect_url,
                redirect_text,
                state: random(),
            }),
            verifier: Zeroizing::new(random()),
        })
    }

    /// The address for the browser.
    pub fn address(&self, settings: &OAuth2) -> Result<String, String> {
        let mut url = address(&settings.authorization_url, LOGIN_ADDRESS)?;
        let challenge = challenge(&self.verifier);
        let mut pairs = vec![
            ("response_type", "code"),
            ("client_id", settings.client_id.trim()),
            ("redirect_uri", &self.expected.redirect_text),
            ("state", &self.expected.state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        if !settings.scope.trim().is_empty() {
            pairs.push(("scope", settings.scope.trim()));
        }
        add_extra(&mut pairs, settings);
        url.query_pairs_mut().extend_pairs(pairs);
        Ok(url.into())
    }

    pub async fn wait(self) -> Result<Answer, String> {
        let code = tokio::time::timeout(LOGIN_TIMEOUT, self.code())
            .await
            .map_err(|_| "The login took longer than 5 minutes".to_owned())??;
        Ok(Answer {
            code,
            redirect_url: self.expected.redirect_text.clone(),
            verifier: self.verifier,
        })
    }

    async fn code(&self) -> Outcome {
        let mut connections = JoinSet::new();
        loop {
            let stream = tokio::select! {
                stream = accept(self.ipv4.as_ref()) => stream,
                stream = accept(self.ipv6.as_ref()) => stream,
                Some(answered) = connections.join_next() => match answered {
                    Ok(Some(outcome)) => return outcome,
                    _ => continue,
                },
            };
            if connections.len() < MAX_CONNECTIONS {
                let expected = Arc::clone(&self.expected);
                connections.spawn(async move {
                    let answering = answer(stream, &expected);
                    tokio::time::timeout(CONNECTION_TIMEOUT, answering)
                        .await
                        .ok()?
                });
            }
        }
    }
}

fn explain(error: &io::Error, port: u16) -> String {
    if error.kind() == ErrorKind::AddrInUse {
        return format!(
            "The port {port} of the redirect address is in use. Close the program that uses it, \
             or choose another port"
        );
    }
    format!("askpad cannot listen on the port {port} of the redirect address: {error}")
}

/// 244 random bits, in characters that need no encoding.
fn random() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub(super) fn challenge(verifier: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn accept(listener: Option<&TcpListener>) -> TcpStream {
    let Some(listener) = listener else {
        return pending().await;
    };
    loop {
        match listener.accept().await {
            Ok((stream, _)) => return stream,
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// Answers one call. `None` if it does not belong to the login, which then goes on.
async fn answer(mut stream: TcpStream, expected: &Expected) -> Option<Outcome> {
    let target = read_target(&mut stream).await?;
    let (status, text, outcome) = match target.as_deref() {
        Some(target) => check(target, expected),
        None => ("405 Method Not Allowed", "Not available", None),
    };
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>askpad</title>\
         <body style=\"font-family: sans-serif; margin: 4em; text-align: center\"><p>{text}</p>"
    );
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    // The login worked even if the browser does not wait for the page.
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
    outcome
}

/// The address in the first line of a GET request. `None` inside for other methods.
async fn read_target(stream: &mut TcpStream) -> Option<Option<Zeroizing<String>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    let mut chunk = Zeroizing::new([0; 4096]);
    while !bytes.windows(4).any(|end| end == b"\r\n\r\n") {
        let count = stream.read(chunk.as_mut_slice()).await.ok()?;
        if count == 0 || bytes.len() > MAX_REQUEST_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let end = bytes.iter().position(|byte| *byte == b'\r')?;
    let mut words = str::from_utf8(&bytes[..end]).ok()?.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    Some((method == "GET").then(|| Zeroizing::new(target.to_owned())))
}

fn check(target: &str, expected: &Expected) -> (&'static str, &'static str, Option<Outcome>) {
    let not_found = ("404 Not Found", "Not found", None);
    let Ok(url) = expected.redirect_url.join(target) else {
        return not_found;
    };
    if url.path() != expected.redirect_url.path() {
        return not_found;
    }
    let value = |name: &str| {
        let mut pairs = url.query_pairs();
        let value = pairs.find(|(key, _)| key == name);
        value.map_or(Cow::Borrowed(""), |(_, value)| value)
    };
    if value("state") != expected.state {
        let text = "This is not the login that askpad waits for.";
        return ("400 Bad Request", text, None);
    }
    let error = value("error");
    if !error.is_empty() {
        let mut message = format!("The login did not work: {}", readable(&error, &[]));
        let description = readable(&value("error_description"), &[]);
        if !description.is_empty() {
            message = format!("{message}: {description}");
        }
        return ("200 OK", REFUSED, Some(Err(message)));
    }
    let code = value("code");
    if code.is_empty() {
        let message = "The login did not work: the server sent no code".to_owned();
        return ("200 OK", REFUSED, Some(Err(message)));
    }
    let code = Zeroizing::new(code.into_owned());
    ("200 OK", DONE, Some(Ok(code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_the_one_of_the_standard() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(challenge(verifier), expected);
    }
}
