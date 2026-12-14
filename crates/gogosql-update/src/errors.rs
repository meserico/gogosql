//! The failures of an update check, download, verification or install: one place owns each
//! one's code (`GGS-UPD-nnnn`) and localization key.
//!
//! **Factory Method** (GoF): every variant builds its own [`GgsError`] through
//! [`From<UpdateError>`]; call sites name what went wrong, never how it is rendered.

use gogosql_abstractions::{ErrorDetail, GgsError};

/// What went wrong while updating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// The releases server could not be reached, or a download broke off.
    Network(String),
    /// The releases API refused more requests for now; minutes until it accepts them again.
    RateLimited(u64),
    /// The releases API answered something that is not a release.
    BadResponse(String),
    /// The release has no package for this system.
    NoAsset,
    /// SHA256SUMS or its signature is missing from the release.
    SignatureMissing,
    /// The signature of SHA256SUMS does not match the update key.
    SignatureInvalid(String),
    /// SHA256SUMS does not list the package.
    ChecksumMissing(String),
    /// The downloaded package does not match its checksum.
    ChecksumMismatch(String),
    /// A file of the update could not be written, read or moved.
    Io(String),
    /// This copy cannot replace itself (a development build or a distribution package).
    NotInstallable,
    /// The installer or the replacement step failed.
    InstallFailed(String),
    /// The new application's code signature did not verify (macOS).
    CodeSignature(String),
    /// A download was larger than the release said it would be.
    TooLarge(String),
    /// The download was cancelled.
    Cancelled,
}

impl UpdateError {
    /// The stable code of the failure.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Network(_) => "GGS-UPD-0001",
            Self::RateLimited(_) => "GGS-UPD-0002",
            Self::BadResponse(_) => "GGS-UPD-0003",
            Self::NoAsset => "GGS-UPD-0004",
            Self::SignatureMissing => "GGS-UPD-0005",
            Self::SignatureInvalid(_) => "GGS-UPD-0006",
            Self::ChecksumMissing(_) => "GGS-UPD-0007",
            Self::ChecksumMismatch(_) => "GGS-UPD-0008",
            Self::Io(_) => "GGS-UPD-0009",
            Self::NotInstallable => "GGS-UPD-0010",
            Self::InstallFailed(_) => "GGS-UPD-0011",
            Self::CodeSignature(_) => "GGS-UPD-0012",
            Self::TooLarge(_) => "GGS-UPD-0013",
            Self::Cancelled => "GGS-UPD-0014",
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Network(_) => "Error_UpdateNetwork",
            Self::RateLimited(_) => "Error_UpdateRateLimited",
            Self::BadResponse(_) => "Error_UpdateBadResponse",
            Self::NoAsset => "Error_UpdateNoAsset",
            Self::SignatureMissing => "Error_UpdateSignatureMissing",
            Self::SignatureInvalid(_) => "Error_UpdateSignatureInvalid",
            Self::ChecksumMissing(_) => "Error_UpdateChecksumMissing",
            Self::ChecksumMismatch(_) => "Error_UpdateChecksumMismatch",
            Self::Io(_) => "Error_UpdateIo",
            Self::NotInstallable => "Error_UpdateNotInstallable",
            Self::InstallFailed(_) => "Error_UpdateInstallFailed",
            Self::CodeSignature(_) => "Error_UpdateCodeSignature",
            Self::TooLarge(_) => "Error_UpdateTooLarge",
            Self::Cancelled => "Error_UpdateCancelled",
        }
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(d)
            | Self::BadResponse(d)
            | Self::SignatureInvalid(d)
            | Self::Io(d)
            | Self::InstallFailed(d)
            | Self::CodeSignature(d) => write!(f, "{}: {d}", self.code()),
            Self::ChecksumMissing(n) | Self::ChecksumMismatch(n) | Self::TooLarge(n) => {
                write!(f, "{}: {n}", self.code())
            }
            Self::RateLimited(m) => write!(f, "{}: rate limited for {m} min", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}

impl From<std::io::Error> for UpdateError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<UpdateError> for GgsError {
    fn from(error: UpdateError) -> Self {
        let mut detail = ErrorDetail::new(error.key())
            .code(error.code())
            .technical(error.to_string());
        match &error {
            UpdateError::RateLimited(minutes) => detail = detail.arg(minutes),
            UpdateError::ChecksumMissing(name)
            | UpdateError::ChecksumMismatch(name)
            | UpdateError::TooLarge(name) => detail = detail.arg(name),
            _ => {}
        }
        GgsError::Detailed(Box::new(detail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_has_its_own_code() {
        let all = [
            UpdateError::Network(String::new()),
            UpdateError::RateLimited(1),
            UpdateError::BadResponse(String::new()),
            UpdateError::NoAsset,
            UpdateError::SignatureMissing,
            UpdateError::SignatureInvalid(String::new()),
            UpdateError::ChecksumMissing(String::new()),
            UpdateError::ChecksumMismatch(String::new()),
            UpdateError::Io(String::new()),
            UpdateError::NotInstallable,
            UpdateError::InstallFailed(String::new()),
            UpdateError::CodeSignature(String::new()),
            UpdateError::TooLarge(String::new()),
            UpdateError::Cancelled,
        ];
        let codes: std::collections::HashSet<_> = all.iter().map(UpdateError::code).collect();
        assert_eq!(codes.len(), all.len());
        let GgsError::Detailed(d) = GgsError::from(UpdateError::ChecksumMismatch("a".into()))
        else {
            panic!("detailed")
        };
        assert_eq!(d.code.as_deref(), Some("GGS-UPD-0008"));
        assert_eq!(d.message_key, "Error_UpdateChecksumMismatch");
    }
}
