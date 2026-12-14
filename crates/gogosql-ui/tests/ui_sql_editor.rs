//! Headless UI tests of the SQL editor: the real widget, driven through egui_kittest with
//! simulated keys, mouse and IME events, and found through its AccessKit node.

use egui::accesskit::Role;
use egui::{Event, ImeEvent, Key, Modifiers, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::editor::code_editor::{CodeEditor, EditorEnv};
use gogosql_ui::editor::highlight::Keywords;

mod common;

const FONT: f32 = 14.0;

fn harness(text: &str) -> Harness<'static, CodeEditor> {
    gogosql_localization::set_culture("en");
    let keywords: &'static Keywords = Box::leak(Box::new(Keywords::new(["select", "from"])));
    let mut editor = CodeEditor::new(egui::Id::unique("editor"), text.to_string());
    editor.focus();
    let mut builder = Harness::builder().with_size([600.0, 400.0]);
    // The bundled fonts have no CJK: with a system fallback face the IME text must draw (a box
    // fails the test); only a machine with no CJK font at all may show boxes.
    if !"日本に"
        .chars()
        .all(gogosql_ui::fonts::has_system_fallback_for)
    {
        builder = builder.allow_missing_glyphs();
    }
    builder.build_ui_state(
        move |ui, editor: &mut CodeEditor| {
            if !common::ready(ui) {
                return;
            }
            let env = EditorEnv {
                keywords,
                splitter: None,
                session: None,
                show_line_numbers: true,
                font_size: FONT,
                marked_line: None,
            };
            editor.show(ui, &env);
        },
        editor,
    )
}

/// A few frames: the editor's caret blinks forever, so `run` would never settle.
fn settle(h: &mut Harness<'_, CodeEditor>) {
    h.run_steps(3);
    h.check_accessibility();
}

fn key(h: &mut Harness<'_, CodeEditor>, modifiers: Modifiers, key: Key) {
    h.key_press_modifiers(modifiers, key);
    settle(h);
}

fn type_text(h: &mut Harness<'_, CodeEditor>, text: &str) {
    h.event(Event::Text(text.into()));
    settle(h);
}

/// Presses and releases the primary button at `pos` holding `modifiers`.
fn click_at(h: &mut Harness<'_, CodeEditor>, pos: Pos2, modifiers: Modifiers) {
    h.event(Event::ModifiersChanged(modifiers));
    h.event(Event::PointerMoved(pos));
    settle(h);
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers,
        });
        settle(h);
    }
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    settle(h);
}

/// The screen position of a (line, column) of the text, from the AccessKit text runs' layout:
/// the editor's node rect plus the gutter, the margin and the monospaced cell size.
fn cell(h: &Harness<'_, CodeEditor>, line: usize, column: usize) -> Pos2 {
    let rect = h.get_by_role(Role::MultilineTextInput).rect();
    let (row, glyph) = h.ctx.fonts_mut(|f| {
        let font = egui::FontId::monospace(FONT);
        (f.row_height(&font), f.glyph_width(&font, 'x'))
    });
    // The text starts where the first character's run is.
    let runs: Vec<egui::Rect> = h.get_all_by_role(Role::TextRun).map(|n| n.rect()).collect();
    let origin = runs
        .iter()
        .fold(Pos2::new(f32::INFINITY, f32::INFINITY), |o, r| {
            Pos2::new(o.x.min(r.min.x), o.y.min(r.min.y))
        });
    let origin = if origin.x.is_finite() {
        origin
    } else {
        rect.min
    };
    Pos2::new(
        origin.x + glyph * column as f32 + glyph * 0.3,
        origin.y + row * line as f32 + row * 0.5,
    )
}

