//! Putting a verified package in place of the running application, per system.
//!
//! **Strategy** (GoF): [`InstallKind`] is how this copy was installed, and owns how it is
//! replaced: the Windows installer runs once the app has exited, an AppImage file is swapped
//! atomically, a macOS bundle is swapped from the mounted disk image after its code signature
//! verified. A copy that cannot replace itself (a development build, a distribution package)
//! only offers the download page.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::UpdateError;

/// How the running copy was installed, so how it is updated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// Installed by the Windows installer: the new installer runs over it.
    WindowsInstaller,
    /// Running from this AppImage file.
    AppImage(PathBuf),
    /// Running from this macOS application bundle.
    MacBundle(PathBuf),
    /// Cannot replace itself: the release page is offered instead.
    Manual,
}

impl InstallKind {
    /// How the running copy was installed.
    pub fn detect() -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        Self::detect_from(
            std::env::consts::OS,
            &exe,
            std::env::var_os("APPIMAGE").map(PathBuf::from),
        )
    }

    /// [`InstallKind::detect`] from its inputs: the system, the executable's path and the
    /// `APPIMAGE` variable the AppImage runtime sets.
    pub fn detect_from(os: &str, exe: &Path, appimage: Option<PathBuf>) -> Self {
        match os {
            // The installer leaves its uninstaller next to the executable; a build tree has none.
            "windows" if exe.with_file_name("unins000.exe").is_file() => Self::WindowsInstaller,
            "linux" => match appimage {
                Some(path) if path.is_file() => Self::AppImage(path),
                _ => Self::Manual,
            },
            "macos" => exe
                .ancestors()
                .find(|p| p.extension().is_some_and(|e| e == "app"))
                .map_or(Self::Manual, |b| Self::MacBundle(b.to_path_buf())),
            _ => Self::Manual,
        }
    }

    /// Whether the update can be downloaded and installed from within the app.
    pub fn installs_in_place(&self) -> bool {
        !matches!(self, Self::Manual)
    }

    /// Whether putting the package in place takes a visible step before the restart (the
    /// AppImage and bundle swaps); the Windows installer runs after the app exited.
    pub fn replaces_before_restart(&self) -> bool {
        matches!(self, Self::AppImage(_) | Self::MacBundle(_))
    }
}

/// The program started when the app exits: the installer, or the replaced application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relaunch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, OsString)>,
}

impl Relaunch {
    fn program(program: impl Into<PathBuf>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(OsString::from).collect(),
            env: Vec::new(),
        }
    }

    /// Starts it, detached: the app exits right after.
    pub fn spawn(&self) -> Result<(), UpdateError> {
        Command::new(&self.program)
            .args(&self.args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .spawn()
            .map(drop)
            .map_err(|e| UpdateError::InstallFailed(format!("{}: {e}", self.program.display())))
    }
}

/// The silent switches of the Windows installer: progress shown, no question, no reboot, and
/// the app started again at the end (`/RELAUNCH=1`, read by `installer/windows/gogosql.iss`).
pub const WINDOWS_INSTALLER_ARGS: [&str; 4] =
    ["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"];

/// Puts `package` in place for `kind` (the swap itself, for an AppImage or a bundle) and
/// returns what to start once the app exits.
pub fn prepare(kind: &InstallKind, package: &Path) -> Result<Relaunch, UpdateError> {
    match kind {
        InstallKind::WindowsInstaller => Ok(windows_installer(package)),
        InstallKind::AppImage(target) => {
            replace_file(target, package)?;
            Ok(Relaunch::program(target, &[]))
        }
        InstallKind::MacBundle(bundle) => {
            replace_bundle(bundle, package)?;
            let mut relaunch = Relaunch::program("open", &["-n"]);
            relaunch.args.push(bundle.as_os_str().to_owned());
            Ok(relaunch)
        }
        InstallKind::Manual => Err(UpdateError::NotInstallable),
    }
}

