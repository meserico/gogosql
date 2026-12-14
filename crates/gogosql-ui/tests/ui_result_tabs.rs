//! Headless UI test of the results tab strip: the Pin and Close buttons of a result tab take
//! their clicks (the tab's own click area used to be laid over them and swallow them).

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{StatementInfo, StatementKind, StatementResult};
use gogosql_ui::results::ResultsPane;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    pane: ResultsPane,
    app: Option<AppState>,
    _dir: tempfile::TempDir,
}

fn affected() -> StatementResult {
    StatementResult::AffectedRows {
        statement: StatementInfo {
            index: 0,
            text: "update t set a = 1".into(),
            start_offset: 0,
            length: 18,
            start_line: 1,
            kind: StatementKind::DataModification,
        },
        elapsed: std::time::Duration::from_millis(2),
        affected_rows: 3,
    }
}

fn harness() -> Harness<'static, Screen> {
    gogosql_localization::set_culture("en");
    let mut pane = ResultsPane::new(egui::Id::unique("results"));
    pane.push(affected());
    let screen = Screen {
        pane,
        app: None,
        _dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder()
        .with_size([800.0, 400.0])
        .with_step_dt(0.05)
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s._dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                s.pane.show(ui, app);
            },
            screen,
        )
}

#[test]
fn the_pin_and_close_buttons_of_a_result_tab_take_clicks() {
    let mut h = harness();
    h.run_steps(4);

    h.get_by_label("Pin: keep this result on the next run")
        .click();
    h.run_steps(4);
    assert!(h.state().pane.tabs[0].pinned, "Pin pins the tab");

    h.get_by_label("Unpin").click();
    h.run_steps(4);
    assert!(!h.state().pane.tabs[0].pinned, "Unpin unpins it again");

    h.get_by_label("Close").click();
    h.run_steps(4);
    assert!(h.state().pane.is_empty(), "Close removes the tab");
}
