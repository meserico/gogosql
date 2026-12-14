//! The one atomic file write of the application: the stores, the editor's scripts and every
//! exported file go through it. It lives here, in the crate every other crate depends on, so no
//! crate needs a copy of its own.

use std::path::Path;

/// Writes `bytes` to a temporary file beside `path` (flushed to disk) and moves it into place,
/// so a crash, a full disk or a dropped network share never leaves half a file behind: the
/// previous file stays whole. The permissions of the file being replaced are kept. The one
/// atomic write of the application: the stores, the editor's scripts and every exported file
/// go through it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, |out| out.write_all(bytes))
}

/// [`write_atomic`] for content written by `write` (through a buffer), so a large file is
/// streamed to disk instead of being built in memory first.
pub fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("not a file path"))?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(name);
    temporary_name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let temporary = path.with_file_name(temporary_name);
    // The replaced file's permissions apply from the first byte: a store restricted to its owner
    // is never readable by others while it is written, nor if a crash leaves the temporary.
    let permissions = std::fs::metadata(path).ok().map(|meta| meta.permissions());
    let written = create_restricted(&temporary, permissions.as_ref())
        .and_then(|file| {
            let mut out = std::io::BufWriter::with_capacity(64 * 1024, file);
            write(&mut out)?;
            out.flush()?;
            out.get_ref().sync_all()
        })
        .and_then(|()| {
            if let Some(permissions) = permissions {
                // The mode was set at creation (minus the umask); this restores the exact bits.
                std::fs::set_permissions(&temporary, permissions)?;
            }
            // `rename` replaces an existing destination on every platform std supports
            // (MoveFileEx with MOVEFILE_REPLACE_EXISTING on Windows).
            std::fs::rename(&temporary, path)
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
        return written;
    }
    sync_parent(path);
    Ok(())
}

/// Creates the temporary file, on Unix with the mode of the file it replaces from the start.
fn create_restricted(
    temporary: &Path,
    permissions: Option<&std::fs::Permissions>,
) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(permissions) = permissions {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(permissions.mode() & 0o7777);
    }
    #[cfg(not(unix))]
    let _ = permissions;
    options.open(temporary)
}

/// Makes the rename durable: on Unix a rename is only on disk once its directory is synced.
/// Elsewhere (Windows cannot open a directory as a file) there is nothing to do.
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if let Err(error) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            tracing::warn!(target: "gogosql_abstractions", "{} could not be synced after a save: {error}", parent.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_keeps_the_previous_file_and_leaves_no_temporary() {
        let dir =
            std::env::temp_dir().join(format!("ggs-atomic-{}", uuid::Uuid::new_v4().simple()));
        let path = dir.join("export.json");
        write_atomic(&path, b"old").unwrap();
        let failed = write_atomic_with(&path, |out| {
            out.write_all(b"half")?;
            Err(std::io::Error::other("disk full"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
