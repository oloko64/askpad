//! Encrypts local data.
//!
//! A random key encrypts the files. That key is itself encrypted with a second key in the
//! key store of the system, and with the password if there is one. With both, neither of
//! them alone is enough.

use std::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, prelude::BASE64_STANDARD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, Payload},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::key_store::Failure;

/// Version 1 was only for a password without the key store.
const VERSION: u32 = 2;
/// Every encrypted file starts with this.
const MAGIC: &[u8] = b"askpad-encrypted-1\n";
const NONCE_BYTES: usize = 24;
const KEY_BYTES: usize = 32;
/// What the encrypted keys are bound to.
const KEY_NAME: &str = "vault key";
const STORE_NAME: &str = "vault key in the key store";
const PREVIOUS_NAME: &str = "previous vault key";
const SEALED_NAME: &str = "export";

const MEMORY_KIB: u32 = if cfg!(test) { 64 } else { 64 * 1024 };
const PASSES: u32 = 3;
/// A changed file must not make the app use all memory or never finish.
const MAX_MEMORY_KIB: u32 = 1024 * 1024;
const MAX_PASSES: u32 = 32;

pub const MIN_PASSWORD_CHARS: usize = 8;

/// Why a password must not be used. Without a key store, it is the only protection.
pub fn password_problem(password: &str) -> Option<String> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Some(format!("Use at least {MIN_PASSWORD_CHARS} characters"));
    }
    let strength = zxcvbn::zxcvbn(password, &["askpad"]);
    (strength.score() < zxcvbn::Score::Three).then(|| {
        "This password is easy to guess. Use several words that do not belong together".into()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    WrongPassword,
    WeakPassword(String),
    /// Written by a newer version of askpad.
    Newer,
    Damaged,
    KeyStore(Failure),
    /// The key store answered, but does not have the key.
    KeyMissing,
    /// `vault.json` is gone or belongs to other files, so these cannot be read.
    Foreign,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongPassword => f.write_str("The password is wrong"),
            Self::WeakPassword(problem) => f.write_str(problem),
            Self::Newer => f.write_str("The secrets were encrypted by a newer version of askpad"),
            Self::Damaged => f.write_str("The encrypted data is damaged"),
            Self::KeyStore(Failure::Missing) => {
                f.write_str("This computer has no key store, or it is not running")
            }
            Self::KeyStore(Failure::NoAnswer(cause)) => write!(
                f,
                "The key store of your system is locked or does not answer: {cause}"
            ),
            Self::KeyMissing => f.write_str(
                "The key store of your system does not have the key of your secrets. \
                 Maybe it is locked. The key only exists on the computer that made it, \
                 and is gone after the system was installed again",
            ),
            Self::Foreign => f.write_str(
                "The file vault.json is missing or belongs to other data, \
                 so your secrets cannot be opened",
            ),
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Self::KeyStore(failure)
    }
}

/// A change of all files that is not finished. Version 1 could also decrypt them, which
/// is no longer done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Conversion {
    Encrypting,
    Decrypting,
}

/// The content of `vault.json`. Nothing in it is secret without the key store and the
/// password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    version: u32,
    /// Changes with the key.
    pub id: Uuid,
    memory_kib: u32,
    passes: u32,
    /// Empty if there is no password.
    salt: String,
    key: String,
    /// The name of the second key in the key store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<Uuid>,
    /// The key before the last change, encrypted with the new one. Some files may still
    /// need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion: Option<Conversion>,
}

