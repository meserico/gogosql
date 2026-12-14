//! Headless UI tests of the shared close path: a document with unsaved work asks before its
//! tab closes ("Save", "Don't save", Cancel), several are listed together when quitting, and a
//! clean document closes without a question.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{
    ColumnDefinition, ConnectionDescriptor, MetadataNode, MetadataNodeKind, ProviderId,
    TableDefinition,
};
use gogosql_data::Session;
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::documents::query_builder::{QueryBuilderDocument, QueryDesign};
use gogosql_ui::documents::table_designer::TableDesignerDocument;
use gogosql_ui::documents::{Document, DocumentId};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod common;

fn app(dir: &std::path::Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h
}

fn session(h: &mut Harness<'static, GoGoSqlApp>, dir: &std::path::Path) -> Arc<Session> {
    let descriptor = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "demo".into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [(
            "DataSource".to_string(),
            dir.join("close.db").to_string_lossy().into_owned(),
        )]
        .into_iter()
        .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    h.state_mut()
        .test_state()
        .connections
        .connect(&descriptor, &Default::default())
        .expect("sqlite opens")
}

/// A builder holding a query nobody kept yet.
fn edited_builder(h: &mut Harness<'static, GoGoSqlApp>, session: &Arc<Session>) -> DocumentId {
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
    let session = session.clone();
    let id = h.state_mut().test_open_with(move |state, id| {
        Box::new(QueryBuilderDocument::with_design(
            state, id, session, design,
        ))
    });
    h.run_steps(4);
    id
}

fn close(h: &mut Harness<'static, GoGoSqlApp>, id: DocumentId) {
    h.state_mut().test_dispatch(AppCommand::CloseDocuments {
        ids: vec![id],
        force: false,
    });
    h.run_steps(3);
}

fn click(h: &mut Harness<'static, GoGoSqlApp>, label: &str) {
    h.get_by_role_and_label(Role::Button, label).click();
    h.run_steps(4);
}

fn asks(h: &Harness<'static, GoGoSqlApp>) -> bool {
    h.query_all_by_role_and_label(Role::Button, "Don't save")
        .next()
        .is_some()
        || h.query_all_by_role_and_label(Role::Button, "Discard all")
            .next()
            .is_some()
}

#[test]
fn an_edited_query_builder_asks_before_closing() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    let session = session(&mut h, dir.path());

    // Cancel keeps it.
    let id = edited_builder(&mut h, &session);
    close(&mut h, id);
    assert!(common::shows(&h, "Save changes to \"Query builder\"?"));
    click(&mut h, "Cancel");
    assert!(h.state().test_is_open(id), "Cancel keeps the builder");

    // Don't save closes it.
    close(&mut h, id);
    click(&mut h, "Don't save");
    assert!(!h.state().test_is_open(id), "Don't save closes it");

    // Save keeps the query in a new SQL editor, then closes the builder.
    let id = edited_builder(&mut h, &session);
    close(&mut h, id);
    click(&mut h, "Save");
    h.run_steps(4);
    assert!(!h.state().test_is_open(id), "the builder closes once saved");
    let text = h
        .state_mut()
        .test_active_editor_text()
        .expect("the query opened in an editor");
    assert!(text.to_lowercase().contains("customers"), "{text}");
}

#[test]
fn a_clean_document_closes_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    let session = session(&mut h, dir.path());
    let id = h.state_mut().test_open_with(move |state, id| {
        Box::new(QueryBuilderDocument::new(state, id, session, None))
    });
    h.run_steps(4);
    close(&mut h, id);
    assert!(!asks(&h));
    assert!(!h.state().test_is_open(id));
}

fn edited_designer(h: &mut Harness<'static, GoGoSqlApp>, session: &Arc<Session>) -> DocumentId {
    let session = session.clone();
    let id = h
        .state_mut()
        .test_open_with(move |_, id| Box::new(TableDesignerDocument::new_table(id, session, None)));
    h.run_steps(6);
    let field = h
        .get_all_by_label("Table")
        .find(|n| n.accesskit_node().role() == Role::TextInput)
        .expect("the table name field");
    field.focus();
    h.run_steps(1);
    h.get_all_by_label("Table")
        .find(|n| n.accesskit_node().role() == Role::TextInput)
        .unwrap()
        .type_text("orders");
    h.run_steps(4);
    id
}

