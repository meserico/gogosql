//! Shared set-up of the UI tests.
#![allow(dead_code)]

/// Installs the application's fonts and theme on the first frame and answers `false` then:
/// the fonts take effect from the next frame, and drawing the app's icons before would fail.
pub fn ready(ui: &egui::Ui) -> bool {
    let id = egui::Id::unique("gogosql_test_fonts");
    if ui.ctx().data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
        return true;
    }
    gogosql_localization::set_culture("en");
    ui.ctx().set_fonts(gogosql_ui::fonts::definitions());
    gogosql_ui::theme::install(ui.ctx());
    ui.ctx().data_mut(|d| d.insert_temp(id, true));
    ui.ctx().request_repaint();
    false
}

/// GoGoSql always opens on the sessions page with the last session selected: Enter opens it,
/// as a user carrying on where they left off would.
/// The Welcome dialog a fresh profile shows once the session opens is closed (Escape), so the
/// tests start on the workspace; `ui_welcome.rs` uses [`open_last_session`] to see it.
pub fn enter_last_session(h: &mut egui_kittest::Harness<'_, gogosql_ui::app::GoGoSqlApp>) {
    use egui_kittest::kittest::Queryable;
    open_last_session(h);
    h.run_steps(4);
    if h.query_by_label("Welcome to GoGoSql").is_some() {
        h.key_press(egui::Key::Escape);
        h.run_steps(8);
    }
}

/// Enter on the start page, as a user carrying on where they left off.
pub fn open_last_session(h: &mut egui_kittest::Harness<'_, gogosql_ui::app::GoGoSqlApp>) {
    h.run_steps(4);
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
}

/// The list row (a button) whose accessible name contains `text`: a designer list row shares its
/// text with the label drawn inside it.
pub fn row<'a, S>(h: &'a egui_kittest::Harness<'_, S>, text: &'a str) -> egui_kittest::Node<'a> {
    use egui_kittest::kittest::{NodeT, Queryable};
    h.get_all_by_label_contains(text)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::Button)
        .unwrap_or_else(|| panic!("no row {text}"))
}

/// Whether a node whose accessible name contains `text` is shown.
pub fn shows<S>(h: &egui_kittest::Harness<'_, S>, text: &str) -> bool {
    use egui_kittest::kittest::Queryable;
    h.query_all_by_label_contains(text).next().is_some()
}
