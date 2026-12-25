//! The way to a server: the proxy of the system, none, or an own one.

use std::{error::Error as _, fmt, io};

use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use reqwest::{ClientBuilder, NoProxy};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::local::LocalStore;

/// Suggested for a new proxy, because these addresses mean this computer.
pub const DIRECT_HOSTS: &str = "localhost, 127.0.0.1, ::1";
const LOGIN_FILE: &str = "proxy.json";
const LOCKED: &str = "Unlock your secrets first";
const SOCKS_PORT: u16 = 1080;
/// SOCKS writes the length into one byte.
const MAX_SOCKS_LOGIN: usize = 255;
/// The library ignores a proxy whose address, with the login in it, is longer than 64 KB.
const MAX_LOGIN: usize = 4096;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    System,
    Off,
    Own,
}

/// This is saved in a readable file, so it only says whether there is a login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setting {
    pub mode: Mode,
    pub address: String,
    /// Hosts that are reached without the proxy, in the format of `NO_PROXY`.
    pub direct: String,
    pub has_login: bool,
}

impl Default for Setting {
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            address: String::new(),
            direct: DIRECT_HOSTS.into(),
            has_login: false,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub user: String,
    pub password: String,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login").finish_non_exhaustive()
    }
}

impl Login {
    pub fn is_empty(&self) -> bool {
        self.user.is_empty() && self.password.is_empty()
    }

    pub fn load(local: &LocalStore) -> Option<Self> {
        local.load(LOGIN_FILE)
    }

    pub fn save(&self, local: &LocalStore) -> io::Result<()> {
        local.save(LOGIN_FILE, self)
    }

    pub fn remove(local: &LocalStore) {
        local.remove(LOGIN_FILE);
    }

    /// Why the proxy could not understand this login.
    pub fn problem(&self, address: &Address) -> Option<&'static str> {
        let limit = if address.is_socks() {
            MAX_SOCKS_LOGIN
        } else {
            MAX_LOGIN
        };
        if self.user.len().max(self.password.len()) > limit {
            Some("The user name or the password is too long for this proxy")
        } else if self.user.contains(':') && !address.is_socks() {
            Some("The user name must not contain a colon")
        } else {
            None
        }
    }
}

/// The address of a proxy, without a login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address(Url);

impl Address {
    /// Also returns the login, if the text has one.
    pub fn parse(text: &str) -> Result<(Self, Login), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Enter the address of the proxy".into());
        }
        let text = if text.contains("://") {
            text.to_owned()
        } else {
            format!("http://{text}")
        };
        let mut url = Url::parse(&text).map_err(|_| "This is not a valid address".to_owned())?;
        if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h") {
            return Err("The address must start with http, https, socks5 or socks5h".into());
        }
        let has_more = !matches!(url.path(), "" | "/")
            || url.query().is_some()
            || url.fragment().is_some()
            || url.port() == Some(0);
        if url.host_str().is_none_or(str::is_empty) || has_more {
            return Err("The address must only have a host and a port".into());
        }
        let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
        let login = Login {
            user: decode(url.username()),
            password: decode(url.password().unwrap_or_default()),
        };
        let is_socks = url.scheme().starts_with("socks");
        let has_no_port = url.port().is_none();
        let cleaned = url
            .set_username("")
            .and_then(|()| url.set_password(None))
            // The HTTP library would take 80.
            .and_then(|()| {
                let port = (is_socks && has_no_port).then_some(SOCKS_PORT);
                port.map_or(Ok(()), |port| url.set_port(Some(port)))
            });
        // The library ignores an address that it does not understand, and sends directly.
        let is_understood = Matcher::builder()
            .all(url.as_str())
            .build()
            .intercept(&"http://example.com".parse().expect("a valid address"))
            .is_some();
        if cleaned.is_err() || !is_understood {
            return Err("This is not a valid address".into());
        }
        Ok((Self(url), login))
    }

    pub fn is_socks(&self) -> bool {
        self.0.scheme().starts_with("socks")
    }

    /// Whether others in the network can read a login on its way to the proxy.
    pub fn is_readable(&self) -> bool {
        self.0.scheme() != "https"
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str().trim_end_matches('/'))
    }
}

