//! Headless UI test of the table designer's column form: renaming the first column of a
//! composite primary key by typing in its name box keeps the key's order, so the script never
//! rebuilds PRIMARY KEY (a, b) as (b, x).

use egui::Key;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ColumnDefinition, TableDefinition};
use gogosql_ui::documents::table_designer::{
    DesignerContext, DesignerTab, DesignerView, TableDesign,
};

mod common;

struct Screen {
    design: TableDesign,
    view: DesignerView,
    context: DesignerContext,
}

fn key_column(name: &str, ordinal: u32) -> ColumnDefinition {
    let mut c = ColumnDefinition::new(name, "integer");
    c.is_primary_key = true;
    c.key_ordinal = Some(ordinal);
    c.is_nullable = false;
    c
}

#[test]
fn renaming_a_key_column_in_the_form_keeps_the_key_order() {
    let table = TableDefinition {
        name: "t".into(),
        columns: vec![key_column("a", 1), key_column("b", 2)],
        ..Default::default()
    };
    // PostgreSQL's dialect, as the designer would use it.
    let dialect = gogosql_providers::all()[1].dialect();
    let screen = Screen {
        design: TableDesign::new(Some(table), None),
        view: DesignerView::new(1, DesignerTab::Columns),
        context: DesignerContext::new(dialect, Vec::new()),
    };
    let mut h = Harness::builder()
        .with_size([1400.0, 700.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if common::ready(ui) {
                    s.view.show(&mut s.design, &s.context, ui, false, None);
                }
            },
            screen,
        );
    h.run_steps(3);
    h.get_by_label("Column, column a").focus();
    h.run_steps(1);
    h.key_press(Key::End);
    h.key_press(Key::Backspace);
    h.run_steps(2);
    h.get_by_label("Column, column ").type_text("x");
    h.run_steps(2);
    let design = &h.state().design;
    let key: Vec<&str> = design
        .key_order
        .iter()
        .map(|id| design.column_name(*id))
        .collect();
    assert_eq!(key, ["x", "b"]);
    let definition = design.to_definition();
    let ordered: Vec<String> = definition
        .primary_key_columns()
        .into_iter()
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(ordered, ["x", "b"]);
    assert!(
        design.script.contains("RENAME COLUMN \"a\" TO \"x\""),
        "{}",
        design.script
    );
    assert!(!design.script.contains("PRIMARY KEY"), "{}", design.script);
    // The list row follows the rename and marks the column as modified.
    assert!(common::shows(&h, "x integer, modified"));
}
