//! Client certificates of a collection, and which one an address gets.

mod read;

use std::{fmt, io, sync::Arc};

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    local::LocalStore,
    variables::{Resolver, Scopes},
};

pub use read::{Files, read};

/// A certificate with its private key. It has no way to show the key.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    /// Changes with the content, so a connection is never used with an old one.
    id: Uuid,
    /// The name on the certificate.
    pub name: String,
    /// Seconds since 1970.
    pub expires: i64,
    /// The certificate, those that it depends on, and the key.
    pem: Arc<Zeroizing<String>>,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Identity {
    pub(crate) fn id(&self) -> Uuid {
        self.id
    }

    pub(crate) fn tls(&self) -> reqwest::Result<reqwest::Identity> {
        reqwest::Identity::from_pem(self.pem.as_bytes())
    }

    pub fn is_expired(&self) -> bool {
        self.expires < jiff::Timestamp::now().as_second()
    }
}

/// A row in the list of a collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    /// Can have variables.
    pub host: String,
    /// File name of the environment it is limited to.
    pub environment: Option<String>,
    pub enabled: bool,
    pub identity: Identity,
}

/// The only form in which a key is written. It goes through [`LocalStore::save`],
/// which always encrypts.
#[derive(Serialize, Deserialize)]
struct Saved {
    id: Uuid,
    host: String,
    environment: Option<String>,
    enabled: bool,
    name: String,
    expires: i64,
    pem: Zeroizing<String>,
}

fn file_name(collection: Uuid) -> String {
    format!("certificates/{collection}.json")
}

/// The certificates of a collection. None while the store is locked.
pub fn load(local: &LocalStore, collection: Uuid) -> Vec<Certificate> {
    let saved: Vec<Saved> = local.load(&file_name(collection)).unwrap_or_default();
    let certificates = saved.into_iter().map(|saved| Certificate {
        host: saved.host,
        environment: saved.environment,
        enabled: saved.enabled,
        identity: Identity {
            id: saved.id,
            name: saved.name,
            expires: saved.expires,
            pem: Arc::new(saved.pem),
        },
    });
    certificates.collect()
}

pub fn save(local: &LocalStore, collection: Uuid, certificates: &[Certificate]) -> io::Result<()> {
    let saved = certificates.iter().map(|certificate| Saved {
        id: certificate.identity.id,
        host: certificate.host.clone(),
        environment: certificate.environment.clone(),
        enabled: certificate.enabled,
        name: certificate.identity.name.clone(),
        expires: certificate.identity.expires,
        pem: Zeroizing::clone(&certificate.identity.pem),
    });
    local.save(&file_name(collection), &saved.collect::<Vec<_>>())
}

/// The addresses that get a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// Without `*.` at the start.
    name: String,
    with_subdomains: bool,
    port: Option<u16>,
}

impl Host {
    /// Reads `api.example.com`, `api.example.com:8443`, `*.example.com` or an address.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let authority = text.split_once("://").map_or(text, |(_, rest)| rest);
        let authority = authority.split(['/', '?', '#', '\\']).next()?;
        let url = Url::parse(&format!("https://{authority}")).ok()?;
        let host = url.host_str()?.trim_end_matches('.');
        let (name, with_subdomains) = match host.strip_prefix("*.") {
            Some(name) => (name, true),
            None => (host, false),
        };
        if name.is_empty() || name.contains(['*', '{', '}']) {
            return None;
        }
        // The usual port is left out by the parser.
        let port = url.port().or(authority.ends_with(":443").then_some(443));
        Some(Self {
            name: name.to_owned(),
            with_subdomains,
            port,
        })
    }

    fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let host = host.trim_end_matches('.');
        let is_host = if self.with_subdomains {
            host.strip_suffix(&*self.name)
                .is_some_and(|start| start.len() > 1 && start.ends_with('.'))
        } else {
            host == self.name
        };
        is_host && (self.port.is_none() || self.port == url.port_or_known_default())
    }
}

