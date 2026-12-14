//! Guard: every drop-down built with `ComboBox::from_id_salt` has no accessible name of its own,
//! so each one must be named right where it is built: through `widgets::name_combo`, a
//! `labelled_by` on its response, or an explicit `widget_info`. Text fields and number fields
//! (`TextEdit`, `DragValue`) get the same check in the folders listed in [`FIELD_SCOPE`].

use std::path::{Path, PathBuf};

const MARKERS: [&str; 6] = [
    "name_combo(",
    "labelled_by(",
    "widget_info(",
    "name_field(",
    "named(",
    "accessible_name(",
];
/// The markers that wrap the widget, so they come before it.
const WRAPPERS: [&str; 2] = ["name_field(", "named("];
const NEEDLE: &str = "ComboBox::from_id_salt(";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("readable source dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The end of the statement that starts at `from`: the first `;` at bracket depth zero, or the
/// bracket that closes the enclosing block.
fn statement_end(src: &[u8], from: usize) -> usize {
    let mut depth = 0i32;
    for (i, &c) in src.iter().enumerate().skip(from) {
        match c {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
            }
            b';' if depth == 0 => return i,
            _ => {}
        }
    }
    src.len()
}

/// Where every widget built with `needle` must be named, as `(file, line)` entries.
fn unnamed(needles: &[&str], scope: &[&str]) -> Vec<String> {
    unnamed_where(needles, scope, None)
}

/// As [`unnamed`], for the widgets whose statement holds `only_with` when it is given.
fn unnamed_where(needles: &[&str], scope: &[&str], only_with: Option<&str>) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    for part in scope {
        let path = root.join(part);
        if path.is_dir() {
            rust_files(&path, &mut files);
        } else {
            files.push(path);
        }
    }
    let mut unnamed = Vec::new();
    for file in files {
        let src = std::fs::read_to_string(&file).expect("readable source");
        let bytes = src.as_bytes();
        for needle in needles {
            for (at, _) in src.match_indices(needle) {
                let end = statement_end(bytes, at + needle.len() - 1);
                // The statement itself, plus the line that follows it (`name_combo(&r.response,
                // ..)` right after a `let r = ComboBox..` binding).
                let tail_end = src[end..]
                    .match_indices('\n')
                    .nth(1)
                    .map_or(src.len(), |(i, _)| end + i);
                // From four lines before (a field wrapped in `named(ui.add(..))`).
                let start = src[..at].rmatch_indices('\n').nth(4).map_or(0, |(i, _)| i);
                // After the widget, any marker names it; before it, only a call that wraps it
                // (a `name_combo` there belongs to the widget before).
                if only_with.is_some_and(|w| !src[at..end].contains(w)) {
                    continue;
                }
                let named_after = MARKERS.iter().any(|m| src[at..tail_end].contains(m));
                let named_before = WRAPPERS.iter().any(|m| src[start..at].contains(m));
                if !named_after && !named_before {
                    let line = src[..at].lines().count();
                    unnamed.push(format!(
                        "{}:{line}",
                        file.strip_prefix(&root).unwrap_or(&file).display()
                    ));
                }
            }
        }
    }
    unnamed
}

#[test]
fn every_combo_box_has_an_accessible_name() {
    let unnamed = unnamed(&[NEEDLE], &[""]);
    assert!(
        unnamed.is_empty(),
        "ComboBox without an accessible name (use widgets::name_combo): {unnamed:#?}"
    );
}

/// The folders whose text and number fields are checked.
const FIELD_SCOPE: [&str; 8] = [
    "tools",
    "results",
    "overlays",
    "admin",
    "workbench",
    "workspace",
    "widgets.rs",
    "accordion.rs",
];

#[test]
fn every_text_and_number_field_has_an_accessible_name() {
    let unnamed = unnamed(
        &[
            "text_edit_singleline(",
            "text_edit_multiline(",
            "TextEdit::singleline(",
            "TextEdit::multiline(",
            "DragValue::new(",
        ],
        &FIELD_SCOPE,
    );
    assert!(
        unnamed.is_empty(),
        "Field without an accessible name (use labelled_by or widgets::name_field): {unnamed:#?}"
    );
}

/// A field whose only caption is its placeholder (`hint_text`) has no accessible name: the
/// placeholder disappears once something is typed. Checked everywhere, documents included.
#[test]
fn every_field_with_only_a_placeholder_has_an_accessible_name() {
    let unnamed = unnamed_where(
        &["TextEdit::singleline(", "TextEdit::multiline("],
        &[""],
        Some("hint_text("),
    );
    assert!(
        unnamed.is_empty(),
        "Field named only by its placeholder (use widgets::name_field): {unnamed:#?}"
    );
}

#[test]
fn every_slider_has_an_accessible_name() {
    let unnamed = unnamed(&["Slider::new("], &FIELD_SCOPE);
    assert!(
        unnamed.is_empty(),
        "Slider without an accessible name (wrap it in widgets::name_field): {unnamed:#?}"
    );
}

/// A check box drawn with an empty caption (its text sits in another column) has no name of its
/// own: `widgets::name_checkbox` (or `widgets::name_field` around it) gives it one.
#[test]
fn every_check_box_has_an_accessible_name() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    // The documents are checked too: their check boxes sit in grids with no visible label.
    for part in FIELD_SCOPE.iter().chain(&["documents"]) {
        let path = root.join(part);
        if path.is_dir() {
            rust_files(&path, &mut files);
        } else {
            files.push(path);
        }
    }
    let mut unnamed = Vec::new();
    for file in files {
        let src = std::fs::read_to_string(&file).expect("readable source");
        for (at, _) in src.match_indices(".checkbox(") {
            let end = statement_end(src.as_bytes(), at + ".checkbox(".len() - 1);
            let call = &src[at..end.min(src.len())];
            let args = call.split_once('(').map_or("", |(_, a)| a);
            // Named where it is built: wrapped in `name_field(..)` on its line or the one before.
            let before = src[..at].rmatch_indices('\n').nth(1).map_or(0, |(i, _)| i);
            let named = src[before..at].contains("name_field(");
            if !named && (args.contains(", \"\")") || args.trim_end().ends_with(", \"\"")) {
                let line = src[..at].lines().count();
                unnamed.push(format!(
                    "{}:{line}",
                    file.strip_prefix(&root).unwrap_or(&file).display()
                ));
            }
        }
    }
    assert!(
        unnamed.is_empty(),
        "Check box without a caption or accessible name (use widgets::name_checkbox): {unnamed:#?}"
    );
}

#[test]
fn the_custom_radio_button_reports_its_role_and_name() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/widgets.rs"))
        .expect("widgets.rs");
    let start = src.find("pub fn radio(").expect("widgets::radio");
    let end = src[start + 1..]
        .find("\npub fn ")
        .map_or(src.len(), |i| start + 1 + i);
    let body = &src[start..end];
    assert!(
        body.contains("Role::RadioButton"),
        "widgets::radio must describe itself with WidgetInfo::selected(Role::RadioButton, ..)"
    );
}
