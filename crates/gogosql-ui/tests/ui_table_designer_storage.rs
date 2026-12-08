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
use gogosql_ui::documents::table_designer::{TableDesign, TableDesignerDocument};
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

fn harness(design: TableDesign, key: &'static str) -> Harness<'static, TableDesign> {
    Harness::builder().with_size([900.0, 600.0]).build_ui_state(
        move |ui, design: &mut TableDesign| {
            if common::ready(ui) {
                let d = dialect(key);
                TableDesignerDocument::options_ui(design, ui, &[], d.ddl());
                TableDesignerDocument::foreign_keys_ui(design, ui, d.ddl());
            }
        },
        design,
    )
}

#[test]
fn sqlite_shows_and_keeps_storage_and_deferral() {
    let mut h = harness(TableDesign::new(Some(table()), None), "sqlite");
    h.run_steps(3);
    assert!(h.query_by_label_contains("WITHOUT ROWID").is_some());
    assert!(h.query_all_by_label_contains("Match").next().is_some());
    assert!(h.query_by_label_contains("unsupported").is_none());
    assert!(h.query_by_label_contains("no WITHOUT ROWID").is_none());
    let definition = h.state().to_definition();
    assert!(definition.storage.without_rowid && definition.storage.strict);
    assert_eq!(
        definition.foreign_keys[0].deferral,
        ForeignKeyDeferral::InitiallyDeferred
    );
    assert_eq!(definition.foreign_keys[0].match_kind, ForeignKeyMatch::Full);
    h.check_accessibility();
}

#[test]
fn an_engine_without_storage_options_says_why() {
    let mut h = harness(TableDesign::new(None, None), "mysql");
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("no WITHOUT ROWID or STRICT tables")
            .is_some()
    );
}

/// PostgreSQL refuses MATCH PARTIAL, so its Match combo offers only Simple and Full.
#[test]
fn postgresql_match_offers_no_partial() {
    let mut h = harness(TableDesign::new(Some(table()), None), "postgresql");
    h.run_steps(3);
    h.get_all_by_label("Match")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox)
        .expect("the Match combo")
        .click();
    h.run_steps(3);
    assert!(h.query_by_label("Simple").is_some());
    assert!(h.query_by_label("Partial").is_none());
    let mut h = harness(TableDesign::new(Some(table()), None), "sqlite");
    h.run_steps(3);
    h.get_all_by_label("Match")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox)
        .expect("the Match combo")
        .click();
    h.run_steps(3);
    assert!(h.query_by_label("Partial").is_some());
}
