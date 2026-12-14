//! The one file policy of the MCP tools: every tool that reads or writes a file named by the
//! client (`import_csv`, `export_query`, `backup`, `restore`) goes through [`FileRequest`], which
//! checks the path and asks the user before the file is touched. Reading is guarded exactly like
//! writing: a preview of a file is a read of that file.

use std::path::{Component, Path, PathBuf};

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
    /// The path policy: absolute, no `..`, an extension from `extensions` (an empty entry
    /// allows a name with no extension, such as a DuckDB export folder), and, for a file on this
    /// machine, the rules of [`LocalGuard`] applied to the canonical path.
    pub fn check(raw: &str, access: FileAccess, extensions: &[&str]) -> Result<Self, String> {
        Self::check_with(raw, access, extensions, &LocalGuard::current())
    }

    /// [`FileRequest::check`] against an explicit guard (tests).
    fn check_with(
        raw: &str,
        access: FileAccess,
        extensions: &[&str],
        guard: &LocalGuard,
    ) -> Result<Self, String> {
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
        let file_name = parts.last().copied().unwrap_or_default();
        if file_name.starts_with('.') {
            return Err(HIDDEN.into());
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
        let path = if access.on_server() {
            PathBuf::from(raw)
        } else {
            guard.resolve(raw, access)?
        };
        Ok(Self { path, access })
    }

    /// Checks the path again, right before the tool touches it: the approval may have taken
    /// minutes, during which the file or a folder on its way could have become a link or moved
    /// into a protected place. Refused unless it still resolves to the place approved.
    pub fn recheck(&self) -> Result<(), String> {
        self.recheck_with(&LocalGuard::current())
    }

    fn recheck_with(&self, guard: &LocalGuard) -> Result<(), String> {
        if self.access.on_server() {
            return Ok(());
        }
        let raw = self.path.to_str().ok_or(CHANGED)?;
        match guard.resolve(raw, self.access) {
            Ok(now) if now == self.path => Ok(()),
            Ok(_) => Err(CHANGED.into()),
            Err(e) => Err(e),
        }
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

const CHANGED: &str = "Refused: the file changed after it was approved.";
const HIDDEN: &str = "Refused: hidden files and hidden folders of the home folder are off limits.";
const PROTECTED: &str =
    "Refused: the application's own folders and the system configuration folders are off limits.";

/// The rules for a file on this machine. The path is resolved first (the file for a read, the
/// folder for a write: a file that does not exist yet has only its folder resolved), so
/// another spelling of the same place (`/proc/self/root/…`, another letter case, a link) is
/// judged where it really points; then it is refused when it lies inside a protected folder
/// (the app's data folder, the platform's configuration, data and cache folders, the system
/// configuration) or inside a hidden folder of the home folder.
#[derive(Debug, Clone)]
struct LocalGuard {
    home: Option<PathBuf>,
    protected: Vec<PathBuf>,
    /// The temporary folder, allowed even where it lies inside a protected one or under a
    /// hidden folder rule of the home (Windows keeps it under `%LOCALAPPDATA%`).
    scratch: Option<PathBuf>,
    /// Windows and macOS volumes ignore letter case by default.
    fold_case: bool,
}

impl LocalGuard {
    /// The guard for this process: the home folder and the protected folders, resolved.
    fn current() -> Self {
        Self::from_vars(|k| std::env::var_os(k))
    }

    /// Built from environment lookups, so a test can name the data folder.
    fn from_vars(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let base = directories::BaseDirs::new();
        let home = base
            .as_ref()
            .map(|b| b.home_dir().to_path_buf())
            .or_else(|| {
                ["HOME", "USERPROFILE"]
                    .iter()
                    .find_map(|k| var(k))
                    .map(PathBuf::from)
            });
        let mut protected: Vec<PathBuf> = Vec::new();
        if let Some(dir) = var("GOGOSQL_DATA_DIR").filter(|d| !d.is_empty()) {
            protected.push(PathBuf::from(dir));
        }
        protected.push(gogosql_core::AppPaths::new().user_data_dir().to_path_buf());
        if let Some(b) = &base {
            protected.extend(
                [
                    b.config_dir(),
                    b.config_local_dir(),
                    b.data_dir(),
                    b.data_local_dir(),
                    b.cache_dir(),
                    b.preference_dir(),
                ]
                .map(Path::to_path_buf),
            );
        }
        for key in [
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
        ] {
            if let Some(dir) = var(key).filter(|d| !d.is_empty()) {
                protected.push(PathBuf::from(dir));
            }
        }
        if cfg!(windows) {
            for key in ["ProgramData", "SystemRoot"] {
                if let Some(dir) = var(key).filter(|d| !d.is_empty()) {
                    protected.push(PathBuf::from(dir));
                }
            }
        } else {
            protected.push(PathBuf::from("/etc"));
            if cfg!(target_os = "macos") {
                protected.push(PathBuf::from("/Library/Preferences"));
                protected.push(PathBuf::from("/private/etc"));
            }
        }
        let mut guard = Self::new(home, protected, cfg!(any(windows, target_os = "macos")));
        guard.scratch = std::fs::canonicalize(std::env::temp_dir())
            .map(plain)
            .ok()
            // A temporary folder that is the home folder itself lends nothing.
            .filter(|t| guard.home.as_deref() != Some(t.as_path()));
        guard
    }

    /// Resolves every folder once, keeping the spelling given when it cannot be resolved.
    fn new(home: Option<PathBuf>, protected: Vec<PathBuf>, fold_case: bool) -> Self {
        let canon = |p: PathBuf| std::fs::canonicalize(&p).map(plain).unwrap_or(p);
        let mut protected: Vec<PathBuf> = protected
            .into_iter()
            .filter(|p| p.is_absolute())
            .map(canon)
            .collect();
        protected.sort();
        protected.dedup();
        Self {
            home: home.map(canon),
            protected,
            scratch: None,
            fold_case,
        }
    }

    /// The canonical path of `raw`, or the reason it is refused.
    fn resolve(&self, raw: &str, access: FileAccess) -> Result<PathBuf, String> {
        if is_device_path(raw) {
            return Err("Refused: device and verbatim paths are not accepted.".into());
        }
        let path = Path::new(raw);
        let unresolved = || "Refused: the file path cannot be resolved.".to_string();
        let canonical = match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err("Refused: the file may not be a symbolic link.".into());
            }
            Ok(_) => std::fs::canonicalize(path).map_err(|_| unresolved())?,
            Err(_) if access == FileAccess::Write => {
                let name = path.file_name().ok_or_else(unresolved)?;
                let parent = path.parent().ok_or_else(unresolved)?;
                std::fs::canonicalize(parent)
                    .map_err(|_| unresolved())?
                    .join(name)
            }
            Err(_) => return Err("Refused: the file does not exist.".into()),
        };
        let canonical = plain(canonical);
        if canonical
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        {
            return Err(HIDDEN.into());
        }
        let in_scratch = self
            .scratch
            .as_deref()
            .filter(|t| within(&canonical, t, self.fold_case).is_some());
        // The temporary folder is exempt only from the folders that hold it: a protected
        // folder inside it (a throwaway data folder) is still refused.
        let protected = self.protected.iter().any(|dir| {
            within(&canonical, dir, self.fold_case).is_some()
                && !in_scratch.is_some_and(|t| within(t, dir, self.fold_case).is_some())
        });
        if protected {
            return Err(PROTECTED.into());
        }
        // The temporary folder is not the home's hidden configuration even where the home
        // holds it (Windows keeps it under `%LOCALAPPDATA%`, and temporary folders are often
        // named `.tmp…`): inside it only a hidden file itself is refused, as on systems whose
        // temporary folder lies outside the home.
        let hidden = in_scratch.is_none()
            && self
                .home
                .as_deref()
                .and_then(|h| within(&canonical, h, self.fold_case))
                .is_some_and(|rest| {
                    rest.iter().any(
                    |c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.')),
                )
                });
        if hidden {
            return Err(HIDDEN.into());
        }
        Ok(canonical)
    }
}

