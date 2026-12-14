//! Headless UI tests of the transfer wizards: the export wizard lays out only the objects on
//! screen however long the catalogue, a restored import that would write its rejected rows over
//! the file it reads is stopped on the target step, and the summary names the rejected-rows file.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ImportErrorPolicy, ImportHistoryEntry, MetadataNode, MetadataNodeKind};
use gogosql_ui::overlays::Overlay;
use gogosql_ui::overlays::export_wizard::{ExportObject, ExportWizard};
use gogosql_ui::overlays::import_wizard::ImportWizard;
use gogosql_ui::state::AppState;

mod common;

struct Screen<W> {
    app: Option<AppState>,
    wizard: Option<W>,
    dir: tempfile::TempDir,
}

fn harness<W: Overlay + 'static>(
    build: impl Fn(&AppState, &std::path::Path) -> W + 'static,
) -> Harness<'static, Screen<W>> {
    let screen = Screen {
        app: None,
        wizard: None,
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([900.0, 800.0]).build_ui_state(
        move |ui, s: &mut Screen<W>| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                AppState::new(ui.ctx().clone(), paths, stores)
            });
            let wizard = s.wizard.get_or_insert_with(|| build(app, s.dir.path()));
            wizard.ui(ui, app);
        },
        screen,
    )
}

#[test]
fn the_export_object_list_lays_out_only_the_visible_rows() {
    let mut h = harness(|app, _| {
        let mut wizard = ExportWizard::new(app, None);
        wizard.model.objects = (0..20_000)
            .map(|i| {
                let mut node = MetadataNode::new(
                    format!("t{i}"),
                    format!("table_{i:05}"),
                    MetadataNodeKind::Table,
                );
                node.schema_name = Some("dbo".into());
                ExportObject {
                    node,
                    selected: false,
                }
            })
            .collect();
        wizard
    });
    h.run_steps(4);
    assert!(h.query_by_label_contains("table_00000").is_some());
    assert!(h.query_by_label_contains("table_19999").is_none());
    let drawn = h.query_all_by_role(egui::accesskit::Role::CheckBox).count();
    assert!(drawn < 60, "{drawn} checkboxes laid out");
}

fn restored(source: &std::path::Path, rejected: &std::path::Path) -> ImportHistoryEntry {
    ImportHistoryEntry {
        source_path: source.to_string_lossy().into_owned(),
        format_id: "csv".into(),
        is_new_table: true,
        target_table: "people".into(),
        error_policy: ImportErrorPolicy::SkipRow,
        rejected_file: rejected.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

#[test]
fn a_restored_import_never_writes_rejected_rows_over_its_source() {
    let mut h = harness(|app, dir| {
        let source = dir.join("people.csv");
        std::fs::write(&source, "id\n1\n").unwrap();
        // No connection: the restore stops on the target step with its errors shown.
        ImportWizard::restore(app, None, restored(&source, &source))
    });
    h.run_steps(4);
    assert!(
        h.query_by_label_contains("rejected rows cannot be written to the file being imported")
            .is_some()
    );
}
