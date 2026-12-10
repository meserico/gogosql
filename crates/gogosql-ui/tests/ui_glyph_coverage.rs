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

/// Every character written directly in the interface's code (a `"●"` in a string literal) is
/// drawn by the app's fonts too: a mark taken from a system font that Linux happens to have
/// showed nothing on Windows. Icons come from the icon font's constants, never as literals.
#[test]
fn every_literal_character_of_the_interface_has_a_glyph() {
    let mut chars = BTreeSet::new();
    let mut stack = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                // Text written for another program to draw (the ER diagram's Graphviz file).
                if path.file_name().is_some_and(|n| n == "er_export.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                // A file's tests (sample text in many scripts) are not drawn.
                let drawn = text.split("#[cfg(test)]").next().unwrap_or_default();
                for line in drawn.lines() {
                    // Comments are not drawn.
                    let code = line.split("//").next().unwrap_or_default();
                    for (i, part) in code.split('"').enumerate() {
                        if i % 2 == 1 {
                            chars.extend(part.chars().filter(|c| !c.is_ascii() && !c.is_control()));
                        }
                    }
                }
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
        "characters written in the interface's code without a glyph: {absent:?}"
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
