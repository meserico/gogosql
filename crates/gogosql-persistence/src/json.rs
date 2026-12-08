//! File plumbing shared by every store: atomic writes, setting aside a damaged file, and the
//! PascalCase property names the files are written with.

use std::path::{Path, PathBuf};

use gogosql_abstractions::GgsResult;
use parking_lot::Mutex;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

/// One store's JSON file, read and written whole: the one place the rule "a file that failed
/// to load is never saved over" lives (**Proxy**, GoF, in front of the file). Every store goes
/// through it.
///
/// A missing file loads as nothing; a damaged one is set aside ([`set_aside`]) and loads as
/// nothing. Any other read error (a sharing violation from an antivirus or a sync client, a
/// permission, an I/O error) is remembered **by this value**, which owns the file for the
/// process (each store is opened once and shared): until a read succeeds, a save first tries
/// the file again; when it is readable by then, what it holds is set aside before the new state
/// is written, so neither is lost; when it is still unreadable the save is refused with
/// `GGS-STORE-0002`.
pub struct JsonFile {
    path: PathBuf,
    /// Serializes this value's loads and saves; holds why the last read failed, if it did.
    unread: Mutex<Option<String>>,
}

impl JsonFile {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            unread: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file under the gate, recording whether it could be read.
    fn read_locked(&self, unread: &mut Option<String>) -> GgsResult<Option<Vec<u8>>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                *unread = None;
                Ok(Some(bytes))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *unread = None;
                Ok(None)
            }
            Err(error) => {
                tracing::error!(target: "gogosql_persistence", "{} could not be read; it will not be saved over: {error}", self.path.display());
                *unread = Some(error.to_string());
                Err(crate::errors::file_failed(&self.path, error))
            }
        }
    }

    /// The file's bytes; `None` when it does not exist, or when it could not be read (then
    /// remembered: see the type).
    pub(crate) fn read(&self) -> Option<Vec<u8>> {
        self.read_locked(&mut self.unread.lock()).ok().flatten()
    }

    /// The file parsed by `parse`: `Ok(None)` when it does not exist or is damaged (then set
    /// aside), an error when it could not be read.
    pub(crate) fn try_load_with<T, E: std::fmt::Display>(
        &self,
        parse: impl FnOnce(&[u8]) -> Result<T, E>,
    ) -> GgsResult<Option<T>> {
        let mut unread = self.unread.lock();
        let Some(bytes) = self.read_locked(&mut unread)? else {
            return Ok(None);
        };
        match parse(crate::connections::strip_bom(&bytes)) {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                tracing::error!(target: "gogosql_persistence", "{} is unreadable and was set aside: {error}", self.path.display());
                set_aside(&self.path);
                Ok(None)
            }
        }
    }

    /// [`Self::try_load_with`] for a plain JSON document.
    pub fn try_load<T: DeserializeOwned>(&self) -> GgsResult<Option<T>> {
        self.try_load_with(|bytes| serde_json::from_slice::<Option<T>>(bytes))
            .map(Option::flatten)
    }

    /// The parsed file; the default when it is missing, could not be read, or is damaged (then
    /// set aside).
    pub(crate) fn load<T: DeserializeOwned + Default>(&self) -> T {
        self.try_load().ok().flatten().unwrap_or_default()
    }

    /// Moves a file that does not parse out of the way of the next save.
    pub(crate) fn set_aside(&self, error: &dyn std::fmt::Display) {
        let _gate = self.unread.lock();
        tracing::error!(target: "gogosql_persistence", "{} is unreadable and was set aside: {error}", self.path.display());
        set_aside(&self.path);
    }

    /// Writes the file in place, atomically, streaming through `write`. While the last read
    /// failed, the file is tried again first: still unreadable, the save is refused
    /// (`GGS-STORE-0002`); readable now, its content is set aside before it is replaced.
    pub(crate) fn write_with(
        &self,
        write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
    ) -> GgsResult<()> {
        let mut unread = self.unread.lock();
        if unread.is_some() {
            let reason = unread.clone().unwrap_or_default();
            if self.read_locked(&mut unread).is_err() {
                return Err(crate::errors::not_overwritten(&self.path, &reason));
            }
            tracing::warn!(target: "gogosql_persistence", "{} can be read again; what it held is set aside before it is saved over.", self.path.display());
            set_aside(&self.path);
        }
        write_atomic_with(&self.path, write).map_err(|e| crate::errors::file_failed(&self.path, e))
    }

    /// [`Self::write_with`] for bytes already built.
    pub fn write(&self, bytes: &[u8]) -> GgsResult<()> {
        self.write_with(|out| out.write_all(bytes))
    }

    /// Writes `value` with PascalCase property names (except inside `opaque`) and no nulls, the
    /// shape of the files earlier versions wrote. A value that cannot be serialized is an error
    /// and the file is left as it was.
    pub(crate) fn save_pascal<T: Serialize + ?Sized>(
        &self,
        value: &T,
        opaque: &[&str],
    ) -> GgsResult<()> {
        let bytes = serde_json::to_value(value)
            .and_then(|tree| to_pretty_bytes(to_pascal_case(tree, opaque)))
            .map_err(|e| crate::errors::file_failed(&self.path, e))?;
        self.write(&bytes)
    }

    pub(crate) fn save<T: Serialize + ?Sized>(&self, value: &T) -> GgsResult<()> {
        self.write_with(|out| {
            serde_json::to_writer_pretty(out, value).map_err(std::io::Error::other)
        })
    }
}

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
pub(crate) fn write_atomic_with(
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
            tracing::warn!(target: "gogosql_persistence", "{} could not be synced after a save: {error}", parent.display());
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Moves an unreadable file under a name nothing writes to, so the next save cannot overwrite
/// what may still be recovered by hand.
pub(crate) fn set_aside(path: &Path) {
    if !path.exists() {
        return;
    }
    let aside = PathBuf::from(format!(
        "{}.unreadable-{}",
        path.display(),
        chrono::Utc::now().format("%Y%m%d%H%M%S")
    ));
    // Two failures within a second must not leave the second file in place: a suffix keeps both.
    let aside = (0..1000)
        .map(|n| {
            if n == 0 {
                aside.clone()
            } else {
                PathBuf::from(format!("{}-{n}", aside.display()))
            }
        })
        .find(|candidate| !candidate.exists());
    let Some(aside) = aside else {
        tracing::error!(target: "gogosql_persistence", "The unreadable file {} could not be set aside: every name is taken.", path.display());
        return;
    };
    match std::fs::rename(path, &aside) {
        Ok(()) => {
            tracing::warn!(target: "gogosql_persistence", "The unreadable file was kept as {}.", aside.display())
        }
        Err(error) => {
            tracing::error!(target: "gogosql_persistence", "The unreadable file {} could not be set aside: {error}", path.display())
        }
    }
}

/// Serializes indented, without nulls (`JsonIgnoreCondition.WhenWritingNull`). Takes the tree by
/// value, so nothing is copied; a failure is returned, never written as an empty file.
pub(crate) fn to_pretty_bytes(value: Value) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec_pretty(&strip_nulls(value))
}

