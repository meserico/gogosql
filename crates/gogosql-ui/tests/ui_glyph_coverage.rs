//! Every character of every interface string is drawn by the app's fonts: a character missing
//! from them would show as an empty box.

mod common;

use egui_kittest::Harness;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

#[test]
fn every_localized_character_has_a_glyph() {
    let resources =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../gogosql-localization/resources");
    let mut chars = BTreeSet::new();
    for lang in ["en", "it", "es", "fr", "de"] {
        let text = std::fs::read_to_string(resources.join(format!("{lang}.json"))).unwrap();
        let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text).unwrap();
        for value in map.values() {
            if let Some(s) = value.as_str() {
                chars.extend(s.chars().filter(|c| !c.is_control()));
            }
        }
    }
    let missing = Rc::new(RefCell::new(None));
    let out = missing.clone();
    let mut h = Harness::new_ui(move |ui| {
        if !common::ready(ui) {
            return;
        }
        let font = egui::FontId::proportional(13.0);
        let absent: Vec<char> = ui.ctx().fonts_mut(|f| {
            chars
                .iter()
                .copied()
                .filter(|c| !f.has_glyph(&font, *c))
                .collect()
        });
        *out.borrow_mut() = Some(absent);
    });
    h.run_steps(3);
    let absent = missing
        .borrow()
        .clone()
        .expect("the fonts were never installed");
    assert!(
        absent.is_empty(),
        "characters without a glyph in the app's fonts: {absent:?}"
    );
}

/// The marks run logs put before each line (`✓` ran, `×` failed) are drawn in the monospace
/// font the logs use, not as empty boxes.
#[test]
fn run_log_marks_have_a_monospace_glyph() {
    let missing = Rc::new(RefCell::new(None));
    let out = missing.clone();
    let mut h = Harness::new_ui(move |ui| {
        if !common::ready(ui) {
            return;
        }
        let font = egui::FontId::monospace(12.0);
        let absent: Vec<char> = ui.ctx().fonts_mut(|f| {
            ['✓', '×', '…', '—']
                .into_iter()
                .filter(|c| !f.has_glyph(&font, *c))
                .collect()
        });
        *out.borrow_mut() = Some(absent);
    });
    h.run_steps(3);
    let absent = missing.borrow().clone().expect("the fonts were installed");
    assert!(absent.is_empty(), "no monospace glyph for {absent:?}");
}
