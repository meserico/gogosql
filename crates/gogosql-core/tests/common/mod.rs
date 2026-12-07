//! The repository walk the guard tests share.

use std::path::{Path, PathBuf};

/// Folders never looked into: not ours, generated, or kept as they were.
const SKIPPED: &[&str] = &["target", "vendor", ".git", "node_modules"];

/// The workspace root.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the workspace root")
        .to_path_buf()
}

/// Every file under `dir`, skipping the folders in [`SKIPPED`].
pub fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !SKIPPED.contains(&name.as_ref()) {
                walk(&path, files);
            }
        } else {
            files.push(path);
        }
    }
}
