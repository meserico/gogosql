//! File plumbing shared by every store: atomic writes, setting aside a damaged file, and the
//! PascalCase property names the files are written with.

use std::path::{Path, PathBuf};

use gogosql_abstractions::GgsResult;
use parking_lot::Mutex;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

/// One store's JSON file, read and written whole: the one place the rule "a file that failed
/// to load is never saved over" lives (**Proxy**, GoF, in front of the file).
///
/// Loading gives the default when the file does not exist, and sets a damaged file aside
/// ([`set_aside`]) before giving the default. Any other read error (a sharing violation from an
/// antivirus or a sync client, a permission, an I/O error) also gives the default so the
/// application starts, but the file is remembered as unread, for the whole process (several
/// store values may front one file): every save is then refused with `GGS-STORE-0002` until a
/// load succeeds, so the data still in it is never replaced by a state that lacks it.
pub(crate) struct JsonFile {
    path: PathBuf,
    /// Serializes this value's loads and saves.
    gate: Mutex<()>,
}

/// The files whose last load could not read them, with the reason.
fn unread_files() -> &'static Mutex<std::collections::HashMap<PathBuf, String>> {
    static UNREAD: std::sync::OnceLock<Mutex<std::collections::HashMap<PathBuf, String>>> =
        std::sync::OnceLock::new();
    UNREAD.get_or_init(Default::default)
}

impl JsonFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            gate: Mutex::new(()),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The file's bytes; `None` when it does not exist, or when it could not be read (then
    /// remembered: saves are refused until a read succeeds).
    pub(crate) fn read(&self) -> Option<Vec<u8>> {
        let _gate = self.gate.lock();
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                unread_files().lock().remove(&self.path);
                Some(bytes)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                unread_files().lock().remove(&self.path);
                None
            }
            Err(error) => {
                tracing::error!(target: "gogosql_persistence", "{} could not be read; it will not be saved over: {error}", self.path.display());
                unread_files()
                    .lock()
                    .insert(self.path.clone(), error.to_string());
                None
            }
        }
    }

    /// The parsed file; the default when it is missing, could not be read, or is damaged (then
    /// set aside).
    pub(crate) fn load<T: DeserializeOwned + Default>(&self) -> T {
        let Some(bytes) = self.read() else {
            return T::default();
        };
        match serde_json::from_slice(crate::connections::strip_bom(&bytes)) {
            Ok(value) => value,
            Err(error) => {
                self.set_aside(&error);
                T::default()
            }
        }
    }

    /// Moves a file that does not parse out of the way of the next save.
    pub(crate) fn set_aside(&self, error: &dyn std::fmt::Display) {
        let _gate = self.gate.lock();
        tracing::error!(target: "gogosql_persistence", "{} is unreadable and was set aside: {error}", self.path.display());
        set_aside(&self.path);
    }

    /// Writes `bytes` in place, atomically; refused while the file could not be read.
    pub(crate) fn write(&self, bytes: &[u8]) -> GgsResult<()> {
        let _gate = self.gate.lock();
        if let Some(reason) = unread_files().lock().get(&self.path) {
            return Err(crate::errors::not_overwritten(&self.path, reason));
        }
        write_atomic(&self.path, bytes).map_err(|e| crate::errors::file_failed(&self.path, e))
    }

    pub(crate) fn save<T: Serialize + ?Sized>(&self, value: &T) -> GgsResult<()> {
        let bytes = serde_json::to_vec_pretty(value)
            .map_err(|e| crate::errors::file_failed(&self.path, e))?;
        self.write(&bytes)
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
    let written = std::fs::File::create(&temporary)
        .and_then(|file| {
            let mut out = std::io::BufWriter::with_capacity(64 * 1024, file);
            write(&mut out)?;
            out.flush()?;
            out.get_ref().sync_all()
        })
        .and_then(|()| {
            if let Ok(meta) = std::fs::metadata(path) {
                std::fs::set_permissions(&temporary, meta.permissions())?;
            }
            // `rename` replaces an existing destination on every platform std supports
            // (MoveFileEx with MOVEFILE_REPLACE_EXISTING on Windows).
            std::fs::rename(&temporary, path)
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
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

/// Serializes indented, without nulls (`JsonIgnoreCondition.WhenWritingNull`).
pub(crate) fn to_pretty_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(&strip_nulls(value.clone())).unwrap_or_default()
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
    fn nulls_are_not_written() {
        let bytes = to_pretty_bytes(&json!({ "a": null, "b": { "c": null, "d": 1 } }));
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("null"));
        assert!(text.contains("\"d\": 1"));
    }
}
