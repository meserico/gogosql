//! The MCP tools that write or compare go through the app's own engines (grid writer, import
//! service, database copy, schema and data compare): checked end to end on two SQLite files.

use super::json_value;
use crate::workspace::mcp_tools::{McpHost, call_tool};
use gogosql_abstractions::Value;
use gogosql_abstractions::{
    CancellationToken, ConnectionDescriptor, McpMode, McpSettings, ProviderId,
};
use gogosql_data::Session;
use serde_json::{Value as Json, json};
use std::sync::Arc;

struct Host {
    settings: McpSettings,
    sessions: Vec<Arc<Session>>,
    /// Answers every approval with "no".
    refuse: bool,
}

impl McpHost for Host {
    fn settings(&self) -> McpSettings {
        self.settings.clone()
    }
    fn connections(&self) -> Vec<Json> {
        Vec::new()
    }
    fn session(
        &self,
        key: &str,
        _: &gogosql_abstractions::CancellationToken,
    ) -> Result<Arc<Session>, String> {
        self.sessions
            .iter()
            .find(|s| s.descriptor().display_name == key)
            .cloned()
            .ok_or_else(|| format!("no {key}"))
    }
    fn approve(
        &self,
        _connection: &str,
        _sql: &str,
        _: &gogosql_abstractions::CancellationToken,
    ) -> bool {
        !self.refuse
    }
    fn record(&self, _peer: &str, _tool: &str, _detail: &str, _outcome: &str) {}
    fn instructions(&self) -> &'static str {
        ""
    }
}

fn open(dir: &std::path::Path, name: &str) -> Arc<Session> {
    let provider = gogosql_providers::all()
        .into_iter()
        .find(|p| p.id() == ProviderId::new("sqlite"))
        .expect("sqlite provider");
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: provider.id(),
        parameters: [(
            "DataSource".to_string(),
            dir.join(format!("{name}.db")).display().to_string(),
        )]
        .into(),
        environment: Default::default(),
        is_read_only: false,
    };
    let s = Arc::new(Session::new(provider, descriptor));
    s.open(&CancellationToken::none()).expect("open");
    s
}

fn raw(s: &Session, sql: &str) {
    s.with_connection(|c| c.execute(sql, &[]))
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn count(s: &Session, sql: &str) -> String {
    let (_, rows) = s.with_connection(|c| c.query(sql, &[])).unwrap();
    rows[0][0].to_string()
}

fn host(dir: &std::path::Path, mode: McpMode) -> Host {
    let mut settings = McpSettings::default();
    settings.set_mode(mode);
    let a = open(dir, "a");
    let b = open(dir, "b");
    for s in [&a, &b] {
        raw(
            s,
            "CREATE TABLE IF NOT EXISTS t (id INTEGER PRIMARY KEY, name TEXT, amount REAL)",
        );
    }
    Host {
        settings,
        sessions: vec![a, b],
        refuse: false,
    }
}

fn call(h: &Host, tool: &str, args: Json) -> Result<Json, String> {
    call_tool(tool, &args, "test", h, &CancellationToken::new())
}

#[test]
fn edit_rows_uses_the_grid_writer() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadWrite);
    let a = &h.sessions[0];
    raw(a, "INSERT INTO t VALUES (1, 'one', 1.0), (2, 'two', 2.0)");
    // Preview: bound-statement shapes written with literals, nothing run.
    let preview = call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t",
               "insert": [{"id": "3", "name": "three"}],
               "update": [{"where": {"id": 1}, "set": {"name": "uno"}}],
               "delete": [{"id": 2}]}),
    )
    .unwrap();
    assert_eq!(preview["applied"], false);
    let text = preview["preview"].as_str().unwrap();
    assert!(
        text.contains("INSERT") && text.contains("UPDATE") && text.contains("DELETE"),
        "{text}"
    );
    assert_eq!(count(a, "SELECT count(*) FROM t"), "2");
    // Applied in one transaction.
    let done = call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "apply": true,
               "insert": [{"id": "3", "name": "three"}],
               "update": [{"where": {"id": 1}, "set": {"name": "uno"}}],
               "delete": [{"id": 2}]}),
    )
    .unwrap();
    assert_eq!(done["affectedRows"], 3, "{done}");
    assert_eq!(count(a, "SELECT name FROM t WHERE id = 1"), "uno");
    assert_eq!(count(a, "SELECT count(*) FROM t"), "2");
    // Concurrency detection: the client read 'one', the row now says 'uno': a conflict, no write.
    let e = call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "apply": true,
               "update": [{"where": {"id": 1}, "set": {"name": "x"}, "original": {"name": "one"}}]}),
    )
    .unwrap_err();
    assert!(
        e.to_lowercase().contains("changed") || e.contains("Concurrent"),
        "{e}"
    );
    assert_eq!(count(a, "SELECT name FROM t WHERE id = 1"), "uno");
    // With the right original it goes through.
    call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "apply": true,
               "update": [{"where": {"id": 1}, "set": {"name": "x"}, "original": {"name": "uno"}}]}),
    )
    .unwrap();
    assert_eq!(count(a, "SELECT name FROM t WHERE id = 1"), "x");
    // A key that matches nothing rolls the whole set back.
    let e = call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "apply": true,
               "insert": [{"id": 9, "name": "nine"}],
               "delete": [{"id": 42}]}),
    );
    assert!(e.is_err());
    assert_eq!(count(a, "SELECT count(*) FROM t WHERE id = 9"), "0");
}

