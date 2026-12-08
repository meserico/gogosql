//! Headless UI test of the table designer's index cards: a FULLTEXT and a SPATIAL index show
//! their kind, a prefix part its length and an expression part its expression; an index the
//! driver could not describe shows the reason, with its controls disabled, and can still be
//! removed.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{
    ColumnDefinition, IndexColumn, IndexDefinition, IndexKind, TableDefinition,
};
use gogosql_ui::documents::table_designer::{TableDesign, TableDesignerDocument};

mod common;

fn index(name: &str, kind: IndexKind, parts: Vec<IndexColumn>) -> IndexDefinition {
    IndexDefinition {
        name: name.into(),
        original_name: Some(name.into()),
        kind,
        columns: parts,
        ..Default::default()
    }
}

fn part(name: &str) -> IndexColumn {
    IndexColumn {
        name: name.into(),
        ..Default::default()
    }
}

#[test]
fn index_cards_show_kinds_prefixes_expressions_and_read_only_reasons() {
    let mut prefixed = part("title");
    prefixed.prefix_length = Some(10);
    let expression = IndexColumn {
        name: "lower(title)".into(),
        expression: Some("lower(title)".into()),
        ..Default::default()
    };
    let mut undescribed = index("ix_odd", IndexKind::Plain, vec![part("title")]);
    undescribed.read_only_reason = Some("Ddl_IndexPartUndescribed".into());
    let table = TableDefinition {
        name: "t".into(),
        columns: vec![
            ColumnDefinition::new("body", "text"),
            ColumnDefinition::new("g", "point"),
            ColumnDefinition::new("title", "varchar(200)"),
        ],
        indexes: vec![
            index("ft_body", IndexKind::FullText, vec![part("body")]),
            index("sp_g", IndexKind::Spatial, vec![part("g")]),
            index("ix_title", IndexKind::Plain, vec![prefixed, expression]),
            undescribed,
        ],
        ..Default::default()
    };
    let mut h = Harness::builder()
        .with_size([1200.0, 900.0])
        .build_ui_state(
            |ui, design: &mut TableDesign| {
                if !common::ready(ui) {
                    return;
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    TableDesignerDocument::indexes_ui(design, ui);
                });
            },
            TableDesign::new(Some(table), None),
        );
    h.run_steps(3);
    h.get_by_label("FULLTEXT");
    h.get_by_label("SPATIAL");
    h.get_by_label("(10)");
    h.get_by_label("(lower(title))");
    h.get_by_label_contains("has a part the driver does not describe");
    // Only the plain indexes have a Unique box; the read-only one's is disabled.
    let unique: Vec<bool> = h
        .get_all_by_label("Unique")
        .map(|n| n.accesskit_node().is_disabled())
        .collect();
    assert_eq!(unique, [false, true]);
    // Its name cannot be edited either (a rename would never be written).
    let names: Vec<bool> = h
        .query_all_by_role_and_label(egui::accesskit::Role::TextInput, "Index name")
        .map(|n| n.accesskit_node().is_disabled())
        .collect();
    assert_eq!(names, [false, false, false, true]);
    // Removing stays possible for the read-only index (the last card).
    h.get_all_by_label("Remove index").last().unwrap().click();
    h.run_steps(2);
    let names: Vec<String> = h.state().indexes.iter().map(|i| i.name.clone()).collect();
    assert_eq!(names, ["ft_body", "sp_g", "ix_title"]);
}
