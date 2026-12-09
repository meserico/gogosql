//! TLS for PostgreSQL connections: one builder for every mode, with the connection's TLS files
//! applied on top. native-tls takes a client key only as PKCS#8 PEM, so PKCS#1 (`BEGIN RSA
//! PRIVATE KEY`) and SEC1 (`BEGIN EC PRIVATE KEY`) keys are wrapped into PKCS#8 here, and the key
//! may also sit in the certificate file itself.

use crate::SslMode;
use crate::errors::{TlsFailure, tls_failure};
use gogosql_abstractions::connection_options::{SSL_CA_FILE, SSL_CERT_FILE, SSL_KEY_FILE};
use gogosql_abstractions::{ConnectionDescriptor, GgsResult};
use postgres_native_tls::MakeTlsConnector;

/// The TLS files of a connection, as paths; empty when not set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsFiles {
    /// A CA certificate the server's chain must lead to (added to the system roots).
    pub ca: String,
    /// The client certificate (PEM), possibly with its key in the same file.
    pub cert: String,
    /// The client key (PEM: PKCS#8, PKCS#1 or SEC1); empty when it is in `cert`.
    pub key: String,
}

impl TlsFiles {
    pub fn from_descriptor(descriptor: &ConnectionDescriptor) -> Self {
        let get = |key: &str| descriptor.parameter(key, "").trim().to_string();
        Self {
            ca: get(SSL_CA_FILE),
            cert: get(SSL_CERT_FILE),
            key: get(SSL_KEY_FILE),
        }
    }
}

/// What the certificate check covers: the chain, and the host name it was issued for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertificateChecks {
    pub chain: bool,
    pub host_name: bool,
}

/// The checks a mode makes. Prefer and Require encrypt without judging the certificate, as
/// libpq's `sslmode=require` does, unless a CA file is set: then, as libpq does once a root
/// certificate is given, the chain must lead to it (the host name is not checked). VerifyCa always
/// checks the chain against the system roots and the CA file, and VerifyFull also the host name.
pub fn certificate_checks(mode: SslMode, has_ca_file: bool) -> CertificateChecks {
    match mode {
        SslMode::Prefer | SslMode::Require | SslMode::Disable => CertificateChecks {
            chain: has_ca_file,
            host_name: false,
        },
        SslMode::VerifyCa => CertificateChecks {
            chain: true,
            host_name: false,
        },
        SslMode::VerifyFull => CertificateChecks {
            chain: true,
            host_name: true,
        },
    }
}

/// Builds the TLS connector a mode needs (see [`certificate_checks`]).
pub fn tls_connector(mode: SslMode, files: &TlsFiles) -> GgsResult<MakeTlsConnector> {
    let mut builder = native_tls::TlsConnector::builder();
    let checks = certificate_checks(mode, !files.ca.is_empty());
    builder
        .danger_accept_invalid_certs(!checks.chain)
        .danger_accept_invalid_hostnames(!checks.host_name);
    if !files.ca.is_empty() {
        let certificate = native_tls::Certificate::from_pem(&read(&files.ca)?)
            .map_err(|e| tls_failure(TlsFailure::CaInvalid, &files.ca, e.to_string()))?;
        builder.add_root_certificate(certificate);
    }
    if !files.cert.is_empty() {
        let cert_pem = read(&files.cert)?;
        let key_pem = if files.key.is_empty() {
            None
        } else {
            Some(read(&files.key)?)
        };
        let (chain, key) = client_identity_pem(&cert_pem, key_pem.as_deref())?;
        let identity = native_tls::Identity::from_pkcs8(chain.as_bytes(), key.as_bytes())
            .map_err(|e| tls_failure(TlsFailure::IdentityRefused, &files.cert, e.to_string()))?;
        builder.identity(identity);
    }
    let connector = builder
        .build()
        .map_err(|e| tls_failure(TlsFailure::InitFailed, "", e.to_string()))?;
    Ok(MakeTlsConnector::new(connector))
}

