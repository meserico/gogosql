//! Headless UI test of the table designer's Keys & indexes tab: a FULLTEXT and a SPATIAL index
//! show their kind in the list, a prefix part its length and an expression part its expression
//! in the form; an index the driver could not describe shows the reason, with its controls
//! disabled, and can still be removed (struck through, with Undo, until applied).

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{
    ColumnDefinition, IndexColumn, IndexDefinition, IndexKind, TableDefinition,
};
use gogosql_ui::documents::table_designer::{
    DesignerContext, DesignerTab, DesignerView, TableDesign,
};

mod common;

type Screen = (TableDesign, DesignerView, DesignerContext);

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
fn index_rows_show_kinds_prefixes_expressions_and_read_only_reasons() {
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
    let dialect = gogosql_providers::all()[3].dialect();
    let screen = (
        TableDesign::new(Some(table), None),
        DesignerView::new(1, DesignerTab::Keys),
        DesignerContext::new(dialect, Vec::new()),
    );
    let mut h = Harness::builder()
        .with_size([1200.0, 900.0])
        .build_ui_state(
            |ui, (design, view, context): &mut Screen| {
                if common::ready(ui) {
                    view.show(design, context, ui, false, None);
                }
            },
            screen,
        );
    h.run_steps(3);
    // The primary key comes first, then the indexes with their kinds.
    assert!(common::shows(&h, "Primary key ("));
    assert!(common::shows(&h, "ft_body · FULLTEXT (body)"));
    assert!(common::shows(&h, "sp_g · SPATIAL (g)"));
    // The form of the plain index with a prefix part and an expression part.
    common::row(&h, "ix_title ·").click();
    h.run_steps(2);
    h.get_by_label("(10)");
    h.get_by_label("(lower(title))");
    let name = h
        .query_all_by_role_and_label(egui::accesskit::Role::TextInput, "Index name")
        .next()
        .unwrap();
    assert!(!name.accesskit_node().is_disabled());
    // The read-only one: the reason, and its name and kind disabled.
    common::row(&h, "ix_odd ·").click();
    h.run_steps(2);
    assert!(common::shows(&h, "has a part the driver does not describe"));
    let name = h
        .query_all_by_role_and_label(egui::accesskit::Role::TextInput, "Index name")
        .next()
        .unwrap();
    assert!(name.accesskit_node().is_disabled());
    let kind = h
        .get_all_by_label("Kind")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox)
        .unwrap();
    assert!(kind.accesskit_node().is_disabled());
    // Removing stays possible: the index is struck through until applied, and can be undone.
    common::row(&h, "Remove index").click();
    h.run_steps(2);
    assert!(h.state().0.indexes[3].deleted);
    assert!(
        h.query_by_label_contains("ix_odd · (title), removed")
            .is_some()
    );
    assert_eq!(
        h.state().0.to_definition().indexes.len(),
        3,
        "a removed index is not written"
    );
    h.get_all_by_label("Undo").next().unwrap().click();
    h.run_steps(2);
    assert!(!h.state().0.indexes[3].deleted);
}
