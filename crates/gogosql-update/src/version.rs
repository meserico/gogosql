//! Release versions: a tag (`v1.2.3`) read as semantic versioning and compared with the running
//! application's own version.

/// The version of the running application.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// A release tag or version text as a version: `v1.2.3`, `1.2.3` and `1.2.3-rc.1` read;
/// anything else is `None`.
pub fn parse(text: &str) -> Option<semver::Version> {
    let text = text.trim();
    semver::Version::parse(text.strip_prefix(['v', 'V']).unwrap_or(text)).ok()
}

/// Whether `candidate` is newer than `current` (semantic-versioning precedence, so a
/// pre-release sorts before its release); text that does not read as a version never is.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// The running application's version.
pub fn current() -> semver::Version {
    parse(CURRENT_VERSION).unwrap_or_else(|| semver::Version::new(0, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_semantic_precedence() {
        assert!(is_newer("v0.8.1", "0.8.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("v1.0.0", "1.0.0-rc.2"));
        assert!(is_newer("1.0.0-rc.2", "1.0.0-rc.1"));
        assert!(!is_newer("v0.8.0", "0.8.0"));
        assert!(!is_newer("0.7.9", "0.8.0"));
        assert!(!is_newer("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer("latest", "0.8.0"));
        assert!(!is_newer("0.9.0", "garbage"));
        assert_eq!(parse(" V2.3.4 "), Some(semver::Version::new(2, 3, 4)));
        assert_eq!(current().to_string(), CURRENT_VERSION);
    }
}
