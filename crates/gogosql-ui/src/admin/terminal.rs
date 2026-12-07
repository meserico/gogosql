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

/// Starts the program in a new terminal window.
pub fn launch(cmd: &NativeCommand) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let mut c = Command::new("cmd");
        c.arg("/C")
            .arg("start")
            .arg("")
            .arg(&cmd.program)
            .args(&cmd.args);
        for (k, v) in &cmd.env {
            c.env(k, v);
        }
        return c.spawn().map(|_| ()).map_err(|e| e.to_string());
    }
    #[cfg(target_os = "macos")]
    {
        // Terminal.app does not pass our environment on: a throwaway script carries it.
        let dir = std::env::temp_dir();
        let path = dir.join(format!("gogosql-term-{}.command", uuid::Uuid::new_v4()));
        let mut script = String::from("#!/bin/sh\n");
        for (k, v) in &cmd.env {
            script.push_str(&format!("export {k}='{}'\n", v.replace('\'', "'\\''")));
        }
        script.push_str(&format!("rm -f '{}'\n", path.display()));
        script.push_str("exec ");
        script.push_str(&sh_quote(&cmd.program));
        for a in &cmd.args {
            script.push(' ');
            script.push_str(&sh_quote(a));
        }
        script.push('\n');
        std::fs::write(&path, script).map_err(|e| e.to_string())?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        return Command::new("open")
            .arg("-a")
            .arg("Terminal")
            .arg(&path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string());
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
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
        let mut last = String::from("no terminal emulator found");
        for (terminal, prefix) in candidates {
            let mut c = Command::new(terminal);
            c.args(prefix).arg(&cmd.program).args(&cmd.args);
            for (k, v) in &cmd.env {
                c.env(k, v);
            }
            match c.spawn() {
                Ok(_) => return Ok(()),
                Err(e) => last = format!("{terminal}: {e}"),
            }
        }
        Err(last)
    }
}

#[allow(dead_code)]
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
