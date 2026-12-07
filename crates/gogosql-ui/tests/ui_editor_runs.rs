//! Headless UI tests of what a run leaves in the SQL editor and its neighbours, on SQLite: an
//! error in a statement whose parameters were replaced (with non-ASCII text after them) is
//! underlined in the buffer's own text, never in the rewritten one; a dashboard tile pinned to a
//! connection that is not open says so instead of running elsewhere; notes added to an ER
//! diagram count as unsaved work.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_data::Session;
use gogosql_ui::commands::{AppCommand, ErScope, ExecuteScope};
use gogosql_ui::documents::Document;
use gogosql_ui::documents::dashboard::{DashboardDocument, DashboardSpec, TileSpec};
use gogosql_ui::documents::er_diagram::ErDiagramDocument;
use gogosql_ui::documents::sql_editor::{SqlEditorDocument, TitleSource};
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

/// The application state with an open SQLite session, made on the first ready frame.
fn open(ui: &egui::Ui, dir: &std::path::Path) -> (AppState, Arc<Session>) {
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    let mut app = AppState::new(ui.ctx().clone(), paths, stores);
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "demo".into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [(
            "DataSource".to_string(),
            dir.join("d.db").to_string_lossy().into_owned(),
        )]
        .into_iter()
        .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    let session = app
        .connections
        .connect(&descriptor, &Default::default())
        .expect("sqlite opens");
    session
        .with_connection(|c| c.execute("create table customers (id integer primary key)", &[]))
        .unwrap();
    app.active_session = Some(session.id());
    (app, session)
}

struct EditorScreen {
    app: Option<AppState>,
    doc: Option<SqlEditorDocument>,
    dir: tempfile::TempDir,
}

const SCRIPT: &str = "SELECT :value, 'èèèè' FROM nope;";

fn editor_harness() -> Harness<'static, EditorScreen> {
    let screen = EditorScreen {
        app: None,
        doc: None,
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder()
        .with_size([1000.0, 700.0])
        .build_ui_state(
            |ui, s: &mut EditorScreen| {
                if !common::ready(ui) {
                    return;
                }
                if s.app.is_none() {
                    let (app, session) = open(ui, s.dir.path());
                    s.doc = Some(SqlEditorDocument::new(
                        1,
                        TitleSource::Untitled(1),
                        SCRIPT.into(),
                        Some(session),
                    ));
                    s.app = Some(app);
                }
                let (Some(app), Some(doc)) = (s.app.as_mut(), s.doc.as_mut()) else {
                    return;
                };
                doc.ui(ui, app);
                for command in app.take_commands() {
                    if let AppCommand::ExecuteForced(scope) = command {
                        doc.execute(scope, true, app);
                    }
                }
            },
            screen,
        )
}

fn step_until<S>(h: &mut Harness<'_, S>, what: &str, done: impl Fn(&Harness<'_, S>) -> bool) {
    for _ in 0..400 {
        h.step();
        if done(h) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{what} never happened");
}

#[test]
fn an_error_after_a_replaced_parameter_is_underlined_in_the_buffer() {
    let mut h = editor_harness();
    h.run_steps(3);
    {
        let s = h.state_mut();
        let (app, doc) = (s.app.as_mut().unwrap(), s.doc.as_mut().unwrap());
        doc.execute(ExecuteScope::Script, false, app);
    }
    h.run_steps(3);
    // The values window asks for `value`.
    let field = h.get_by_role(Role::TextInput);
    field.focus();
    h.run_steps(1);
    h.get_by_role(Role::TextInput).type_text("x");
    h.run_steps(1);
    h.get_by_role_and_label(Role::Button, "Run")
        .click_accesskit();
    step_until(&mut h, "the run ends", |h| {
        h.state()
            .doc
            .as_ref()
            .is_some_and(|d| !d.is_executing() && !d.editor.decorations.diagnostics.is_empty())
    });
    let doc = h.state().doc.as_ref().unwrap();
    assert_eq!(doc.text(), SCRIPT, "the buffer keeps its parameter");
    let error = &doc.editor.decorations.diagnostics[0];
    assert!(error.error);
    assert!(
        SCRIPT.is_char_boundary(error.start) && SCRIPT.is_char_boundary(error.end),
        "{error:?}"
    );
    let underlined = &SCRIPT[error.start..error.end];
    // The engine's position, mapped back to the buffer, or the whole statement as typed (with
    // `:value`, not the shorter `'x'` that ran).
    assert!(
        underlined == "nope" || underlined == SCRIPT.trim_end_matches(';'),
        "{underlined:?}"
    );
}

struct DashboardScreen {
    app: Option<AppState>,
    doc: DashboardDocument,
    dir: tempfile::TempDir,
}

#[test]
fn a_tile_pinned_to_a_closed_connection_never_runs_elsewhere() {
    let spec = DashboardSpec {
        name: "pinned".into(),
        refresh_seconds: 0,
        tiles: vec![TileSpec {
            title: "Billing".into(),
            sql: "select 42".into(),
            view: "value".into(),
            connection: Some(uuid::Uuid::new_v4()),
            ..Default::default()
        }],
        variables: Vec::new(),
        connection: None,
    };
    let screen = DashboardScreen {
        app: None,
        doc: DashboardDocument::new(1, Some(spec)),
        dir: tempfile::tempdir().unwrap(),
    };
    let mut h = Harness::builder()
        .with_size([1000.0, 700.0])
        .build_ui_state(
            |ui, s: &mut DashboardScreen| {
                if !common::ready(ui) {
                    return;
                }
                let dir = s.dir.path().to_path_buf();
                let app = s.app.get_or_insert_with(|| open(ui, &dir).0);
                s.doc.ui(ui, app);
            },
            screen,
        );
    step_until(&mut h, "the tile reports the closed connection", |h| {
        h.query_by_label_contains("which is not connected")
            .is_some()
    });
    assert!(
        h.query_by_label("42").is_none(),
        "the dashboard's own connection was not used"
    );
}

struct ErScreen {
    app: Option<AppState>,
    doc: Option<ErDiagramDocument>,
    dir: tempfile::TempDir,
}

#[test]
fn a_note_on_the_diagram_is_unsaved_work() {
    let screen = ErScreen {
        app: None,
        doc: None,
        dir: tempfile::tempdir().unwrap(),
    };
    let mut h = Harness::builder()
        .with_size([1000.0, 700.0])
        .build_ui_state(
            |ui, s: &mut ErScreen| {
                if !common::ready(ui) {
                    return;
                }
                if s.app.is_none() {
                    let (app, session) = open(ui, s.dir.path());
                    s.doc = Some(ErDiagramDocument::new(
                        &app,
                        7,
                        session,
                        ErScope::Schema(None),
                    ));
                    s.app = Some(app);
                }
                if let (Some(app), Some(doc)) = (s.app.as_mut(), s.doc.as_mut()) {
                    doc.ui(ui, app);
                    let _ = app.take_commands();
                }
            },
            screen,
        );
    step_until(&mut h, "the diagram loads", |h| {
        h.query_by_label_contains("Table customers").is_some()
    });
    assert!(!h.state().doc.as_ref().unwrap().has_unsaved_work());
    let layout = format!("{}  Layout", gogosql_ui::icons::SAVE);
    h.get_by_label(&layout).click_accesskit();
    h.run_steps(3);
    h.get_by_role_and_label(Role::Button, "Add note")
        .click_accesskit();
    h.run_steps(2);
    assert!(
        h.state().doc.as_ref().unwrap().has_unsaved_work(),
        "a note only a layout file keeps is asked about before the tab closes"
    );
}
