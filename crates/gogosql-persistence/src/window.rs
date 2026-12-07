//! Where the main window was, in `window.json`.

use std::path::PathBuf;

use gogosql_abstractions::WindowPlacement;

use crate::connections::strip_bom;
use crate::json::{to_camel_case, to_pascal_case, to_pretty_bytes, write_atomic};

pub const FILE_NAME: &str = "window.json";

pub struct WindowPlacementStore {
    path: PathBuf,
}

impl WindowPlacementStore {
    pub fn new(paths: &gogosql_core::AppPaths) -> Self {
        Self {
            path: paths.user_data_dir().join(FILE_NAME),
        }
    }

    /// The kept placement; `None` on a first run or when the file cannot be read — only where
    /// the window goes is lost: it opens where a first run would put it.
    pub fn load(&self) -> Option<WindowPlacement> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!(target: "gogosql_persistence", "The window placement in {} could not be read: {error}", self.path.display());
                return None;
            }
        };
        serde_json::from_slice::<serde_json::Value>(strip_bom(&bytes))
            .and_then(|value| serde_json::from_value::<Option<WindowPlacement>>(to_camel_case(value, &[])))
            .unwrap_or_else(|error| {
                tracing::warn!(target: "gogosql_persistence", "The window placement in {} could not be read: {error}", self.path.display());
                None
            })
    }

    /// Keeps the placement. The application is closing: a placement that cannot be kept is
    /// logged, not worth stopping it.
    pub fn save(&self, placement: &WindowPlacement) {
        let outcome = serde_json::to_value(placement)
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|value| {
                write_atomic(&self.path, &to_pretty_bytes(&to_pascal_case(value, &[])))
            });
        if let Err(error) = outcome {
            tracing::warn!(target: "gogosql_persistence", "The window placement could not be written to {}: {error}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_core::AppPaths;

    #[test]
    fn nothing_is_restored_on_a_first_run() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            WindowPlacementStore::new(&AppPaths::with_user_data_dir(dir.path())).load(),
            None
        );
    }

    #[test]
    fn a_placement_comes_back_as_it_was_kept() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path().join("nested"));
        let placement = WindowPlacement {
            x: -1800,
            y: 64,
            width: 1280.5,
            height: 800.0,
            is_maximized: true,
        };
        WindowPlacementStore::new(&paths).save(&placement);
        assert_eq!(WindowPlacementStore::new(&paths).load(), Some(placement));
        let text = std::fs::read_to_string(paths.user_data_dir().join(FILE_NAME)).unwrap();
        assert!(text.contains("\"IsMaximized\": true"));
    }

    #[test]
    fn an_unreadable_file_opens_the_window_as_on_a_first_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE_NAME), "{ broken").unwrap();
        assert_eq!(
            WindowPlacementStore::new(&AppPaths::with_user_data_dir(dir.path())).load(),
            None
        );
    }
}