fn read(path: &str) -> GgsResult<Vec<u8>> {
    std::fs::read(path).map_err(|e| tls_failure(TlsFailure::FileUnreadable, path, e.to_string()))
}

/// The certificate chain and the key as PEM native-tls accepts (certificates, then a PKCS#8
/// key), from a certificate file and an optional separate key file.
pub fn client_identity_pem(cert_pem: &[u8], key_pem: Option<&[u8]>) -> GgsResult<(String, String)> {
    let parse = |pem: &[u8]| {
        rustls_pemfile::read_all(&mut &pem[..])
            .map_err(|e| tls_failure(TlsFailure::PemUnreadable, "", e.to_string()))
    };
    let mut chain = String::new();
    let mut key = None;
    let items = parse(cert_pem)?
        .into_iter()
        .chain(key_pem.map(parse).transpose()?.into_iter().flatten());
    for item in items {
        match item {
            rustls_pemfile::Item::X509Certificate(der) => {
                chain.push_str(&pem_block("CERTIFICATE", &der))
            }
            rustls_pemfile::Item::PKCS8Key(der) if key.is_none() => key = Some(der),
            rustls_pemfile::Item::RSAKey(der) if key.is_none() => {
                key = Some(pkcs8_from_pkcs1(&der))
            }
            rustls_pemfile::Item::ECKey(der) if key.is_none() => key = Some(pkcs8_from_sec1(&der)?),
            _ => {}
        }
    }
    if chain.is_empty() {
        return Err(tls_failure(
            TlsFailure::NoCertificate,
            "",
            "no certificate in the client certificate file",
        ));
    }
    let key = key.ok_or_else(|| {
        tls_failure(
            TlsFailure::NoKey,
            "",
            "no unencrypted private key in the key or certificate file",
        )
    })?;
    Ok((chain, pem_block("PRIVATE KEY", &key)))
}

fn pem_block(label: &str, der: &[u8]) -> String {
    use base64::Engine;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

// ---- PKCS#8 wrapping (RFC 5208), with the few DER pieces it needs ----------------------------

/// rsaEncryption, 1.2.840.113549.1.1.1.
const RSA_ENCRYPTION: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
/// id-ecPublicKey, 1.2.840.10045.2.1.
const EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes: Vec<u8> = len
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
    out.extend_from_slice(content);
    out
}

/// PrivateKeyInfo { version 0, algorithm, privateKey OCTET STRING }.
fn private_key_info(algorithm: &[u8], key: &[u8]) -> Vec<u8> {
    let mut content = der(0x02, &[0]);
    content.extend(der(0x30, algorithm));
    content.extend(der(0x04, key));
    der(0x30, &content)
}

pub fn pkcs8_from_pkcs1(pkcs1: &[u8]) -> Vec<u8> {
    let mut algorithm = der(0x06, RSA_ENCRYPTION);
    algorithm.extend_from_slice(&[0x05, 0x00]);
    private_key_info(&algorithm, pkcs1)
}

/// A SEC1 key names its curve in its `[0] parameters`, which PKCS#8 carries in the algorithm.
pub fn pkcs8_from_sec1(sec1: &[u8]) -> GgsResult<Vec<u8>> {
    let refused = || {
        tls_failure(
            TlsFailure::EcKeyInvalid,
            "",
            "EC private key without a named curve",
        )
    };
    let (tag, body, _) = read_tlv(sec1).ok_or_else(refused)?;
    if tag != 0x30 {
        return Err(refused());
    }
    let mut rest = body;
    let mut curve = None;
    while let Some((tag, content, next)) = read_tlv(rest) {
        if tag == 0xA0 {
            curve = Some(content);
        }
        rest = next;
    }
    let curve = curve.ok_or_else(refused)?;
    let mut algorithm = der(0x06, EC_PUBLIC_KEY);
    algorithm.extend_from_slice(curve);
    Ok(private_key_info(&algorithm, sec1))
}

