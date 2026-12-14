//! Headless UI tests of "Apply directly" with a script too large for a text box (a dump, or the
//! fake-data generator's INSERTs): only a bounded read-only preview is shown, Copy and Open in
//! editor are disabled, and Run streams the script to a real SQLite database statement by
//! statement, from memory or from a file.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_data::Session;
use gogosql_ui::admin::apply_sql::ApplySql;
use gogosql_ui::admin::script_stream::{LARGE_SCRIPT_BYTES, PREVIEW_BYTES};
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use std::sync::Arc;
use std::time::Duration;

mod common;

/// How the dialog gets its script.
#[derive(Clone, Copy)]
enum Source {
    Text,
    File,
}

struct Screen {
    dir: tempfile::TempDir,
    source: Source,
    app: Option<AppState>,
    session: Option<Arc<Session>>,
    overlay: Option<Box<dyn Overlay>>,
}

const ROWS: usize = 5_000;

/// A script of more than [`LARGE_SCRIPT_BYTES`], and longer than one 4 MB read window so the
/// stream crosses a window boundary: a table and INSERTs with semicolons inside their literals.
/// Few statements with long rows rather than many short ones: each INSERT commits on its own,
/// and a commit waits for the disk (on Windows 40 000 of them took over a minute).
fn script() -> String {
    let padding = "x; -- ".repeat(170);
    let mut sql = String::from("CREATE TABLE big (id INTEGER PRIMARY KEY, note TEXT);\n");
    for i in 0..ROWS {
        sql.push_str(&format!(
            "INSERT INTO big (id, note) VALUES ({i}, 'row; number {i} -- not a comment {padding}');\n"
        ));
    }
    assert!(sql.len() > LARGE_SCRIPT_BYTES);
    assert!(sql.len() > 4 * 1024 * 1024, "longer than one read window");
    sql
}

fn harness(source: Source) -> Harness<'static, Screen> {
    let screen = Screen {
        dir: tempfile::tempdir().unwrap(),
        source,
        app: None,
        session: None,
        overlay: None,
    };
    Harness::builder().with_size([900.0, 800.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            if s.app.is_none() {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let app = AppState::new(ui.ctx().clone(), paths, stores);
                let db = s.dir.path().join("big.db");
                let descriptor = ConnectionDescriptor {
                    id: uuid::Uuid::new_v4(),
                    display_name: "big".into(),
                    provider_id: ProviderId::new("sqlite"),
                    parameters: [("DataSource".to_string(), db.to_string_lossy().into())]
                        .into_iter()
                        .collect(),
                    environment: Default::default(),
                    is_read_only: false,
                };
                let session = app
                    .connections
                    .connect(&descriptor, &Default::default())
                    .expect("sqlite opens");
                let sql = script();
                let dialog = match s.source {
                    Source::Text => ApplySql::new(session.clone(), "Big", sql),
                    Source::File => {
                        let path = s.dir.path().join("big.sql");
                        std::fs::write(&path, &sql).unwrap();
                        let preview = sql[..PREVIEW_BYTES].to_string();
                        ApplySql::file(session.clone(), "Big", path, sql.len() as u64, preview)
                    }
                };
                s.overlay = Some(Box::new(dialog));
                s.session = Some(session);
                s.app = Some(app);
            }
            let app = s.app.as_mut().unwrap();
            if let Some(overlay) = &mut s.overlay {
                overlay.ui(ui, app);
            }
            app.take_commands();
        },
        screen,
    )
}

fn wait(h: &mut Harness<'static, Screen>, mut done: impl FnMut(&Harness<'static, Screen>) -> bool) {
    for _ in 0..3000 {
        h.step();
        if done(h) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out");
}

fn count(session: &Session) -> i64 {
    session
        .with_connection(|c| c.query("select count(*) from big", &[]))
        .ok()
        .and_then(|(_, rows)| rows.first()?.first()?.to_invariant_string())
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1)
}

fn runs_the_whole_script_from_a_preview(source: Source) {
    let mut h = harness(source);
    h.run_steps(3);
    // The text box holds the preview only, read-only.
    let field = h.get_by_label("SQL text");
    let shown = field.accesskit_node().value().unwrap_or_default().len();
    assert!(shown <= PREVIEW_BYTES, "the box holds {shown} bytes");
    h.get_by_label_contains("Large script");
    assert!(
        h.get_by_label_contains("Copy")
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        h.get_by_label_contains("Open in editor")
            .accesskit_node()
            .is_disabled()
    );
    h.get_by_label("Run").click();
    wait(&mut h, |h| h.query_by_label_contains("succeeded").is_some());
    assert!(
        h.query_by_label_contains(", 0 failed").is_some(),
        "every statement ran"
    );
    let session = h.state().session.clone().unwrap();
    assert_eq!(count(&session), ROWS as i64);
}

#[test]
fn a_large_text_is_previewed_and_streamed() {
    runs_the_whole_script_from_a_preview(Source::Text);
}

#[test]
fn a_large_file_is_previewed_and_streamed_from_disk() {
    runs_the_whole_script_from_a_preview(Source::File);
}