#[derive(Debug, Clone)]
enum Way {
    System,
    Off,
    Own {
        address: Address,
        direct: String,
        /// An error says why nothing can be sent through the proxy.
        login: Result<Login, String>,
    },
    /// Nothing is sent, because the proxy could be there for a reason.
    Unknown(String),
}

/// The setting together with the login.
#[derive(Debug, Clone)]
pub struct Proxy(Way);

impl Default for Proxy {
    fn default() -> Self {
        Self(Way::System)
    }
}

/// A proxy that is used for a certain address.
struct Used {
    name: String,
    is_socks: bool,
    has_login: bool,
}

impl Proxy {
    pub fn new(setting: &Setting, local: &LocalStore) -> Self {
        Self(match setting.mode {
            Mode::System => Way::System,
            Mode::Off => Way::Off,
            Mode::Own => match Address::parse(&setting.address) {
                Ok((address, login)) if login.is_empty() => Way::Own {
                    address,
                    direct: setting.direct.clone(),
                    login: Self::login(setting, local),
                },
                Ok(_) => Way::Unknown("The address of the proxy must not have a login".into()),
                Err(error) => Way::Unknown(format!("The proxy cannot be used. {error}")),
            },
        })
    }

    fn login(setting: &Setting, local: &LocalStore) -> Result<Login, String> {
        if !setting.has_login {
            return Ok(Login::default());
        }
        if local.is_locked() {
            return Err(LOCKED.into());
        }
        Login::load(local).ok_or_else(|| "Enter it again under \"⚙\", \"Proxy…\"".into())
    }

    pub(crate) fn apply(&self, builder: ClientBuilder) -> Result<ClientBuilder, String> {
        let (address, direct, login) = match &self.0 {
            Way::System => return Ok(builder),
            Way::Off => return Ok(builder.no_proxy()),
            Way::Unknown(error) => return Err(error.clone()),
            Way::Own {
                address,
                direct,
                login,
            } => (address, direct, login),
        };
        let proxy = reqwest::Proxy::all(address.0.clone());
        let mut proxy = proxy.map_err(|_| "The address of the proxy is not valid".to_owned())?;
        // Without the login, `check` lets only direct hosts through.
        if let Ok(login) = login
            && !login.is_empty()
        {
            // The library puts both into an address, but does not encode "%".
            let encode = |text| utf8_percent_encode(text, NON_ALPHANUMERIC).to_string();
            proxy = proxy.basic_auth(&encode(&login.user), &encode(&login.password));
        }
        Ok(builder.proxy(proxy.no_proxy(NoProxy::from_string(direct))))
    }

    /// Fails if the address needs something that is not known. Must be called before
    /// anything is sent.
    pub(crate) fn check(&self, url: &Url) -> Result<(), String> {
        match &self.0 {
            Way::Unknown(error) => Err(error.clone()),
            Way::Own {
                address,
                login: Err(problem),
                ..
            } if self.intercept(url).is_some() => {
                let is_locked = problem == LOCKED;
                Err(if is_locked {
                    format!("{LOCKED}. The proxy {address} needs a login")
                } else {
                    format!("The login of the proxy {address} is missing. {problem}")
                })
            }
            _ => Ok(()),
        }
    }

    /// Decides like the HTTP library, which uses the same type but does not tell.
    fn intercept(&self, url: &Url) -> Option<Intercept> {
        let matcher = match &self.0 {
            Way::System => Matcher::from_system(),
            Way::Own {
                address, direct, ..
            } => Matcher::builder()
                .all(address.0.as_str())
                .no(direct.as_str())
                .build(),
            Way::Off | Way::Unknown(_) => return None,
        };
        let mut url = url.clone();
        url.set_fragment(None);
        // A WebSocket starts as a normal request.
        let text = match url.as_str().strip_prefix("ws") {
            Some(rest) => format!("http{rest}"),
            None => url.into(),
        };
        matcher.intercept(&text.parse().ok()?)
    }