#[test]
fn typing_undo_and_redo() {
    let mut h = harness("");
    settle(&mut h);
    assert!(h.get_by_role(Role::MultilineTextInput).is_focused());
    type_text(&mut h, "s");
    type_text(&mut h, "e");
    type_text(&mut h, "l");
    type_text(&mut h, "ect 1");
    assert_eq!(h.state().text(), "select 1");
    key(&mut h, Modifiers::COMMAND, Key::Z);
    assert_ne!(
        h.state().text(),
        "select 1",
        "undo takes the last edit back"
    );
    while !h.state().text().is_empty() {
        let before = h.state().text().to_string();
        key(&mut h, Modifiers::COMMAND, Key::Z);
        assert_ne!(before, h.state().text(), "every undo changes something");
    }
    key(&mut h, Modifiers::COMMAND, Key::Y);
    assert!(!h.state().text().is_empty(), "redo");
    // The AccessKit value follows the text.
    assert_eq!(
        h.get_by_role(Role::MultilineTextInput).value().as_deref(),
        Some(h.state().text())
    );
}

#[test]
fn tab_and_shift_tab_indent_and_outdent_the_selected_lines() {
    let mut h = harness("a\nb\nc");
    settle(&mut h);
    key(&mut h, Modifiers::COMMAND, Key::A);
    key(&mut h, Modifiers::NONE, Key::Tab);
    assert_eq!(h.state().text(), "    a\n    b\n    c");
    key(&mut h, Modifiers::SHIFT, Key::Tab);
    assert_eq!(h.state().text(), "a\nb\nc");
    // Shift+Tab on a caret inside an indented line outdents that line only.
    h.state_mut().set_text("        x\ny".into());
    settle(&mut h);
    key(&mut h, Modifiers::NONE, Key::End);
    key(&mut h, Modifiers::SHIFT, Key::Tab);
    assert_eq!(h.state().text(), "    x\ny");
}

