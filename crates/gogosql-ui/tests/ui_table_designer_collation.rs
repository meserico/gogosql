//! Headless UI test of the table designer's Collation field: offered on an engine whose columns
//! have a collation of their own, hidden on one whose catalogue reports none (ODBC), and an
//! edit written into the script as the engine's ALTER.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{ColumnDefinition, TableDefinition};
use gogosql_sql::Dialect;
use gogosql_ui::documents::table_designer::{
    DesignerContext, DesignerTab, DesignerView, TableDesign,
};
use std::sync::Arc;

mod common;

const FIELD: &str = "Collation, column name";

fn dialect(key: &str) -> Arc<dyn Dialect> {
    gogosql_providers::all()
        .into_iter()
        .find(|p| p.id().as_str() == key)
        .unwrap()
        .dialect()
}

fn table(type_name: &str) -> TableDefinition {
    let mut name = ColumnDefinition::new("name", type_name);
    name.is_nullable = false;
    TableDefinition {
        name: "person".into(),
        columns: vec![name],
        ..Default::default()
    }
}

type Screen = (TableDesign, DesignerView, DesignerContext);

fn harness(key: &'static str, type_name: &str) -> Harness<'static, Screen> {
    let mut view = DesignerView::new(1, DesignerTab::Columns);
    view.set_collations(Arc::new(vec![
        "Latin1_General_BIN2".into(),
        "Latin1_General_CI_AS".into(),
    ]));
    let screen = (
        TableDesign::new(Some(table(type_name)), None),
        view,
        DesignerContext::new(dialect(key), Vec::new()),
    );
    Harness::builder()
        .with_size([1100.0, 900.0])
        .build_ui_state(
            |ui, (design, view, context): &mut Screen| {
                if common::ready(ui) {
                    view.show(design, context, ui, false, None);
                }
            },
            screen,
        )
}

fn field<'a>(h: &'a Harness<'static, Screen>) -> Option<egui_kittest::Node<'a>> {
    h.query_all_by_label(FIELD)
        .find(|n| n.accesskit_node().role() == Role::TextInput)
}

#[test]
fn sql_server_offers_the_collation_and_an_edit_alters_the_column() {
    let mut h = harness("sqlserver", "nvarchar(100)");
    h.run_steps(3);
    assert!(field(&h).is_some(), "the Collation field is shown");
    assert!(
        h.query_all_by_label(FIELD)
            .any(|n| n.accesskit_node().role() == Role::ComboBox),
        "with the engine's collations to choose from"
    );
    field(&h).unwrap().focus();
    h.run_steps(1);
    field(&h).unwrap().type_text("Latin1_General_BIN2");
    h.run_steps(4);
    let design = &h.state().0;
    assert_eq!(
        design.to_definition().columns[0].collation.as_deref(),
        Some("Latin1_General_BIN2")
    );
    assert!(
        design.script.contains(
            "ALTER TABLE [person] ALTER COLUMN [name] nvarchar(100) COLLATE Latin1_General_BIN2 NOT NULL;"
        ),
        "{}",
        design.script
    );
    h.check_accessibility();
}

#[test]
fn odbc_hides_the_collation() {
    let mut h = harness("odbc", "VARCHAR(100)");
    h.run_steps(3);
    assert!(common::shows(&h, "Comment"));
    assert!(field(&h).is_none());
}
