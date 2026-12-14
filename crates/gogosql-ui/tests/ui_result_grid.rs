//! Headless UI tests of the result grid: cells found through AccessKit, edited with the mouse
//! and the keyboard, and pending edits carried across a page change the way the data editor
//! does it (export, new page, restore).

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    ResultColumn, ResultEditability, ResultIdentity, ResultSet, RowStore, StatementInfo,
    StatementKind, Value, ValueKind,
};
use gogosql_ui::results::grid::ResultGrid;
use gogosql_ui::state::AppState;
use std::sync::Arc;

mod common;

struct Screen {
    grid: ResultGrid,
    app: Option<AppState>,
    _dir: tempfile::TempDir,
}

fn result(rows: Vec<Vec<Value>>) -> ResultSet {
    let column = |ordinal, name: &str, kind| ResultColumn {
        ordinal,
        name: name.into(),
        engine_type_name: "t".into(),
        kind,
        hidden: false,
    };
    ResultSet {
        statement: StatementInfo {
            index: 0,
            text: "select".into(),
            start_offset: 0,
            length: 6,
            start_line: 1,
            kind: StatementKind::Query,
        },
        elapsed: std::time::Duration::from_millis(3),
        result_set_index: 0,
        columns: vec![
            column(0, "id", ValueKind::Int),
            column(1, "name", ValueKind::Text),
        ],
        rows: Arc::new(RowStore {
            rows,
            is_truncated: false,
            cursor: None,
        }),
        identity: ResultIdentity {
            reason: ResultEditability::Editable,
            key_ordinals: vec![0],
            writable_ordinals: vec![0, 1],
            ..Default::default()
        },
    }
}

fn page(ids: std::ops::Range<i64>) -> Vec<Vec<Value>> {
    ids.map(|i| vec![Value::Int(i), Value::Text(format!("n{i}"))])
        .collect()
}

fn harness(rows: Vec<Vec<Value>>) -> Harness<'static, Screen> {
    gogosql_localization::set_culture("en");
    let dir = tempfile::tempdir().unwrap();
    let screen = Screen {
        grid: ResultGrid::new(egui::Id::unique("grid"), result(rows)),
        app: None,
        _dir: dir,
    };
    Harness::builder()
        .with_size([800.0, 500.0])
        .with_step_dt(0.05)
        .build_ui_state(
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
                s.grid.show(ui, app);
            },
            screen,
        )
}

fn settle(h: &mut Harness<'_, Screen>) {
    h.run_steps(4);
    // Every input on screen must have a name (`run` checks this, `run_steps` does not).
    h.check_accessibility();
}

/// The cell whose spoken label is `column, row n: text`.
fn cell_label(column: &str, row: usize, text: &str) -> String {
    format!("{column}, row {row}: {text}")
}

fn double_click(h: &mut Harness<'_, Screen>, label: &str) {
    let pos = h.get_by_label(label).rect().center();
    h.event(Event::PointerMoved(pos));
    settle(h);
    // Two clicks one frame apart (a frame is 0.25 s of input time: within a double click).
    for _ in 0..2 {
        for pressed in [true, false] {
            h.event(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        h.step();
    }
    settle(h);
}

#[test]
fn a_cell_is_edited_by_double_click_and_enter_and_reverted() {
    let mut h = harness(page(1..4));
    settle(&mut h);
    double_click(&mut h, &cell_label("name", 2, "n2"));
    let editor = h.get_by(|n| n.role() == Role::TextInput && n.is_focused());
    assert_eq!(
        editor.value().as_deref(),
        Some("n2"),
        "the cell editor holds the value"
    );
    // Select what is there and type over it.
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("changed".into()));
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(h.state().grid.pending_count(), 1);
    assert_eq!(h.state().grid.value(1, 1), &Value::Text("changed".into()));
    assert!(
        h.query_by(|n| n.role() == Role::TextInput && n.is_focused())
            .is_none(),
        "Enter commits and closes the cell editor (it used to reopen at once)"
    );
    assert!(
        h.query_by_label(&cell_label("name", 2, "changed"))
            .is_some()
    );
    // Escape while editing keeps the old value.
    double_click(&mut h, &cell_label("name", 3, "n3"));
    h.event(Event::Text("zzz".into()));
    settle(&mut h);
    h.key_press(Key::Escape);
    settle(&mut h);
    assert_eq!(h.state().grid.value(2, 1), &Value::Text("n3".into()));
    assert_eq!(h.state().grid.pending_count(), 1);
}

#[test]
fn pending_edits_survive_a_page_change_and_come_back_with_their_page() {
    let mut h = harness(page(1..4));
    settle(&mut h);
    double_click(&mut h, &cell_label("name", 1, "n1"));
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("edited".into()));
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(h.state().grid.pending_count(), 1);

    // Next page: the data editor keeps the edits by key and shows the other rows.
    let kept = h.state().grid.export_pending().expect("edits keyed by id");
    h.state_mut().grid.set_result(result(page(4..7)));
    let (rest, missing) = h.state_mut().grid.restore_pending(&kept);
    assert_eq!(missing, 0);
    h.state_mut().grid.other_pages_pending = 1;
    settle(&mut h);
    assert!(h.query_by_label(&cell_label("name", 1, "n4")).is_some());
    assert!(h.query_by_label_contains("edited").is_none());
    // The footer still counts the edit waiting for page 1.
    assert!(
        h.query_by_label_contains("1 pending change").is_some(),
        "the pending total includes the other page"
    );

    // Back to page 1: the edit is shown again.
    h.state_mut().grid.set_result(result(page(1..4)));
    let (rest, _) = h.state_mut().grid.restore_pending(&rest);
    h.state_mut().grid.other_pages_pending = 0;
    assert!(rest.updates.is_empty());
    settle(&mut h);
    assert!(h.query_by_label(&cell_label("name", 1, "edited")).is_some());
    assert_eq!(h.state().grid.pending_count(), 1);
}

/// The clipboard text a frame asked for, if any.
fn copied(h: &Harness<'_, Screen>) -> Option<String> {
    h.output()
        .platform_output
        .commands
        .iter()
        .find_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
}

#[test]
fn a_large_view_is_sorted_in_the_background_and_lands_in_order() {
    // More rows than the frame sorts itself, in descending order.
    let rows = gogosql_ui::results::grid::SORT_INLINE_ROWS as i64 + 10;
    let mut h = harness(page(0..rows).into_iter().rev().collect());
    settle(&mut h);
    assert!(
        h.query_by_label(&cell_label("id", 1, &(rows - 1).to_string()))
            .is_some()
    );
    // The header reads "<state icon> id"; a click sorts ascending.
    h.get_by(|n| n.role() == Role::Label && n.value().is_some_and(|v| v.ends_with(" id")))
        .click();
    h.step();
    h.step();
    for _ in 0..400 {
        if !h.state().grid.sorting() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.step();
    }
    assert!(
        !h.state().grid.sorting(),
        "the background sort never landed"
    );
    settle(&mut h);
    assert!(
        h.query_by_label(&cell_label("id", 1, "0")).is_some(),
        "ascending after the sort"
    );
}

#[test]
fn ctrl_c_copies_the_selected_cell() {
    let mut h = harness(page(1..4));
    settle(&mut h);
    let pos = h.get_by_label(&cell_label("name", 2, "n2")).rect().center();
    h.event(Event::PointerMoved(pos));
    h.run_steps(2);
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    settle(&mut h);
    h.event(Event::Copy);
    h.step();
    assert_eq!(copied(&h).as_deref(), Some("n2"));
}
