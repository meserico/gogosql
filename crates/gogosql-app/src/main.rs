//! The `gogosql` executable: everything lives in `gogosql-ui`; this binary only starts it.
//!
//! `gogosql --mcp-stdio [...]` runs the MCP tools over stdin/stdout instead of opening the
//! window (see docs/features/mcp-server.md).

// A release build is a windowed application: without this Windows opens a console beside it.
// (The stdio MCP mode still works there: the pipes are inherited from the client that starts it.)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    let args = arguments(std::env::args_os().skip(1));
    if args.iter().any(|a| a == "--mcp-stdio") {
        std::process::exit(gogosql_ui::workspace::mcp_stdio::run(args));
    }
    // A failure to start is logged and shown (a message box on Windows) by `run` itself.
    if gogosql_ui::run().is_err() {
        std::process::exit(1);
    }
}

/// The command-line arguments as text. An argument that is not valid Unicode (a file name in an
/// older 8-bit encoding, passed by a launcher) is converted lossily instead of stopping the program.
fn arguments(raw: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    raw.map(|a| a.to_string_lossy().into_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::arguments;
    use std::ffi::OsString;

    #[test]
    fn plain_arguments_pass_through() {
        let args = arguments(["--mcp-stdio", "-c", "dev"].into_iter().map(OsString::from));
        assert_eq!(args, ["--mcp-stdio", "-c", "dev"]);
    }

    #[cfg(unix)]
    #[test]
    fn invalid_unicode_does_not_panic() {
        use std::os::unix::ffi::OsStringExt;
        let args = arguments([OsString::from_vec(vec![b'a', 0xff, b'b'])].into_iter());
        assert_eq!(args, ["a\u{fffd}b"]);
    }
}