    fn used_for(&self, url: &Url) -> Option<Used> {
        let intercept = self.intercept(url)?;
        let uri = intercept.uri();
        let scheme = uri.scheme_str()?;
        let has_own_login =
            matches!(&self.0, Way::Own { login: Ok(login), .. } if !login.is_empty());
        // Without the login, which can be in a variable of the system.
        let name = if let Way::Own { address, .. } = &self.0 {
            address.to_string()
        } else {
            let port = uri.port().map_or(String::new(), |port| format!(":{port}"));
            format!("{scheme}://{}{port}", uri.host()?)
        };
        Some(Used {
            name,
            is_socks: scheme.starts_with("socks"),
            has_login: has_own_login
                || intercept.basic_auth().is_some()
                || intercept.raw_auth().is_some(),
        })
    }

    /// The proxy for an address, for an error that cannot say who is the problem.
    pub(crate) fn name_for(&self, url: &Url) -> Option<String> {
        self.used_for(url).map(|used| used.name)
    }

    /// The proxy answers requests without encryption itself, so its refusal looks like an
    /// answer of the server.
    pub(crate) fn refusal(&self, url: &Url, status: u16) -> Option<String> {
        if status != 407 || !matches!(url.scheme(), "http" | "ws") {
            return None;
        }
        self.used_for(url)
            .filter(|used| !used.is_socks)
            .map(|used| used.refuses())
    }

    /// `None` if the proxy is not the problem, or not known to be.
    pub(crate) fn explain(&self, error: &reqwest::Error) -> Option<String> {
        if !error.is_connect() {
            return None;
        }
        let url = error.url()?;
        let used = self.used_for(url)?;
        let host = url.host_str().unwrap_or("the server");
        let name = &used.name;
        let is_encrypted = url.scheme() == "https";
        // The types of the library are private, so only the texts tell what happened.
        // `tests/proxy.rs` notices when they change.
        let mut causes = Vec::new();
        let mut source = error.source();
        while let Some(error) = source {
            causes.push(error.to_string());
            source = error.source();
        }
        let has = |text: &str| causes.iter().any(|cause| cause.contains(text));
        let last = causes.last().map_or("", String::as_str);
        let unreachable = || format!("Could not connect to the proxy {name}: {last}");

        if error.is_timeout() {
            return Some(if is_encrypted || used.is_socks {
                format!("No connection to {host} through the proxy {name} in time")
            } else {
                format!("The proxy {name} did not answer in time")
            });
        }
        if used.is_socks {
            let reason = causes
                .iter()
                .find_map(|cause| cause.strip_prefix("SOCKS error: "))?;
            return Some(match reason {
                "failed to create underlying connection" => {
                    format!("Could not connect to the proxy {name}")
                }
                "server does not support user/pass authentication" if used.has_login => {
                    format!("The proxy {name} does not take a user name and a password")
                }
                // The library says the first one also if there was no login.
                "server does not support user/pass authentication" | "credentials not accepted" => {
                    used.refuses()
                }
                reason => format!("The proxy {name} did not connect to {host}: {reason}"),
            });
        }
        if !is_encrypted {
            return Some(unreachable());
        }
        if has("proxy authorization required") {
            Some(used.refuses())
        } else if has("tunnel error: failed to create underlying connection") {
            Some(unreachable())
        } else if has("tunnel error: unsuccessful") {
            Some(format!("The proxy {name} did not connect to {host}"))
        } else if has("tunnel error: ") {
            Some(format!("The proxy {name} broke the connection: {last}"))
        } else {
            None
        }
    }
}

