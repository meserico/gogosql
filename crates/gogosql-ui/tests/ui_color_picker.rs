//! Headless UI test of the colour picker: a hex typed sets the colour, a preset swatch sets it,
//! and the recent colours are offered as named swatches.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::color_picker::{self, ColorPicker};

mod common;

type Screen = (ColorPicker, Vec<[u8; 3]>);

fn harness(recent: Vec<[u8; 3]>) -> Harness<'static, Screen> {
    gogosql_localization::set_culture("en");
    Harness::builder().with_size([500.0, 700.0]).build_ui_state(
        |ui, (picker, recent): &mut Screen| {
            if common::ready(ui) {
                picker.show(ui, &[], recent);
            }
        },
        (ColorPicker::new([0x2F, 0x6F, 0xD0]), recent),
    )
}

#[test]
fn a_typed_hex_sets_the_colour() {
    let mut h = harness(Vec::new());
    h.run_steps(3);
    h.get_by_role_and_label(Role::TextInput, "Hex").focus();
    h.run_steps(1);
    for _ in 0..7 {
        h.key_press(egui::Key::Backspace);
    }
    h.run_steps(1);
    h.get_by_role_and_label(Role::TextInput, "Hex")
        .type_text("#10A37F");
    h.run_steps(3);
    assert_eq!(h.state().0.color(), [0x10, 0xA3, 0x7F]);
    assert_eq!(h.state().0.original(), [0x2F, 0x6F, 0xD0]);
    h.check_accessibility();
}

#[test]
fn a_preset_sets_the_colour() {
    let mut h = harness(Vec::new());
    h.run_steps(3);
    h.get_by_label("Navy (#1E347A)").click_accesskit();
    h.run_steps(3);
    assert_eq!(h.state().0.color(), [0x1E, 0x34, 0x7A]);
    // The old colour puts itself back.
    h.get_by_label("Current (#2F6FD0)").click_accesskit();
    h.run_steps(3);
    assert_eq!(h.state().0.color(), [0x2F, 0x6F, 0xD0]);
}

#[test]
fn a_used_colour_is_offered_among_the_recent_ones() {
    let mut recent = Vec::new();
    color_picker::remember(&mut recent, [0xAB, 0xCD, 0xEF]);
    let mut h = harness(recent);
    h.run_steps(3);
    assert!(h.query_by_label("Recent").is_some());
    h.get_by_label("#ABCDEF (#ABCDEF)").click_accesskit();
    h.run_steps(3);
    assert_eq!(h.state().0.color(), [0xAB, 0xCD, 0xEF]);
}
