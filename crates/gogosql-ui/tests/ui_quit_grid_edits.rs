//! Headless UI test of quitting with result-grid edits never applied to the database: they
//! are not a transaction, so the dialog offers to review or discard them (never "Commit"), and
//! discarding really forgets them before the window closes.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::documents::{Document, DocumentId};
use gogosql_ui::state::AppState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod common;

/// A document holding unapplied grid edits until told to discard them.
struct EditedGrid {
    id: DocumentId,
    edits: Arc<AtomicBool>,
}

impl Document for EditedGrid {
    fn id(&self) -> DocumentId {
        self.id
    }
    fn title(&self) -> String {
        "Edited grid".into()
    }
    fn icon(&self) -> &'static str {
        ""
    }
    fn ui(&mut self, _ui: &mut egui::Ui, _state: &mut AppState) {}
    fn has_unapplied_grid_edits(&self) -> bool {
        self.edits.load(Ordering::SeqCst)
    }
    fn discard_grid_edits(&mut self) {
        self.edits.store(false, Ordering::SeqCst);
    }
}

fn app(dir: &std::path::Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1200.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h
}

fn close_window(h: &mut Harness<'_, GoGoSqlApp>) {
    h.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    h.run_steps(3);
}

fn has_button(h: &Harness<'_, GoGoSqlApp>, label: &str) -> bool {
    h.query_all_by_role_and_label(Role::Button, label)
        .next()
        .is_some()
}

fn open_edited(h: &mut Harness<'_, GoGoSqlApp>) -> (DocumentId, Arc<AtomicBool>) {
    let edits = Arc::new(AtomicBool::new(true));
    let flag = edits.clone();
    let id = h
        .state_mut()
        .test_open(move |id| Box::new(EditedGrid { id, edits: flag }));
    h.run_steps(3);
    (id, edits)
}

#[test]
fn unapplied_grid_edits_are_reviewed_or_discarded_never_committed() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    h.run_steps(3);
    let (id, edits) = open_edited(&mut h);
    close_window(&mut h);
    assert!(has_button(&h, "Discard edits and quit"));
    assert!(has_button(&h, "Review edits"));
    assert!(
        !has_button(&h, "Commit and quit"),
        "grid edits are not a transaction"
    );
    // Review: the quit stops and the edited document comes to the front.
    h.get_by_role_and_label(Role::Button, "Review edits")
        .click();
    h.run_steps(3);
    assert!(!has_button(&h, "Discard edits and quit"));
    assert_eq!(h.state().test_active_document(), Some(id));
    assert!(edits.load(Ordering::SeqCst), "reviewing keeps the edits");
    // Discard: the edits are forgotten, then the app quits.
    close_window(&mut h);
    h.get_by_role_and_label(Role::Button, "Discard edits and quit")
        .click();
    h.run_steps(5);
    assert!(
        !edits.load(Ordering::SeqCst),
        "discarding forgets the edits"
    );
}