#[test]
fn edit_rows_takes_json_values_literally_and_refuses_non_key_where_columns() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadWrite);
    let a = &h.sessions[0];
    raw(a, "INSERT INTO t VALUES (1, 'one', 1.0)");
    // `""` is an empty text, never NULL.
    call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "apply": true,
               "update": [{"where": {"id": 1}, "set": {"name": ""}}]}),
    )
    .unwrap();
    assert_eq!(count(a, "SELECT count(*) FROM t WHERE name = ''"), "1");
    // A `where` column outside the key is refused with the reason, not ignored.
    let e = call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "apply": true,
               "update": [{"where": {"id": 1, "name": "zzz"}, "set": {"name": "x"}}]}),
    )
    .unwrap_err();
    assert!(e.contains("not part of the key"), "{e}");
    assert_eq!(count(a, "SELECT name FROM t WHERE id = 1"), "");
    // The value rule: only JSON null is NULL; exact spellings take the column's kind.
    use gogosql_abstractions::ValueKind;
    assert_eq!(
        json_value(&json!(""), Some(ValueKind::Int)),
        Value::Text(String::new())
    );
    assert_eq!(json_value(&json!(null), Some(ValueKind::Text)), Value::Null);
    assert_eq!(json_value(&json!("7"), Some(ValueKind::Int)), Value::Int(7));
    assert_eq!(
        json_value(&json!(" 7"), Some(ValueKind::Int)),
        Value::Text(" 7".into())
    );
}

#[test]
fn a_stopped_call_ends_its_catalogue_walks() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadOnly);
    let stopped = CancellationToken::new();
    stopped.cancel();
    for (tool, args) in [
        ("list_objects", json!({"connection": "a"})),
        ("er_diagram", json!({"connection": "a"})),
        ("describe_table", json!({"connection": "a", "table": "t"})),
        (
            "schema_compare",
            json!({"source": "a", "target": "b", "schema": "main"}),
        ),
    ] {
        let e = call_tool(tool, &args, "test", &h, &stopped).unwrap_err();
        assert!(e.starts_with("Stopped"), "{tool}: {e}");
    }
}

#[test]
fn edit_rows_follows_the_powers() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadOnly);
    let e = call(
        &h,
        "edit_rows",
        json!({"connection": "a", "table": "t", "insert": [{"id": 1}]}),
    )
    .unwrap_err();
    assert!(e.contains("Refused"), "{e}");
}

