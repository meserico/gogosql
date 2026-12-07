//! Headless UI test of the plan diagram: the heaviest-path toggle and "Export SVG…", answered by
//! a scripted save dialog and written through the file facade as a Task Center task.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ExecutionPlan, ExecutionPlanNode};
use gogosql_ui::results::plan::PlanView;
use gogosql_ui::state::AppState;

mod common;

fn node(op: &str, cost: f64, children: Vec<ExecutionPlanNode>) -> ExecutionPlanNode {
    ExecutionPlanNode {
        operation: op.into(),
        estimated_cost: Some(cost),
        children,
        ..Default::default()
    }
}

#[test]
fn the_diagram_exports_svg_with_the_heaviest_path() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("plan.svg");
    let plan = ExecutionPlan {
        text: "plan".into(),
        roots: vec![node(
            "Hash Join",
            90.0,
            vec![
                node("Seq Scan big", 70.0, vec![]),
                node("Index Scan", 5.0, vec![]),
            ],
        )],
        ..Default::default()
    };
    let data = tempfile::tempdir().unwrap();
    let mut h = Harness::builder().with_size([900.0, 600.0]).build_ui_state(
        |ui, (app, view): &mut (Option<AppState>, PlanView)| {
            if common::ready(ui) {
                let app = app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(data.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                view.show(ui, app);
            }
        },
        (None, PlanView::new(plan, "select 1".into())),
    );
    h.run_steps(3);
    h.get_by_label_contains("Diagram").click();
    h.run_steps(3);
    h.check_accessibility();
    assert!(h.query_by_label("Highlight heaviest path").is_some());
    gogosql_ui::file_dialogs::script_answers([Some(target.clone())]);
    h.get_by_label_contains("Export SVG").click();
    for _ in 0..40 {
        h.run_steps(2);
        if h.query_by_label_contains("Saved to").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(h.query_by_label_contains("Saved to").is_some());
    let tasks = h.state().0.as_ref().unwrap().tasks.completed();
    assert!(!tasks.is_empty(), "the write ran as a Task Center task");
    let svg = std::fs::read_to_string(&target).unwrap();
    assert!(svg.starts_with("<svg") && svg.contains("Seq Scan big"));
    assert!(
        svg.contains("stroke-width=\"3.5\""),
        "the heaviest edge is outlined"
    );
}
