//! Tokens of OAuth 2: where they are kept, and when a new one is needed. A token server is
//! only contacted as a part of a send, or when the user asks for a token.

mod exchange;
mod login;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::{self, Write as _},
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::{Host, Url};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    http::Connection,
    local::LocalStore,
    model::{Grant, OAuth2},
};

use exchange::{Failure, exchange};
use login::Login;

/// Stands for the token in copied code, and in a request until it is sent.
pub const PLACEHOLDER: &str = "<access token>";
/// How errors are worded that a new login can solve.
pub const NEEDS_LOGIN: &str = "Get a new token to log in";

/// A token that ends within this time is renewed, so that it is still valid on arrival.
const MARGIN_SECONDS: i64 = 30;

/// Belongs to exactly one set of filled-in settings in one environment, so that a token
/// for one server is never sent to another.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key(String);

impl Key {
    fn new(settings: &OAuth2, environment: Option<&str>) -> Self {
        let text = Zeroizing::new(serde_json::to_vec(&(settings, environment)).unwrap_or_default());
        let mut key = String::new();
        for byte in Sha256::digest(&*text) {
            let _ = write!(key, "{byte:02x}");
        }
        Self(key)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub access: Zeroizing<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh: Option<Zeroizing<String>>,
    /// Seconds since 1970. `None` if the server did not say it.
    pub expires: Option<i64>,
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

impl Token {
    pub fn is_expired(&self) -> bool {
        self.expires
            .is_some_and(|expires| expires <= now() + MARGIN_SECONDS)
    }

    pub fn can_be_renewed(&self) -> bool {
        self.refresh.is_some()
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// The only form in which tokens are written. It goes through [`LocalStore::save`], which
/// always encrypts.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    tokens: BTreeMap<Key, Token>,
    servers: BTreeSet<String>,
}

/// The tokens of a collection. Shared by all of its requests, also while they run.
#[derive(Default)]
pub struct Tokens(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    saved: Saved,
    changed: bool,
    /// Two requests at the same time must not both use a refresh token, because it often
    /// works only once.
    locks: HashMap<Key, Arc<tokio::sync::Mutex<()>>>,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Tokens(…)")
    }
}

pub(crate) fn file_name(collection: Uuid) -> String {
    format!("tokens/{collection}.json")
}

impl Tokens {
    /// None while the store is locked.
    pub fn load(local: &LocalStore, collection: Uuid) -> Self {
        Self(Mutex::new(Inner {
            saved: local.load(&file_name(collection)).unwrap_or_default(),
            ..Inner::default()
        }))
    }

    /// Writes the tokens if they changed.
    pub fn save(&self, local: &LocalStore, collection: Uuid) -> io::Result<()> {
        let mut inner = self.lock();
        if inner.changed {
            local.save(&file_name(collection), &inner.saved)?;
            inner.changed = false;
        }
        Ok(())
    }

    fn get(&self, key: &Key) -> Option<Token> {
        self.lock().saved.tokens.get(key).cloned()
    }

    fn insert(&self, key: Key, token: Token) {
        let mut inner = self.lock();
        let tokens = &mut inner.saved.tokens;
        tokens.retain(|_, token| !token.is_expired() || token.can_be_renewed());
        tokens.insert(key, token);
        inner.changed = true;
    }

    fn remove(&self, key: &Key) {
        let mut inner = self.lock();
        inner.saved.tokens.remove(key);
        inner.changed = true;
    }

    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.saved.tokens.clear();
        inner.changed = true;
    }

    pub fn count(&self) -> usize {
        self.lock().saved.tokens.len()
    }

    /// Whether the user has confirmed a server before.
    pub fn knows_servers(&self) -> bool {
        !self.lock().saved.servers.is_empty()
    }

    /// Remembers that logins may be sent to these servers.
    pub fn allow(&self, servers: &[Server]) {
        let mut inner = self.lock();
        let origins = servers.iter().map(|server| server.origin.clone());
        inner.saved.servers.extend(origins);
        inner.changed = true;
    }

    fn lock_for(&self, key: &Key) -> Arc<tokio::sync::Mutex<()>> {
        let mut inner = self.lock();
        Arc::clone(inner.locks.entry(key.clone()).or_default())
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A server that the user has to confirm before it gets a login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Such as `https://login.example.com`.
    pub origin: String,
    pub is_encrypted: bool,
}

/// What a request needs to get its token.
#[derive(Debug, Clone)]
pub struct TokenSource {
    /// With the values of their variables.
    settings: Box<OAuth2>,
    key: Key,
    tokens: Arc<Tokens>,
}

impl PartialEq for TokenSource {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && Arc::ptr_eq(&self.tokens, &other.tokens)
    }
}

impl Eq for TokenSource {}

impl TokenSource {
    pub fn new(settings: OAuth2, environment: Option<&str>, tokens: Arc<Tokens>) -> Self {
        Self {
            key: Key::new(&settings, environment),
            settings: Box::new(settings),
            tokens,
        }
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    pub fn grant(&self) -> Grant {
        self.settings.grant
    }

    pub fn token(&self) -> Option<Token> {
        self.tokens.get(&self.key)
    }

    pub fn forget(&self) {
        self.tokens.remove(&self.key);
    }

    /// The servers of these settings that the user has not confirmed yet. A pull can change
    /// the addresses, and the login would then go to somebody else.
    pub fn unconfirmed(&self) -> Vec<Server> {
        let mut servers: Vec<Server> = Vec::new();
        for url in self.addresses().into_iter().flatten() {
            let server = Server {
                origin: url.origin().ascii_serialization(),
                is_encrypted: url.scheme() == "https",
            };
            let is_known =
                is_loopback(&url) || self.tokens.lock().saved.servers.contains(&server.origin);
            if !is_known && !servers.contains(&server) {
                servers.push(server);
            }
        }
        servers
    }

    fn addresses(&self) -> [Option<Url>; 2] {
        let token = address(&self.settings.token_url, TOKEN_ADDRESS);
        let login = match self.settings.grant {
            Grant::ClientCredentials => None,
            Grant::AuthorizationCode => {
                address(&self.settings.authorization_url, LOGIN_ADDRESS).ok()
            }
        };
        [token.ok(), login]
    }

    fn check_servers(&self) -> Result<(), String> {
        match self.unconfirmed().first() {
            Some(server) => Err(format!(
                "You have not allowed askpad to send your login to {}",
                server.origin
            )),
            None => Ok(()),
        }
    }

    fn usable(&self) -> Option<Zeroizing<String>> {
        let token = self.token().filter(|token| !token.is_expired())?;
        Some(token.access)
    }

    /// The token for a request. Gets a new one if there is none that can be used. `changed`
    /// is called when the tokens must be saved.
    pub(crate) async fn access(
        self,
        connection: Connection,
        changed: impl Fn() + Send + 'static,
    ) -> Result<Zeroizing<String>, String> {
        if let Some(token) = self.usable() {
            return Ok(token);
        }
        self.check_servers()?;
        // Goes on if the request is canceled, because the server may have replaced the
        // refresh token already.
        let task = tokio::spawn(async move {
            let lock = self.tokens.lock_for(&self.key);
            let _guard = lock.lock().await;
            if let Some(token) = self.usable() {
                return Ok(token);
            }
            let result = match self.settings.grant {
                Grant::ClientCredentials => {
                    let grant = [("grant_type", "client_credentials")];
                    exchange(&self.settings, &connection, &grant).await
                }
                Grant::AuthorizationCode => self.renew(&connection).await,
            };
            let result = result.map(|token| {
                let access = token.access.clone();
                self.tokens.insert(self.key.clone(), token);
                access
            });
            changed();
            result.map_err(|failure| failure.message)
        });
        task.await
            .map_err(|_| "askpad could not get a token".to_owned())?
    }

    async fn renew(&self, connection: &Connection) -> Result<Token, Failure> {
        let Some(old) = self.token() else {
            return Err(format!("This request needs a login. {NEEDS_LOGIN}").into());
        };
        let Some(refresh) = old.refresh.clone() else {
            return Err(format!("The login has expired. {NEEDS_LOGIN}").into());
        };
        let grant = [("grant_type", "refresh_token"), ("refresh_token", &refresh)];
        match exchange(&self.settings, connection, &grant).await {
            Ok(token) => Ok(Token {
                refresh: token.refresh.or(Some(refresh)),
                ..token
            }),
            Err(failure) if failure.is_refused => {
                // The user may have logged in again in the meantime.
                if self.token() == Some(old) {
                    self.forget();
                }
                let message = format!("{}\n\nThe login has ended. {NEEDS_LOGIN}", failure.message);
                Err(message.into())
            }
            Err(failure) => Err(failure),
        }
    }

    /// Gets a new token because the user asked for it. `open` gets the address that must be
    /// opened in the browser, if the user has to log in.
    pub(crate) async fn obtain(
        self,
        connection: Connection,
        open: impl Fn(String),
    ) -> Result<(), String> {
        self.check_servers()?;
        let token = match self.settings.grant {
            Grant::ClientCredentials => {
                let grant = [("grant_type", "client_credentials")];
                exchange(&self.settings, &connection, &grant).await
            }
            Grant::AuthorizationCode => {
                // Before the login, which would be for nothing with a wrong address.
                address(&self.settings.token_url, TOKEN_ADDRESS)?;
                let login = Login::start(&self.settings).await?;
                open(login.address(&self.settings)?);
                let answer = login.wait().await?;
                let grant = [
                    ("grant_type", "authorization_code"),
                    ("code", &answer.code),
                    ("redirect_uri", &answer.redirect_url),
                    ("code_verifier", &answer.verifier),
                ];
                exchange(&self.settings, &connection, &grant).await
            }
        };
        self.tokens
            .insert(self.key.clone(), token.map_err(|failure| failure.message)?);
        Ok(())
    }
}

const TOKEN_ADDRESS: &str = "token address";
const LOGIN_ADDRESS: &str = "login address";

/// Other schemes than these could start a program when the address is opened.
fn address(text: &str, name: &str) -> Result<Url, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("The {name} is missing"));
    }
    let mut url = Url::parse(text).map_err(|error| format!("The {name} is not valid: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("The {name} must start with https://"));
    }
    url.set_fragment(None);
    Ok(url)
}

/// Whether an address is on this computer.
pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        None => false,
    }
}
