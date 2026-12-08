//! Certificates for SQL Server: the TLS client certificate (PEM or PKCS#12), server-certificate
//! pinning by SHA-256 fingerprint, and Microsoft Entra ID service-principal sign-in with a
//! certificate (OAuth 2.0 client-credentials flow with a signed JWT assertion), whose access
//! token is then handed to tiberius as `AuthMethod::AADToken`.

use crate::driver::configuration_error;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use gogosql_abstractions::GgsResult;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;

/// The longest lifetime an answer is believed: the authority is configurable, and an absurd
/// `expires_in` must neither overflow the clock nor keep a token past any real lifetime.
const MAX_TOKEN_LIFETIME_SECS: u64 = 24 * 60 * 60;

/// When a token living `lifetime` seconds from `now` expires, capped at a day.
fn token_expiry(now: std::time::Instant, lifetime: u64) -> std::time::Instant {
    let lifetime = std::time::Duration::from_secs(lifetime.min(MAX_TOKEN_LIFETIME_SECS));
    now.checked_add(lifetime).unwrap_or(now)
}

/// The scope of an Azure SQL access token.
pub const AZURE_SQL_SCOPE: &str = "https://database.windows.net/.default";
/// The default Entra ID authority host (public cloud).
pub const DEFAULT_AUTHORITY: &str = "https://login.microsoftonline.com";

/// A certificate chain (DER, leaf first) and its private key (DER).
#[derive(Clone)]
pub struct Identity {
    pub chain: Vec<Vec<u8>>,
    pub key: PrivateKeyDer,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("certificates", &self.chain.len())
            .finish_non_exhaustive()
    }
}

/// A private key in one of the DER encodings rustls and ring take.
#[derive(Clone, PartialEq, Eq)]
pub enum PrivateKeyDer {
    Pkcs8(Vec<u8>),
    Pkcs1(Vec<u8>),
    Sec1(Vec<u8>),
}

impl PrivateKeyDer {
    pub fn der(&self) -> &[u8] {
        match self {
            Self::Pkcs8(d) | Self::Pkcs1(d) | Self::Sec1(d) => d,
        }
    }
}

fn is_pkcs12(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pfx") || e.eq_ignore_ascii_case("p12"))
}

fn read(path: &str, what: &str) -> GgsResult<Vec<u8>> {
    std::fs::read(path)
        .map_err(|e| configuration_error(format!("The {what} '{path}' cannot be read: {e}")))
}

/// Loads a certificate and key: a `.pfx`/`.p12` file opened with `password`, or PEM files (the
/// key may be in the certificate file itself when `key_path` is empty).
pub fn load_identity(cert_path: &str, key_path: &str, password: &str) -> GgsResult<Identity> {
    if is_pkcs12(cert_path) {
        return identity_from_pkcs12(&read(cert_path, "certificate file")?, password);
    }
    let mut pem = read(cert_path, "certificate file")?;
    if !key_path.trim().is_empty() && key_path.trim() != cert_path.trim() {
        pem.push(b'\n');
        pem.extend(read(key_path.trim(), "key file")?);
    }
    identity_from_pem(&pem)
}

pub fn identity_from_pkcs12(data: &[u8], password: &str) -> GgsResult<Identity> {
    let store = p12_keystore::KeyStore::from_pkcs12(data, password).map_err(|e| {
        configuration_error(format!(
            "The PKCS#12 file cannot be opened (wrong password?): {e}"
        ))
    })?;
    let (_, chain) = store.private_key_chain().ok_or_else(|| {
        configuration_error("The PKCS#12 file holds no private key with its certificate.")
    })?;
    if chain.chain().is_empty() {
        return Err(configuration_error(
            "The PKCS#12 file holds no certificate for its key.",
        ));
    }
    Ok(Identity {
        chain: chain.chain().iter().map(|c| c.as_der().to_vec()).collect(),
        key: PrivateKeyDer::Pkcs8(chain.key().to_vec()),
    })
}

pub fn identity_from_pem(pem: &[u8]) -> GgsResult<Identity> {
    let items = rustls_pemfile::read_all(&mut &pem[..])
        .map_err(|e| configuration_error(format!("The PEM data cannot be read: {e}")))?;
    let mut chain = Vec::new();
    let mut key = None;
    for item in items {
        match item {
            rustls_pemfile::Item::X509Certificate(der) => chain.push(der),
            rustls_pemfile::Item::PKCS8Key(der) if key.is_none() => {
                key = Some(PrivateKeyDer::Pkcs8(der))
            }
            rustls_pemfile::Item::RSAKey(der) if key.is_none() => {
                key = Some(PrivateKeyDer::Pkcs1(der))
            }
            rustls_pemfile::Item::ECKey(der) if key.is_none() => {
                key = Some(PrivateKeyDer::Sec1(der))
            }
            _ => {}
        }
    }
    if chain.is_empty() {
        return Err(configuration_error(
            "No certificate was found in the PEM data.",
        ));
    }
    let key = key.ok_or_else(|| {
        configuration_error(
            "No unencrypted private key was found (an encrypted key needs a .pfx/.p12 file).",
        )
    })?;
    Ok(Identity { chain, key })
}