#[test]
fn import_csv_uses_the_import_service() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadWrite);
    let file = dir.path().join("rows.csv");
    std::fs::write(&file, "id,name,amount\n1,\"a, b\",1.5\n2,c,2\n").unwrap();
    let path = file.display().to_string();
    // Files is not in Read-write: refused before anything is read.
    let e = call(
        &h,
        "import_csv",
        json!({"connection": "a", "table": "t", "path": path}),
    )
    .unwrap_err();
    assert!(e.contains("Refused"), "{e}");
    let mut h = h;
    h.settings.set_mode(McpMode::Administrator);
    let preview = call(
        &h,
        "import_csv",
        json!({"connection": "a", "table": "t", "path": path}),
    )
    .unwrap();
    assert_eq!(
        preview["mappedColumns"].as_array().unwrap().len(),
        3,
        "{preview}"
    );
    let done = call(
        &h,
        "import_csv",
        json!({"connection": "a", "table": "t", "path": path, "apply": true}),
    )
    .unwrap();
    assert_eq!(done["rows"], 2, "{done}");
    assert_eq!(
        count(&h.sessions[0], "SELECT name FROM t WHERE id = 1"),
        "a, b"
    );
}

#[test]
fn transfer_and_compare_use_the_app_engines() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadWrite);
    let (a, b) = (&h.sessions[0], &h.sessions[1]);
    raw(
        a,
        "INSERT INTO t VALUES (1, 'one', 1.0), (2, 'two', 2.0), (3, 'three', 3.0)",
    );
    raw(a, "CREATE VIEW v AS SELECT id FROM t");
    // A filtered copy (a plain read on the source), appended.
    let preview = call(
        &h,
        "transfer_table",
        json!({"source": "a", "target": "b", "table": "t", "where": "id < 3"}),
    )
    .unwrap();
    assert_eq!(preview["applied"], false);
    let done = call(
        &h,
        "transfer_table",
        json!({"source": "a", "target": "b", "table": "t", "where": "id < 3", "apply": true}),
    )
    .unwrap();
    assert_eq!(done["rows"], 2, "{done}");
    // A filter that writes is refused.
    let e = call(
        &h,
        "transfer_table",
        json!({"source": "a", "target": "b", "table": "t", "where": "1 = 1; DELETE FROM t", "apply": true}),
    )
    .unwrap_err();
    assert!(e.contains("Refused"), "{e}");
    // Truncate needs TRUNCATE (in Read-write) and recreate DROP + CREATE.
    raw(b, "UPDATE t SET amount = 2.0004 WHERE id = 2");

    // Data compare: one to insert; id 2 differs unless the tolerance covers it.
    let cmp = call(
        &h,
        "data_compare",
        json!({"source": "a", "target": "b", "table": "t"}),
    )
    .unwrap();
    assert_eq!(cmp["toInsert"], 1, "{cmp}");
    assert_eq!(cmp["toUpdate"], 1, "{cmp}");
    assert_eq!(cmp["identical"], 1, "{cmp}");
    assert!(cmp["syncScript"].as_array().unwrap().len() == 2);
    let cmp = call(
        &h,
        "data_compare",
        json!({"source": "a", "target": "b", "table": "t", "tolerance": 0.001}),
    )
    .unwrap();
    assert_eq!(cmp["toUpdate"], 0, "{cmp}");
    let cmp = call(
        &h,
        "data_compare",
        json!({"source": "a", "target": "b", "table": "t", "ignore": "amount", "keys": "id"}),
    )
    .unwrap();
    assert_eq!(cmp["toUpdate"], 0, "{cmp}");

    // Schema compare: the view exists only in the source; with an extra column the table differs.
    raw(b, "ALTER TABLE t ADD COLUMN extra TEXT");
    let cmp = call(&h, "schema_compare", json!({"source": "a", "target": "b"})).unwrap();
    let objects = cmp["objects"].as_array().unwrap();
    assert!(
        objects
            .iter()
            .any(|o| o["name"] == "v" && o["status"] == "onlyInSource" && o["kind"] == "View"),
        "{cmp}"
    );
    assert!(
        objects
            .iter()
            .any(|o| o["name"] == "t" && o["status"] == "different"),
        "{cmp}"
    );
    assert!(!cmp["syncScript"].as_array().unwrap().is_empty());
}

