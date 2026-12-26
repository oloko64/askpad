//! Reads certificates and keys from PEM, DER and PKCS #12 files.

use std::{fs, path::PathBuf, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use p12_keystore::{KeyStore, Pkcs12ImportPolicy};
use pkcs8::EncryptedPrivateKeyInfoRef;
use rustls_pki_types::PrivateKeyDer;
use uuid::Uuid;
use x509_parser::prelude::{FromDer, X509Certificate};
use zeroize::Zeroizing;

use super::{
    Identity, Tls,
    tls::{WRONG_KEY, unusable},
};

const MAX_BYTES: u64 = 1024 * 1024;

const NO_KEY: &str = "There is no private key in the file. Choose the file with the key too";
const WRONG_PASSPHRASE: &str = "The passphrase is wrong";
const UNKNOWN: &str =
    "This is not a certificate that askpad knows. Use a PEM, DER, PFX or P12 file";
const OLD_ENCRYPTION: &str = "The key uses an old kind of encryption. Convert it with: \
     openssl pkcs8 -topk8 -in old.key -out new.key";
const NEEDS_PASSPHRASE: &str = "The key is encrypted. Enter its passphrase";

/// What the user chose.
pub struct Files {
    /// PEM, DER or PKCS #12.
    pub certificate: PathBuf,
    /// Only if the key is in a file of its own.
    pub key: Option<PathBuf>,
}

/// The content of files, before it is checked.
#[derive(Default)]
struct Parts {
    certificates: Vec<Vec<u8>>,
    keys: Vec<Key>,
}

struct Key {
    /// What the PEM form of the key is called.
    label: &'static str,
    der: Zeroizing<Vec<u8>>,
}

/// Reads the files and checks that they belong together. This is slow, so it must not
/// run on the UI thread. The passphrase is not kept.
pub fn read(files: &Files, passphrase: &str) -> Result<Identity, String> {
    let mut parts = parse(
        &content(&files.certificate)?,
        passphrase,
        files.key.is_none(),
    )?;
    if let Some(path) = &files.key {
        parts.keys = parse(&content(path)?, passphrase, true)?.keys;
    }
    if parts.certificates.is_empty() {
        return Err("There is no certificate in the file".into());
    }
    let key = match &parts.keys[..] {
        [] => return Err(NO_KEY.into()),
        [key] => key,
        _ => return Err("There is more than one private key in the file".into()),
    };
    identity(&parts.certificates, key)
}

fn content(path: &PathBuf) -> Result<Zeroizing<Vec<u8>>, String> {
    let failed = |error| format!("Could not read {}: {error}", path.display());
    if fs::metadata(path).map_err(failed)?.len() > MAX_BYTES {
        return Err(format!("{} is too large for a certificate", path.display()));
    }
    fs::read(path).map(Zeroizing::new).map_err(failed)
}

fn parse(data: &[u8], passphrase: &str, with_keys: bool) -> Result<Parts, String> {
    if let Ok(text) = str::from_utf8(data)
        && text.contains("-----BEGIN ")
    {
        return parse_pem(text, passphrase, with_keys);
    }
    if is_pkcs12(data) {
        return parse_pkcs12(data, passphrase);
    }
    let mut parts = Parts::default();
    if X509Certificate::from_der(data).is_ok() {
        parts.certificates.push(data.to_vec());
    } else if EncryptedPrivateKeyInfoRef::try_from(data).is_ok() {
        parts.keys.push(decrypt(data, passphrase)?);
    } else if let Ok(key) = PrivateKeyDer::try_from(data) {
        let label = match key {
            PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
            PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
            _ => "PRIVATE KEY",
        };
        parts.keys.push(Key {
            label,
            der: Zeroizing::new(data.to_vec()),
        });
    } else {
        return Err(UNKNOWN.into());
    }
    Ok(parts)
}

/// A sequence that starts with the version 3. The versions of keys are lower.
fn is_pkcs12(data: &[u8]) -> bool {
    let [0x30, length, rest @ ..] = data else {
        return false;
    };
    let more = if *length > 0x80 { length & 0x7f } else { 0 };
    rest.get(usize::from(more)..)
        .is_some_and(|content| content.starts_with(&[2, 1, 3]))
}

fn parse_pem(text: &str, passphrase: &str, with_keys: bool) -> Result<Parts, String> {
    let mut parts = Parts::default();
    let mut lines = text.lines().map(str::trim);
    while let Some(line) = lines.next() {
        let label = line.strip_prefix("-----BEGIN ");
        let Some(label) = label.and_then(|label| label.strip_suffix("-----")) else {
            continue;
        };
        let end = format!("-----END {label}-----");
        let mut encoded = Zeroizing::new(String::with_capacity(text.len()));
        let mut is_complete = false;
        let mut is_old_encryption = false;
        for line in lines.by_ref() {
            if line == end {
                is_complete = true;
                break;
            }
            if line.contains(':') {
                is_old_encryption |= line.contains("ENCRYPTED");
            } else {
                encoded.push_str(line);
            }
        }
        let is_key = label.ends_with("PRIVATE KEY");
        if is_key && !with_keys {
            continue;
        }
        if is_key && is_old_encryption {
            return Err(OLD_ENCRYPTION.into());
        }
        let decoded = STANDARD.decode(encoded.as_bytes()).map(Zeroizing::new);
        let Some(der) = decoded.ok().filter(|_| is_complete) else {
            return Err(format!("The part \"{label}\" of the file is damaged"));
        };
        let label = match label {
            "CERTIFICATE" | "X509 CERTIFICATE" => {
                parts.certificates.push(der.to_vec());
                continue;
            }
            "ENCRYPTED PRIVATE KEY" => {
                parts.keys.push(decrypt(&der, passphrase)?);
                continue;
            }
            "PRIVATE KEY" => "PRIVATE KEY",
            "RSA PRIVATE KEY" => "RSA PRIVATE KEY",
            "EC PRIVATE KEY" => "EC PRIVATE KEY",
            _ if is_key => return Err(format!("askpad cannot use a \"{label}\"")),
            _ => continue,
        };
        parts.keys.push(Key { label, der });
    }
    Ok(parts)
}

fn decrypt(data: &[u8], passphrase: &str) -> Result<Key, String> {
    use pkcs8::{Error, pkcs5};

    if passphrase.is_empty() {
        return Err(NEEDS_PASSPHRASE.into());
    }
    let key = EncryptedPrivateKeyInfoRef::try_from(data).map_err(|_| OLD_ENCRYPTION)?;
    match key.decrypt(passphrase) {
        Ok(key) => Ok(Key {
            label: "PRIVATE KEY",
            der: Zeroizing::new(key.as_bytes().to_vec()),
        }),
        // A wrong passphrase can also look like a right one that leads to nonsense.
        Err(Error::EncryptedPrivateKey(pkcs5::Error::DecryptFailed) | Error::Asn1(_)) => {
            Err(WRONG_PASSPHRASE.into())
        }
        Err(error) => Err(format!("askpad cannot decrypt the key: {error}")),
    }
}

fn parse_pkcs12(data: &[u8], passphrase: &str) -> Result<Parts, String> {
    use p12_keystore::error::Error;

    let store = KeyStore::from_pkcs12(data, passphrase, Pkcs12ImportPolicy::Strict);
    let store = store.map_err(|error| match error {
        Error::MacError(_) | Error::UnpadError if passphrase.is_empty() => NEEDS_PASSPHRASE.into(),
        Error::MacError(_) | Error::UnpadError => WRONG_PASSPHRASE.into(),
        Error::DerError(_) | Error::X509Error(_) | Error::InvalidVersion => UNKNOWN.into(),
        error => format!("askpad cannot read the file: {error}"),
    })?;
    let Some((_, chain)) = store.private_key_chain() else {
        return Err("There is no certificate with its private key in the file".into());
    };
    Ok(Parts {
        certificates: chain.certs().iter().map(|c| c.as_der().to_vec()).collect(),
        keys: vec![Key {
            label: "PRIVATE KEY",
            der: Zeroizing::new(chain.key().as_der().to_vec()),
        }],
    })
}

fn identity(certificates: &[Vec<u8>], key: &Key) -> Result<Identity, String> {
    let (_, own) = X509Certificate::from_der(&certificates[0])
        .map_err(|_| "The certificate is damaged".to_owned())?;
    let common = own.subject().iter_common_name().next();
    let name = common.and_then(|name| name.as_str().ok());
    let name = name.map_or_else(|| own.subject().to_string(), str::to_owned);
    let mut size = key.der.len() * 2 + 200;
    size += certificates
        .iter()
        .map(|c| c.len() * 2 + 200)
        .sum::<usize>();
    // Growing would leave copies of the key in memory.
    let mut pem = Zeroizing::new(String::with_capacity(size));
    for certificate in certificates {
        write_pem(&mut pem, "CERTIFICATE", certificate);
    }
    write_pem(&mut pem, key.label, &key.der);
    let identity = Identity {
        id: Uuid::new_v4(),
        name: if name.is_empty() {
            "Unnamed".into()
        } else {
            name
        },
        expires: own.validity().not_after.timestamp(),
        pem: Arc::new(pem),
    };
    check(&identity)?;
    Ok(identity)
}

fn write_pem(pem: &mut String, label: &str, der: &[u8]) {
    let encoded = Zeroizing::new(STANDARD.encode(der));
    pem.push_str("-----BEGIN ");
    pem.push_str(label);
    pem.push_str("-----\n");
    let mut rest = encoded.as_str();
    while !rest.is_empty() {
        let (line, next) = rest.split_at(rest.len().min(64));
        pem.push_str(line);
        pem.push('\n');
        rest = next;
    }
    pem.push_str("-----END ");
    pem.push_str(label);
    pem.push_str("-----\n");
}

/// Builds a client, which is what checks the key against the certificate.
fn check(identity: &Identity) -> Result<(), String> {
    let tls = Tls {
        verify_certificates: true,
        http1_only: false,
    };
    let builder = tls.apply(reqwest::Client::builder(), Some(identity))?;
    let Err(error) = builder.build() else {
        return Ok(());
    };
    let cause = crate::http::cause(&error);
    if cause.contains("KeyMismatch") {
        return Err(WRONG_KEY.into());
    }
    Err(unusable(cause))
}
