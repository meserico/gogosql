//! Headless UI test of the query builder's "Save as view": the CREATE VIEW it opens in an
//! editor keeps neither the preview's row limit (on by default) nor the sorts.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{
    ColumnDefinition, ConnectionDescriptor, MetadataNode, MetadataNodeKind, ProviderId,
    TableDefinition,
};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::Document;
use gogosql_ui::documents::query_builder::{QueryBuilderDocument, QueryDesign};
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    doc: Option<QueryBuilderDocument>,
    dir: tempfile::TempDir,
    sent: Vec<AppCommand>,
}

fn design() -> QueryDesign {
    let mut design = QueryDesign::new();
    let definition = TableDefinition {
        name: "customers".into(),
        columns: vec![
            ColumnDefinition::new("id", "integer"),
            ColumnDefinition::new("name", "text"),
        ],
        ..Default::default()
    };
    let alias = design.add_table(
        MetadataNode::new("customers", "customers", MetadataNodeKind::Table),
        Some(&definition),
    );
    design.toggle_column(&alias, "name");
    design
}

#[test]
fn save_as_view_leaves_the_preview_limit_out() {
    let screen = Screen {
        app: None,
        doc: None,
        dir: tempfile::tempdir().unwrap(),
        sent: Vec::new(),
    };
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                let doc = s.doc.get_or_insert_with(|| {
                    let d = ConnectionDescriptor {
                        id: uuid::Uuid::new_v4(),
                        display_name: "demo".into(),
                        provider_id: ProviderId::new("sqlite"),
                        parameters: [(
                            "DataSource".to_string(),
                            s.dir.path().join("q.db").to_string_lossy().into_owned(),
                        )]
                        .into_iter()
                        .collect(),
                        environment: Default::default(),
                        is_read_only: false,
                    };
                    let session = app
                        .connections
                        .connect(&d, &Default::default())
                        .expect("sqlite opens");
                    QueryBuilderDocument::with_design(app, 1, session, design())
                });
                doc.ui(ui, app);
                s.sent.extend(app.take_commands());
            },
            screen,
        );
    h.run_steps(4);
    h.get_by(|n| {
        n.role() == egui::accesskit::Role::Button
            && n.label().is_some_and(|l| l.ends_with("Save as view"))
    })
    .click();
    h.run_steps(3);
    // The name field takes the focus once: Tab then moves on to the buttons.
    assert!(h.get_by_label("View name").is_focused());
    h.key_press(egui::Key::Tab);
    h.run_steps(3);
    assert!(
        !h.get_by_label("View name").is_focused(),
        "Tab leaves the view-name field"
    );
    h.get_by_label("View name").click();
    h.run_steps(2);
    h.get_by_label("View name").type_text("v_customers");
    h.run_steps(2);
    h.get_by_label("OK").click();
    h.run_steps(3);
    let sql = h
        .state()
        .sent
        .iter()
        .find_map(|c| match c {
            AppCommand::NewQuery(request) => request.sql.clone(),
            _ => None,
        })
        .expect("the CREATE VIEW opens in an editor");
    let upper = sql.to_uppercase();
    assert!(
        upper.contains("CREATE VIEW") && upper.contains("V_CUSTOMERS"),
        "{sql}"
    );
    assert!(!upper.contains("LIMIT") && !upper.contains("200"), "{sql}");
}
