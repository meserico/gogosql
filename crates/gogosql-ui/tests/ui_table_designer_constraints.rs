//! Headless UI test of the table designer's Constraints tab where the engine's catalogue cannot
//! report CHECK constraints (ODBC): the tab says so for an existing table, and stays quiet for
//! a new one, where there is nothing to read. An empty list says so and offers to add one.

use egui_kittest::Harness;

use gogosql_abstractions::{ColumnDefinition, TableDefinition};
use gogosql_ui::documents::table_designer::{
    DesignerContext, DesignerTab, DesignerView, TableDesign,
};

mod common;

const SHOWN: &str = "does not report CHECK constraints";

type Screen = (TableDesign, DesignerView, DesignerContext);

fn harness(design: TableDesign) -> Harness<'static, Screen> {
    let dialect = gogosql_providers::all()
        .into_iter()
        .find(|p| p.id().as_str() == "odbc")
        .unwrap()
        .dialect();
    let screen = (
        design,
        DesignerView::new(1, DesignerTab::Constraints),
        DesignerContext::new(dialect, Vec::new()),
    );
    Harness::builder()
        .with_size([1100.0, 600.0])
        .build_ui_state(
            |ui, (design, view, context): &mut Screen| {
                if common::ready(ui) {
                    view.show(design, context, ui, false, None);
                }
            },
            screen,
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
    assert!(common::shows(&h, SHOWN));
    assert!(common::shows(&h, "No CHECK or UNIQUE constraints"));
    // Adding a constraint stays possible, and selects it for editing.
    common::row(&h, "Add CHECK").click();
    h.run_steps(3);
    assert!(common::shows(&h, "Expression / columns"));
    assert!(common::shows(&h, "ck_orders_1 · CHECK"));
    h.check_accessibility();
}

#[test]
fn a_new_table_shows_no_reason() {
    let mut h = harness(TableDesign::new(None, None));
    h.run_steps(3);
    assert!(!common::shows(&h, SHOWN));
}
