//! The rustls client configuration of a connection's TLS settings, with
//! ring passed explicitly, shared by the drivers that wrap their own stream
//! in TLS: PostgreSQL (moved here unchanged from `kerno-postgres`) and
//! Redis (K90, D-162).

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};

use crate::config::{TlsConfig, TlsMode};
use crate::error::{Error, Result};

fn read_error(what: &str, path: &std::path::Path, error: impl std::fmt::Display) -> Error {
    Error::Tls(format!(
        "could not read the {what} {}: {error}",
        path.display()
    ))
}

/// Builds the rustls configuration for a connection's TLS settings.
pub fn client_config(tls: &TlsConfig) -> Result<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Tls(error.to_string()))?;

    let builder = if tls.mode.verifies_certificate() {
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots(tls)?), provider)
            .build()
            .map_err(|error| Error::Tls(error.to_string()))?;
        if tls.mode == TlsMode::VerifyFull {
            builder.with_webpki_verifier(verifier)
        } else {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AnyHostName(verifier)))
        }
    } else {
        // disable / prefer / require: encryption without authentication,
        // exactly what those modes promise.
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
    };

    match (&tls.cert_file, &tls.key_file) {
        (Some(cert_file), Some(key_file)) => {
            let certs = CertificateDer::pem_file_iter(cert_file)
                .and_then(|certs| certs.collect::<std::result::Result<Vec<_>, _>>())
                .map_err(|error| read_error("client certificate", cert_file, error))?;
            if certs.is_empty() {
                return Err(read_error(
                    "client certificate",
                    cert_file,
                    "no certificate found in the file",
                ));
            }
            let key = PrivateKeyDer::from_pem_file(key_file)
                .map_err(|error| read_error("client key", key_file, error))?;
            builder.with_client_auth_cert(certs, key).map_err(|error| {
                Error::Tls(format!(
                    "the client certificate and key cannot be used: {error}"
                ))
            })
        }
        (None, None) => Ok(builder.with_no_client_auth()),
        _ => Err(Error::Config(
            "a client certificate needs both the certificate file and the key file".into(),
        )),
    }
}

/// The certificate authorities to trust: the configured file, or the
/// system's store.
fn roots(tls: &TlsConfig) -> Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    match &tls.ca_file {
        Some(ca_file) => {
            let certs = CertificateDer::pem_file_iter(ca_file)
                .and_then(|certs| certs.collect::<std::result::Result<Vec<_>, _>>())
                .map_err(|error| read_error("CA certificate", ca_file, error))?;
            let (added, _) = store.add_parsable_certificates(certs);
            if added == 0 {
                return Err(read_error(
                    "CA certificate",
                    ca_file,
                    "no certificate found in the file",
                ));
            }
        }
        None => {
            let native = rustls_native_certs::load_native_certs();
            let (added, _) = store.add_parsable_certificates(native.certs);
            if added == 0 {
                return Err(Error::Tls(
                    "the system has no trusted certificate authorities; choose a CA file".into(),
                ));
            }
        }
    }
    Ok(store)
}

/// `verify-ca`: the chain must lead to a trusted authority; the host name
/// is not compared.
#[derive(Debug)]
struct AnyHostName(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for AnyHostName {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            // The chain is checked before the name, so reaching a name
            // error means the chain is good.
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// `prefer` / `require`: any certificate is accepted. The handshake
/// signature is still checked, so the peer holds the key of the certificate
/// it presents.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    /// The handshake of `config` with Valkey's TLS port, as `name`.
    fn handshake(config: ClientConfig, name: &str) -> std::result::Result<(), String> {
        let text = |error: &dyn std::fmt::Display| error.to_string();
        let tcp = std::net::TcpStream::connect(("127.0.0.1", testing::REDIS_TLS_PORT))
            .map_err(|e| text(&e))?;
        tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .map_err(|e| text(&e))?;
        let name = ServerName::try_from(name.to_string()).map_err(|e| text(&e))?;
        let connection =
            rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| text(&e))?;
        let mut stream = rustls::StreamOwned::new(connection, tcp);
        while stream.conn.is_handshaking() {
            stream
                .conn
                .complete_io(&mut stream.sock)
                .map_err(|e| text(&e))?;
        }
        Ok(())
    }

    fn settings(mode: TlsMode, ca: &str) -> TlsConfig {
        TlsConfig {
            mode,
            ca_file: Some(testing::generated(&format!("tls/{ca}"))),
            ..TlsConfig::default()
        }
    }

    /// The shared configuration against a server whose TLS is not
    /// PostgreSQL's (Valkey, `kerno-redis`, K90): verify-full takes the test
    /// CA's certificate by its name and refuses a wrong CA and a wrong name;
    /// verify-ca takes a wrong name but not a wrong CA; require takes both.
    #[test]
    fn the_shared_config_checks_what_each_level_promises_on_redis() {
        if !testing::redis_targets()
            .iter()
            .any(|target| target.name == "kerno-redis")
        {
            return;
        }
        let config = |mode, ca| client_config(&settings(mode, ca)).unwrap();
        handshake(config(TlsMode::VerifyFull, "ca.crt"), "localhost").unwrap();
        let wrong_ca = handshake(config(TlsMode::VerifyFull, "wrong-ca.crt"), "localhost");
        assert!(
            wrong_ca
                .as_ref()
                .is_err_and(|e| e.contains("UnknownIssuer")),
            "{wrong_ca:?}"
        );
        let wrong_name = handshake(config(TlsMode::VerifyFull, "ca.crt"), "kerno-redis");
        assert!(
            wrong_name
                .as_ref()
                .is_err_and(|e| e.contains("not valid for name")),
            "{wrong_name:?}"
        );
        handshake(config(TlsMode::VerifyCa, "ca.crt"), "kerno-redis").unwrap();
        let wrong_ca = handshake(config(TlsMode::VerifyCa, "wrong-ca.crt"), "localhost");
        assert!(wrong_ca.is_err(), "{wrong_ca:?}");
        handshake(config(TlsMode::Require, "wrong-ca.crt"), "kerno-redis").unwrap();
    }
}
