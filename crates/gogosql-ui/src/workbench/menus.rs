//! The workbench's entries in the title bar menus (Query and Database).

use super::{EditorOp, StudioCommand, cmd, op, prefs};
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use egui::Ui;
use gogosql_abstractions::PlanOptions;

fn entry(
    ui: &mut Ui,
    label: String,
    shortcut: Option<&egui::KeyboardShortcut>,
    enabled: bool,
) -> bool {
    let mut button = egui::Button::new(label);
    if let Some(s) = shortcut {
        button = button.shortcut_text(crate::gestures::text(&crate::gestures::effective(s)));
    }
    let clicked = ui.add_enabled(enabled, button).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// The Query menu's workbench part; `editor`: a SQL editor is in front.
pub fn query_menu(ui: &mut Ui, state: &mut AppState, editor: bool) {
    ui.separator();
    if entry(
        ui,
        format!("{}  {}", icons::PLAY, t("Editor_RunInNewTab")),
        None,
        editor,
    ) {
        state.send(op(EditorOp::RunInNewTab));
    }
    if entry(
        ui,
        format!("{}  {}", icons::EXPLAIN, t("Plan_ExplainAnalyze")),
        None,
        editor,
    ) {
        let options = prefs::read(|s| PlanOptions {
            analyze: true,
            buffers: s.explain_buffers,
            verbose: s.explain_verbose,
            settings: s.explain_settings,
            wal: s.explain_wal,
            timing: true,
        });
        state.send(op(EditorOp::ExplainWith(options)));
    }
    if entry(ui, t("Stats_Title").to_string(), None, editor) {
        state.send(op(EditorOp::ShowStatistics));
    }
    if entry(ui, t("Params_Title").to_string(), None, editor) {
        state.send(op(EditorOp::ManageVariables));
    }
    if entry(ui, t("Editor_Sqlcmd").to_string(), None, editor) {
        state.send(op(EditorOp::ToggleSqlcmd));
    }
    ui.separator();
    if entry(
        ui,
        t("Editor_PickDatabase").to_string(),
        Some(&crate::gestures::PICK_DATABASE),
        editor,
    ) {
        state.send(op(EditorOp::PickDatabase));
    }
    if entry(
        ui,
        t("Editor_PickSchema").to_string(),
        Some(&crate::gestures::PICK_SCHEMA),
        editor,
    ) {
        state.send(op(EditorOp::PickSchema));
    }
    if entry(ui, t("Editor_ExpandStar").to_string(), None, editor) {
        state.send(op(EditorOp::ExpandStar));
    }
    if entry(ui, t("Editor_SuggestJoins").to_string(), None, editor) {
        state.send(op(EditorOp::SuggestJoins));
    }
    if entry(ui, t("Editor_InsertUuid").to_string(), None, editor) {
        state.send(op(EditorOp::InsertUuid));
    }
    if entry(
        ui,
        t("Editor_DuplicateLine").to_string(),
        Some(&crate::gestures::DUPLICATE_LINE),
        editor,
    ) {
        state.send(op(EditorOp::DuplicateLine));
    }
    if entry(ui, t("Editor_SidePanel").to_string(), None, editor) {
        state.send(op(EditorOp::ToggleSidePanel));
    }
    ui.separator();
    if entry(ui, t("Editor_NewDedicated").to_string(), None, true) {
        state.send(cmd(StudioCommand::NewDedicatedQuery));
    }
    if entry(ui, t("RunOptions_Title").to_string(), None, true) {
        state.send(cmd(StudioCommand::ShowRunOptions));
    }
    if entry(ui, t("Formatter_Title").to_string(), None, true) {
        state.send(cmd(StudioCommand::ShowFormatterOptions));
    }
    if entry(ui, t("Templates_Title").to_string(), None, true) {
        state.send(cmd(StudioCommand::ManageTemplates));
    }
}

/// The Database menu's workbench part.
pub fn database_menu(ui: &mut Ui, state: &mut AppState, _has_session: bool) {
    ui.separator();
    if entry(
        ui,
        format!(
            "{}  {}",
            egui_phosphor::regular::CHART_PIE_SLICE,
            t("Reports_Title")
        ),
        None,
        true,
    ) {
        state.send(cmd(StudioCommand::OpenReports));
    }
    if entry(
        ui,
        format!(
            "{}  {}",
            egui_phosphor::regular::VAULT,
            t("QueryStore_Title")
        ),
        None,
        true,
    ) {
        state.send(cmd(StudioCommand::OpenQueryStore));
    }
    if entry(
        ui,
        format!(
            "{}  {}",
            egui_phosphor::regular::SQUARES_FOUR,
            t("Dashboard_New")
        ),
        None,
        true,
    ) {
        state.send(cmd(StudioCommand::NewDashboard));
    }
    if entry(
        ui,
        format!("{}  {}", egui_phosphor::regular::COLUMNS, t("Monitor_New")),
        None,
        true,
    ) {
        state.send(cmd(StudioCommand::NewMonitor));
    }
}
