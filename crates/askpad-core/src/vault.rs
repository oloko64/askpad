//! Encrypts local data with a password.
//!
//! A random key encrypts the files. The password only encrypts that key, so
//! changing the password does not touch the files.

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

const VERSION: u32 = 1;
/// Every encrypted file starts with this.
const MAGIC: &[u8] = b"askpad-encrypted-1\n";
const NONCE_BYTES: usize = 24;
const KEY_BYTES: usize = 32;
/// What the encrypted key is bound to.
const KEY_NAME: &str = "vault key";

const MEMORY_KIB: u32 = if cfg!(test) { 64 } else { 64 * 1024 };
const PASSES: u32 = 3;
/// A changed file must not make the app use all memory or never finish.
const MAX_MEMORY_KIB: u32 = 1024 * 1024;
const MAX_PASSES: u32 = 32;

pub const MIN_PASSWORD_CHARS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    WrongPassword,
    /// Written by a newer version of askpad.
    Newer,
    Damaged,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongPassword => f.write_str("The password is wrong"),
            Self::Newer => f.write_str("The secrets were encrypted by a newer version of askpad"),
            Self::Damaged => f.write_str("The encrypted data is damaged"),
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

/// What is left to do when all files are being converted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Conversion {
    Encrypting,
    Decrypting,
}

/// The content of `vault.json`. Nothing in it is secret without the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    version: u32,
    /// Changes with the key, not with the password.
    pub id: Uuid,
    memory_kib: u32,
    passes: u32,
    salt: String,
    key: String,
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

impl Header {
    /// Creates a new key. This takes about as long as [`Header::unlock`].
    pub fn create(password: &str) -> Result<(Self, Key), Error> {
        let mut bytes = Zeroizing::new([0; KEY_BYTES]);
        bytes.copy_from_slice(&chacha20poly1305::Key::generate());
        let key = Key {
            id: Uuid::new_v4(),
            bytes,
        };
        Ok((Self::protect(&key, password)?, key))
    }

    /// Protects a key with a new password.
    pub fn protect(key: &Key, password: &str) -> Result<Self, Error> {
        let salt = XNonce::generate();
        let outer = derive(password, &salt, MEMORY_KIB, PASSES)?;
        Ok(Self {
            version: VERSION,
            id: key.id,
            memory_kib: MEMORY_KIB,
            passes: PASSES,
            salt: BASE64_STANDARD.encode(salt),
            key: BASE64_STANDARD.encode(encrypt(&outer, KEY_NAME, key.bytes.as_slice())?),
            conversion: None,
        })
    }

    /// This is slow on purpose, so it must not run on the thread of the window.
    pub fn unlock(&self, password: &str) -> Result<Key, Error> {
        if self.version > VERSION {
            return Err(Error::Newer);
        }
        if self.memory_kib > MAX_MEMORY_KIB || self.passes > MAX_PASSES {
            return Err(Error::Damaged);
        }
        let decode = |text: &str| BASE64_STANDARD.decode(text).map_err(|_| Error::Damaged);
        let salt = decode(&self.salt)?;
        let outer = derive(password, &salt, self.memory_kib, self.passes)?;
        let inner =
            decrypt(&outer, KEY_NAME, &decode(&self.key)?).map_err(|error| match error {
                Unreadable::Shape => Error::Damaged,
                Unreadable::Key => Error::WrongPassword,
            })?;
        let mut bytes = Zeroizing::new([0; KEY_BYTES]);
        if inner.len() != KEY_BYTES {
            return Err(Error::Damaged);
        }
        bytes.copy_from_slice(&inner);
        Ok(Key { id: self.id, bytes })
    }
}

impl Key {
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

    #[test]
    fn only_the_right_password_gives_the_key() {
        let (header, key) = Header::create("correct horse").unwrap();
        let data = key.encrypt("a", b"hush").unwrap();
        assert!(!data.windows(4).any(|part| part == b"hush"));
        assert_ne!(data, key.encrypt("a", b"hush").unwrap());

        let text = serde_json::to_string(&header).unwrap();
        let header: Header = serde_json::from_str(&text).unwrap();
        let again = header.unlock("correct horse").unwrap();
        assert_eq!(again.decrypt("a", &data).unwrap().as_slice(), b"hush");
        assert_eq!(header.unlock("wrong").unwrap_err(), Error::WrongPassword);

        let changed = Header::protect(&again, "battery staple").unwrap();
        assert_eq!(changed.id, header.id);
        let key = changed.unlock("battery staple").unwrap();
        assert_eq!(key.decrypt("a", &data).unwrap().as_slice(), b"hush");
        assert_eq!(
            changed.unlock("correct horse").unwrap_err(),
            Error::WrongPassword
        );
    }

    #[test]
    fn changed_data_is_refused() {
        let (_, key) = Header::create("correct horse").unwrap();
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
        let (header, _) = Header::create("correct horse").unwrap();
        let unlock = |change: fn(&mut Header)| {
            let mut header = header.clone();
            change(&mut header);
            header.unlock("correct horse").unwrap_err()
        };
        assert_eq!(unlock(|h| h.memory_kib = u32::MAX), Error::Damaged);
        assert_eq!(unlock(|h| h.memory_kib = 0), Error::Damaged);
        assert_eq!(unlock(|h| h.passes = u32::MAX), Error::Damaged);
        assert_eq!(unlock(|h| h.key = "?".into()), Error::Damaged);
        assert_eq!(unlock(|h| h.key.clear()), Error::Damaged);
        assert_eq!(unlock(|h| h.version = 2), Error::Newer);
    }
}
