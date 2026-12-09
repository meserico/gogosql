//! Which package of a release belongs to this system: the names the release workflow
//! (`.github/workflows/release.yml`) gives them.
//!
//! **Strategy** (GoF): [`Platform`] picks the naming rule of its package; the selection itself
//! is the same for every system.

use crate::source::Asset;

/// A system the release workflow builds a package for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Windows x64: the Inno Setup installer.
    WindowsX64,
    /// Linux on x86_64: the AppImage.
    LinuxX86_64,
    /// Linux on aarch64: the AppImage.
    LinuxAarch64,
    /// macOS on Apple Silicon: the dmg.
    MacArm64,
    /// macOS on Intel: the dmg.
    MacX64,
}

impl Platform {
    /// The system this build runs on; `None` where no package is published.
    pub fn current() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => Some(Self::WindowsX64),
            ("linux", "x86_64") => Some(Self::LinuxX86_64),
            ("linux", "aarch64") => Some(Self::LinuxAarch64),
            ("macos", "aarch64") => Some(Self::MacArm64),
            ("macos", "x86_64") => Some(Self::MacX64),
            _ => None,
        }
    }

    /// The package name for `version` (without the tag's `v`).
    pub fn asset_name(self, version: &str) -> String {
        match self {
            Self::WindowsX64 => format!("GoGoSql-{version}-x64-setup.exe"),
            Self::LinuxX86_64 => format!("GoGoSql-{version}-x86_64.AppImage"),
            Self::LinuxAarch64 => format!("GoGoSql-{version}-aarch64.AppImage"),
            Self::MacArm64 => format!("GoGoSql-{version}-macos-arm64.dmg"),
            Self::MacX64 => format!("GoGoSql-{version}-macos-x64.dmg"),
        }
    }
}

/// The package of `assets` for `platform` and `version`.
pub fn select<'a>(assets: &'a [Asset], platform: Platform, version: &str) -> Option<&'a Asset> {
    let name = platform.asset_name(version);
    assets.iter().find(|a| a.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            url: format!("https://example.invalid/{name}"),
            size: 1,
        }
    }

    #[test]
    fn every_platform_finds_its_own_package() {
        let assets: Vec<Asset> = [
            "GoGoSql-1.2.0-x64-setup.exe",
            "GoGoSql-1.2.0-x86_64.AppImage",
            "GoGoSql-1.2.0-aarch64.AppImage",
            "GoGoSql-1.2.0-macos-arm64.dmg",
            "GoGoSql-1.2.0-macos-x64.dmg",
            "SHA256SUMS",
            "SHA256SUMS.minisig",
        ]
        .into_iter()
        .map(asset)
        .collect();
        let pick = |p| select(&assets, p, "1.2.0").map(|a| a.name.as_str());
        assert_eq!(
            pick(Platform::WindowsX64),
            Some("GoGoSql-1.2.0-x64-setup.exe")
        );
        assert_eq!(
            pick(Platform::LinuxX86_64),
            Some("GoGoSql-1.2.0-x86_64.AppImage")
        );
        assert_eq!(
            pick(Platform::LinuxAarch64),
            Some("GoGoSql-1.2.0-aarch64.AppImage")
        );
        assert_eq!(
            pick(Platform::MacArm64),
            Some("GoGoSql-1.2.0-macos-arm64.dmg")
        );
        assert_eq!(pick(Platform::MacX64), Some("GoGoSql-1.2.0-macos-x64.dmg"));
        // Another version's package is never taken.
        assert_eq!(select(&assets, Platform::MacX64, "1.3.0"), None);
    }

    #[test]
    fn this_build_knows_its_platform() {
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(Platform::current(), Some(Platform::LinuxX86_64));
        }
    }
}