// ---- pinning --------------------------------------------------------------------------------

pub fn sha256(der: &[u8]) -> [u8; 32] {
    Sha256::digest(der).into()
}

/// `AB:CD:…`, the way certificate viewers show a fingerprint.
pub fn format_fingerprint(fingerprint: &[u8]) -> String {
    fingerprint
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Reads a SHA-256 fingerprint written in hex, with or without `:`, spaces or `-`, in any case.
pub fn parse_fingerprint(text: &str) -> GgsResult<[u8; 32]> {
    let hex: String = text
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-' | '\t'))
        .collect();
    let invalid = || {
        configuration_error(format!(
            "'{text}' is not a SHA-256 fingerprint (64 hexadecimal digits)."
        ))
    };
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(invalid());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(out)
}

/// The SHA-256 fingerprint of the first certificate of a PEM or DER file.
pub fn certificate_file_fingerprint(path: &str) -> GgsResult<[u8; 32]> {
    let data = read(path, "certificate file")?;
    let der = rustls_pemfile::certs(&mut &data[..])
        .ok()
        .and_then(|certs| certs.into_iter().next())
        .unwrap_or(data);
    Ok(sha256(&der))
}

/// The check that accepts only the server certificate with this fingerprint.
pub fn pin_check(expected: [u8; 32]) -> tiberius::ServerCertificateCheck {
    Arc::new(move |der: &[u8]| {
        let actual = sha256(der);
        if actual == expected {
            Ok(())
        } else {
            Err(format!(
                "the server certificate's SHA-256 fingerprint {} does not match the pinned {}",
                format_fingerprint(&actual),
                format_fingerprint(&expected)
            ))
        }
    })
}

// ---- Entra ID -------------------------------------------------------------------------------

/// The authority as given, refused unless it is an `https://` address: the signed client
/// assertion it receives can be replayed for its lifetime, so it never travels in clear text.
pub fn checked_authority(authority: &str) -> GgsResult<String> {
    let authority = authority.trim();
    if authority
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    {
        Ok(authority.to_string())
    } else {
        Err(gogosql_abstractions::GgsError::detailed(
            gogosql_abstractions::ErrorDetail::new("Error_MssqlEntraAuthorityNotHttps")
                .arg(authority)
                .code("GGS-MSSQL-0005")
                .technical(format!("the Entra ID authority {authority:?} is not https")),
        ))
    }
}

pub fn token_endpoint(authority: &str, tenant: &str) -> String {
    format!(
        "{}/{}/oauth2/v2.0/token",
        authority.trim().trim_end_matches('/'),
        tenant.trim()
    )
}

fn b64(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

/// The signed client assertion (RFC 7523) Entra ID takes in place of a client secret: RS256,
/// with the certificate's SHA-256 thumbprint (`x5t#S256`) and SHA-1 thumbprint (`x5t`) in the
/// header so Entra finds the uploaded certificate.
pub fn client_assertion(
    identity: &Identity,
    client_id: &str,
    audience: &str,
    now_unix: u64,
    jti: &str,
) -> GgsResult<String> {
    let leaf = &identity.chain[0];
    let header = serde_json::json!({
        "alg": "RS256",
        "typ": "JWT",
        "x5t": b64(&sha1(leaf)),
        "x5t#S256": b64(&sha256(leaf)),
    });
    let claims = serde_json::json!({
        "aud": audience,
        "iss": client_id,
        "sub": client_id,
        "jti": jti,
        "nbf": now_unix,
        "iat": now_unix,
        "exp": now_unix + 600,
    });
    let signing_input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let key = match &identity.key {
        PrivateKeyDer::Pkcs8(d) => ring::signature::RsaKeyPair::from_pkcs8(d),
        PrivateKeyDer::Pkcs1(d) => ring::signature::RsaKeyPair::from_der(d),
        PrivateKeyDer::Sec1(_) => {
            return Err(configuration_error(
                "Entra ID certificate credentials need an RSA key.",
            ));
        }
    }
    .map_err(|e| configuration_error(format!("The RSA key cannot be used: {e}")))?;
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(
        &ring::signature::RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        signing_input.as_bytes(),
        &mut signature,
    )
    .map_err(|_| configuration_error("Signing the Entra ID assertion failed."))?;
    Ok(format!("{signing_input}.{}", b64(&signature)))
}

fn sha1(data: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data)
        .as_ref()
        .to_vec()
}

/// The form posted to the token endpoint.
pub fn token_request(client_id: &str, assertion: &str) -> Vec<(&'static str, String)> {
    vec![
        ("grant_type", "client_credentials".into()),
        ("client_id", client_id.into()),
        ("scope", AZURE_SQL_SCOPE.into()),
        (
            "client_assertion_type",
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer".into(),
        ),
        ("client_assertion", assertion.into()),
    ]
}

/// How long Entra's token request may take; matches the TDS connect timeout.
const TOKEN_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The lifetime assumed when Entra's answer leaves `expires_in` out.
const DEFAULT_TOKEN_LIFETIME_SECS: u64 = 3600;

/// An Entra access token and the moment it stops being accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessToken {
    pub token: String,
    pub expires_at: std::time::Instant,
}