impl Used {
    fn refuses(&self) -> String {
        let name = &self.name;
        if self.has_login {
            format!("The proxy {name} does not accept the user name and the password")
        } else {
            format!("The proxy {name} needs a user name and a password")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::key_store::MemoryKeyStore;

    const PASSWORD: &str = "hush:%41 /@";

    fn own(address: &str, has_login: bool) -> Setting {
        Setting {
            mode: Mode::Own,
            address: address.into(),
            has_login,
            ..Setting::default()
        }
    }

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn addresses_are_completed_and_checked() {
        for (text, expected) in [
            ("proxy.example.com:8080", "http://proxy.example.com:8080"),
            (" https://proxy.example.com/ ", "https://proxy.example.com"),
            ("socks5h://127.0.0.1", "socks5h://127.0.0.1:1080"),
            ("socks5://[::1]:9050", "socks5://[::1]:9050"),
        ] {
            let (address, login) = Address::parse(text).unwrap();
            assert_eq!(address.to_string(), expected);
            assert!(login.is_empty());
        }
        for text in [
            "",
            "ftp://proxy",
            "socks4://proxy",
            "http://",
            "socks5://",
            "http://proxy/path",
            "http://proxy?query",
            "http://proxy:0",
            "http://proxy:99999",
            "two words",
            "socks5://bücher.example",
        ] {
            assert!(Address::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_login_is_taken_out_of_the_address() {
        for scheme in ["", "http://", "socks5://"] {
            let text = format!("{scheme}me%40work:hush%3A%2541@proxy:8080");
            let (address, login) = Address::parse(&text).unwrap();
            assert_eq!(login.user, "me@work");
            assert_eq!(login.password, "hush:%41");
            assert!(!address.to_string().contains("hush"));
            assert!(!format!("{login:?}").contains("hush"));
        }
    }

    #[test]
    fn a_login_that_the_proxy_would_misread_is_refused() {
        let login = Login {
            user: "a:b".into(),
            password: "c".repeat(256),
        };
        let problem = |text| login.problem(&Address::parse(text).unwrap().0).unwrap();
        assert!(problem("http://proxy").contains("colon"));
        assert!(problem("socks5://proxy").contains("too long"));
        let login = Login {
            password: "%".repeat(MAX_LOGIN + 1),
            ..Login::default()
        };
        let address = Address::parse("http://proxy").unwrap().0;
        assert!(login.problem(&address).unwrap().contains("too long"));
    }

    #[test]
    fn listed_hosts_are_direct() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::new(dir.path(), Arc::<MemoryKeyStore>::default()).unwrap();
        let mut setting = own("proxy:8080", false);
        setting.direct.push_str(", example.com, 10.0.0.0/8");
        let proxy = Proxy::new(&setting, &local);
        let name = |text| proxy.name_for(&url(text));
        for text in [
            "http://localhost:3000",
            "https://127.0.0.1",
            "ws://[::1]:80/live",
            "https://example.com",
            "wss://api.example.com",
            "http://10.1.2.3/a",
        ] {
            assert_eq!(name(text), None, "{text}");
        }
        for text in [
            "http://notexample.com",
            "https://11.1.2.3",
            "ws://other.org",
            "wss://other.org/#x",
        ] {
            assert_eq!(name(text).as_deref(), Some("http://proxy:8080"), "{text}");
        }
        setting.mode = Mode::Off;
        assert_eq!(
            Proxy::new(&setting, &local).name_for(&url("http://a.b")),
            None
        );
    }

    #[test]
    fn nothing_is_sent_without_what_the_proxy_needs() {
        let dir = tempfile::tempdir().unwrap();
        let locked = LocalStore::new(dir.path(), Arc::<MemoryKeyStore>::default()).unwrap();
        let open = locked.open().unwrap().store;
        let setting = own("proxy:8080", true);
        let check = |setting: &Setting, local, text| Proxy::new(setting, local).check(&url(text));

        let error = check(&setting, &locked, "https://a.b").unwrap_err();
        assert_eq!(
            error,
            "Unlock your secrets first. The proxy http://proxy:8080 needs a login"
        );
        assert_eq!(check(&setting, &locked, "http://localhost"), Ok(()));
        let error = check(&setting, &open, "https://a.b").unwrap_err();
        assert!(error.contains("is missing"), "{error}");

        let login = Login {
            user: "me".into(),
            password: PASSWORD.into(),
        };
        login.save(&open).unwrap();
        assert_eq!(check(&setting, &open, "https://a.b"), Ok(()));
        assert!(check(&setting, &locked, "https://a.b").is_err());

        for address in ["", "ftp://proxy", "http://me:hush@proxy"] {
            let error = check(&own(address, false), &open, "http://localhost").unwrap_err();
            assert!(!error.contains("hush"));
        }
    }
}
