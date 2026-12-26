//! The TLS options of a client. Certificates older than version 3 need their own setup.

use std::sync::Arc;

use reqwest::ClientBuilder;
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    sign::{CertifiedKey, SingleCertAndKey},
};
use rustls_platform_verifier::Verifier;
use x509_parser::prelude::{FromDer, X509Certificate, X509Version};
use zeroize::Zeroizing;

use super::Identity;
use crate::http::cause;

pub(super) const WRONG_KEY: &str = "The key does not belong to the first certificate in the file";

pub(crate) struct Tls {
    pub verify_certificates: bool,
    pub http1_only: bool,
}

impl Tls {
    /// Sets every TLS option of the client.
    pub(crate) fn apply(
        &self,
        builder: ClientBuilder,
        certificate: Option<&Identity>,
    ) -> Result<ClientBuilder, String> {
        let mut builder = builder.tls_danger_accept_invalid_certs(!self.verify_certificates);
        if self.http1_only {
            builder = builder.http1_only();
        }
        let Some(certificate) = certificate else {
            return Ok(builder);
        };
        let pem = certificate.pem.as_bytes();
        if is_old(pem) {
            // `reqwest` ignores the TLS options from above now.
            return Ok(builder.tls_backend_preconfigured(self.config(pem)?));
        }
        let identity = reqwest::Identity::from_pem(pem).map_err(|error| unusable(cause(&error)))?;
        Ok(builder.identity(identity))
    }

    /// The same setup as the one of `reqwest`, but nothing in it parses the certificate of
    /// the client, because `rustls` only knows version 3.
    fn config(&self, pem: &[u8]) -> Result<ClientConfig, String> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let verifier: Arc<dyn ServerCertVerifier> = if self.verify_certificates {
            Arc::new(Verifier::new(Arc::clone(&provider)).map_err(unusable)?)
        } else {
            Arc::new(AcceptEverything)
        };
        let resolver = SingleCertAndKey::from(certified_key(pem)?);
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(unusable)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(Arc::new(resolver));
        config.alpn_protocols = if self.http1_only {
            vec!["http/1.1".into()]
        } else {
            vec!["h2".into(), "http/1.1".into()]
        };
        Ok(config)
    }
}

pub(super) fn unusable(cause: impl std::fmt::Display) -> String {
    format!("askpad cannot use this certificate: {cause}")
}

fn is_old(pem: &[u8]) -> bool {
    CertificateDer::from_pem_slice(pem).is_ok_and(|own| {
        X509Certificate::from_der(&own).is_ok_and(|(_, own)| own.version().0 < X509Version::V3.0)
    })
}

/// Compares the key with the certificate, which `rustls` only does for version 3.
fn certified_key(pem: &[u8]) -> Result<CertifiedKey, String> {
    let damaged = |_| unusable("it is damaged");
    let chain = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(damaged)?;
    let key = Zeroizing::new(PrivateKeyDer::from_pem_slice(pem).map_err(damaged)?);
    let key = aws_lc_rs::sign::any_supported_type(&key).map_err(unusable)?;
    let own = chain.first().ok_or_else(|| unusable("it is missing"))?;
    let (_, own) = X509Certificate::from_der(own).map_err(|_| unusable("it is damaged"))?;
    let public = key.public_key().ok_or_else(|| unusable("unknown key"))?;
    if public.as_ref() != own.public_key().raw {
        return Err(WRONG_KEY.into());
    }
    Ok(CertifiedKey::new(chain, key))
}

/// Only for requests that turn the check of the server off.
#[derive(Debug)]
struct AcceptEverything;

impl ServerCertVerifier for AcceptEverything {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    /// The same list as in `reqwest`, so old servers work with every certificate.
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA1,
            SignatureScheme::ECDSA_SHA1_Legacy,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
            SignatureScheme::ED448,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_3_keeps_the_setup_of_reqwest() {
        let own = rcgen::generate_simple_self_signed(["a.io".to_owned()]).unwrap();
        assert!(!is_old(own.cert.pem().as_bytes()));
        assert!(!is_old(b"damaged"));
    }
}