/// The key of the files.
pub struct Key {
    pub id: Uuid,
    bytes: Zeroizing<[u8; KEY_BYTES]>,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A key that is no longer used, and its second key in the key store.
#[derive(Debug)]
pub struct Previous {
    pub key: Key,
    pub store: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
struct SavedPrevious {
    id: Uuid,
    key: Zeroizing<String>,
    store: Option<Uuid>,
}

impl Header {
    /// Protects a key with a key from the key store, a password or both. With a password,
    /// this is as slow as [`Header::unlock`].
    pub fn protect(
        key: &Key,
        store: Option<&Key>,
        password: Option<&str>,
        previous: Option<&Previous>,
    ) -> Result<Self, Error> {
        if store.is_none() && password.is_none() {
            return Err(Error::Other("Nothing would protect the key".into()));
        }
        let mut inner = Zeroizing::new(key.bytes.to_vec());
        let mut salt = String::new();
        if let Some(password) = password {
            let bytes = XNonce::generate();
            let outer = derive(password, &bytes, MEMORY_KIB, PASSES)?;
            inner = Zeroizing::new(encrypt(&outer, KEY_NAME, &inner)?);
            salt = BASE64_STANDARD.encode(bytes);
        }
        if let Some(store) = store {
            inner = Zeroizing::new(encrypt(&store.bytes, STORE_NAME, &inner)?);
        }
        let previous = previous.map(|previous| {
            let saved = SavedPrevious {
                id: previous.key.id,
                key: Zeroizing::new(BASE64_STANDARD.encode(previous.key.bytes.as_slice())),
                store: previous.store,
            };
            let text = serde_json::to_vec(&saved).map(Zeroizing::new);
            let text = text.map_err(|error| Error::Other(error.to_string()))?;
            encrypt(&key.bytes, PREVIOUS_NAME, &text).map(|data| BASE64_STANDARD.encode(data))
        });
        Ok(Self {
            version: VERSION,
            id: key.id,
            memory_kib: MEMORY_KIB,
            passes: PASSES,
            salt,
            key: BASE64_STANDARD.encode(&*inner),
            store: store.map(|store| store.id),
            previous: previous.transpose()?,
            conversion: Some(Conversion::Encrypting),
        })
    }

    pub fn has_password(&self) -> bool {
        self.version == 1 || !self.salt.is_empty()
    }

    /// Written before askpad used the key store.
    pub fn is_old(&self) -> bool {
        self.version == 1
    }

    pub fn is_finished(&self) -> bool {
        self.previous.is_none() && self.conversion.is_none()
    }

    pub fn finish(&mut self) {
        self.previous = None;
        self.conversion = None;
    }

    /// With a password, this is slow on purpose, so it must not run on the thread of the
    /// window.
    pub fn unlock(&self, store: Option<&Key>, password: Option<&str>) -> Result<Key, Error> {
        if self.version > VERSION {
            return Err(Error::Newer);
        }
        if self.memory_kib > MAX_MEMORY_KIB || self.passes > MAX_PASSES {
            return Err(Error::Damaged);
        }
        // Without this, removing a part of the file could remove a part of the protection.
        if self.store.is_none() && !self.has_password() {
            return Err(Error::Damaged);
        }
        let mut inner = Zeroizing::new(decode(&self.key)?);
        if self.store.is_some() {
            let store = store.ok_or(Error::KeyMissing)?;
            inner = decrypt(&store.bytes, STORE_NAME, &inner).map_err(|_| Error::Damaged)?;
        }
        if self.has_password() {
            let password = password.ok_or(Error::WrongPassword)?;
            let outer = derive(password, &decode(&self.salt)?, self.memory_kib, self.passes)?;
            inner = decrypt(&outer, KEY_NAME, &inner).map_err(|error| match error {
                Unreadable::Shape => Error::Damaged,
                Unreadable::Key => Error::WrongPassword,
            })?;
        }
        Key::from_bytes(self.id, &inner)
    }

    pub fn previous(&self, key: &Key) -> Result<Option<Previous>, Error> {
        let Some(previous) = &self.previous else {
            return Ok(None);
        };
        let text =
            decrypt(&key.bytes, PREVIOUS_NAME, &decode(previous)?).map_err(|_| Error::Damaged)?;
        let saved: SavedPrevious = serde_json::from_slice(&text).map_err(|_| Error::Damaged)?;
        let bytes = Zeroizing::new(decode(&saved.key)?);
        Ok(Some(Previous {
            key: Key::from_bytes(saved.id, &bytes)?,
            store: saved.store,
        }))
    }
}

#[cfg(test)]
impl Header {
    /// Turns this into what version 1 wrote, which only knew the password.
    pub fn make_old(&mut self, conversion: Option<Conversion>) {
        self.version = 1;
        self.conversion = conversion;
    }
}

/// Data for another computer, which is protected only by its own password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    memory_kib: u32,
    passes: u32,
    salt: String,
    data: String,
}

impl Sealed {
    /// As slow as [`Header::unlock`].
    pub fn new(password: &str, plain: &[u8]) -> Result<Self, Error> {
        if let Some(problem) = password_problem(password) {
            return Err(Error::WeakPassword(problem));
        }
        let salt = XNonce::generate();
        let key = derive(password, &salt, MEMORY_KIB, PASSES)?;
        Ok(Self {
            memory_kib: MEMORY_KIB,
            passes: PASSES,
            salt: BASE64_STANDARD.encode(salt),
            data: BASE64_STANDARD.encode(encrypt(&key, SEALED_NAME, plain)?),
        })
    }