/// The certificates that a request can use, with the best match first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates(Vec<(Host, Identity)>);

impl Candidates {
    /// `scopes` fills in the variables of the hosts. A host without a value matches nothing.
    pub fn new(certificates: &[Certificate], environment: Option<&str>, scopes: &Scopes) -> Self {
        let mut found: Vec<_> = certificates
            .iter()
            .filter(|row| row.enabled)
            .filter(|row| row.environment.is_none() || row.environment.as_deref() == environment)
            .filter_map(|row| {
                let mut resolver = Resolver::new(scopes);
                let host = resolver.resolve(&row.host);
                let host = Host::parse(&host).filter(|_| resolver.problems.is_empty())?;
                let rank = (
                    row.environment.is_none(),
                    host.with_subdomains,
                    host.port.is_none(),
                );
                Some((rank, (host, row.identity.clone())))
            })
            .collect();
        // Rows with the same rank keep their order.
        found.sort_by_key(|(rank, _)| *rank);
        Self(found.into_iter().map(|(_, candidate)| candidate).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The certificate for an address. Connections without encryption have none.
    pub fn choose(&self, url: &Url) -> Option<&Identity> {
        if !matches!(url.scheme(), "https" | "wss") {
            return None;
        }
        let found = self.0.iter().find(|(host, _)| host.matches(url));
        found.map(|(_, identity)| identity)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{model::Variable, variables::Source};

    /// Not a real key, for tests that never connect.
    pub fn fake(name: &str) -> Identity {
        Identity {
            id: Uuid::new_v4(),
            name: name.into(),
            expires: 0,
            pem: Arc::new(Zeroizing::new("hush-key".into())),
        }
    }

    fn row(host: &str, environment: Option<&str>) -> Certificate {
        Certificate {
            host: host.into(),
            environment: environment.map(str::to_owned),
            enabled: true,
            identity: fake(&format!("{host} {}", environment.unwrap_or("all"))),
        }
    }

    fn chosen(rows: &[Certificate], environment: Option<&str>, url: &str) -> Option<String> {
        let candidates = Candidates::new(rows, environment, &Scopes::default());
        let identity = candidates.choose(&Url::parse(url).unwrap())?;
        Some(identity.name.clone())
    }

    #[test]
    fn hosts_match_whole_names_and_ports() {
        let matches = |host: &str, url: &str| {
            let host = Host::parse(host).expect(host);
            host.matches(&Url::parse(url).unwrap())
        };
        for (host, url) in [
            ("a.io", "https://a.io/x"),
            (" A.io ", "https://a.IO:8443"),
            ("a.io", "https://a.io./"),
            ("a.io:443", "https://a.io"),
            ("a.io:8443", "https://a.io:8443"),
            ("https://a.io/path?x=1", "wss://a.io"),
            ("https://a.io:8443/v1", "https://a.io:8443"),
            ("*.a.io", "https://b.a.io"),
            ("*.a.io:8443", "https://c.b.a.io:8443"),
            ("bücher.de", "https://xn--bcher-kva.de"),
            ("127.0.0.1:1", "https://127.0.0.1:1"),
            ("[::1]:8443", "https://[::1]:8443"),
        ] {
            assert!(matches(host, url), "{host} {url}");
        }
        for (host, url) in [
            ("a.io", "https://b.a.io"),
            ("a.io", "https://a.io.evil.com"),
            ("a.io", "https://a.io@evil.com"),
            ("a.io:443", "https://a.io:8443"),
            ("a.io:8443", "https://a.io"),
            ("*.a.io", "https://a.io"),
            ("*.a.io", "https://evila.io"),
        ] {
            assert!(!matches(host, url), "{host} {url}");
        }
        for host in ["", " ", "*", "*.", "a.*.io", "https://", "a b", "{{host}}"] {
            assert_eq!(Host::parse(host), None, "{host}");
        }
    }

    #[test]
    fn the_most_specific_row_wins() {
        let rows = [
            row("*.a.io", None),
            row("b.a.io", None),
            row("b.a.io:8443", None),
            row("*.a.io", Some("prod.json")),
            row("b.a.io", Some("dev.json")),
            row("b.a.io", None),
        ];
        let chosen = |environment, url| chosen(&rows, environment, url);
        let name = |name: &str| Some(name.to_owned());
        assert_eq!(chosen(None, "https://c.a.io"), name("*.a.io all"));
        assert_eq!(chosen(None, "https://b.a.io"), name("b.a.io all"));
        assert_eq!(chosen(None, "https://b.a.io:8443"), name("b.a.io:8443 all"));
        let prod = Some("prod.json");
        assert_eq!(
            chosen(prod, "https://b.a.io:8443"),
            name("*.a.io prod.json")
        );
        assert_eq!(chosen(None, "https://other.io"), None);
        assert_eq!(chosen(None, "http://b.a.io"), None);
        assert_eq!(chosen(None, "ws://b.a.io"), None);
    }

    #[test]
    fn rows_that_are_off_or_for_another_environment_are_not_used() {
        let mut off = row("a.io", None);
        off.enabled = false;
        let rows = [off, row("a.io", Some("dev.json"))];
        assert_eq!(chosen(&rows, None, "https://a.io"), None);
        assert_eq!(chosen(&rows, Some("prod.json"), "https://a.io"), None);
        assert!(chosen(&rows, Some("dev.json"), "https://a.io").is_some());
    }

    #[test]
    fn hosts_can_have_variables() {
        let rows = [row("{{host}}", None), row("{{missing}}", None)];
        let mut scopes = Scopes::default();
        let host = Variable::new("host", "https://a.io:8443/v1");
        scopes.add(Source::Collection, &[host]);
        let candidates = Candidates::new(&rows, None, &scopes);
        assert_eq!(candidates.0.len(), 1);
        let url = Url::parse("https://a.io:8443/v2").unwrap();
        assert!(candidates.choose(&url).is_some());
    }

    #[test]
    fn keys_are_encrypted_whatever_the_protection_is() {
        let dir = tempfile::tempdir().unwrap();
        let is_readable = || {
            let mut folders = vec![dir.path().to_owned()];
            let mut found = false;
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        folders.push(path);
                    } else {
                        let data = std::fs::read(path).unwrap();
                        found |= data.windows(8).any(|part| part == b"hush-key");
                    }
                }
            }
            found
        };
        let id = Uuid::new_v4();
        let rows = [row("a.io", None), row("b.io", Some("dev.json"))];
        let local = LocalStore::for_tests(dir.path());
        save(&local, id, &rows).unwrap();
        assert_eq!(load(&local, id), rows);
        assert!(!is_readable());

        let local = local.set_password("correct horse battery").unwrap();
        assert_eq!(load(&local, id), rows);
        assert!(!is_readable());

        let local = local.remove_password("correct horse battery").unwrap();
        assert_eq!(load(&local, id), rows);
        assert!(!is_readable());
        assert_eq!(load(&local, Uuid::new_v4()), []);
    }

    #[test]
    fn nothing_is_saved_or_lost_while_locked() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(crate::key_store::MemoryKeyStore::default());
        let start = || LocalStore::new(dir.path(), keys.clone()).unwrap();
        let id = Uuid::new_v4();
        let rows = [row("a.io", None)];
        let local = start().open().unwrap().store;
        let local = local.set_password("correct horse battery").unwrap();
        save(&local, id, &rows).unwrap();

        let locked = start();
        assert!(locked.is_locked());
        assert_eq!(load(&locked, id), []);
        assert!(save(&locked, id, &[]).is_err());
        let local = locked.unlock("correct horse battery").unwrap().store;
        assert_eq!(load(&local, id), rows);
    }

    #[test]
    fn debug_output_has_no_key() {
        let rows = [row("a.io", None)];
        let candidates = Candidates::new(&rows, None, &Scopes::default());
        let text = format!("{rows:?} {candidates:?}");
        assert!(text.contains("a.io") && !text.contains("hush"), "{text}");
    }
}
