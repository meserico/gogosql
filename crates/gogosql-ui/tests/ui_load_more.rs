//! Headless UI test of "Load more" on a result whose server-side cursor is open: the button asks
//! for the next rows, and the rows read from the cursor are appended without losing the ones
//! shown (nor their edits); once the cursor is exhausted the result is complete.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    ResultColumn, ResultIdentity, ResultSet, RowStore, StatementInfo, StatementKind, Value,
    ValueKind,
};
use gogosql_ui::results::grid::{GridEvent, ResultGrid};
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

struct Screen {
    grid: ResultGrid,
    app: Option<AppState>,
    events: Vec<GridEvent>,
    _dir: tempfile::TempDir,
}

fn result() -> ResultSet {
    ResultSet {
        statement: StatementInfo {
            index: 0,
            text: "select n from t".into(),
            start_offset: 0,
            length: 15,
            start_line: 1,
            kind: StatementKind::Query,
        },
        elapsed: std::time::Duration::from_millis(1),
        result_set_index: 0,
        columns: vec![ResultColumn {
            ordinal: 0,
            name: "n".into(),
            engine_type_name: "int".into(),
            kind: ValueKind::Int,
            hidden: false,
        }],
        rows: Arc::new(RowStore {
            rows: (1..=3).map(|i| vec![Value::Int(i)]).collect(),
            is_truncated: true,
            cursor: Some(7),
        }),
        identity: ResultIdentity::default(),
    }
}

fn harness() -> Harness<'static, Screen> {
    let screen = Screen {
        grid: ResultGrid::new(egui::Id::unique("grid"), result()),
        app: None,
        events: Vec::new(),
        _dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([800.0, 500.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s._dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                AppState::new(ui.ctx().clone(), paths, stores)
            });
            let events = s.grid.show(ui, app);
            s.events.extend(events);
        },
        screen,
    )
}

#[test]
fn load_more_appends_the_rows_read_from_the_cursor() {
    let mut h = harness();
    h.run_steps(4);
    h.get_by_label("Load more").click();
    h.run_steps(2);
    assert!(h.state().events.contains(&GridEvent::LoadMore(6)));
    // The editor answers with the next rows of the cursor.
    h.state_mut()
        .grid
        .append_rows(vec![vec![Value::Int(4)], vec![Value::Int(5)]], true);
    h.run_steps(3);
    assert_eq!(h.state().grid.result.rows.rows.len(), 5);
    assert_eq!(h.state().grid.result.rows.cursor, Some(7));
    assert!(h.query_by_label_contains("n, row 5: 5").is_some());
    assert!(h.query_by_label("Load more").is_some());
    // The last batch: the cursor is done, the result complete.
    h.state_mut()
        .grid
        .append_rows(vec![vec![Value::Int(6)]], false);
    h.run_steps(3);
    assert_eq!(h.state().grid.result.rows.cursor, None);
    assert!(!h.state().grid.result.rows.is_truncated);
    assert!(h.query_by_label("Load more").is_none());
}

#[test]
fn without_a_cursor_load_more_waits_for_pending_edits() {
    let mut h = harness();
    // No cursor: reading more runs the statement again and replaces the rows.
    let mut set = result();
    Arc::make_mut(&mut set.rows).cursor = None;
    h.state_mut().grid.set_result(set);
    h.state_mut().grid.add_row();
    h.run_steps(4);
    h.get_by_label("Load more").click();
    h.run_steps(2);
    assert!(
        h.state().events.is_empty(),
        "a rerun would drop the new row: the button is disabled"
    );
    // Once the edits are gone the button works again.
    h.state_mut().grid.revert();
    h.run_steps(3);
    h.get_by_label("Load more").click();
    h.run_steps(2);
    assert!(h.state().events.contains(&GridEvent::LoadMore(6)));
}
