use crate::{
    client::{config::Config, TrustConfig},
    error::IoErrorKind,
    Error,
};
use futures_util::io::{AsyncRead, AsyncWrite};
use std::{
    fs, io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::SystemTime,
};
use tokio_rustls::{
    rustls::{
        client::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
            WantsTransparencyPolicyOrClientCert,
        },
        Certificate, CertificateError, ClientConfig, ConfigBuilder, DigitallySignedStruct, Error as RustlsError,
        PrivateKey, RootCertStore, ServerName, WantsVerifier,
    },
    TlsConnector,
};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use tracing::{event, Level};

impl From<tokio_rustls::rustls::Error> for Error {
    fn from(e: tokio_rustls::rustls::Error) -> Self {
        crate::Error::Tls(e.to_string())
    }
}

pub(crate) struct TlsStream<S: AsyncRead + AsyncWrite + Unpin + Send>(
    Compat<tokio_rustls::client::TlsStream<Compat<S>>>,
);

struct NoCertVerifier;

impl ServerCertVerifier for NoCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &Certificate,
        _intermediates: &[Certificate],
        _server_name: &ServerName,
        _scts: &mut dyn Iterator<Item = &[u8]>,
        _ocsp_response: &[u8],
        _now: SystemTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &Certificate,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }
}

// GoGoSql patch: a caller-supplied check of the end-entity certificate (e.g. a pinned
// fingerprint). The handshake signatures keep rustls' default verification.
struct CheckedCertVerifier(crate::client::ServerCertificateCheck);

impl ServerCertVerifier for CheckedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &Certificate,
        _intermediates: &[Certificate],
        _server_name: &ServerName,
        _scts: &mut dyn Iterator<Item = &[u8]>,
        _ocsp_response: &[u8],
        _now: SystemTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        // An invalid certificate, not a general failure: the caller must tell it apart.
        (self.0)(&end_entity.0)
            .map(|()| ServerCertVerified::assertion())
            .map_err(|reason| {
                RustlsError::InvalidCertificate(CertificateError::Other(Arc::new(
                    io::Error::other(reason),
                )))
            })
    }
}

// GoGoSql patch: send the client certificate when one is configured.
fn finish_client_auth(
    config: &Config,
    builder: ConfigBuilder<ClientConfig, WantsTransparencyPolicyOrClientCert>,
) -> crate::Result<ClientConfig> {
    match &config.tls_extras.client_auth {
        Some((chain, key)) => Ok(builder.with_client_auth_cert(
            chain.iter().cloned().map(Certificate).collect(),
            PrivateKey(key.clone()),
        )?),
        None => Ok(builder.with_no_client_auth()),
    }
}

// GoGoSql patch: a refused server certificate is reported as such, so the caller never
// retries the login without TLS against an endpoint that failed its identity check.
fn handshake_error(error: io::Error) -> Error {
    let rejected = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<RustlsError>())
        .and_then(|e| match e {
            RustlsError::InvalidCertificate(CertificateError::Other(reason)) => {
                Some(reason.to_string())
            }
            RustlsError::InvalidCertificate(_) => Some(e.to_string()),
            _ => None,
        });
    match rejected {
        Some(message) => Error::TlsHandshake {
            server_requires: false,
            certificate_rejected: true,
            message,
        },
        None => error.into(),
    }
}

