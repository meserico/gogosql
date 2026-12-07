//! A draggable list row (a saved connection) leaves its buttons clickable: the row's own sense
//! sits under its contents, so the Connect button inside gets the pointer.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use std::cell::Cell;
use std::rc::Rc;

#[test]
fn buttons_inside_a_draggable_row_take_the_click() {
    let clicks = Rc::new(Cell::new(0));
    let row_clicks = Rc::new(Cell::new(0));
    let (button, row) = (clicks.clone(), row_clicks.clone());
    let mut h = Harness::new_ui(move |ui| {
        let response = gogosql_ui::widgets::list_row_sensing(
            ui,
            false,
            44.0,
            egui::Sense::click_and_drag(),
            "Saved connection",
            |ui| {
                if ui.button("Connect").clicked() {
                    button.set(button.get() + 1);
                }
            },
        );
        if response.clicked() {
            row.set(row.get() + 1);
        }
    });
    h.run();
    h.get_by_label("Connect").click();
    h.run();
    assert_eq!(clicks.get(), 1, "the button inside the row was not clicked");
    assert_eq!(row_clicks.get(), 0, "the row took the button's click");
}

/// A clickable row is announced by its name, like any button.
#[test]
fn a_list_row_has_an_accessible_name() {
    let mut h = Harness::new_ui(|ui| {
        gogosql_ui::widgets::list_row(ui, false, 30.0, "Production database", |ui| {
            ui.label("prod");
        });
    });
    h.run();
    h.get_by_label("Production database");
}
