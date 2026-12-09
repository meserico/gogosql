//! Updates from the application's GitHub releases: whether a newer one exists, downloading its
//! package for this system, verifying it (a minisign-signed `SHA256SUMS`), and putting it in
//! place of the running copy. Blocking calls throughout: the interface runs them as background
//! tasks.
//!
//! **Facade** (GoF): [`Updater`] is the one entry point; the release source, the package names,
//! the verification and the install strategies sit behind it.

pub mod assets;
mod errors;
pub mod install;
pub mod source;
pub mod verify;
pub mod version;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};

pub use assets::Platform;
pub use errors::UpdateError;
pub use install::{InstallKind, Relaunch};
pub use source::{Asset, GitHubReleases, Release, ReleaseSource};

/// The largest package downloaded (the release packages are a few dozen MB).
pub const MAX_PACKAGE_BYTES: u64 = 1 << 30;
/// The largest checksum or signature file read.
const MAX_SMALL_FILE: u64 = 1 << 20;
/// The checksum list published with every release.
pub const SUMS_NAME: &str = "SHA256SUMS";
/// Its minisign signature.
pub const SIGNATURE_NAME: &str = "SHA256SUMS.minisig";

/// Checks for and downloads updates from one release source.
pub struct Updater {
    source: Arc<dyn ReleaseSource>,
    public_key: String,
    platform: Option<Platform>,
    current: semver::Version,
}

impl Updater {
    /// Updates of this build: this system's packages, newer than this version, signed by the
    /// built-in key.
    pub fn new(source: Arc<dyn ReleaseSource>) -> Self {
        Self::with(
            source,
            verify::UPDATE_PUBLIC_KEY.to_string(),
            Platform::current(),
            version::current(),
        )
    }

    /// An updater with every input given (tests: another key, platform or version).
    pub fn with(
        source: Arc<dyn ReleaseSource>,
        public_key: String,
        platform: Option<Platform>,
        current: semver::Version,
    ) -> Self {
        Self {
            source,
            public_key,
            platform,
            current,
        }
    }

    /// The latest release when it is newer than this version.
    pub fn check(&self) -> Result<Option<Release>, UpdateError> {
        Ok(self
            .source
            .latest()?
            .filter(|release| release.version > self.current))
    }