fn get_server_name(config: &Config) -> crate::Result<ServerName> {
    match (ServerName::try_from(config.get_host()), &config.trust) {
        (Ok(sn), _) => Ok(sn),
        (Err(_), _) if config.tls_extras.server_check.is_some() => {
            Ok(ServerName::try_from("placeholder.domain.com").unwrap())
        }
        (Err(_), TrustConfig::TrustAll) => {
            Ok(ServerName::try_from("placeholder.domain.com").unwrap())
        }
        (Err(e), _) => Err(crate::Error::Tls(e.to_string())),
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> TlsStream<S> {
    pub(super) async fn new(config: &Config, stream: S) -> crate::Result<Self> {
        event!(Level::INFO, "Performing a TLS handshake");

        let builder = ClientConfig::builder().with_safe_defaults();

        let mut client_config = match &config.trust {
            TrustConfig::CaCertificateLocation(path) => {
                if let Ok(buf) = fs::read(path) {
                    let cert = match path.extension() {
                            Some(ext)
                            if ext.to_ascii_lowercase() == "pem"
                                || ext.to_ascii_lowercase() == "crt" =>
                                {
                                    let pem_cert = rustls_pemfile::certs(&mut buf.as_slice())?;
                                    if pem_cert.len() != 1 {
                                        return Err(crate::Error::Io {
                                            kind: IoErrorKind::InvalidInput,
                                            message: format!("Certificate file {} contain 0 or more than 1 certs", path.to_string_lossy()),
                                        });
                                    }

                                    Certificate(pem_cert.into_iter().next().unwrap())
                                }
                            Some(ext) if ext.to_ascii_lowercase() == "der" => {
                                Certificate(buf)
                            }
                            Some(_) | None => return Err(crate::Error::Io {
                                kind: IoErrorKind::InvalidInput,
                                message: "Provided CA certificate with unsupported file-extension! Supported types are pem, crt and der.".to_string(),
                            }),
                        };
                    let mut cert_store = RootCertStore::empty();
                    cert_store.add(&cert)?;
                    finish_client_auth(config, builder.with_root_certificates(cert_store))?
                } else {
                    return Err(Error::Io {
                        kind: IoErrorKind::InvalidData,
                        message: "Could not read provided CA certificate!".to_string(),
                    });
                }
            }
            TrustConfig::TrustAll => {
                event!(
                    Level::WARN,
                    "Trusting the server certificate without validation."
                );
                let mut client_config =
                    finish_client_auth(config, builder.with_root_certificates(RootCertStore::empty()))?;
                client_config
                    .dangerous()
                    .set_certificate_verifier(Arc::new(NoCertVerifier {}));
                // config.enable_sni = false;
                client_config
            }
            TrustConfig::Default => {
                event!(Level::INFO, "Using default trust configuration.");
                if config.tls_extras.server_check.is_some() {
                    // GoGoSql patch: the check replaces the roots, which may be absent.
                    finish_client_auth(config, builder.with_root_certificates(RootCertStore::empty()))?
                } else {
                    finish_client_auth(config, builder.with_native_roots()?)?
                }
            }
        };

        if let Some(check) = &config.tls_extras.server_check {
            client_config
                .dangerous()
                .set_certificate_verifier(Arc::new(CheckedCertVerifier(check.clone())));
        }

        let connector = TlsConnector::from(Arc::new(client_config));

        let tls_stream = connector
            .connect(get_server_name(config)?, stream.compat())
            .await
            .map_err(handshake_error)?;

        Ok(TlsStream(tls_stream.compat()))
    }

    pub(crate) fn get_mut(&mut self) -> &mut S {
        self.0.get_mut().get_mut().0.get_mut()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncRead for TlsStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncWrite for TlsStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let inner = Pin::get_mut(self);
        Pin::new(&mut inner.0).poll_close(cx)
    }
}

trait ConfigBuilderExt {
    fn with_native_roots(
        self,
    ) -> crate::Result<ConfigBuilder<ClientConfig, WantsTransparencyPolicyOrClientCert>>;
}

impl ConfigBuilderExt for ConfigBuilder<ClientConfig, WantsVerifier> {
    // GoGoSql patch: a system without root certificates is an error, never a panic.
    fn with_native_roots(
        self,
    ) -> crate::Result<ConfigBuilder<ClientConfig, WantsTransparencyPolicyOrClientCert>> {
        let mut roots = RootCertStore::empty();
        let mut valid_count = 0;
        let mut invalid_count = 0;

        let native = rustls_native_certs::load_native_certs().map_err(|e| {
            crate::Error::Tls(format!("could not load the system root certificates: {e}"))
        })?;
        for cert in native {
            let cert = Certificate(cert.0);
            match roots.add(&cert) {
                Ok(_) => valid_count += 1,
                Err(err) => {
                    tracing::event!(Level::TRACE, "invalid cert der {:?}", cert.0);
                    tracing::event!(Level::DEBUG, "certificate parsing failed: {:?}", err);
                    invalid_count += 1
                }
            }
        }
        tracing::event!(
            Level::TRACE,
            "with_native_roots processed {} valid and {} invalid certs",
            valid_count,
            invalid_count
        );
        if roots.is_empty() {
            return Err(crate::Error::Tls(
                "no system root certificates were found; set a CA file or pin the certificate"
                    .into(),
            ));
        }

        Ok(self.with_root_certificates(roots))
    }
}

#[cfg(test)]
mod gogosql_tests {
    use super::*;

    fn rejected(error: RustlsError) -> Option<(bool, String)> {
        match handshake_error(io::Error::new(io::ErrorKind::InvalidData, error)) {
            Error::TlsHandshake {
                certificate_rejected,
                message,
                ..
            } => Some((certificate_rejected, message)),
            _ => None,
        }
    }

    #[test]
    fn a_refused_certificate_is_told_apart() {
        let pin = RustlsError::InvalidCertificate(CertificateError::Other(Arc::new(
            io::Error::other("fingerprint mismatch"),
        )));
        assert_eq!(rejected(pin), Some((true, "fingerprint mismatch".into())));
        let chain = rejected(RustlsError::InvalidCertificate(CertificateError::UnknownIssuer));
        assert!(matches!(chain, Some((true, _))));
        assert_eq!(rejected(RustlsError::HandshakeNotComplete), None);
    }
}
