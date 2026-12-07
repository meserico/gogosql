//! Headless UI test of the table designer's Constraints tab where the engine's catalogue cannot
//! report CHECK constraints (ODBC): the tab says so for an existing table, and stays quiet for
//! a new one, where there is nothing to read.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ColumnDefinition, TableDefinition};
use gogosql_ui::documents::table_designer::{TableDesign, TableDesignerDocument};

mod common;

const REASON: &str = "Designer_ConstraintsUnread_Odbc";
const SHOWN: &str = "does not report CHECK constraints";

fn harness(design: TableDesign) -> Harness<'static, TableDesign> {
    Harness::builder().with_size([900.0, 500.0]).build_ui_state(
        |ui, design: &mut TableDesign| {
            if common::ready(ui) {
                TableDesignerDocument::constraints_ui(design, ui, Some(REASON));
            }
        },
        design,
    )
}

#[test]
fn an_existing_table_says_its_checks_are_not_listed() {
    let table = TableDefinition {
        name: "orders".into(),
        columns: vec![ColumnDefinition::new("id", "int4")],
        ..Default::default()
    };
    let mut h = harness(TableDesign::new(Some(table), None));
    h.run_steps(3);
    assert!(h.query_by_label_contains(SHOWN).is_some());
    // Adding a constraint stays possible.
    assert!(h.query_by_label_contains("Add CHECK").is_some());
    h.check_accessibility();
}

#[test]
fn a_new_table_shows_no_reason() {
    let mut h = harness(TableDesign::new(None, None));
    h.run_steps(3);
    assert!(h.query_by_label_contains(SHOWN).is_none());
}
