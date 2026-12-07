//! Application directories and shell conventions.

use std::path::{Path, PathBuf};

const PRODUCT_FOLDER_NAME: &str = "GoGoSql";

/// The folders the application keeps its files in, under the user's application data folder.
///
/// The root is `%APPDATA%` on Windows, and `$XDG_CONFIG_HOME` (else `~/.config`) on Linux *and*
/// macOS, so the files earlier versions wrote are found again: the XDG folder on every Unix, not to `~/Library/Application Support`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    user_data_dir: PathBuf,
    log_dir: PathBuf,
    workspace_dir: PathBuf,
    plugin_dir: PathBuf,
}

impl AppPaths {
    /// The platform folders described above.
    pub fn new() -> Self {
        Self::with_user_data_dir(application_data_root().join(PRODUCT_FOLDER_NAME))
    }

    /// Every folder under an explicit user data folder (tests, portable installs).
    pub fn with_user_data_dir(user_data_dir: impl Into<PathBuf>) -> Self {
        let user_data_dir = user_data_dir.into();
        Self {
            log_dir: user_data_dir.join("logs"),
            workspace_dir: user_data_dir.join("workspace"),
            plugin_dir: user_data_dir.join("plugins"),
            user_data_dir,
        }
    }

    pub fn user_data_dir(&self) -> &Path {
        &self.user_data_dir
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    pub fn plugin_dir(&self) -> &Path {
        &self.plugin_dir
    }

    /// Creates every folder that does not exist yet.
    pub fn ensure_created(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.user_data_dir)?;
        std::fs::create_dir_all(&self.log_dir)?;
        std::fs::create_dir_all(&self.workspace_dir)?;
        std::fs::create_dir_all(&self.plugin_dir)?;
        Ok(())
    }
}

impl Default for AppPaths {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
fn application_data_root() -> PathBuf {
    // Roaming application data, %APPDATA%.
    directories::BaseDirs::new()
        .map(|dirs| dirs.config_dir().to_path_buf())
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
}

#[cfg(not(windows))]
fn application_data_root() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        let xdg = PathBuf::from(xdg);
        if xdg.is_absolute() {
            return xdg;
        }
    }
    directories::BaseDirs::new()
        .map(|dirs| dirs.home_dir().join(".config"))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
}

/// The conventions of the operating system the application runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellEnvironment {
    /// macOS puts the application menu in the system menu bar.
    pub uses_system_menu_bar: bool,
    /// Everywhere but macOS the frameless window draws its own minimise/maximise/close buttons.
    pub draws_own_caption_buttons: bool,
}

impl ShellEnvironment {
    pub fn current() -> Self {
        let mac = cfg!(target_os = "macos");
        Self {
            uses_system_menu_bar: mac,
            draws_own_caption_buttons: !mac,
        }
    }
}

impl Default for ShellEnvironment {
    fn default() -> Self {
        Self::current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_hang_off_the_user_data_folder() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path().join("GoGoSql"));
        paths.ensure_created().unwrap();
        assert!(paths.log_dir().ends_with("logs") && paths.log_dir().is_dir());
        assert!(paths.workspace_dir().ends_with("workspace") && paths.workspace_dir().is_dir());
        assert!(paths.plugin_dir().ends_with("plugins") && paths.plugin_dir().is_dir());
    }

    #[test]
    fn the_default_root_ends_with_the_product_folder() {
        assert!(
            AppPaths::new()
                .user_data_dir()
                .ends_with(PRODUCT_FOLDER_NAME)
        );
    }
}