    pub fn open(&self, password: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        if self.memory_kib > MAX_MEMORY_KIB || self.passes > MAX_PASSES {
            return Err(Error::Damaged);
        }
        let salt = decode(&self.salt)?;
        let key = derive(password, &salt, self.memory_kib, self.passes)?;
        decrypt(&key, SEALED_NAME, &decode(&self.data)?).map_err(|error| match error {
            Unreadable::Shape => Error::Damaged,
            Unreadable::Key => Error::WrongPassword,
        })
    }
}

fn decode(text: &str) -> Result<Vec<u8>, Error> {
    BASE64_STANDARD.decode(text).map_err(|_| Error::Damaged)
}

impl Key {
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0; KEY_BYTES]);
        bytes.copy_from_slice(&chacha20poly1305::Key::generate());
        Self {
            id: Uuid::new_v4(),
            bytes,
        }
    }

    pub fn from_bytes(id: Uuid, data: &[u8]) -> Result<Self, Error> {
        let mut bytes = Zeroizing::new([0; KEY_BYTES]);
        if data.len() != KEY_BYTES {
            return Err(Error::Damaged);
        }
        bytes.copy_from_slice(data);
        Ok(Self { id, bytes })
    }

    /// Only for the key store.
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// The same key, for keeping it in two places.
    #[must_use]
    pub fn copy(&self) -> Self {
        Self {
            id: self.id,
            bytes: self.bytes.clone(),
        }
    }

    /// `name` must be the same for decrypting, so files cannot be swapped.
    pub fn encrypt(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>, Error> {
        encrypt(&self.bytes, name, plain)
    }

    pub fn decrypt(&self, name: &str, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        decrypt(&self.bytes, name, data).map_err(|_| Error::Damaged)
    }
}

enum Unreadable {
    Shape,
    Key,
}

fn derive(
    password: &str,
    salt: &[u8],
    memory_kib: u32,
    passes: u32,
) -> Result<Zeroizing<[u8; KEY_BYTES]>, Error> {
    let params = Params::new(memory_kib, passes, 1, Some(KEY_BYTES)).map_err(|_| Error::Damaged)?;
    let mut key = Zeroizing::new([0; KEY_BYTES]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut_slice())
        .map_err(|error| Error::Other(format!("Could not use the password: {error}")))?;
    Ok(key)
}

fn encrypt(key: &[u8; KEY_BYTES], name: &str, plain: &[u8]) -> Result<Vec<u8>, Error> {
    let nonce = XNonce::generate();
    let payload = Payload {
        msg: plain,
        aad: name.as_bytes(),
    };
    let encrypted = XChaCha20Poly1305::new(key.into())
        .encrypt(&nonce, payload)
        .map_err(|_| Error::Other("Could not encrypt the data".into()))?;
    Ok([MAGIC, &nonce, &encrypted].concat())
}

