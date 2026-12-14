//! The errors this crate raises itself, each with its code and localization key, so the rule
//! "every error carries a `GGS-xxx-nnnn` code and a key" lives in one place.

use std::path::Path;

use gogosql_abstractions::{ErrorDetail, ErrorSeverity, GgsError};

fn error(key: &str, code: &str, technical: String) -> ErrorDetail {
    ErrorDetail::new(key)
        .code(code)
        .severity(ErrorSeverity::Error)
        .technical(technical)
}

/// A store's file could not be read, written or parsed.
pub(crate) fn file_failed(path: &Path, reason: impl std::fmt::Display) -> GgsError {
    let (path, reason) = (path.display().to_string(), reason.to_string());
    GgsError::detailed(
        error(
            "Error_StoreFileFailed",
            "GGS-STORE-0001",
            format!("{path}: {reason}"),
        )
        .arg(&path)
        .arg(&reason),
    )
}

/// A save refused because the file could not be read when it was loaded: writing would replace
/// what is still in it with what the program holds, which lacks it.
pub(crate) fn not_overwritten(path: &Path, reason: &str) -> GgsError {
    let path = path.display().to_string();
    GgsError::detailed(
        error(
            "Error_StoreNotOverwritten",
            "GGS-STORE-0002",
            format!("{path} could not be read ({reason}), so it is not saved over."),
        )
        .arg(&path)
        .arg(reason),
    )
}

/// The secret store said it saved a secret, but reading it back gave something else.
pub(crate) fn secret_not_kept() -> GgsError {
    GgsError::detailed(error(
        "Error_SecretNotKept",
        "GGS-SEC-0001",
        "The secret store did not keep the secret.".into(),
    ))
}

/// The platform secret store failed; `reason` is its own message.
pub(crate) fn secret_store_failed(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    GgsError::detailed(error("Error_SecretStoreFailed", "GGS-SEC-0002", reason.clone()).arg(reason))
}

/// No random bytes could be had from the operating system: nothing that needs a salt or a
/// nonce (an encrypted export, the lock PIN) is made without them.
pub(crate) fn no_randomness(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    GgsError::detailed(error("Error_NoRandomness", "GGS-SEC-0003", reason.clone()).arg(reason))
}

/// Encrypting an export failed.
pub(crate) fn encryption_failed(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    GgsError::detailed(error("Error_EncryptionFailed", "GGS-SEC-0004", reason.clone()).arg(reason))
}

/// A value could not be turned into the JSON of an export.
pub(crate) fn serialize_failed(reason: impl std::fmt::Display) -> GgsError {
    let reason = reason.to_string();
    GgsError::detailed(
        error(
            "Error_ExportSerializeFailed",
            "GGS-IMP-0005",
            reason.clone(),
        )
        .arg(reason),
    )
}
