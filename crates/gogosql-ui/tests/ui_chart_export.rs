//! Headless UI test of the chart exports: "SVG" and "PNG" answered by scripted save dialogs and
//! written through the file facade, as Task Center tasks.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ResultColumn, Value, ValueKind};
use gogosql_ui::results::chart::{self, ChartState};
use gogosql_ui::state::AppState;

mod common;

fn columns() -> Vec<ResultColumn> {
    ["m", "v"]
        .iter()
        .enumerate()
        .map(|(i, n)| ResultColumn {
            ordinal: i,
            name: (*n).into(),
            engine_type_name: String::new(),
            kind: if i == 0 {
                ValueKind::Text
            } else {
                ValueKind::Int
            },
            hidden: false,
        })
        .collect()
}

fn rows() -> Vec<Vec<Value>> {
    vec![
        vec![Value::Text("a".into()), Value::Int(3)],
        vec![Value::Text("b".into()), Value::Int(5)],
    ]
}

type Screen = (Option<AppState>, ChartState);

fn harness(data: &std::path::Path) -> Harness<'static, Screen> {
    let data = data.to_path_buf();
    Harness::builder().with_size([800.0, 500.0]).build_ui_state(
        move |ui, (app, chart): &mut Screen| {
            if common::ready(ui) {
                let app = app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                chart::show_projected(ui, app, chart, 1, |needed| {
                    let columns = columns();
                    let needed = needed(columns.len());
                    let rows = rows().iter().map(|r| chart::pick(r, &needed)).collect();
                    (columns, rows)
                });
            }
        },
        (None, ChartState::guess(&columns(), &rows())),
    )
}

fn export(h: &mut Harness<'static, Screen>, button: &str, target: &std::path::Path) {
    gogosql_ui::file_dialogs::script_answers([Some(target.to_path_buf())]);
    h.get_by_label(button).click();
    for _ in 0..80 {
        h.run_steps(2);
        if target.exists() && h.query_by_label_contains("Saved").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn the_chart_exports_svg_through_the_task_center() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.run_steps(3);
    let target = dir.path().join("chart.svg");
    export(&mut h, "SVG", &target);
    let svg = std::fs::read_to_string(&target).unwrap();
    assert!(svg.starts_with("<svg"), "{svg}");
    assert!(!h.state().0.as_ref().unwrap().tasks.completed().is_empty());
}