impl AccessToken {
    /// Still usable for a login at `now` with `margin` to spare.
    pub fn fresh_at(&self, now: std::time::Instant, margin: std::time::Duration) -> bool {
        now + margin < self.expires_at
    }
}

/// Reads the access token, or Entra's error, from the token endpoint's JSON answer received at
/// `now`.
pub fn read_token_response(
    body: &serde_json::Value,
    now: std::time::Instant,
) -> GgsResult<AccessToken> {
    if let Some(token) = body.get("access_token").and_then(|t| t.as_str()) {
        // `expires_in` is a number of seconds, sent as a number or as a string.
        let lifetime = body
            .get("expires_in")
            .and_then(|e| e.as_u64().or_else(|| e.as_str()?.trim().parse().ok()))
            .unwrap_or(DEFAULT_TOKEN_LIFETIME_SECS);
        return Ok(AccessToken {
            token: token.to_string(),
            expires_at: token_expiry(now, lifetime),
        });
    }
    let error = body
        .get("error_description")
        .or_else(|| body.get("error"))
        .and_then(|e| e.as_str())
        .unwrap_or("no access token in the answer");
    Err(configuration_error(format!(
        "Microsoft Entra ID refused the sign-in: {error}"
    )))
}

/// Signs in the service principal and returns an access token for Azure SQL. The request gives
/// up after [`TOKEN_REQUEST_TIMEOUT`]; `cancel` is checked before it is sent and after it ends.
pub fn acquire_token(
    identity: &Identity,
    authority: &str,
    tenant: &str,
    client_id: &str,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<AccessToken> {
    if tenant.trim().is_empty() || client_id.trim().is_empty() {
        return Err(configuration_error(
            "Entra ID sign-in needs the tenant id and the application (client) id.",
        ));
    }
    let endpoint = token_endpoint(authority, tenant);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let jti = uuid::Uuid::new_v4().to_string();
    let assertion = client_assertion(identity, client_id.trim(), &endpoint, now, &jti)?;
    let form = token_request(client_id.trim(), &assertion);
    cancel.check()?;
    let mut response = ureq::post(&endpoint)
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(TOKEN_REQUEST_TIMEOUT))
        .build()
        .send_form(form.iter().map(|(k, v)| (*k, v.as_str())))
        .map_err(|e| configuration_error(format!("Entra ID cannot be reached: {e}")))?;
    let body: serde_json::Value = response
        .body_mut()
        .read_json()
        .map_err(|e| configuration_error(format!("Entra ID's answer cannot be read: {e}")))?;
    cancel.check()?;
    read_token_response(&body, std::time::Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entra_authority_must_be_https() {
        assert!(checked_authority(" https://login.microsoftonline.com ").is_ok());
        assert!(checked_authority("HTTPS://login.example").is_ok());
        assert!(checked_authority("http://login.example").is_err());
        assert!(checked_authority("login.example").is_err());
        assert!(checked_authority("").is_err());
    }

    #[test]
    fn fingerprints_parse_in_any_common_spelling() {
        let fp = sha256(b"certificate");
        let text = format_fingerprint(&fp);
        assert_eq!(parse_fingerprint(&text).unwrap(), fp);
        assert_eq!(
            parse_fingerprint(&text.replace(':', "").to_lowercase()).unwrap(),
            fp
        );
        assert_eq!(parse_fingerprint(&text.replace(':', " ")).unwrap(), fp);
        assert!(parse_fingerprint("AB:CD").is_err());
        assert!(parse_fingerprint(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn the_pin_accepts_only_its_certificate() {
        let check = pin_check(sha256(b"right"));
        assert!(check(b"right").is_ok());
        let err = check(b"wrong").unwrap_err();
        assert!(err.contains("does not match"), "{err}");
    }

    #[test]
    fn the_token_answer_gives_the_token_or_the_reason() {
        let now = std::time::Instant::now();
        let ok =
            serde_json::json!({"token_type": "Bearer", "access_token": "abc", "expires_in": 600});
        let token = read_token_response(&ok, now).unwrap();
        assert_eq!(token.token, "abc");
        assert_eq!(token.expires_at, now + std::time::Duration::from_secs(600));
        let text = serde_json::json!({"access_token": "abc", "expires_in": "120"});
        assert_eq!(
            read_token_response(&text, now).unwrap().expires_at,
            now + std::time::Duration::from_secs(120)
        );
        // An absurd lifetime neither overflows the clock nor outlives a day.
        let huge = serde_json::json!({"access_token": "abc", "expires_in": u64::MAX});
        assert_eq!(
            read_token_response(&huge, now).unwrap().expires_at,
            now + std::time::Duration::from_secs(MAX_TOKEN_LIFETIME_SECS)
        );
        let bare = serde_json::json!({"access_token": "abc"});
        assert_eq!(
            read_token_response(&bare, now).unwrap().expires_at,
            now + std::time::Duration::from_secs(DEFAULT_TOKEN_LIFETIME_SECS)
        );
        let err = serde_json::json!({"error": "invalid_client", "error_description": "AADSTS700027: bad"});
        assert!(
            read_token_response(&err, now)
                .unwrap_err()
                .to_string()
                .contains("AADSTS700027")
        );
        assert_eq!(
            token_endpoint("https://login.microsoftonline.com/", "contoso"),
            "https://login.microsoftonline.com/contoso/oauth2/v2.0/token"
        );
        let form = token_request("app", "jwt");
        assert!(form.contains(&("scope", AZURE_SQL_SCOPE.to_string())));
        assert!(form.contains(&("client_assertion", "jwt".to_string())));
    }

    /// A test RSA key and self-signed certificate, generated once with openssl.
    pub(crate) const TEST_PEM: &str = include_str!("../tests/data/client.pem");

    #[test]
    fn the_assertion_is_a_verifiable_rs256_jwt() {
        let identity = identity_from_pem(TEST_PEM.as_bytes()).unwrap();
        let jwt = client_assertion(&identity, "app-id", "https://aud/token", 1_000, "j1").unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(
            header["x5t#S256"],
            b64(&sha256(&identity.chain[0])).as_str()
        );
        assert_eq!(header["x5t"], b64(&sha1(&identity.chain[0])).as_str());
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "app-id");
        assert_eq!(claims["sub"], "app-id");
        assert_eq!(claims["aud"], "https://aud/token");
        assert_eq!(claims["exp"], 1_600);
        assert_eq!(claims["jti"], "j1");

        // The signature verifies with the certificate's public key.
        let cert = x509_public_key(&identity.chain[0]);
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, cert)
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("signature verifies");
    }

    /// The RSAPublicKey (PKCS#1) inside the certificate's SubjectPublicKeyInfo: found as the
    /// BIT STRING that follows the rsaEncryption OID.
    fn x509_public_key(cert: &[u8]) -> Vec<u8> {
        const RSA_OID: [u8; 11] = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01,
        ];
        let at = cert
            .windows(RSA_OID.len())
            .position(|w| w == RSA_OID)
            .unwrap();
        let mut i = at + RSA_OID.len();
        if cert[i] == 0x05 {
            i += 2; // NULL parameters
        }
        assert_eq!(cert[i], 0x03); // BIT STRING
        i += 1;
        let len = if cert[i] & 0x80 == 0 {
            let l = cert[i] as usize;
            i += 1;
            l
        } else {
            let n = (cert[i] & 0x7f) as usize;
            let l = cert[i + 1..i + 1 + n]
                .iter()
                .fold(0usize, |a, b| (a << 8) | *b as usize);
            i += 1 + n;
            l
        };
        cert[i + 1..i + len].to_vec()
    }

    #[test]
    fn pem_and_pkcs12_give_the_same_identity() {
        let pem = identity_from_pem(TEST_PEM.as_bytes()).unwrap();
        let p12 =
            identity_from_pkcs12(include_bytes!("../tests/data/client.p12"), "secret").unwrap();
        assert_eq!(pem.chain[0], p12.chain[0]);
        assert!(identity_from_pkcs12(include_bytes!("../tests/data/client.p12"), "nope").is_err());
        assert!(identity_from_pem(b"-----BEGIN CERTIFICATE-----\n").is_err());
    }
}