    /// The package of `release` for this system.
    pub fn package<'a>(&self, release: &'a Release) -> Result<&'a Asset, UpdateError> {
        let platform = self.platform.ok_or(UpdateError::NoAsset)?;
        assets::select(&release.assets, platform, &release.version.to_string())
            .ok_or(UpdateError::NoAsset)
    }

    /// Downloads the package of `release` into `dir` and returns its path, once the signature
    /// of `SHA256SUMS` and the package's digest both verified; a file that fails either is
    /// deleted. `progress` gets (received, total) bytes and returns `false` to cancel.
    pub fn download(
        &self,
        release: &Release,
        dir: &Path,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<PathBuf, UpdateError> {
        let package = self.package(release)?;
        let small = |name: &str| -> Result<Vec<u8>, UpdateError> {
            let asset = release.asset(name).ok_or(UpdateError::SignatureMissing)?;
            self.source.fetch(&asset.url, MAX_SMALL_FILE)
        };
        let sums = small(SUMS_NAME)?;
        let signature = small(SIGNATURE_NAME)?;
        let signature = String::from_utf8_lossy(&signature);
        verify::verify_signature(&self.public_key, &sums, &signature)?;
        let expected = verify::expected_digest(&String::from_utf8_lossy(&sums), &package.name)?;

        std::fs::create_dir_all(dir)?;
        let target = dir.join(&package.name);
        let partial = dir.join(format!("{}.part", package.name));
        let result = self.fetch_package(package, &partial, expected, progress);
        match result {
            Ok(()) => {
                std::fs::rename(&partial, &target)?;
                Ok(target)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                Err(e)
            }
        }
    }

    fn fetch_package(
        &self,
        package: &Asset,
        partial: &Path,
        expected: [u8; 32],
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<(), UpdateError> {
        let file = std::fs::File::create(partial)?;
        let mut out = HashingWriter {
            inner: std::io::BufWriter::with_capacity(256 * 1024, file),
            hasher: Sha256::new(),
        };
        let total = package.size;
        let limit = if total > 0 { total } else { MAX_PACKAGE_BYTES };
        let mut too_large = false;
        self.source
            .download(&package.url, &mut out, &mut |received| {
                too_large = received > limit;
                !too_large && progress(received, total)
            })
            .map_err(|e| match e {
                UpdateError::Cancelled if too_large => UpdateError::TooLarge(package.name.clone()),
                other => other,
            })?;
        let digest = out.hasher.finalize();
        let file = out
            .inner
            .into_inner()
            .map_err(|e| UpdateError::Io(e.error().to_string()))?;
        file.sync_all()?;
        if digest.as_slice() != expected {
            return Err(UpdateError::ChecksumMismatch(package.name.clone()));
        }
        Ok(())
    }
}

/// Writes through and hashes what passes, so the package is read once.
struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// A release source serving fixed bytes, for tests of this crate and of the interface: never
/// touches the network.
pub mod testing {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Serves `release` and the files named in `files` (by URL).
    #[derive(Default)]
    pub struct FixedSource {
        pub release: Option<Release>,
        pub files: Vec<(String, Vec<u8>)>,
        /// Answer every call with this failure instead.
        pub failure: Option<UpdateError>,
        /// How many times the latest release was asked for.
        pub checks: AtomicUsize,
    }

    impl FixedSource {
        /// How many times [`ReleaseSource::latest`] was asked.
        pub fn checks(&self) -> usize {
            self.checks.load(Ordering::Relaxed)
        }

        fn file(&self, url: &str) -> Result<&[u8], UpdateError> {
            if let Some(e) = &self.failure {
                return Err(e.clone());
            }
            self.files
                .iter()
                .find(|(u, _)| u == url)
                .map(|(_, b)| b.as_slice())
                .ok_or_else(|| UpdateError::Network(format!("HTTP 404 {url}")))
        }
    }

    impl ReleaseSource for FixedSource {
        fn latest(&self) -> Result<Option<Release>, UpdateError> {
            self.checks.fetch_add(1, Ordering::Relaxed);
            match &self.failure {
                Some(e) => Err(e.clone()),
                None => Ok(self.release.clone()),
            }
        }
        fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
            let bytes = self.file(url)?;
            if bytes.len() as u64 > limit {
                return Err(UpdateError::TooLarge(url.into()));
            }
            Ok(bytes.to_vec())
        }
        fn download(
            &self,
            url: &str,
            out: &mut dyn Write,
            progress: &mut dyn FnMut(u64) -> bool,
        ) -> Result<u64, UpdateError> {
            let bytes = self.file(url)?;
            let mut sent = 0u64;
            for chunk in bytes.chunks(7) {
                out.write_all(chunk)?;
                sent += chunk.len() as u64;
                if !progress(sent) {
                    return Err(UpdateError::Cancelled);
                }
            }
            Ok(sent)
        }
    }

    /// A release of `version` listing one asset per name, each at `mem://<name>`.
    pub fn release(version: &str, names: &[&str]) -> Release {
        Release {
            version: version::parse(version).expect("a version"),
            page_url: source::release_page(version),
            assets: names
                .iter()
                .map(|n| Asset {
                    name: (*n).into(),
                    url: format!("mem://{n}"),
                    size: 0,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{FixedSource, release};
    use super::*;

    const TEST_KEY: &str = include_str!("../testdata/test.pub");
    const SUMS: &[u8] = include_bytes!("../testdata/SHA256SUMS");
    const SIGNATURE: &[u8] = include_bytes!("../testdata/SHA256SUMS.minisig");
    const PACKAGE: &[u8] = include_bytes!("../testdata/pkg.bin");
    const NAME: &str = "GoGoSql-9.9.9-x64-setup.exe";

    fn source(package: &[u8]) -> FixedSource {
        FixedSource {
            release: Some(release("9.9.9", &[NAME, SUMS_NAME, SIGNATURE_NAME])),
            files: vec![
                (format!("mem://{NAME}"), package.to_vec()),
                (format!("mem://{SUMS_NAME}"), SUMS.to_vec()),
                (format!("mem://{SIGNATURE_NAME}"), SIGNATURE.to_vec()),
            ],
            ..Default::default()
        }
    }

    fn updater(source: FixedSource, current: &str) -> Updater {
        Updater::with(
            Arc::new(source),
            TEST_KEY.into(),
            Some(Platform::WindowsX64),
            version::parse(current).unwrap(),
        )
    }

    #[test]
    fn only_a_newer_release_is_an_update() {
        assert!(updater(source(PACKAGE), "1.0.0").check().unwrap().is_some());
        assert!(updater(source(PACKAGE), "9.9.9").check().unwrap().is_none());
        assert!(
            updater(source(PACKAGE), "10.0.0")
                .check()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_verified_package_is_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let u = updater(source(PACKAGE), "1.0.0");
        let release = u.check().unwrap().unwrap();
        let mut last = 0;
        let path = u
            .download(&release, dir.path(), &mut |received, _| {
                last = received;
                true
            })
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), PACKAGE);
        assert_eq!(last, PACKAGE.len() as u64);
    }

    #[test]
    fn a_tampered_package_or_signature_is_refused_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let u = updater(source(b"evil"), "1.0.0");
        let release = u.check().unwrap().unwrap();
        let error = u
            .download(&release, dir.path(), &mut |_, _| true)
            .unwrap_err();
        assert_eq!(error, UpdateError::ChecksumMismatch(NAME.into()));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let mut bad = source(PACKAGE);
        bad.files[1].1.extend_from_slice(b"0000  extra\n");
        let u = updater(bad, "1.0.0");
        assert!(matches!(
            u.download(&release, dir.path(), &mut |_, _| true),
            Err(UpdateError::SignatureInvalid(_))
        ));

        let mut unsigned = source(PACKAGE);
        unsigned.release = Some(testing::release("9.9.9", &[NAME, SUMS_NAME]));
        let u = updater(unsigned, "1.0.0");
        let release = u.check().unwrap().unwrap();
        assert_eq!(
            u.download(&release, dir.path(), &mut |_, _| true),
            Err(UpdateError::SignatureMissing)
        );
    }

    #[test]
    fn a_missing_package_or_a_cancel_stops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let u = Updater::with(
            Arc::new(source(PACKAGE)),
            TEST_KEY.into(),
            Some(Platform::MacArm64),
            version::parse("1.0.0").unwrap(),
        );
        let release = u.check().unwrap().unwrap();
        assert_eq!(u.package(&release), Err(UpdateError::NoAsset));
        let u = updater(source(PACKAGE), "1.0.0");
        assert_eq!(
            u.download(&release, dir.path(), &mut |_, _| false),
            Err(UpdateError::Cancelled)
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
