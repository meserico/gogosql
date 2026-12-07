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
pub fn enter_last_session(h: &mut egui_kittest::Harness<'_, gogosql_ui::app::GoGoSqlApp>) {
    h.run_steps(4);
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
}