/// The components of `path` after `dir`, when `path` lies inside `dir` (or is `dir`).
fn within<'a>(path: &'a Path, dir: &Path, fold_case: bool) -> Option<Vec<Component<'a>>> {
    let mut rest = path.components();
    for want in dir.components() {
        let got = rest.next()?;
        let same = if fold_case {
            got.as_os_str().to_string_lossy().to_lowercase()
                == want.as_os_str().to_string_lossy().to_lowercase()
        } else {
            got == want
        };
        if !same {
            return None;
        }
    }
    Some(rest.collect())
}

/// `\\?\…` (verbatim) and `\\.\…` (device) spellings, refused as typed by the client.
fn is_device_path(raw: &str) -> bool {
    let r = raw.replace('/', "\\");
    r.starts_with("\\\\?\\") || r.starts_with("\\\\.\\") || r.starts_with("\\??\\")
}

/// Drops the verbatim prefix Windows' canonical paths carry (`\\?\C:\…` → `C:\…`,
/// `\\?\UNC\s\x` → `\\s\x`), so the path compares with the folders and reads normally.
fn plain(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        return PathBuf::from(format!("\\\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix("\\\\?\\")
        && is_drive_path(rest)
    {
        return PathBuf::from(rest);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guard whose home is `home` and whose only protected folder is `data`.
    fn guard(home: &Path, data: &Path) -> LocalGuard {
        LocalGuard::new(Some(home.into()), vec![data.into()], false)
    }

    #[test]
    fn the_policy_refuses_relative_parent_hidden_and_foreign_extensions() {
        let dir = tempfile::tempdir().unwrap();
        let g = guard(&dir.path().join("home"), &dir.path().join("data"));
        let rows = dir.path().join("rows.CSV");
        std::fs::write(&rows, "a").unwrap();
        let ok = |raw: &str, a| FileRequest::check_with(raw, a, &["csv"], &g).is_ok();
        assert!(!ok("rows.csv", FileAccess::Read));
        assert!(!ok("/tmp/../etc/rows.csv", FileAccess::Read));
        assert!(!ok("/tmp/.rows.csv", FileAccess::Write));
        assert!(!ok("/tmp/rows.txt", FileAccess::Read));
        assert!(ok(&rows.display().to_string(), FileAccess::Read));
        assert!(!ok(
            &dir.path().join("none.csv").display().to_string(),
            FileAccess::Read
        ));
        assert!(ok(
            &dir.path().join("new.csv").display().to_string(),
            FileAccess::Write
        ));
        assert!(ok("C:\\backups\\rows.csv", FileAccess::ServerWrite));
        assert!(!ok("C:\\backups\\..\\rows.csv", FileAccess::ServerWrite));
        let folder = dir.path().join("export").display().to_string();
        assert!(FileRequest::check_with(&folder, FileAccess::Write, &[""], &g).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_turned_into_a_link_after_the_check_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let g = guard(&home, &dir.path().join("data"));
        let out = dir.path().join("out.csv");
        let r =
            FileRequest::check_with(&out.display().to_string(), FileAccess::Write, &["csv"], &g)
                .unwrap();
        assert!(r.recheck_with(&g).is_ok());
        std::os::unix::fs::symlink(home.join(".ssh").join("k.csv"), &out).unwrap();
        assert!(r.recheck_with(&g).is_err());
    }

    #[test]
    fn hidden_folders_of_the_home_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh").join("k.csv"), "x").unwrap();
        let g = guard(&home, &dir.path().join("data"));
        let key = home.join(".ssh").join("k.csv").display().to_string();
        assert!(FileRequest::check_with(&key, FileAccess::Read, &["csv"], &g).is_err());
        assert!(FileRequest::check_with(&key, FileAccess::Write, &["csv"], &g).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_spelling_of_the_home_is_resolved_first() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::write(home.join(".config").join("x.txt"), "x").unwrap();
        let g = guard(&home, &dir.path().join("data"));
        let raw = format!(
            "/proc/self/root{}",
            home.join(".config").join("x.txt").display()
        );
        assert!(FileRequest::check_with(&raw, FileAccess::Read, &["txt"], &g).is_err());
        let new = format!(
            "/proc/self/root{}",
            home.join(".config").join("n.txt").display()
        );
        assert!(FileRequest::check_with(&new, FileAccess::Write, &["txt"], &g).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused_and_linked_folders_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh").join("k.txt"), "x").unwrap();
        let g = guard(&home, &dir.path().join("data"));
        let link = dir.path().join("l.txt");
        std::os::unix::fs::symlink(home.join(".ssh").join("k.txt"), &link).unwrap();
        let raw = link.display().to_string();
        assert!(FileRequest::check_with(&raw, FileAccess::Read, &["txt"], &g).is_err());
        assert!(FileRequest::check_with(&raw, FileAccess::Write, &["txt"], &g).is_err());
        // A linked folder: the new file is judged inside the folder the link points to.
        let folder = dir.path().join("lf");
        std::os::unix::fs::symlink(home.join(".ssh"), &folder).unwrap();
        let raw = folder.join("new.txt").display().to_string();
        assert!(FileRequest::check_with(&raw, FileAccess::Write, &["txt"], &g).is_err());
    }

    #[test]
    fn the_data_folder_is_refused_even_when_not_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("profile");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("connections.json"), "[]").unwrap();
        let g = LocalGuard::from_vars(|k| {
            (k == "GOGOSQL_DATA_DIR").then(|| data.clone().into_os_string())
        });
        let raw = data.join("connections.json").display().to_string();
        assert!(FileRequest::check_with(&raw, FileAccess::Write, &["json"], &g).is_err());
        assert!(FileRequest::check_with(&raw, FileAccess::Read, &["json"], &g).is_err());
        let fine = dir.path().join("out.json").display().to_string();
        assert!(FileRequest::check_with(&fine, FileAccess::Write, &["json"], &g).is_ok());
    }

    #[test]
    fn folded_case_matches_another_spelling_of_a_folder() {
        let p = Path::new("/Users/U/.ssh/k.txt");
        assert!(within(p, Path::new("/users/u"), true).is_some());
        assert!(within(p, Path::new("/users/u"), false).is_none());
    }

    #[test]
    fn device_and_verbatim_spellings_are_refused() {
        assert!(is_device_path(r"\\?\C:\Users\u\.aws\x.csv"));
        assert!(is_device_path(r"\\.\PhysicalDrive0"));
        assert!(is_device_path("//?/C:/x.csv"));
        assert!(!is_device_path(r"\\server\share\x.csv"));
        assert_eq!(plain(PathBuf::from(r"\\?\C:\x")), PathBuf::from(r"C:\x"));
        assert_eq!(
            plain(PathBuf::from(r"\\?\UNC\s\x")),
            PathBuf::from(r"\\s\x")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_fold_case_and_refuse_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("Home");
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        std::fs::create_dir_all(dir.path().join("Data")).unwrap();
        let g = LocalGuard::new(Some(home.clone()), vec![dir.path().join("Data")], true);
        let upper = home
            .join(".aws")
            .join("c.csv")
            .display()
            .to_string()
            .to_uppercase();
        assert!(FileRequest::check_with(&upper, FileAccess::Write, &["csv"], &g).is_err());
        let verbatim = format!(r"\\?\{}", dir.path().join("x.csv").display());
        assert!(FileRequest::check_with(&verbatim, FileAccess::Write, &["csv"], &g).is_err());
        let data = dir
            .path()
            .join("data")
            .join("settings.json")
            .display()
            .to_string();
        assert!(FileRequest::check_with(&data, FileAccess::Write, &["json"], &g).is_err());
    }

    #[test]
    fn the_approval_names_the_access_and_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let g = guard(&dir.path().join("home"), &dir.path().join("data"));
        let file = dir.path().join("x.csv");
        std::fs::write(&file, "a").unwrap();
        let canon = std::fs::canonicalize(&file).unwrap();
        let r =
            FileRequest::check_with(&file.display().to_string(), FileAccess::Read, &["csv"], &g)
                .unwrap();
        assert!(
            r.approval_text("t")
                .starts_with(&format!("Read {}", plain(canon).display()))
        );
    }
}
