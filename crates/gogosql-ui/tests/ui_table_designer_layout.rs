//! Headless UI tests of the table designer's list-and-form layout: a column's type edited in
//! its form becomes an ALTER in the script; the Length field shows only for sized types; a
//! foreign key's row reads as a sentence and its referenced-column choices are the referenced
//! table's columns; the Changes panel is hidden while nothing changed.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{ColumnDefinition, ForeignKeyDefinition, TableDefinition};
use gogosql_ui::documents::table_designer::{
    DesignerContext, DesignerTab, DesignerView, TableDesign,
};

mod common;

type Screen = (TableDesign, DesignerView, DesignerContext);

fn table() -> TableDefinition {
    TableDefinition {
        name: "line".into(),
        columns: vec![
            ColumnDefinition::new("id", "int4"),
            ColumnDefinition::new("name", "varchar(20)"),
            ColumnDefinition::new("order_id", "int4"),
        ],
        foreign_keys: vec![ForeignKeyDefinition {
            name: "fk_line_order".into(),
            original_name: Some("fk_line_order".into()),
            columns: vec!["order_id".into()],
            referenced_table: "orders".into(),
            referenced_columns: vec!["id".into()],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// PostgreSQL's designer over [`table`], on `tab`.
fn harness(tab: DesignerTab) -> Harness<'static, Screen> {
    let dialect = gogosql_providers::all()
        .into_iter()
        .find(|p| p.id().as_str() == "postgresql")
        .unwrap()
        .dialect();
    let screen = (
        TableDesign::new(Some(table()), None),
        DesignerView::new(1, tab),
        DesignerContext::new(dialect, Vec::new()),
    );
    Harness::builder()
        .with_size([1300.0, 800.0])
        .build_ui_state(
            |ui, (design, view, context): &mut Screen| {
                if common::ready(ui) {
                    view.show(design, context, ui, false, None);
                }
            },
            screen,
        )
}

fn text_input<'a>(
    h: &'a Harness<'static, Screen>,
    name: &'a str,
) -> Option<egui_kittest::Node<'a>> {
    h.query_all_by_label(name)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
}

fn replace(h: &mut Harness<'static, Screen>, name: &str, text: &str) {
    text_input(h, name).expect(name).focus();
    h.run_steps(1);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.key_press(egui::Key::Backspace);
    h.run_steps(1);
    text_input(h, name).expect(name).type_text(text);
    h.run_steps(3);
}

#[test]
fn editing_a_columns_size_in_its_form_writes_an_alter() {
    let mut h = harness(DesignerTab::Columns);
    h.run_steps(3);
    common::row(&h, "name varchar(20)").click();
    h.run_steps(2);
    replace(&mut h, "Length, column name", "60");
    let design = &h.state().0;
    assert_eq!(design.columns[1].type_name, "varchar(60)");
    assert!(
        design.script.contains("ALTER") && design.script.contains("varchar(60)"),
        "{}",
        design.script
    );
    // The list row shows the new type and the change mark.
    assert!(
        h.query_by_label_contains("name varchar(60), modified")
            .is_some()
    );
}

#[test]
fn length_shows_only_for_sized_types() {
    let mut h = harness(DesignerTab::Columns);
    h.run_steps(3);
    assert!(h.query_all_by_label("Type, column id").next().is_some());
    assert!(
        text_input(&h, "Length, column id").is_none(),
        "int4 takes no size"
    );
    common::row(&h, "name varchar(20)").click();
    h.run_steps(2);
    assert!(text_input(&h, "Length, column name").is_some());
    // Typed to a type without a size, the field goes.
    replace(&mut h, "Type, column name", "text");
    assert!(text_input(&h, "Length, column name").is_none());
    assert_eq!(h.state().0.columns[1].type_name, "text");
}

#[test]
fn a_foreign_key_reads_as_a_sentence_and_offers_the_referenced_columns() {
    let mut h = harness(DesignerTab::ForeignKeys);
    h.run_steps(3);
    common::row(
        &h,
        "fk_line_order: order_id → orders(id) · on delete: refuse",
    );
    // The form asks for the referenced table's columns; the document reads them in the
    // background and hands them over.
    let wanted = h.state_mut().1.take_wanted_referenced();
    assert_eq!(wanted, Some((String::new(), "orders".to_string())));
    assert!(common::shows(&h, "Reading the referenced"));
    h.state_mut()
        .1
        .set_referenced_columns(wanted.unwrap(), vec!["id".into(), "code".into()]);
    h.run_steps(2);
    assert!(!common::shows(&h, "Reading the referenced"));
    h.get_all_by_label("referenced column, part 1 of fk_line_order")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox)
        .expect("the referenced column choices")
        .click();
    h.run_steps(3);
    assert!(h.query_by_label("code").is_some());
}

#[test]
fn the_changes_panel_is_hidden_with_no_changes() {
    let mut h = harness(DesignerTab::Columns);
    h.run_steps(3);
    assert!(!common::shows(&h, "Changes ("));
    assert!(
        h.get_by_label_contains("Apply")
            .accesskit_node()
            .is_disabled(),
        "nothing to apply"
    );
    common::row(&h, "Add column").click();
    h.run_steps(3);
    assert!(h.query_by_label_contains("Changes (1)").is_some());
    assert!(h.query_by_label_contains("Apply (1 change)").is_some());
    assert!(h.query_by_label("Generated script").is_some());
    assert!(common::shows(&h, ", new"), "the new column is marked");
}

/// A column of the table removed is struck through with Undo, and dropped by the script.
#[test]
fn a_removed_column_is_marked_until_undone() {
    let mut h = harness(DesignerTab::Columns);
    h.run_steps(3);
    common::row(&h, "name varchar(20)").click();
    h.run_steps(2);
    common::row(&h, "Remove this column").click();
    h.run_steps(3);
    assert!(
        h.state().0.script.contains("DROP COLUMN"),
        "{}",
        h.state().0.script
    );
    assert!(
        h.query_by_label_contains("name varchar(20), removed")
            .is_some()
    );
    h.get_all_by_label("Undo").next().unwrap().click();
    h.run_steps(3);
    assert!(
        h.state().0.script.trim().is_empty(),
        "{}",
        h.state().0.script
    );
}