/// One DER element: its tag, its content and what follows it.
fn read_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *data.first()?;
    let first = *data.get(1)?;
    let (len, header) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > std::mem::size_of::<usize>() {
            return None;
        }
        let len = data
            .get(2..2 + count)?
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, 2 + count)
    };
    let end = header.checked_add(len)?;
    Some((tag, data.get(header..end)?, data.get(end..)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ca_file_makes_require_and_prefer_check_the_chain() {
        let none = CertificateChecks {
            chain: false,
            host_name: false,
        };
        let chain = CertificateChecks {
            chain: true,
            host_name: false,
        };
        assert_eq!(certificate_checks(SslMode::Require, false), none);
        assert_eq!(certificate_checks(SslMode::Prefer, false), none);
        assert_eq!(certificate_checks(SslMode::Require, true), chain);
        assert_eq!(certificate_checks(SslMode::Prefer, true), chain);
        assert_eq!(certificate_checks(SslMode::VerifyCa, false), chain);
        assert!(certificate_checks(SslMode::VerifyFull, false).host_name);
    }

    #[test]
    fn tls_failures_carry_a_code() {
        let error = read("/nonexistent/ca.pem").unwrap_err();
        assert!(format!("{error:?}").contains("GGS-PG-0007"));
        let error = client_identity_pem(b"", None).unwrap_err();
        assert!(format!("{error:?}").contains("GGS-PG-0012"));
    }

    #[test]
    fn der_lengths_use_the_long_form_past_127() {
        assert_eq!(der(0x04, &[1, 2]), vec![0x04, 2, 1, 2]);
        let long = der(0x04, &[0; 300]);
        assert_eq!(&long[..4], &[0x04, 0x82, 0x01, 0x2C]);
        let (tag, content, rest) = read_tlv(&long).unwrap();
        assert_eq!((tag, content.len(), rest.len()), (0x04, 300, 0));
    }

    #[test]
    fn a_pkcs1_key_is_wrapped_with_the_rsa_algorithm() {
        let wrapped = pkcs8_from_pkcs1(&[0x30, 0x00]);
        let (tag, body, _) = read_tlv(&wrapped).unwrap();
        assert_eq!(tag, 0x30);
        let (_, version, rest) = read_tlv(body).unwrap();
        assert_eq!(version, &[0]);
        let (_, algorithm, rest) = read_tlv(rest).unwrap();
        assert_eq!(read_tlv(algorithm).unwrap().1, RSA_ENCRYPTION);
        assert_eq!(read_tlv(rest).unwrap().1, &[0x30, 0x00]);
    }

    #[test]
    fn a_sec1_key_carries_its_curve_into_the_algorithm() {
        // ECPrivateKey { 1, OCTET STRING, [0] prime256v1 }
        let p256 = der(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]);
        let mut content = der(0x02, &[1]);
        content.extend(der(0x04, &[7; 32]));
        content.extend(der(0xA0, &p256));
        let sec1 = der(0x30, &content);
        let wrapped = pkcs8_from_sec1(&sec1).unwrap();
        let (_, body, _) = read_tlv(&wrapped).unwrap();
        let (_, _, rest) = read_tlv(body).unwrap();
        let (_, algorithm, _) = read_tlv(rest).unwrap();
        let (_, oid, curve) = read_tlv(algorithm).unwrap();
        assert_eq!(oid, EC_PUBLIC_KEY);
        assert_eq!(curve, &p256[..]);
        assert!(pkcs8_from_sec1(&der(0x30, &der(0x02, &[1]))).is_err());
    }

    #[test]
    fn the_key_may_sit_in_the_certificate_file() {
        let cert = pem_block("CERTIFICATE", &[0x30, 0x00]);
        let key = pem_block("RSA PRIVATE KEY", &[0x30, 0x00]);
        let both = format!("{cert}{key}");
        let (chain, pkcs8) = client_identity_pem(both.as_bytes(), None).unwrap();
        assert_eq!(chain, cert);
        assert!(pkcs8.starts_with("-----BEGIN PRIVATE KEY-----"));
        let (_, separate) = client_identity_pem(cert.as_bytes(), Some(key.as_bytes())).unwrap();
        assert_eq!(separate, pkcs8);
        assert!(client_identity_pem(cert.as_bytes(), None).is_err());
    }
}
