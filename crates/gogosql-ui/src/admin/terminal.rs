//! "Open terminal": the engine's own command-line client, started
//! in the platform's terminal with the connection's parameters. The password travels in the
//! child's environment (PGPASSWORD, MYSQL_PWD, SQLCMDPASSWORD), never on its command line.

use crate::commands::AppCommand;
use gogosql_data::admin::NativeCommand;
use std::process::Command;

/// Starts `cmd` in a terminal; on failure, the dialog that says why (with the command line).
pub fn open_command(cmd: NativeCommand) -> Option<AppCommand> {
    launch(&cmd).err().map(|e| {
        AppCommand::ShowConfirmation(Box::new(crate::overlays::confirmation::Confirmation::new(
            crate::i18n::t("Admin_TerminalFailed"),
            format!("{e}\n\n{}", cmd.display()),
            crate::i18n::t("Common_Ok"),
            Vec::new(),
        )))
    })
}

/// Starts the program in a new terminal window. One body per system, so each ends in its own
/// tail expression.
#[cfg(target_os = "windows")]
pub fn launch(cmd: &NativeCommand) -> Result<(), String> {
    {
        // No `cmd /C start`: cmd.exe would reparse the line, so `&`, `|`, `^`, `<` or `>`
        // in a host or database name would run a second command. The client is started
        // directly in a console of its own instead; Rust quotes each argument for it.
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args).creation_flags(CREATE_NEW_CONSOLE);
        for (k, v) in &cmd.env {
            c.env(k, v);
        }
        c.spawn().map(super::reap).map_err(|e| e.to_string())
    }
}

/// Starts the program in a new terminal window.
#[cfg(target_os = "macos")]
pub fn launch(cmd: &NativeCommand) -> Result<(), String> {
    {
        // Terminal.app does not pass our environment on: a throwaway script carries it.
        let dir = std::env::temp_dir();
        let path = dir.join(format!("gogosql-term-{}.command", uuid::Uuid::new_v4()));
        let mut script = String::from("#!/bin/sh\n");
        for (k, v) in &cmd.env {
            script.push_str(&format!("export {k}='{}'\n", v.replace('\'', "'\\''")));
        }
        script.push_str(&format!("rm -f {}\n", sh_quote(&path.to_string_lossy())));
        script.push_str("exec ");
        script.push_str(&sh_quote(&cmd.program));
        for a in &cmd.args {
            script.push(' ');
            script.push_str(&sh_quote(a));
        }
        script.push('\n');
        // The script holds the password: it is created owner-only in one step (never
        // world-readable, not even for an instant), deletes itself as its first act, and is
        // removed here when Terminal cannot be started.
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(&path)
                .map_err(|e| e.to_string())?;
            if let Err(e) = file.write_all(script.as_bytes()) {
                let _ = std::fs::remove_file(&path);
                return Err(e.to_string());
            }
        }
        let launched = Command::new("open")
            .arg("-a")
            .arg("Terminal")
            .arg(&path)
            .status();
        match launched {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => {
                let _ = std::fs::remove_file(&path);
                Err(format!("open: {status}"))
            }
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e.to_string())
            }
        }
    }
}

/// Starts the program in a new terminal window.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn launch(cmd: &NativeCommand) -> Result<(), String> {
    {
        let candidates: [(&str, &[&str]); 8] = [
            ("x-terminal-emulator", &["-e"]),
            ("gnome-terminal", &["--"]),
            ("konsole", &["-e"]),
            ("xfce4-terminal", &["-x"]),
            ("ptyxis", &["--"]),
            ("alacritty", &["-e"]),
            ("kitty", &[]),
            ("xterm", &["-e"]),
        ];
        // A terminal that is not installed is skipped; any other failure is the one reported.
        let mut last: Option<String> = None;
        for (terminal, prefix) in candidates {
            let mut c = Command::new(terminal);
            c.args(prefix).arg(&cmd.program).args(&cmd.args);
            for (k, v) in &cmd.env {
                c.env(k, v);
            }
            match c.spawn() {
                Ok(child) => {
                    super::reap(child);
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => last = Some(format!("{terminal}: {e}")),
            }
        }
        Err(last.unwrap_or_else(|| {
            format!(
                "GGS-ADMIN-0040: {}",
                crate::i18n::t("Admin_NoTerminalEmulator")
            )
        }))
    }
}

#[cfg(target_os = "macos")]
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
