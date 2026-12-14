//! Loads the example plugin (`examples/plugins/markdown-tools`) and runs its command and export
//! through the host, then checks the sandbox limits on it. The example is built here with
//! `cargo build --target wasm32-unknown-unknown`; without that target the test is skipped.

use gogosql_plugins::host::{self, Entry, ExportStream, Invocation, Limits};
use gogosql_plugins::store::read_manifest;
use gogosql_plugins::{Manifest, Permission};
use std::path::PathBuf;
use std::process::Command;

fn example_wasm() -> Option<Vec<u8>> {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/markdown-tools");
    let target = std::env::temp_dir().join("gogosql-example-plugin-target");
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "--release",
            "--quiet",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .status()
        .ok()?;
    if !status.success() {
        eprintln!(
            "skipped: cannot build the example plugin (is wasm32-unknown-unknown installed?)"
        );
        return None;
    }
    std::fs::read(target.join("wasm32-unknown-unknown/release/markdown_tools.wasm")).ok()
}

#[test]
fn the_example_plugin_runs_its_command_and_export_in_the_sandbox() {
    let Some(wasm) = example_wasm() else { return };
    let manifest = read_manifest(&wasm, None).expect("manifest section");
    assert_eq!(manifest.id, "example.markdown-tools");
    host::validate(&wasm, &manifest).expect("valid module");

    // The command upper-cases the selection.
    let effects = host::run(
        &wasm,
        &manifest,
        &Entry::Command("upper".into()),
        Invocation {
            editor_text: Some("select 1".into()),
            editor_selection: Some("select 1".into()),
            ..Default::default()
        },
        Limits::default(),
    )
    .expect("command runs");
    assert_eq!(effects.editor_inserts, ["SELECT 1"]);

    // The export writes a Markdown table of the grid.
    let grid = r#"{"columns":["id","name"],"rows":[["1","a"],["2",null]]}"#;
    let effects = host::run(
        &wasm,
        &manifest,
        &Entry::Export("markdown".into()),
        Invocation {
            grid: Some(grid.into()),
            ..Default::default()
        },
        Limits::default(),
    )
    .expect("export runs");
    let md = String::from_utf8(effects.output).unwrap();
    assert!(md.contains("| id | name |"), "{md}");
    assert!(md.contains("| 1 | a |"), "{md}");
    assert!(md.contains("| 2 | NULL |"), "{md}");

    // The format declares settings; the single-call ABI reads them with export_settings.
    let settings = &manifest.export_formats[0].settings;
    assert_eq!(
        settings.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["null", "align", "count"]
    );
    let effects = host::run(
        &wasm,
        &manifest,
        &Entry::Export("markdown".into()),
        Invocation {
            grid: Some(grid.into()),
            export_settings: Some(r#"{"null":"-","align":"right","count":false}"#.into()),
            ..Default::default()
        },
        Limits::default(),
    )
    .expect("export with settings runs");
    let md = String::from_utf8(effects.output).unwrap();
    assert!(md.contains("| 2 | - |") && md.contains(" ---: |"), "{md}");
    assert!(effects.notifications.is_empty());

    // The streaming ABI: many batches on one instance, far past the old 100 000-row cap.
    assert!(host::supports_streaming(&wasm));
    let mut stream = ExportStream::begin(
        &wasm,
        &manifest,
        "markdown",
        &["id".into(), "name".into()],
        &serde_json::json!({"null": "∅", "align": "center", "count": true}),
        Limits::default(),
        gogosql_abstractions::CancellationToken::new(),
    )
    .expect("stream begins");
    let batch: Vec<[Option<String>; 2]> = (0..5_000).map(|i| [Some(i.to_string()), None]).collect();
    let batch = serde_json::to_string(&batch).unwrap();
    let mut out = Vec::new();
    for _ in 0..24 {
        out.extend(stream.rows(&batch).expect("batch"));
    }
    let end = stream.end().expect("stream ends");
    out.extend(end.output);
    let md = String::from_utf8(out).unwrap();
    assert!(
        md.starts_with("| id | name |\n| :---: | :---: |\n"),
        "{}",
        &md[..60]
    );
    assert_eq!(md.lines().count(), 2 + 120_000);
    assert!(md.contains("| 4999 | ∅ |"));
    assert_eq!(end.notifications, ["120000 rows written as Markdown"]);

    // A tiny fuel budget stops it.
    let err = host::run(
        &wasm,
        &manifest,
        &Entry::Export("markdown".into()),
        Invocation {
            grid: Some(grid.into()),
            ..Default::default()
        },
        Limits {
            fuel: 50,
            ..Limits::default()
        },
    )
    .unwrap_err();
    assert_eq!(err, gogosql_plugins::PluginError::OutOfFuel);

    // Without the grid.read permission the export cannot read the grid.
    let restricted = Manifest {
        permissions: manifest
            .permissions
            .iter()
            .copied()
            .filter(|p| *p != Permission::GridRead)
            .collect(),
        ..manifest.clone()
    };
    let out = host::run(
        &wasm,
        &restricted,
        &Entry::Export("markdown".into()),
        Invocation {
            grid: Some(grid.into()),
            ..Default::default()
        },
        Limits::default(),
    );
    assert!(out.map(|e| e.output.is_empty()).unwrap_or(true));
}

/// The query browser: the host draws its dialog (the user thinks longer than the plugin's time
/// budget, which stands still meanwhile); Run queries (the query's time counts) and the rows
/// come back in a table; Close ends it.
#[test]
fn the_example_query_browser_uses_dialogs_and_queries() {
    let Some(wasm) = example_wasm() else { return };
    let manifest = read_manifest(&wasm, None).expect("manifest section");
    assert!(manifest.has(Permission::Ui) && manifest.has(Permission::Query));
    let shown = std::sync::Arc::new(std::sync::Mutex::new(
        Vec::<gogosql_plugins::ui::Dialog>::new(),
    ));
    let seen = shown.clone();
    let invocation = Invocation {
        query: Some(Ok(Box::new(
            |sql: &str, _: &gogosql_abstractions::CancellationToken| {
                Ok(serde_json::json!({"columns": ["q"], "rows": [[sql]]}).to_string())
            },
        ))),
        ui: Some(Box::new(move |d: &gogosql_plugins::ui::Dialog| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let mut seen = seen.lock().unwrap();
            seen.push(d.clone());
            let mut d = d.clone();
            if seen.len() == 1 {
                // The user edits the SQL and presses Run.
                for item in &mut d.items {
                    if let gogosql_plugins::ui::Item::Text { value, .. } = item {
                        *value = "select 42".into();
                    }
                }
                Some(d.answer("run"))
            } else {
                Some(d.answer("close"))
            }
        })),
        ..Default::default()
    };
    let limits = Limits {
        time: std::time::Duration::from_millis(250),
        ..Limits::default()
    };
    host::run(
        &wasm,
        &manifest,
        &Entry::Command("browse".into()),
        invocation,
        limits,
    )
    .expect("browser runs");
    let shown = shown.lock().unwrap();
    assert_eq!(shown.len(), 2);
    assert!(
        shown
            .iter()
            .all(|d| d.placement == gogosql_plugins::ui::Placement::Panel),
        "the browser docks as a panel"
    );
    let table = shown[1]
        .items
        .iter()
        .find_map(|i| match i {
            gogosql_plugins::ui::Item::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .expect("the second dialog shows the rows");
    assert_eq!(table, [[serde_json::json!("select 42")]]);
}

#[test]
fn a_module_with_a_forbidden_import_is_refused() {
    let wasm = wat::parse_str(
        r#"(module (import "env" "system" (func (param i32) (result i32)))
                   (memory (export "memory") 1)
                   (func (export "gogosql_alloc") (param i32) (result i32) (i32.const 0)))"#,
    )
    .unwrap();
    let err = host::validate(&wasm, &Manifest::default()).unwrap_err();
    assert_eq!(
        err,
        gogosql_plugins::PluginError::ForbiddenImport("env::system".into())
    );
    // Instantiating it anyway fails too: the linker offers no such function.
    assert!(
        host::run(
            &wasm,
            &Manifest::default(),
            &Entry::Command("x".into()),
            Invocation::default(),
            Limits::default()
        )
        .is_err()
    );
}
