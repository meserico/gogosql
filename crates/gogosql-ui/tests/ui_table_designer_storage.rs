//! Headless UI test of the table designer's storage options (WITHOUT ROWID, STRICT) and of a
//! foreign key's deferral and MATCH: offered on SQLite, shown disabled with the reason on an
//! engine without them, and carried into the design's definition.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{
    ColumnDefinition, ForeignKeyDeferral, ForeignKeyDefinition, ForeignKeyMatch, TableDefinition,
    TableStorage,
};
use gogosql_sql::Dialect;
use gogosql_ui::documents::table_designer::{
    DesignerContext, DesignerTab, DesignerView, TableDesign,
};
use std::sync::Arc;

mod common;

fn dialect(key: &str) -> Arc<dyn Dialect> {
    gogosql_providers::all()
        .into_iter()
        .find(|p| p.id().as_str() == key)
        .unwrap()
        .dialect()
}

fn table() -> TableDefinition {
    TableDefinition {
        name: "line".into(),
        columns: vec![
            ColumnDefinition::new("id", "INTEGER"),
            ColumnDefinition::new("order_id", "INTEGER"),
        ],
        foreign_keys: vec![ForeignKeyDefinition {
            name: "fk_line".into(),
            original_name: Some("fk_line".into()),
            columns: vec!["order_id".into()],
            referenced_table: "orders".into(),
            referenced_columns: vec!["id".into()],
            deferral: ForeignKeyDeferral::InitiallyDeferred,
            match_kind: ForeignKeyMatch::Full,
            ..Default::default()
        }],
        storage: TableStorage {
            without_rowid: true,
            strict: true,
        },
        ..Default::default()
    }
}

type Screen = (TableDesign, DesignerView, DesignerContext);

fn harness(design: TableDesign, key: &'static str, tab: DesignerTab) -> Harness<'static, Screen> {
    let screen = (
        design,
        DesignerView::new(1, tab),
        DesignerContext::new(dialect(key), Vec::new()),
    );
    Harness::builder()
        .with_size([1100.0, 700.0])
        .build_ui_state(
            |ui, (design, view, context): &mut Screen| {
                if common::ready(ui) {
                    view.show(design, context, ui, false, None);
                }
            },
            screen,
        )
}

fn combo<'a>(h: &'a Harness<'static, Screen>, name: &'a str) -> Option<egui_kittest::Node<'a>> {
    h.query_all_by_label(name)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox)
}

#[test]
fn sqlite_shows_and_keeps_storage_and_deferral() {
    let mut h = harness(
        TableDesign::new(Some(table()), None),
        "sqlite",
        DesignerTab::Options,
    );
    h.run_steps(3);
    assert!(common::shows(&h, "WITHOUT ROWID"));
    h.state_mut().1.select(DesignerTab::ForeignKeys, 0);
    h.run_steps(3);
    assert!(combo(&h, "Match").is_some());
    assert!(combo(&h, "Check").is_some(), "SQLite defers foreign keys");
    let definition = h.state().0.to_definition();
    assert!(definition.storage.without_rowid && definition.storage.strict);
    assert_eq!(
        definition.foreign_keys[0].deferral,
        ForeignKeyDeferral::InitiallyDeferred
    );
    assert_eq!(definition.foreign_keys[0].match_kind, ForeignKeyMatch::Full);
    h.check_accessibility();
}

/// Storage options are not offered where the engine has none.
#[test]
fn an_engine_without_storage_options_does_not_offer_them() {
    let mut h = harness(TableDesign::new(None, None), "mysql", DesignerTab::Options);
    h.run_steps(3);
    assert!(!common::shows(&h, "WITHOUT ROWID"));
    assert!(common::shows(&h, "Table comment"));
}

/// SQL Server has neither deferrable foreign keys nor MATCH: both are hidden.
#[test]
fn deferrable_and_match_are_hidden_on_sql_server() {
    let mut h = harness(
        TableDesign::new(Some(table()), None),
        "sqlserver",
        DesignerTab::ForeignKeys,
    );
    h.run_steps(3);
    assert!(combo(&h, "On delete").is_some());
    assert!(combo(&h, "Check").is_none());
    assert!(combo(&h, "Match").is_none());
}

/// PostgreSQL refuses MATCH PARTIAL, so its Match combo offers only Simple and Full.
#[test]
fn postgresql_match_offers_no_partial() {
    for (key, partial) in [("postgresql", false), ("sqlite", true)] {
        let mut h = harness(
            TableDesign::new(Some(table()), None),
            key,
            DesignerTab::ForeignKeys,
        );
        h.run_steps(3);
        combo(&h, "Match").expect("the Match combo").click();
        h.run_steps(3);
        assert!(h.query_by_label("Simple").is_some());
        assert_eq!(h.query_by_label("Partial").is_some(), partial, "{key}");
    }
}
