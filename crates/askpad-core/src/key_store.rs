//! The key store of the system, such as the keychain of macOS, where askpad keeps the
//! key of its encrypted files.

use std::{
    collections::HashMap,
    fmt,
    sync::{Mutex, mpsc::channel},
    thread,
    time::Duration,
};

use uuid::Uuid;
use zeroize::Zeroizing;

/// Long enough to type the password of the key store.
const TIMEOUT: Duration = Duration::from_secs(60);
const SERVICE: &str = "askpad";

pub type Secret = Zeroizing<Vec<u8>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// This computer has no key store.
    Missing,
    /// There is one, but it is locked or does not answer.
    NoAnswer(String),
}

/// All functions can wait for the user, so they must not run on the thread of the window.
pub trait KeyStore: fmt::Debug + Send + Sync {
    fn check(&self) -> Result<(), Failure>;
    /// `None` if the key is not there. Some key stores also say so while they are locked.
    fn load(&self, id: Uuid) -> Result<Option<Secret>, Failure>;
    fn save(&self, id: Uuid, secret: &[u8]) -> Result<(), Failure>;
    /// Deleting a key that is not there is not a failure.
    fn delete(&self, id: Uuid) -> Result<(), Failure>;
}

#[derive(Debug, Clone, Copy)]
pub struct SystemKeyStore;

impl KeyStore for SystemKeyStore {
    fn check(&self) -> Result<(), Failure> {
        in_time(|| system::store().map(drop))
    }

    fn load(&self, id: Uuid) -> Result<Option<Secret>, Failure> {
        in_time(move || match system::entry(id)?.get_secret() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(error) => Err(system::failure(&error)),
        })
    }

    fn save(&self, id: Uuid, secret: &[u8]) -> Result<(), Failure> {
        let secret = Zeroizing::new(secret.to_vec());
        in_time(move || {
            let saved = system::entry(id)?.set_secret(&secret);
            saved.map_err(|error| system::failure(&error))
        })
    }

    fn delete(&self, id: Uuid) -> Result<(), Failure> {
        in_time(move || match system::entry(id)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(error) => Err(system::failure(&error)),
        })
    }
}

/// A key store that hangs must not make the app wait forever.
fn in_time<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let (sender, receiver) = channel();
    thread::spawn(move || {
        let _ = sender.send(task());
    });
    receiver
        .recv_timeout(TIMEOUT)
        .unwrap_or_else(|_| Err(Failure::NoAnswer("it did not answer in time".into())))
}

mod system {
    use std::sync::Arc;

    use keyring_core::{CredentialStore, Entry, Error};
    use uuid::Uuid;

    use super::{Failure, SERVICE};

    #[cfg(target_os = "macos")]
    fn open() -> keyring_core::Result<Arc<CredentialStore>> {
        Ok(apple_native_keyring_store::keychain::Store::new()?)
    }

    #[cfg(windows)]
    fn open() -> keyring_core::Result<Arc<CredentialStore>> {
        Ok(windows_native_keyring_store::Store::new()?)
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    fn open() -> keyring_core::Result<Arc<CredentialStore>> {
        Ok(zbus_secret_service_keyring_store::Store::new()?)
    }

    pub fn store() -> Result<Arc<CredentialStore>, Failure> {
        open().map_err(|error| failure(&error))
    }

    pub fn entry(id: Uuid) -> Result<Entry, Failure> {
        Entry::new_in_store(&store()?, SERVICE, &id.to_string()).map_err(|error| failure(&error))
    }

    pub fn failure(error: &Error) -> Failure {
        if is_missing(error) {
            return Failure::Missing;
        }
        Failure::NoAnswer(match error {
            Error::NoStorageAccess(cause) | Error::PlatformFailure(cause) => cause.to_string(),
            error => error.to_string(),
        })
    }

    #[cfg(any(target_os = "macos", windows))]
    fn is_missing(_: &Error) -> bool {
        false
    }

    /// Only what proves that nothing on this computer offers a key store.
    #[cfg(not(any(target_os = "macos", windows)))]
    fn is_missing(error: &Error) -> bool {
        use std::io::ErrorKind;

        use secret_service::Error as Service;

        const UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";
        let Error::PlatformFailure(cause) = error else {
            return false;
        };
        match cause.downcast_ref::<Service>() {
            Some(
                Service::Unavailable
                | Service::Zbus(zbus::Error::Address(_))
                | Service::ZbusFdo(zbus::fdo::Error::ServiceUnknown(_)),
            ) => true,
            Some(Service::Zbus(zbus::Error::MethodError(name, ..))) => name.as_str() == UNKNOWN,
            Some(Service::Zbus(zbus::Error::Connection(cause, _))) => {
                matches!(
                    cause.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                )
            }
            _ => false,
        }
    }
}

/// Keeps keys only in memory. Tests use it, because they must not touch the key store
/// of the person who runs them.
#[derive(Default)]
pub struct MemoryKeyStore {
    keys: Mutex<HashMap<Uuid, Secret>>,
    failure: Mutex<Option<Failure>>,
}

impl fmt::Debug for MemoryKeyStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemoryKeyStore")
    }
}

impl MemoryKeyStore {
    /// Makes every use fail from now on, or work again.
    pub fn fail(&self, failure: Option<Failure>) {
        *self.failure.lock().expect("no test panics here") = failure;
    }

    pub fn ids(&self) -> Vec<Uuid> {
        let keys = self.keys.lock().expect("no test panics here");
        keys.keys().copied().collect()
    }

    pub fn clear(&self) {
        self.keys.lock().expect("no test panics here").clear();
    }
}

impl KeyStore for MemoryKeyStore {
    fn check(&self) -> Result<(), Failure> {
        let failure = self.failure.lock().expect("no test panics here");
        failure.clone().map_or(Ok(()), Err)
    }

    fn load(&self, id: Uuid) -> Result<Option<Secret>, Failure> {
        self.check()?;
        let keys = self.keys.lock().expect("no test panics here");
        Ok(keys.get(&id).cloned())
    }

    fn save(&self, id: Uuid, secret: &[u8]) -> Result<(), Failure> {
        self.check()?;
        let mut keys = self.keys.lock().expect("no test panics here");
        keys.insert(id, Zeroizing::new(secret.to_vec()));
        Ok(())
    }

    fn delete(&self, id: Uuid) -> Result<(), Failure> {
        self.check()?;
        self.keys.lock().expect("no test panics here").remove(&id);
        Ok(())
    }
}