#[test]
fn carets_added_below_type_on_every_line_and_undo_as_one() {
    let mut h = harness("one\ntwo\nthree");
    settle(&mut h);
    let add_below = Modifiers::COMMAND | Modifiers::ALT;
    key(&mut h, add_below, Key::ArrowDown);
    key(&mut h, add_below, Key::ArrowDown);
    assert_eq!(h.state().view().cursors.len(), 3);
    type_text(&mut h, "-");
    assert_eq!(h.state().text(), "-one\n-two\n-three");
    key(&mut h, Modifiers::NONE, Key::End);
    type_text(&mut h, ";");
    assert_eq!(h.state().text(), "-one;\n-two;\n-three;");
    key(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(h.state().text(), "-one\n-two\n-three");
    // Escape keeps only the primary caret.
    key(&mut h, Modifiers::NONE, Key::Escape);
    assert_eq!(h.state().view().cursors.len(), 1);
}

#[test]
fn ctrl_d_adds_the_next_occurrence() {
    let mut h = harness("id, id, name, id");
    settle(&mut h);
    key(&mut h, Modifiers::COMMAND, Key::D); // selects the word at the caret
    key(&mut h, Modifiers::COMMAND, Key::D);
    key(&mut h, Modifiers::COMMAND, Key::D);
    type_text(&mut h, "key");
    assert_eq!(h.state().text(), "key, key, name, key");
}

#[test]
fn alt_click_adds_a_caret_and_alt_shift_drag_selects_a_box() {
    let mut h = harness("abcd\nefgh\nijkl");
    settle(&mut h);
    let (a, b) = (cell(&h, 0, 1), cell(&h, 2, 1));
    click_at(&mut h, a, Modifiers::NONE);
    click_at(&mut h, b, Modifiers::ALT);
    assert_eq!(h.state().view().cursors.len(), 2, "Alt+click adds a caret");
    type_text(&mut h, "_");
    assert_eq!(h.state().text(), "a_bcd\nefgh\ni_jkl");

    // Box selection: Alt+Shift+drag from (0,1) to (2,3) selects columns 1..3 on three lines.
    h.state_mut().set_text("abcd\nefgh\nijkl".into());
    settle(&mut h);
    let mods = Modifiers::ALT | Modifiers::SHIFT;
    let (from, to) = (cell(&h, 0, 1), cell(&h, 2, 3));
    h.event(Event::ModifiersChanged(mods));
    h.event(Event::PointerMoved(from));
    settle(&mut h);
    h.event(Event::PointerButton {
        pos: from,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: mods,
    });
    settle(&mut h);
    for step in 1..=4 {
        let t = step as f32 / 4.0;
        h.event(Event::PointerMoved(from + (to - from) * t));
        settle(&mut h);
    }
    h.event(Event::PointerButton {
        pos: to,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: mods,
    });
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    settle(&mut h);
    assert_eq!(h.state().view().cursors.len(), 3, "one selection per line");
    type_text(&mut h, "X");
    assert_eq!(h.state().text(), "aXd\neXh\niXl");
}

#[test]
fn folding_hides_a_region_and_typing_keeps_the_text_whole() {
    let text = "select (\n  1,\n  2\n)\nfrom t";
    let mut h = harness(text);
    settle(&mut h);
    assert!(!h.state().view().any_folded());
    // Fold all, then unfold all, with the default shortcuts.
    key(&mut h, Modifiers::COMMAND | Modifiers::ALT, Key::M);
    assert!(h.state().view().any_folded(), "Ctrl+Alt+M folds");
    key(&mut h, Modifiers::COMMAND | Modifiers::ALT, Key::J);
    assert!(!h.state().view().any_folded(), "Ctrl+Alt+J unfolds");
    // The fold arrow in the gutter of the first line folds it too, and then reads "Unfold 1".
    h.get_by_label("Fold 1").click();
    settle(&mut h);
    assert!(h.state().view().any_folded(), "a click on the arrow folds");
    assert!(h.query_by_label("Unfold 1").is_some());
    // Typing at the end of the document does not touch the folded lines.
    key(&mut h, Modifiers::COMMAND, Key::End);
    type_text(&mut h, " x");
    assert_eq!(h.state().text(), format!("{text} x"));
}

#[test]
fn ime_composition_commits_once_and_undoes_as_one() {
    let mut h = harness("select ");
    settle(&mut h);
    key(&mut h, Modifiers::COMMAND, Key::End);
    for pre in ["n", "ni", "にh"] {
        h.event(Event::Ime(ImeEvent::Preedit {
            text: pre.into(),
            active_range_chars: None,
        }));
        settle(&mut h);
        assert_eq!(
            h.state().text(),
            format!("select {pre}"),
            "the preedit shows"
        );
    }
    // Keys typed while composing belong to the IME, not to the editor.
    key(&mut h, Modifiers::NONE, Key::Backspace);
    assert_eq!(h.state().text(), "select にh");
    h.event(Event::Ime(ImeEvent::Commit("日本".into())));
    settle(&mut h);
    assert_eq!(h.state().text(), "select 日本");
    key(&mut h, Modifiers::COMMAND, Key::Z);
    assert_eq!(
        h.state().text(),
        "select ",
        "the composition undoes as one edit"
    );
}

#[test]
fn an_unchanged_text_reuses_its_layout_and_an_edit_or_undo_lays_out_again() {
    let mut h = harness("select 1 from t");
    settle(&mut h);
    let revision = h.state().revision();
    let first = h.state().view().laid_out_galley().expect("laid out");
    settle(&mut h);
    let again = h.state().view().laid_out_galley().expect("laid out");
    assert!(
        std::sync::Arc::ptr_eq(&first, &again),
        "frames without a change reuse the galley"
    );
    assert_eq!(h.state().revision(), revision, "no change, same revision");

    type_text(&mut h, "x");
    let typed = h.state().view().laid_out_galley().expect("laid out");
    assert_ne!(h.state().revision(), revision);
    assert!(!std::sync::Arc::ptr_eq(&first, &typed));
    assert!(typed.text().contains('x'));

    key(&mut h, Modifiers::COMMAND, Key::Z);
    let undone = h.state().view().laid_out_galley().expect("laid out");
    assert_eq!(h.state().text(), "select 1 from t");
    assert!(
        !undone.text().contains('x'),
        "undo, made in place, lays out again"
    );
}

#[test]
fn find_replace_and_go_to_line_fields_have_names() {
    use gogosql_ui::commands::EditorAction;
    let mut h = harness("select 1\nselect 2");
    settle(&mut h);
    h.state_mut().apply(EditorAction::Replace);
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "Find");
    h.get_by_role_and_label(Role::TextInput, "Replace with");
    h.state_mut().apply(EditorAction::GoToLine);
    settle(&mut h);
    // Named through its label ("Line (1–2):"), linked to the field.
    h.get_by(|n| n.role() == Role::TextInput && n.label().is_some_and(|l| l.contains("Line (1")));
}