#[test]
fn export_query_streams_reads_and_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::Administrator);
    let a = &h.sessions[0];
    raw(a, "INSERT INTO t VALUES (1, 'x,y', 1.5), (2, NULL, 2.0)");
    let path = dir.path().join("out.csv");
    let done = call(
        &h,
        "export_query",
        json!({"connection": "a", "sql": "SELECT id, name FROM t ORDER BY id",
               "path": path.display().to_string()}),
    )
    .unwrap();
    assert_eq!(done["rows"], 2, "{done}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"x,y\""), "{text}");
    let e = call(
        &h,
        "export_query",
        json!({"connection": "a", "sql": "DELETE FROM t",
               "path": path.display().to_string()}),
    )
    .unwrap_err();
    assert!(e.contains("only exports reads"), "{e}");
    assert_eq!(count(a, "SELECT count(*) FROM t"), "2");
}

#[test]
fn run_query_refuses_huge_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadOnly);
    let e = call(
        &h,
        "run_query",
        json!({"connection": "a", "sql": "SELECT 1", "offset": u64::MAX}),
    )
    .unwrap_err();
    assert!(e.contains("offset"), "{e}");
}

/// A host with an allow-list and a library: the library tools return only allowed connections.
struct LibraryHost {
    settings: McpSettings,
    /// What `list_connections` offers (the allowed connections).
    offered: Vec<Json>,
    library: crate::workspace::mcp_tools::Library,
}

impl McpHost for LibraryHost {
    fn settings(&self) -> McpSettings {
        self.settings.clone()
    }
    fn connections(&self) -> Vec<Json> {
        self.offered.clone()
    }
    fn session(
        &self,
        key: &str,
        _: &gogosql_abstractions::CancellationToken,
    ) -> Result<Arc<Session>, String> {
        Err(format!("no {key}"))
    }
    fn approve(
        &self,
        _connection: &str,
        _sql: &str,
        _: &gogosql_abstractions::CancellationToken,
    ) -> bool {
        false
    }
    fn record(&self, _peer: &str, _tool: &str, _detail: &str, _outcome: &str) {}
    fn instructions(&self) -> &'static str {
        ""
    }
    fn library(&self) -> Option<&crate::workspace::mcp_tools::Library> {
        Some(&self.library)
    }
}

#[test]
fn library_tools_follow_the_allow_list() {
    use gogosql_persistence::{QueryHistoryEntry, WorkSessionRecord, WorkSessions};
    let dir = tempfile::tempdir().unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    paths.ensure_created().unwrap();
    let library = crate::stores::Stores::open(&paths, gogosql_providers::registry()).library();
    let (dev, prod) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    for (id, name, sql) in [
        (dev, "Dev", "SELECT 1"),
        (prod, "Prod", "UPDATE secret SET x = 1"),
    ] {
        library
            .history
            .add(QueryHistoryEntry {
                id: uuid::Uuid::new_v4(),
                executed_at: chrono::Utc::now(),
                connection_id: id,
                connection_name: name.into(),
                sql: sql.into(),
                duration_ms: 1,
                row_count: None,
                succeeded: true,
                error: None,
                database: None,
            })
            .unwrap();
    }
    library
        .work
        .save(&WorkSessions {
            sessions: vec![WorkSessionRecord {
                id: uuid::Uuid::new_v4(),
                name: "w".into(),
                connection_ids: vec![dev, prod],
                ..WorkSessionRecord::default()
            }],
            ..WorkSessions::default()
        })
        .unwrap();
    let mut settings = McpSettings::default();
    settings.set_mode(McpMode::ReadOnly);
    settings.allowed_connections = vec!["dev".into()];
    let host = LibraryHost {
        settings,
        library,
        offered: vec![json!({"id": dev.to_string(), "name": "Dev"})],
    };
    let history = call_tool(
        "query_history",
        &json!({}),
        "t",
        &host,
        &CancellationToken::new(),
    )
    .unwrap();
    let text = history.to_string();
    assert!(text.contains("SELECT 1"));
    assert!(!text.contains("secret"), "Prod history leaked: {text}");
    let work = call_tool(
        "work_sessions",
        &json!({}),
        "t",
        &host,
        &CancellationToken::new(),
    )
    .unwrap();
    let ids = &work[0]["connectionIds"];
    assert_eq!(ids, &json!([dev.to_string()]));
}