fn strip_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, strip_nulls(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(strip_nulls).collect()),
        other => other,
    }
}

/// The files have PascalCase property names (settings saved by earlier versions are in that
/// shape too); the models are camelCase. Renames every property name
/// recursively, except inside the properties named in `opaque` (case-insensitively), whose keys
/// are user data — a format's setting names, a connection's parameter names.
pub(crate) fn to_pascal_case(value: Value, opaque: &[&str]) -> Value {
    rename_keys(value, opaque, &|key| {
        change_first(key, char::to_ascii_uppercase)
    })
}

/// The reverse of [`to_pascal_case`], applied when reading.
pub(crate) fn to_camel_case(value: Value, opaque: &[&str]) -> Value {
    rename_keys(value, opaque, &|key| {
        change_first(key, char::to_ascii_lowercase)
    })
}

fn change_first(key: &str, change: fn(&char) -> char) -> String {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) => std::iter::once(change(&first)).chain(chars).collect(),
        None => String::new(),
    }
}

fn rename_keys(value: Value, opaque: &[&str], rename: &dyn Fn(&str) -> String) -> Value {
    match value {
        Value::Object(map) => {
            let mut renamed = Map::with_capacity(map.len());
            for (key, inner) in map {
                let is_opaque = opaque.iter().any(|name| name.eq_ignore_ascii_case(&key));
                let inner = if is_opaque {
                    inner
                } else {
                    rename_keys(inner, opaque, rename)
                };
                renamed.insert(rename(&key), inner);
            }
            Value::Object(renamed)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| rename_keys(item, opaque, rename))
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_atomic_write_replaces_the_file_and_leaves_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sql");
        std::fs::write(&path, "old text that is longer").unwrap();
        super::write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_atomic_write_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        // The target is a directory: the rename fails, nothing is lost or left behind.
        let path = dir.path().join("taken");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("inside.sql"), "keep").unwrap();
        assert!(super::write_atomic(&path, b"new").is_err());
        assert_eq!(
            std::fs::read_to_string(path.join("inside.sql")).unwrap(),
            "keep"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn an_atomic_write_creates_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new").join("a.json");
        super::write_atomic(&path, b"{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    }

    #[cfg(unix)]
    #[test]
    fn a_restricted_file_is_never_readable_by_others_while_it_is_written() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let folder = dir.path().to_path_buf();
        super::write_atomic_with(&path, |out| {
            let temporary = std::fs::read_dir(&folder)
                .unwrap()
                .filter_map(Result::ok)
                .find(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .expect("the temporary file exists while it is written");
            let mode = temporary.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode & 0o077, 0, "temporary mode {mode:o}");
            out.write_all(b"{\"a\":1}")
        })
        .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn casing_round_trips_and_leaves_opaque_maps_alone() {
        let camel = json!({ "id": 1, "formatSettings": { "delimiter": ";" }, "objects": [{ "name": "x" }] });
        let pascal = to_pascal_case(camel.clone(), &["formatSettings"]);
        assert_eq!(
            pascal,
            json!({ "Id": 1, "FormatSettings": { "delimiter": ";" }, "Objects": [{ "Name": "x" }] })
        );
        assert_eq!(to_camel_case(pascal, &["formatSettings"]), camel);
    }

    #[test]
    fn a_second_set_aside_in_the_same_second_gets_a_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.json");
        std::fs::write(&path, "1").unwrap();
        set_aside(&path);
        std::fs::write(&path, "2").unwrap();
        set_aside(&path);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn an_unread_file_belongs_to_its_loader_and_is_set_aside_before_it_is_saved_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w.json");
        // A directory in its place reads as an I/O error other than "not found".
        std::fs::create_dir(&path).unwrap();
        let owner = JsonFile::new(path.clone());
        let other = JsonFile::new(path.clone());
        assert_eq!(owner.load::<Vec<u32>>(), Vec::<u32>::new());
        let refused = owner.save(&vec![1u32]).unwrap_err();
        assert!(format!("{refused:?}").contains("GGS-STORE-0002"));
        // The file becomes readable and another value reads it: the owner's state is its own.
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "[7, 8]").unwrap();
        assert_eq!(other.load::<Vec<u32>>(), vec![7, 8]);
        owner.save(&vec![1u32]).unwrap();
        assert_eq!(owner.load::<Vec<u32>>(), vec![1]);
        let aside: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p != &path)
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), "[7, 8]");
    }

    #[test]
    fn nulls_are_not_written() {
        let bytes = to_pretty_bytes(json!({ "a": null, "b": { "c": null, "d": 1 } })).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("null"));
        assert!(text.contains("\"d\": 1"));
    }
}
