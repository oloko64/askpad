//! Asks GitHub for the newest release, only when the user wants to know.

use std::{fmt, time::Duration};

use reqwest::{
    Client, StatusCode,
    header::{ACCEPT, USER_AGENT},
    redirect::{Attempt, Policy},
};
use serde::Deserialize;
use url::Url;

use crate::{VERSION, http::cause, proxy::Proxy};

const HOST: &str = "api.github.com";
pub const LATEST_RELEASE: &str = "https://api.github.com/repos/oloko64/askpad/releases/latest";
const RELEASE_PAGES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/tag/");
pub(crate) const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BYTES: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 3;
const NOT_UNDERSTOOD: &str = "GitHub sent an answer that askpad does not understand";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| {
            let is_number = part.bytes().all(|byte| byte.is_ascii_digit());
            part.parse().ok().filter(|_| is_number)
        });
        let version = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self(version))
    }

    /// Where the release can be downloaded.
    pub fn page(self) -> String {
        format!("{RELEASE_PAGES}v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(formatter, "{major}.{minor}.{patch}")
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

/// The newest release, if it is newer than this app.
pub(crate) async fn check(
    address: &str,
    timeout: Duration,
    proxy: &Proxy,
) -> Result<Option<Version>, String> {
    let body = tokio::time::timeout(timeout, fetch(address, proxy))
        .await
        .unwrap_or_else(|_| Err("GitHub did not answer in time".into()))?;
    let release: Release = serde_json::from_slice(&body).map_err(|_| NOT_UNDERSTOOD)?;
    newer(&release.tag_name, VERSION)
}

fn newer(tag: &str, installed: &str) -> Result<Option<Version>, String> {
    let latest = tag.strip_prefix('v').and_then(Version::parse);
    let latest = latest.ok_or(NOT_UNDERSTOOD)?;
    let installed = Version::parse(installed)
        .ok_or_else(|| format!("askpad does not know its own version: {installed}"))?;
    Ok((latest > installed).then_some(latest))
}

/// Uses a client of its own, so that nothing of a collection gets into the request.
async fn fetch(address: &str, proxy: &Proxy) -> Result<Vec<u8>, String> {
    let unreachable = |error: reqwest::Error| {
        let reason = proxy.explain(&error).unwrap_or_else(|| cause(&error));
        format!("Could not reach GitHub: {reason}")
    };
    let url = Url::parse(address).map_err(|error| error.to_string())?;
    proxy.check(&url)?;
    let builder = Client::builder()
        .redirect(Policy::custom(follow))
        .referer(false);
    let client = proxy.apply(builder)?.build().map_err(unreachable)?;
    let mut answer = client
        .get(url)
        // GitHub needs a name, but the version is nobody's business.
        .header(USER_AGENT, "askpad")
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(unreachable)?;
    match answer.status() {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            return Err("GitHub does not answer more checks right now. Try again later.".into());
        }
        StatusCode::NOT_FOUND => return Err("GitHub has no release of askpad".into()),
        status => return Err(format!("GitHub answered with status {}", status.as_u16())),
    }
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.map_err(unreachable)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BYTES {
            return Err("The answer of GitHub is too long".into());
        }
    }
    Ok(body)
}