/// The installer needs administrator rights: PowerShell's `Start-Process` goes through the
/// shell, which asks for them (a plain process start would be refused). The path travels in a
/// variable, so no quoting can break it.
fn windows_installer(package: &Path) -> Relaunch {
    let switches = WINDOWS_INSTALLER_ARGS
        .iter()
        .map(|a| format!("'{a}'"))
        .collect::<Vec<_>>()
        .join(",");
    let mut relaunch = Relaunch::program(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
        ],
    );
    relaunch.args.push(OsString::from(format!(
        "Start-Process -FilePath $env:GOGOSQL_INSTALLER -ArgumentList {switches}"
    )));
    relaunch
        .env
        .push(("GOGOSQL_INSTALLER".into(), package.as_os_str().to_owned()));
    relaunch
}

/// Replaces the file `target` with `package` atomically: copied next to it, made executable,
/// flushed, then renamed over it. The running copy keeps its open file until it exits.
pub fn replace_file(target: &Path, package: &Path) -> Result<(), UpdateError> {
    let name = target
        .file_name()
        .ok_or_else(|| UpdateError::InstallFailed(target.display().to_string()))?;
    let mut staged_name = OsString::from(".");
    staged_name.push(name);
    staged_name.push(".update");
    let staged = target.with_file_name(staged_name);
    let result = (|| {
        std::fs::copy(package, &staged)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        }
        // Flushed through a handle opened for writing: Windows refuses to flush a read-only
        // one (access denied).
        std::fs::OpenOptions::new()
            .write(true)
            .open(&staged)?
            .sync_all()?;
        std::fs::rename(&staged, target)
    })();
    result.map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        UpdateError::InstallFailed(format!("{}: {e}", target.display()))
    })
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() {
        Ok(text)
    } else {
        Err(format!("{program}: {}", text.trim()))
    }
}

/// Detaches the mounted disk image whatever happens.
struct Mounted(PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = run(
            "hdiutil",
            &["detach".as_ref(), "-force".as_ref(), self.0.as_os_str()],
        );
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// The Team ID in `codesign -dv` output.
fn team_id(codesign_output: &str) -> Option<&str> {
    codesign_output
        .lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != "not set")
}