#[test]
fn export_query_refuses_unsafe_paths_and_asks_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = host(dir.path(), McpMode::Administrator);
    let target = dir.path().join("out.csv");
    for bad in ["relative.csv", "/tmp/../etc/x.csv"] {
        let r = call_tool(
            "export_query",
            &json!({"connection": "a", "sql": "SELECT 1", "path": bad}),
            "t",
            &host,
            &CancellationToken::new(),
        );
        assert!(r.is_err(), "{bad} was accepted");
    }
    let hidden = dir.path().join(".hidden.csv");
    assert!(
        call_tool(
            "export_query",
            &json!({"connection": "a", "sql": "SELECT 1", "path": hidden}),
            "t",
            &host,
            &CancellationToken::new(),
        )
        .is_err()
    );
    host.refuse = true;
    let refused = call_tool(
        "export_query",
        &json!({"connection": "a", "sql": "SELECT 1", "path": target}),
        "t",
        &host,
        &CancellationToken::new(),
    );
    assert!(refused.is_err());
    assert!(!target.exists(), "written without approval");
    host.refuse = false;
    call_tool(
        "export_query",
        &json!({"connection": "a", "sql": "SELECT 1", "path": target}),
        "t",
        &host,
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(target.exists());
}

#[test]
fn every_file_tool_refuses_a_private_key_and_asks_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = host(dir.path(), McpMode::Administrator);
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .expect("a home folder");
    let key = home.join(".ssh").join("id_ed25519").display().to_string();
    let key_csv = home
        .join(".ssh")
        .join("id_ed25519.csv")
        .display()
        .to_string();
    let parent = dir.path().join("..").join("x.csv").display().to_string();
    for path in [&key, &key_csv, &parent, &"relative.csv".to_string()] {
        for (tool, args) in [
            (
                "import_csv",
                json!({"connection": "a", "table": "t", "path": path}),
            ),
            (
                "import_csv",
                json!({"connection": "a", "table": "t", "path": path, "apply": true}),
            ),
            (
                "export_query",
                json!({"connection": "a", "sql": "SELECT 1", "path": path}),
            ),
            ("backup", json!({"connection": "a", "path": path})),
            ("restore", json!({"connection": "a", "path": path})),
        ] {
            let e = call(&h, tool, args).unwrap_err();
            assert!(e.starts_with("Refused"), "{tool} {path}: {e}");
        }
    }
    // A preview reads the file: the user is asked first, and a "no" reads nothing.
    let file = dir.path().join("rows.csv");
    std::fs::write(&file, "id,name,amount\n1,a,1\n").unwrap();
    h.refuse = true;
    let e = call(
        &h,
        "import_csv",
        json!({"connection": "a", "table": "t", "path": file}),
    )
    .unwrap_err();
    assert!(e.contains("did not approve"), "{e}");
}

#[test]
fn a_transfer_stops_with_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let h = host(dir.path(), McpMode::ReadWrite);
    raw(&h.sessions[0], "INSERT INTO t VALUES (1, 'one', 1.0)");
    let server = CancellationToken::new();
    server.cancel();
    let e = call_tool(
        "transfer_table",
        &json!({"source": "a", "target": "b", "table": "t", "apply": true}),
        "t",
        &h,
        &server,
    )
    .unwrap_err();
    assert!(e.starts_with("Stopped"), "{e}");
    assert_eq!(count(&h.sessions[1], "SELECT COUNT(*) FROM t"), "0");
}
