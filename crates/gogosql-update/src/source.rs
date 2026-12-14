//! Where releases come from.
//!
//! **Strategy** (GoF): [`ReleaseSource`] is the interchangeable place releases are read and
//! downloaded from; [`GitHubReleases`] is the real one, tests use their own and never touch the
//! network.

use std::io::{Read, Write};
use std::time::Duration;

use serde::Deserialize;

use crate::UpdateError;

/// The repository whose releases are the application's updates.
pub const REPOSITORY: &str = "meserico/gogosql";

/// The User-Agent of every request: names the program only, never the user or the machine.
pub const USER_AGENT: &str = "GoGoSql-updater";

/// A file published with a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    /// Bytes, as the release lists it.
    pub size: u64,
}

/// A published release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: semver::Version,
    /// The release's page (its notes and every package).
    pub page_url: String,
    pub assets: Vec<Asset>,
}

impl Release {
    /// The asset called `name`.
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// The page of the release of `version` (its notes).
pub fn release_page(version: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/tag/v{version}")
}

/// The page listing every release.
pub fn releases_page() -> String {
    format!("https://github.com/{REPOSITORY}/releases/latest")
}

/// A place releases are read and downloaded from.
pub trait ReleaseSource: Send + Sync {
    /// The latest published release (no draft, no pre-release); `None` when there is none.
    fn latest(&self) -> Result<Option<Release>, UpdateError>;
    /// A small file (checksums, signature) of at most `limit` bytes.
    fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError>;
    /// Streams the file at `url` into `out`. `progress` is told the bytes received so far and
    /// returns `false` to stop (the download then ends with [`UpdateError::Cancelled`]).
    fn download(
        &self,
        url: &str,
        out: &mut dyn Write,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<u64, UpdateError>;
}

/// The releases of [`REPOSITORY`] on GitHub, through its public API (no token).
pub struct GitHubReleases {
    agent: ureq::Agent,
    api: String,
}

impl Default for GitHubReleases {
    fn default() -> Self {
        Self::new(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/latest"
        ))
    }
}

impl GitHubReleases {
    /// A source reading the latest release from `api`.
    pub fn new(api: String) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(60 * 30)))
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build()
            .into();
        Self { agent, api }
    }

    fn get(&self, url: &str) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
        let response = self
            .agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        if let Some(minutes) = rate_limit_minutes(
            status,
            header("x-ratelimit-remaining").as_deref(),
            header("x-ratelimit-reset").as_deref(),
            header("retry-after").as_deref(),
            now_seconds(),
        ) {
            return Err(UpdateError::RateLimited(minutes));
        }
        Ok(response)
    }
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn status_error(status: u16) -> UpdateError {
    UpdateError::Network(format!("HTTP {status}"))
}

impl ReleaseSource for GitHubReleases {
    fn latest(&self) -> Result<Option<Release>, UpdateError> {
        let mut response = self.get(&self.api)?;
        match response.status().as_u16() {
            200 => {}
            404 => return Ok(None),
            status => return Err(status_error(status)),
        }
        let text = response
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        parse_release(&text)
    }

    fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
        let mut response = self.get(url)?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(status_error(status));
        }
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| UpdateError::Network(e.to_string()))
    }

    fn download(
        &self,
        url: &str,
        out: &mut dyn Write,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<u64, UpdateError> {
        let mut response = self.get(url)?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(status_error(status));
        }
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(crate::MAX_PACKAGE_BYTES)
            .reader();
        let mut buffer = vec![0u8; 256 * 1024];
        let mut received = 0u64;
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|e| UpdateError::Network(e.to_string()))?;
            if n == 0 {
                return Ok(received);
            }
            out.write_all(&buffer[..n])?;
            received += n as u64;
            if !progress(received) {
                return Err(UpdateError::Cancelled);
            }
        }
    }
}

/// Minutes until the API takes requests again, when this answer says it refuses them for now:
/// 403 or 429 with no request left (`x-ratelimit-remaining: 0`, waiting until
/// `x-ratelimit-reset`) or with a `retry-after` in seconds. At least one minute.
pub fn rate_limit_minutes(
    status: u16,
    remaining: Option<&str>,
    reset: Option<&str>,
    retry_after: Option<&str>,
    now: u64,
) -> Option<u64> {
    if status != 403 && status != 429 {
        return None;
    }
    let seconds = if let Some(after) = retry_after.and_then(|s| s.trim().parse::<u64>().ok()) {
        after
    } else if remaining.map(str::trim) == Some("0") {
        reset
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map_or(3600, |at| at.saturating_sub(now))
    } else {
        return None;
    };
    Some(seconds.div_ceil(60).max(1))
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// A release as the GitHub API describes it; drafts and pre-releases are not updates.
pub fn parse_release(json: &str) -> Result<Option<Release>, UpdateError> {
    let api: ApiRelease =
        serde_json::from_str(json).map_err(|e| UpdateError::BadResponse(e.to_string()))?;
    if api.draft || api.prerelease {
        return Ok(None);
    }
    let version = crate::version::parse(&api.tag_name)
        .ok_or_else(|| UpdateError::BadResponse(format!("tag {}", api.tag_name)))?;
    Ok(Some(Release {
        version,
        page_url: api.html_url,
        assets: api
            .assets
            .into_iter()
            .map(|a| Asset {
                name: a.name,
                url: a.browser_download_url,
                size: a.size,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_release_is_read() {
        let json = r#"{"tag_name":"v1.2.0","html_url":"https://example.invalid/r","draft":false,
            "prerelease":false,"assets":[{"name":"SHA256SUMS","browser_download_url":"u","size":9}]}"#;
        let release = parse_release(json).unwrap().unwrap();
        assert_eq!(release.version, semver::Version::new(1, 2, 0));
        assert_eq!(release.asset("SHA256SUMS").unwrap().size, 9);
    }

    #[test]
    fn drafts_pre_releases_and_bad_tags_are_not_updates() {
        let draft = r#"{"tag_name":"v1.2.0","html_url":"","draft":true,"prerelease":false}"#;
        assert_eq!(parse_release(draft).unwrap(), None);
        let pre = r#"{"tag_name":"v1.2.0-rc.1","html_url":"","prerelease":true}"#;
        assert_eq!(parse_release(pre).unwrap(), None);
        let bad = r#"{"tag_name":"nightly","html_url":""}"#;
        assert!(matches!(
            parse_release(bad),
            Err(UpdateError::BadResponse(_))
        ));
        assert!(parse_release("<html>").is_err());
    }

    #[test]
    fn rate_limits_are_recognised() {
        assert_eq!(rate_limit_minutes(200, Some("0"), None, None, 0), None);
        assert_eq!(rate_limit_minutes(403, Some("12"), None, None, 0), None);
        assert_eq!(
            rate_limit_minutes(403, Some("0"), Some("1150"), None, 1000),
            Some(3)
        );
        assert_eq!(rate_limit_minutes(429, None, None, Some("30"), 0), Some(1));
        assert_eq!(rate_limit_minutes(403, Some("0"), None, None, 0), Some(60));
    }
}