#[test]
fn a_table_designer_with_pending_changes_asks() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    let session = session(&mut h, dir.path());
    let id = edited_designer(&mut h, &session);
    close(&mut h, id);
    assert!(common::shows(&h, "Save changes to \"Design: orders\"?"));
    click(&mut h, "Cancel");
    assert!(h.state().test_is_open(id));
}

#[test]
fn quitting_with_two_dirty_documents_lists_both() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    let session = session(&mut h, dir.path());
    let designer = edited_designer(&mut h, &session);
    let builder = edited_builder(&mut h, &session);
    h.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    h.run_steps(4);
    assert!(common::shows(&h, "Save changes to 2 documents?"));
    assert!(common::shows(&h, "• Design: orders"));
    assert!(common::shows(&h, "• Query builder"));
    assert!(
        h.query_all_by_role_and_label(Role::Button, "Save all")
            .next()
            .is_some()
    );
    click(&mut h, "Cancel");
    assert!(h.state().test_is_open(designer) && h.state().test_is_open(builder));
}

/// A document whose save the test finishes by hand.
struct SlowSave {
    id: DocumentId,
    dirty: Arc<AtomicBool>,
    saving: Arc<AtomicBool>,
}

impl Document for SlowSave {
    fn id(&self) -> DocumentId {
        self.id
    }
    fn title(&self) -> String {
        "Slow".into()
    }
    fn icon(&self) -> &'static str {
        ""
    }
    fn ui(&mut self, _ui: &mut egui::Ui, _state: &mut gogosql_ui::state::AppState) {}
    fn has_unsaved_work(&self) -> bool {
        self.dirty.load(Ordering::SeqCst)
    }
    fn save_work(&mut self, _state: &mut gogosql_ui::state::AppState) -> bool {
        self.saving.store(true, Ordering::SeqCst);
        true
    }
    fn is_saving(&self) -> bool {
        self.saving.load(Ordering::SeqCst)
    }
}

#[test]
fn a_tab_waiting_for_its_save_says_so_and_can_stop_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    let dirty = Arc::new(AtomicBool::new(true));
    let saving = Arc::new(AtomicBool::new(false));
    let (d, s) = (dirty.clone(), saving.clone());
    let id = h.state_mut().test_open(move |id| {
        Box::new(SlowSave {
            id,
            dirty: d,
            saving: s,
        })
    });
    h.run_steps(3);
    let save = |h: &mut Harness<'static, GoGoSqlApp>| {
        close(h, id);
        click(h, "Save");
        assert!(
            common::shows(h, "Slow (saving…)"),
            "the tab says it is saving"
        );
    };

    // Cancel close: the tab stays, no longer marked as closing.
    save(&mut h);
    h.state_mut().test_dispatch(AppCommand::CancelClose(id));
    h.run_steps(3);
    assert!(!common::shows(&h, "(saving…)"));
    saving.store(false, Ordering::SeqCst);
    dirty.store(false, Ordering::SeqCst);
    h.run_steps(3);
    assert!(
        h.state().test_is_open(id),
        "a cancelled close never closes the tab"
    );

    // A save that ends without saving (failed, or its confirmation dismissed) ends the wait.
    dirty.store(true, Ordering::SeqCst);
    save(&mut h);
    saving.store(false, Ordering::SeqCst);
    h.run_steps(4);
    assert!(h.state().test_is_open(id));
    assert!(!common::shows(&h, "(saving…)"), "the wait ended");

    // A save that lands closes the tab.
    save(&mut h);
    saving.store(false, Ordering::SeqCst);
    dirty.store(false, Ordering::SeqCst);
    h.run_steps(4);
    assert!(!h.state().test_is_open(id));
}
