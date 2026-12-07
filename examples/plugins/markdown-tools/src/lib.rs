//! Example GoGoSql plugin: an export format (the grid as a Markdown table), a command
//! (upper-case the editor's selection, or its whole text) and a query browser: a dialog drawn by
//! the host (declarative UI) whose Run button queries the connection and shows the rows in a
//! table, until Close. The browser asks for `"placement": "panel"`, so it opens as a dockable
//! document tab that each Run redraws in place. `query` and `ui_show` suspend the plugin while the host works or the user
//! decides, so neither counts against its time budget.
//!
//! The export implements both ABIs: the streaming one (`gogosql_export_begin` / `_rows` /
//! `_end`, used by GoGoSql for any number of rows) and the single-call `gogosql_export`.
//!
//! The manifest travels inside the module, in the `gogosql.manifest` custom section.

use std::alloc::{Layout, alloc};

// ---- manifest --------------------------------------------------------------------------------

const MANIFEST: &str = r#"{
  "id": "example.markdown-tools",
  "name": "Markdown tools",
  "version": "1.0.0",
  "description": "Exports the grid as a Markdown table; upper-cases the editor selection.",
  "author": "GoGoSql examples",
  "permissions": ["grid.read", "editor.read", "editor.write", "commands", "export", "query", "ui"],
  "commands": [
    { "id": "upper", "title": "Upper-case selection" },
    { "id": "browse", "title": "Query browser" }
  ],
  "exportFormats": [{
    "id": "markdown", "title": "Markdown table", "extension": "md",
    "settings": [
      { "id": "null", "title": "NULL as", "type": "text", "default": "NULL" },
      { "id": "align", "title": "Alignment", "type": "choice", "choices": ["left", "center", "right"], "default": "left" },
      { "id": "count", "title": "Notify the row count", "type": "bool", "default": "true" }
    ]
  }]
}"#;

#[unsafe(link_section = "gogosql.manifest")]
#[used]
static MANIFEST_SECTION: [u8; MANIFEST.len()] = {
    let bytes = MANIFEST.as_bytes();
    let mut out = [0u8; MANIFEST.len()];
    let mut i = 0;
    while i < bytes.len() {
        out[i] = bytes[i];
        i += 1;
    }
    out
};

// ---- host functions --------------------------------------------------------------------------

#[link(wasm_import_module = "gogosql")]
unsafe extern "C" {
    fn log(ptr: *const u8, len: usize);
    fn notify(ptr: *const u8, len: usize);
    fn grid_json() -> i64;
    fn editor_text() -> i64;
    fn editor_selection() -> i64;
    fn editor_insert(ptr: *const u8, len: usize) -> i32;
    fn output_write(ptr: *const u8, len: usize) -> i32;
    fn export_settings() -> i64;
    fn query(ptr: *const u8, len: usize) -> i64;
    fn ui_show(ptr: *const u8, len: usize) -> i64;
}

/// Takes ownership of a block the host filled (`(ptr << 32) | len`); `None` for a negative
/// answer (-1 not permitted, -2 not available, -3 refused).
fn take(answer: i64) -> Option<String> {
    if answer < 0 {
        return None;
    }
    let ptr = (answer >> 32) as u32 as usize as *mut u8;
    let len = (answer & 0xffff_ffff) as usize;
    // The block came from `gogosql_alloc` with exactly this size.
    let bytes = unsafe { Vec::from_raw_parts(ptr, len, len.max(1)) };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn say(text: &str) {
    unsafe { notify(text.as_ptr(), text.len()) }
}

fn trace(text: &str) {
    unsafe { log(text.as_ptr(), text.len()) }
}

// ---- exports ---------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn gogosql_alloc(len: usize) -> *mut u8 {
    unsafe { alloc(Layout::from_size_align(len.max(1), 1).unwrap()) }
}

