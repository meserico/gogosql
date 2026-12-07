//! The `gogosql` executable: everything lives in `gogosql-ui`; this binary only starts it.
//!
//! `gogosql --mcp-stdio [...]` runs the MCP tools over stdin/stdout instead of opening the
//! window (see docs/features/mcp-server.md).

// A release build is a windowed application: without this Windows opens a console beside it.
// (The stdio MCP mode still works there: the pipes are inherited from the client that starts it.)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--mcp-stdio") {
        std::process::exit(gogosql_ui::workspace::mcp_stdio::run(args));
    }
    if let Err(error) = gogosql_ui::run() {
        eprintln!("GoGoSql could not start: {error}");
        std::process::exit(1);
    }
}