/// GitHub redirects within its API after a repository was renamed.
fn follow(attempt: Attempt<'_>) -> reqwest::redirect::Action {
    let url = attempt.url();
    let is_github = url.scheme() == "https" && url.host_str() == Some(HOST);
    if is_github && attempt.previous().len() <= MAX_REDIRECTS {
        attempt.follow()
    } else {
        attempt.stop()
    }
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::any};

    use super::*;

    fn check_with(
        response: ResponseTemplate,
        timeout: Duration,
    ) -> (Result<Option<Version>, String>, Vec<Request>) {
        Runtime::new().unwrap().block_on(async {
            let server = MockServer::start().await;
            let mock = Mock::given(any()).respond_with(response);
            mock.mount(&server).await;
            let result = check(&server.uri(), timeout, &Proxy::default()).await;
            (result, server.received_requests().await.unwrap())
        })
    }

    fn error_for(response: ResponseTemplate) -> String {
        check_with(response, TIMEOUT).0.unwrap_err()
    }

    fn release(tag: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "tag_name": tag }))
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        let newer = |tag, installed| newer(tag, installed).unwrap();
        assert_eq!(newer("v0.10.0", "0.9.9"), Some(Version([0, 10, 0])));
        assert_eq!(newer("v1.0.0", "0.99.99"), Some(Version([1, 0, 0])));
        assert_eq!(newer("v0.6.3", "0.6.3"), None);
        assert_eq!(newer("v0.6.3", "0.7.0"), None);
    }

    #[test]
    fn other_tags_are_errors() {
        for tag in [
            "",
            "latest",
            "1.2.3",
            "v1.2",
            "v1.2.3.4",
            "v1.2.3-beta",
            "v1.+2.3",
            "v1..3",
            "v1.2.99999999999",
        ] {
            assert_eq!(newer(tag, "0.1.0").unwrap_err(), NOT_UNDERSTOOD, "{tag}");
        }
    }

    #[test]
    fn a_newer_release_is_found_without_telling_anything() {
        let (result, requests) = check_with(release("v999.0.1"), TIMEOUT);
        let version = result.unwrap().unwrap();
        assert_eq!(
            version.page(),
            "https://github.com/oloko64/askpad/releases/tag/v999.0.1"
        );
        let [request] = &requests[..] else {
            panic!("{requests:?}")
        };
        assert_eq!(request.headers["user-agent"], "askpad");
        assert!(!request.headers.contains_key("cookie"));
        assert!(!format!("{request:?}").contains(VERSION));
    }

    #[test]
    fn the_installed_release_is_up_to_date() {
        let (result, _) = check_with(release(&format!("v{VERSION}")), TIMEOUT);
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn failures_are_never_up_to_date() {
        for status in [403, 429] {
            assert!(error_for(ResponseTemplate::new(status)).contains("Try again later"));
        }
        assert!(error_for(ResponseTemplate::new(404)).contains("no release"));
        assert!(error_for(ResponseTemplate::new(500)).contains("500"));
        for body in ["<html>Log in to the Wi-Fi</html>", "{}", ""] {
            let response = ResponseTemplate::new(200).set_body_string(body);
            assert_eq!(error_for(response), NOT_UNDERSTOOD, "{body}");
        }
        let long = ResponseTemplate::new(200).set_body_string("a".repeat(MAX_BYTES + 1));
        assert!(error_for(long).contains("too long"));
    }

    #[test]
    fn a_silent_server_is_given_up() {
        let slow = release("v999.0.0").set_delay(Duration::from_secs(60));
        let (result, _) = check_with(slow, Duration::from_millis(200));
        assert!(result.unwrap_err().contains("in time"));
    }

    #[test]
    fn a_missing_server_is_an_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let result = Runtime::new()
            .unwrap()
            .block_on(check(&address, TIMEOUT, &Proxy::default()));
        assert!(result.unwrap_err().contains("Could not reach GitHub"));
    }

    #[test]
    fn a_redirect_to_another_host_is_not_followed() {
        Runtime::new().unwrap().block_on(async {
            let other = MockServer::start().await;
            let mock = Mock::given(any()).respond_with(release("v999.0.0"));
            mock.mount(&other).await;
            let server = MockServer::start().await;
            let redirect = ResponseTemplate::new(301).insert_header("location", other.uri());
            let mock = Mock::given(any()).respond_with(redirect);
            mock.mount(&server).await;
            let error = check(&server.uri(), TIMEOUT, &Proxy::default())
                .await
                .unwrap_err();
            assert!(error.contains("301"), "{error}");
            assert!(other.received_requests().await.unwrap().is_empty());
        });
    }
}