fn id(ptr: *mut u8, len: usize) -> String {
    take(((ptr as i64) << 32) | len as i64).unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "C" fn gogosql_command(ptr: *mut u8, len: usize) -> i32 {
    match id(ptr, len).as_str() {
        "upper" => {
            let text =
                take(unsafe { editor_selection() }).or_else(|| take(unsafe { editor_text() }));
            let Some(text) = text else {
                trace("no editor text");
                return 1;
            };
            let upper = text.to_uppercase();
            unsafe { editor_insert(upper.as_ptr(), upper.len()) };
            0
        }
        "browse" => browse(),
        other => {
            trace(&format!("unknown command {other}"));
            2
        }
    }
}

/// The query browser: shows the dialog, runs the SQL on Run, shows the rows, until Close.
fn browse() -> i32 {
    let mut sql = String::from("select 1");
    let mut table: Option<Value> = None;
    let mut message = String::from("Type a query and press Run.");
    loop {
        let mut items = vec![
            serde_json::json!({"type": "label", "text": message}),
            serde_json::json!({"type": "text", "id": "sql", "label": "SQL", "value": sql, "multiline": true}),
        ];
        if let Some(t) = &table {
            items.push(serde_json::json!({"type": "separator"}));
            items.push(serde_json::json!({"type": "table", "columns": t["columns"], "rows": t["rows"]}));
        }
        let dialog = serde_json::json!({
            "title": "Query browser",
            // A dockable tab redrawn in place, rather than a floating window.
            "placement": "panel",
            "items": items,
            "buttons": [{"id": "run", "label": "Run"}, {"id": "close", "label": "Close"}],
        })
        .to_string();
        // -2: the dialog was closed.
        let Some(answer) = take(unsafe { ui_show(dialog.as_ptr(), dialog.len()) }) else {
            return 0;
        };
        let Ok(answer) = serde_json::from_str::<Value>(&answer) else {
            return 3;
        };
        if answer["button"] != "run" {
            return 0;
        }
        sql = answer["values"]["sql"].as_str().unwrap_or_default().to_string();
        match take(unsafe { query(sql.as_ptr(), sql.len()) }) {
            None => {
                message = "No connection, or the query permission was refused.".into();
                table = None;
            }
            Some(json) => {
                let result: Value = serde_json::from_str(&json).unwrap_or(Value::Null);
                if let Some(error) = result["error"].as_str() {
                    message = format!("Error: {error}");
                    table = None;
                } else {
                    let n = result["rows"].as_array().map_or(0, Vec::len);
                    message = format!("{n} rows");
                    table = Some(result);
                }
            }
        }
    }
}

// ---- the Markdown export ------------------------------------------------------------------

use serde_json::Value;
use std::cell::RefCell;

/// The format's settings, as the wizard handed them.
struct Settings {
    null: String,
    align: String,
    count: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        Self {
            null: v["null"].as_str().unwrap_or("NULL").to_string(),
            align: v["align"].as_str().unwrap_or("left").to_string(),
            count: v["count"].as_bool().unwrap_or(true),
        }
    }
    fn cell(&self, v: &Value) -> String {
        match v {
            Value::String(s) => s.replace('|', "\\|").replace('\n', " "),
            Value::Null => self.null.clone(),
            other => other.to_string(),
        }
    }
    fn header(&self, columns: &[Value]) -> String {
        let names: Vec<String> = columns.iter().map(|c| self.cell(c)).collect();
        let rule = match self.align.as_str() {
            "center" => " :---: |",
            "right" => " ---: |",
            _ => " --- |",
        };
        format!("| {} |\n|{}\n", names.join(" | "), rule.repeat(names.len()))
    }
    fn rows(&self, rows: &[Value]) -> String {
        let mut out = String::new();
        for row in rows {
            let cells: Vec<String> = row
                .as_array()
                .map(|r| r.iter().map(|c| self.cell(c)).collect())
                .unwrap_or_default();
            out.push_str(&format!("| {} |\n", cells.join(" | ")));
        }
        out
    }
}

fn write(text: &str) {
    unsafe { output_write(text.as_ptr(), text.len()) };
}

/// The state of a streaming export between calls.
struct Stream {
    settings: Settings,
    rows: usize,
}

thread_local! {
    static STREAM: RefCell<Option<Stream>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
pub extern "C" fn gogosql_export_begin(ptr: *mut u8, len: usize) -> i32 {
    let Ok(header) = serde_json::from_str::<Value>(&id(ptr, len)) else {
        return 3;
    };
    if header["format"] != "markdown" {
        return 2;
    }
    let settings = Settings::from(&header["settings"]);
    let columns = header["columns"].as_array().cloned().unwrap_or_default();
    write(&settings.header(&columns));
    STREAM.with(|s| *s.borrow_mut() = Some(Stream { settings, rows: 0 }));
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn gogosql_export_rows(ptr: *mut u8, len: usize) -> i32 {
    let Ok(rows) = serde_json::from_str::<Vec<Value>>(&id(ptr, len)) else {
        return 3;
    };
    STREAM.with(|s| match s.borrow_mut().as_mut() {
        Some(stream) => {
            write(&stream.settings.rows(&rows));
            stream.rows += rows.len();
            0
        }
        None => 4,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn gogosql_export_end() -> i32 {
    match STREAM.with(|s| s.borrow_mut().take()) {
        Some(stream) => {
            if stream.settings.count {
                say(&format!("{} rows written as Markdown", stream.rows));
            }
            0
        }
        None => 4,
    }
}

/// The single-call ABI: the whole grid at once.
#[unsafe(no_mangle)]
pub extern "C" fn gogosql_export(ptr: *mut u8, len: usize) -> i32 {
    if id(ptr, len) != "markdown" {
        return 2;
    }
    let Some(json) = take(unsafe { grid_json() }) else {
        trace("no grid in front");
        return 1;
    };
    let Ok(grid) = serde_json::from_str::<Value>(&json) else {
        return 3;
    };
    let settings = take(unsafe { export_settings() })
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null);
    let settings = Settings::from(&settings);
    let columns = grid["columns"].as_array().cloned().unwrap_or_default();
    let rows = grid["rows"].as_array().cloned().unwrap_or_default();
    write(&settings.header(&columns));
    write(&settings.rows(&rows));
    if settings.count {
        say(&format!("{} rows written as Markdown", rows.len()));
    }
    0
}