/// Mounts the dmg, checks the new bundle's code signature (valid, accepted by Gatekeeper, and
/// by the same team as the running one when that one is signed), swaps it in place of `bundle`
/// and unmounts.
fn replace_bundle(bundle: &Path, dmg: &Path) -> Result<(), UpdateError> {
    let parent = bundle
        .parent()
        .ok_or_else(|| UpdateError::InstallFailed(bundle.display().to_string()))?;
    let mount = std::env::temp_dir().join(format!("gogosql-update-{}", std::process::id()));
    std::fs::create_dir_all(&mount)?;
    run(
        "hdiutil",
        &[
            "attach".as_ref(),
            "-nobrowse".as_ref(),
            "-readonly".as_ref(),
            "-noautoopen".as_ref(),
            "-mountpoint".as_ref(),
            mount.as_os_str(),
            dmg.as_os_str(),
        ],
    )
    .map_err(UpdateError::InstallFailed)?;
    let mounted = Mounted(mount);
    let new_app = std::fs::read_dir(&mounted.0)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "app") && p.is_dir())
        .ok_or_else(|| UpdateError::InstallFailed("no application in the disk image".into()))?;

    run(
        "codesign",
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            new_app.as_os_str(),
        ],
    )
    .map_err(UpdateError::CodeSignature)?;
    run(
        "spctl",
        &[
            "--assess".as_ref(),
            "--type".as_ref(),
            "execute".as_ref(),
            new_app.as_os_str(),
        ],
    )
    .map_err(UpdateError::CodeSignature)?;
    let display = |p: &Path| run("codesign", &["-dv".as_ref(), p.as_os_str()]).ok();
    if let Some(current) = display(bundle)
        .as_deref()
        .and_then(team_id)
        .map(str::to_string)
    {
        let new = display(&new_app);
        if new.as_deref().and_then(team_id) != Some(current.as_str()) {
            return Err(UpdateError::CodeSignature(format!(
                "the new application is not signed by team {current}"
            )));
        }
    }

    let name = bundle.file_name().unwrap_or_default().to_string_lossy();
    let staged = parent.join(format!(".{name}.update"));
    let old = parent.join(format!(".{name}.old"));
    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&old);
    // ditto keeps the bundle's extended attributes, links and signature intact.
    run("ditto", &[new_app.as_os_str(), staged.as_os_str()]).map_err(UpdateError::InstallFailed)?;
    std::fs::rename(bundle, &old)
        .map_err(|e| UpdateError::InstallFailed(format!("{}: {e}", bundle.display())))?;
    if let Err(e) = std::fs::rename(&staged, bundle) {
        // Put the running version back: the update failed, the app still works.
        let _ = std::fs::rename(&old, bundle);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(UpdateError::InstallFailed(format!(
            "{}: {e}",
            bundle.display()
        )));
    }
    let _ = std::fs::remove_dir_all(&old);
    drop(mounted);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_kind_follows_how_the_app_runs() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("GoGoSql.AppImage");
        std::fs::write(&image, b"x").unwrap();
        let exe = Path::new("/tmp/.mount_x/usr/bin/gogosql");
        assert_eq!(
            InstallKind::detect_from("linux", exe, Some(image.clone())),
            InstallKind::AppImage(image)
        );
        assert_eq!(
            InstallKind::detect_from("linux", exe, None),
            InstallKind::Manual
        );
        assert_eq!(
            InstallKind::detect_from(
                "macos",
                Path::new("/Applications/GoGoSql.app/Contents/MacOS/gogosql"),
                None
            ),
            InstallKind::MacBundle("/Applications/GoGoSql.app".into())
        );
        assert_eq!(
            InstallKind::detect_from("macos", Path::new("/src/target/debug/gogosql"), None),
            InstallKind::Manual
        );
        let exe = dir.path().join("gogosql.exe");
        assert_eq!(
            InstallKind::detect_from("windows", &exe, None),
            InstallKind::Manual
        );
        std::fs::write(dir.path().join("unins000.exe"), b"x").unwrap();
        assert_eq!(
            InstallKind::detect_from("windows", &exe, None),
            InstallKind::WindowsInstaller
        );
        assert!(!InstallKind::Manual.installs_in_place());
    }

    #[test]
    fn an_appimage_is_replaced_atomically_and_stays_executable() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("GoGoSql.AppImage");
        let package = dir.path().join("new.AppImage");
        std::fs::write(&target, b"old").unwrap();
        std::fs::write(&package, b"new").unwrap();
        let relaunch = prepare(&InstallKind::AppImage(target.clone()), &package).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(relaunch.program, target);
        assert!(!dir.path().join(".GoGoSql.AppImage.update").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111);
        }
    }

    #[test]
    fn the_windows_installer_runs_silently_and_relaunches() {
        let relaunch = prepare(
            &InstallKind::WindowsInstaller,
            Path::new(r"C:\a b\setup.exe"),
        )
        .unwrap();
        let command = relaunch.args.last().unwrap().to_string_lossy().into_owned();
        for switch in WINDOWS_INSTALLER_ARGS {
            assert!(command.contains(switch), "{command}");
        }
        assert_eq!(relaunch.env[0].1, OsString::from(r"C:\a b\setup.exe"));
        assert_eq!(
            prepare(&InstallKind::Manual, Path::new("x")),
            Err(UpdateError::NotInstallable)
        );
    }

    #[test]
    fn the_team_id_is_read_from_codesign() {
        assert_eq!(
            team_id("Identifier=x\nTeamIdentifier=ABCDE12345\n"),
            Some("ABCDE12345")
        );
        assert_eq!(team_id("TeamIdentifier=not set\n"), None);
    }
}
