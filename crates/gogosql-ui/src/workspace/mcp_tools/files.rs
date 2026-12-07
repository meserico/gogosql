//! The one file policy of the MCP tools: every tool that reads or writes a file named by the
//! client (`import_csv`, `export_query`, `backup`, `restore`) goes through [`FileRequest`], which
//! checks the path and asks the user before the file is touched. Reading is guarded exactly like
//! writing: a preview of a file is a read of that file.

use std::path::{Path, PathBuf};

/// What the tool does with the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAccess {
    /// The file is read on this machine (an import, a restore by a native tool).
    Read,
    /// The file is written on this machine (an export, a backup by a native tool).
    Write,
    /// The database server reads the path on its own machine (SQL Server RESTORE).
    ServerRead,
    /// The database server writes the path on its own machine (SQL Server BACKUP).
    ServerWrite,
}

impl FileAccess {
    fn on_server(self) -> bool {
        matches!(self, Self::ServerRead | Self::ServerWrite)
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Write => "Write",
            Self::ServerRead => "The server reads",
            Self::ServerWrite => "The server writes",
        }
    }
}

/// A checked file argument: build it with [`FileRequest::check`], then show
/// [`FileRequest::approval_text`] to the user before the tool touches the file.
#[derive(Debug, Clone)]
pub struct FileRequest {
    pub path: PathBuf,
    pub access: FileAccess,
}

impl FileRequest {
    /// The path policy: absolute, no `..`, never a hidden file nor a file inside a hidden
    /// folder of the home folder (`~/.ssh`, `~/.config`), and an extension from `extensions`
    /// (an empty entry allows a name with no extension, such as a DuckDB export folder).
    pub fn check(raw: &str, access: FileAccess, extensions: &[&str]) -> Result<Self, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("Refused: a file path is required.".into());
        }
        // Server paths may use either separator: they are checked as text.
        let parts: Vec<&str> = raw.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        let absolute = if access.on_server() {
            raw.starts_with('/') || raw.starts_with("\\\\") || is_drive_path(raw)
        } else {
            Path::new(raw).is_absolute()
        };
        if !absolute {
            return Err("Refused: the file path must be absolute.".into());
        }
        if parts.contains(&"..") {
            return Err("Refused: the file path may not contain '..'.".into());
        }
        let path = PathBuf::from(raw);
        let file_name = parts.last().copied().unwrap_or_default();
        if file_name.starts_with('.') || in_hidden_home_folder(&path) {
            return Err(
                "Refused: hidden files and hidden folders of the home folder are off limits."
                    .into(),
            );
        }
        let ext = file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !extensions.iter().any(|e| e.eq_ignore_ascii_case(&ext)) {
            let shown: Vec<String> = extensions
                .iter()
                .map(|e| {
                    if e.is_empty() {
                        "no extension".to_string()
                    } else {
                        format!(".{e}")
                    }
                })
                .collect();
            return Err(format!(
                "Refused: the file must end in {}.",
                shown.join(", ")
            ));
        }
        Ok(Self { path, access })
    }

    /// What the approval window shows: the verb, the path, whether a local file is replaced,
    /// then the tool's own detail (the SQL, the command, the target table).
    pub fn approval_text(&self, detail: &str) -> String {
        let state = match self.access {
            FileAccess::Write if self.path.exists() => " (replaces the existing file)",
            FileAccess::Write => " (new file)",
            _ => "",
        };
        format!(
            "{} {}{state}\n\n{detail}",
            self.access.verb(),
            self.path.display()
        )
    }
}

/// `C:\…` or `C:/…`.
fn is_drive_path(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn in_hidden_home_folder(path: &Path) -> bool {
    let home = ["HOME", "USERPROFILE"]
        .iter()
        .find_map(std::env::var_os)
        .map(PathBuf::from);
    home.as_deref()
        .and_then(|h| path.parent()?.strip_prefix(h).ok())
        .is_some_and(|rest| {
            rest.components().any(|c| {
                matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().starts_with('.'))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_refuses_relative_parent_hidden_and_foreign_extensions() {
        let ok = |raw: &str, a| FileRequest::check(raw, a, &["csv"]).is_ok();
        assert!(!ok("rows.csv", FileAccess::Read));
        assert!(!ok("/tmp/../etc/rows.csv", FileAccess::Read));
        assert!(!ok("/tmp/.rows.csv", FileAccess::Write));
        assert!(!ok("/tmp/rows.txt", FileAccess::Read));
        assert!(ok("/tmp/rows.CSV", FileAccess::Read));
        assert!(ok("C:\\backups\\rows.csv", FileAccess::ServerWrite));
        assert!(!ok("C:\\backups\\..\\rows.csv", FileAccess::ServerWrite));
        assert!(FileRequest::check("/tmp/export", FileAccess::Write, &[""]).is_ok());
        if let Some(home) = std::env::var_os("HOME") {
            let key = PathBuf::from(home).join(".ssh").join("id_ed25519.csv");
            assert!(!ok(&key.display().to_string(), FileAccess::Read));
        }
    }

    #[test]
    fn the_approval_names_the_access_and_the_path() {
        let r = FileRequest::check("/tmp/gogosql-none/x.csv", FileAccess::Read, &["csv"]).unwrap();
        assert!(
            r.approval_text("t")
                .starts_with("Read /tmp/gogosql-none/x.csv")
        );
    }
}