fn decrypt(
    key: &[u8; KEY_BYTES],
    name: &str,
    data: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Unreadable> {
    let (nonce, encrypted) = data
        .strip_prefix(MAGIC)
        .and_then(|rest| rest.split_first_chunk::<NONCE_BYTES>())
        .ok_or(Unreadable::Shape)?;
    let payload = Payload {
        msg: encrypted,
        aad: name.as_bytes(),
    };
    XChaCha20Poly1305::new(key.into())
        .decrypt(&XNonce::from(*nonce), payload)
        .map(Zeroizing::new)
        .map_err(|_| Unreadable::Key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "correct horse battery";

    fn again(header: &Header) -> Header {
        serde_json::from_str(&serde_json::to_string(header).unwrap()).unwrap()
    }

    #[test]
    fn a_password_needs_the_key_store_too() {
        let (key, store) = (Key::generate(), Key::generate());
        let header = again(&Header::protect(&key, Some(&store), Some(PASSWORD), None).unwrap());
        let opened = header.unlock(Some(&store), Some(PASSWORD)).unwrap();
        let data = key.encrypt("a", b"hush").unwrap();
        assert!(!data.windows(4).any(|part| part == b"hush"));
        assert_ne!(data, key.encrypt("a", b"hush").unwrap());
        assert_eq!(opened.decrypt("a", &data).unwrap().as_slice(), b"hush");

        let error = |store: Option<&Key>, password| header.unlock(store, password).unwrap_err();
        assert_eq!(error(None, Some(PASSWORD)), Error::KeyMissing);
        assert_eq!(error(Some(&store), None), Error::WrongPassword);
        assert_eq!(error(Some(&store), Some("wrong")), Error::WrongPassword);
        // Without the key store, nobody can even find out whether a password is right.
        let other = Key::generate();
        assert_eq!(error(Some(&other), Some(PASSWORD)), Error::Damaged);
        assert_eq!(error(Some(&other), Some("wrong")), Error::Damaged);
    }

    #[test]
    fn a_key_is_never_without_protection() {
        let key = Key::generate();
        assert!(Header::protect(&key, None, None, None).is_err());
        let mut header = Header::protect(&key, Some(&Key::generate()), None, None).unwrap();
        header.store = None;
        assert_eq!(header.unlock(None, None).unwrap_err(), Error::Damaged);
    }

    #[test]
    fn the_previous_key_needs_the_new_one() {
        let (old, store) = (Key::generate(), Key::generate());
        let data = old.encrypt("a", b"hush").unwrap();
        let previous = Previous {
            key: old,
            store: Some(store.id),
        };
        let key = Key::generate();
        let header = Header::protect(&key, Some(&store), None, Some(&previous)).unwrap();
        let header = again(&header);
        let found = header.previous(&key).unwrap().unwrap();
        assert_eq!(found.store, Some(store.id));
        assert_eq!(found.key.decrypt("a", &data).unwrap().as_slice(), b"hush");
        assert!(header.previous(&Key::generate()).is_err());
    }

    #[test]
    fn easy_passwords_are_refused() {
        for password in [
            "short",
            "12345678",
            "123456789012",
            "password",
            "Password1",
            "P@ssw0rd",
            "qwertyuiop",
            "aaaaaaaaaaaa",
            "askpad123",
            "iloveyou",
        ] {
            assert!(password_problem(password).is_some(), "{password}");
        }
        for password in [PASSWORD, "tR7#kq!92mZx", "lampe gurke segel"] {
            assert_eq!(password_problem(password), None, "{password}");
        }
    }

    #[test]
    fn changed_data_is_refused() {
        let key = Key::generate();
        let data = key.encrypt("a", b"hush").unwrap();
        assert_eq!(key.decrypt("b", &data).unwrap_err(), Error::Damaged);
        for index in 0..data.len() {
            let mut changed = data.clone();
            changed[index] ^= 1;
            assert!(key.decrypt("a", &changed).is_err(), "byte {index}");
        }
        for length in 0..data.len() {
            assert!(key.decrypt("a", &data[..length]).is_err(), "{length} bytes");
        }
    }

    #[test]
    fn a_changed_header_is_refused() {
        let header = Header::protect(&Key::generate(), None, Some(PASSWORD), None).unwrap();
        let unlock = |change: fn(&mut Header)| {
            let mut header = header.clone();
            change(&mut header);
            header.unlock(None, Some(PASSWORD)).unwrap_err()
        };
        assert_eq!(unlock(|h| h.memory_kib = u32::MAX), Error::Damaged);
        assert_eq!(unlock(|h| h.memory_kib = 0), Error::Damaged);
        assert_eq!(unlock(|h| h.passes = u32::MAX), Error::Damaged);
        assert_eq!(unlock(|h| h.key = "?".into()), Error::Damaged);
        assert_eq!(unlock(|h| h.key.clear()), Error::Damaged);
        assert_eq!(unlock(|h| h.salt.clear()), Error::Damaged);
        assert_eq!(unlock(|h| h.version = 3), Error::Newer);
    }
}
