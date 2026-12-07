//! Reading script files: the size limit the editor can bear (writes go through
//! [`gogosql_persistence::write_atomic`]). Both run on background tasks (see
//! `GoGoSqlApp::open_script` and `GoGoSqlApp::write_editor`), never on the UI thread.

use crate::i18n::tf;
use std::path::Path;

/// The largest script the editor opens: the editor keeps the whole text in memory and lays it
/// out every frame, so a multi-gigabyte dump would freeze the UI.
pub const MAX_SCRIPT_BYTES: u64 = 32 * 1024 * 1024;

/// Reads a script, refusing one too large for the editor.
pub fn read_script(path: &Path) -> std::io::Result<String> {
    let size = std::fs::metadata(path)?.len();
    if size > MAX_SCRIPT_BYTES {
        return Err(std::io::Error::other(tf(
            "File_TooLarge",
            &[&(size / (1024 * 1024)), &(MAX_SCRIPT_BYTES / (1024 * 1024))],
        )));
    }
    std::fs::read_to_string(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_large_scripts_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.sql");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_SCRIPT_BYTES + 1).unwrap();
        assert!(read_script(&path).is_err());
    }
}
