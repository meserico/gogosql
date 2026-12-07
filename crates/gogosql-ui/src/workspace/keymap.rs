//! Customisable shortcuts. Every bindable action has a stable id and its default from
//! [`crate::gestures`]; the user's bindings (Preferences ▸ Keyboard) are kept in the settings as
//! `id -> "Ctrl+Shift+P"` and installed here, so the key handling and the menus read the same
//! value through [`effective`].

use crate::gestures as g;
use egui::{Key, KeyboardShortcut, Modifiers};
use parking_lot::RwLock;
use std::collections::BTreeMap;

/// `(id, label key, default)` of every bindable action.
pub fn bindable() -> Vec<(&'static str, &'static str, KeyboardShortcut)> {
    let mut list = vec![
        ("newQuery", "Menu_File_NewQuery", g::NEW_QUERY),
        (
            "newConnection",
            "Menu_Database_NewConnection",
            g::NEW_CONNECTION,
        ),
        ("openFile", "Menu_File_Open", g::OPEN_FILE),
        ("save", "Menu_File_Save", g::SAVE_FILE),
        ("saveAs", "Menu_File_SaveAs", g::SAVE_FILE_AS),
        ("resetLayout", "Menu_View_ResetLayout", g::RESET_LAYOUT),
        ("execute", "Menu_Query_Execute", g::EXECUTE),
        (
            "executeSelection",
            "Menu_Query_ExecuteSelection",
            g::EXECUTE_SELECTION,
        ),
        (
            "executeCurrent",
            "Menu_Query_ExecuteCurrent",
            g::EXECUTE_CURRENT,
        ),
        (
            "executeScript",
            "Menu_Query_ExecuteScript",
            g::EXECUTE_SCRIPT,
        ),
        ("cancel", "Menu_Query_Cancel", g::CANCEL_EXECUTION),
        ("explain", "Menu_Query_Explain", g::EXPLAIN),
        ("debugStepInto", "Debugger_StepInto", g::DEBUG_STEP_INTO),
        ("debugStepOver", "Debugger_StepOver", g::DEBUG_STEP_OVER),
        ("format", "Menu_Query_Format", g::FORMAT),
        ("find", "Menu_Edit_Find", g::FIND),
        ("replace", "Menu_Edit_Replace", g::REPLACE),
        ("goToLine", "Menu_Edit_GoToLine", g::GO_TO_LINE),
        (
            "toggleComment",
            "Menu_Edit_ToggleComment",
            g::TOGGLE_COMMENT,
        ),
        ("upperCase", "Menu_Edit_UpperCase", g::UPPER_CASE),
        ("lowerCase", "Menu_Edit_LowerCase", g::LOWER_CASE),
        ("preferences", "Menu_Tools_Preferences", g::PREFERENCES),
        ("fold", "Editor_Fold", g::FOLD),
        ("unfold", "Editor_Unfold", g::UNFOLD),
        ("foldAll", "Editor_FoldAll", g::FOLD_ALL),
        ("unfoldAll", "Editor_UnfoldAll", g::UNFOLD_ALL),
        (
            "addCursorAbove",
            "Editor_AddCursorAbove",
            g::ADD_CURSOR_ABOVE,
        ),
        (
            "addCursorBelow",
            "Editor_AddCursorBelow",
            g::ADD_CURSOR_BELOW,
        ),
        (
            "addNextOccurrence",
            "Editor_AddNextOccurrence",
            g::ADD_NEXT_OCCURRENCE,
        ),
        ("openAnything", "Workbench_OpenAnything", g::OPEN_ANYTHING),
        (
            "reopenClosedTab",
            "Workbench_ReopenClosedTab",
            g::REOPEN_CLOSED_TAB,
        ),
        ("nextPanel", "Workbench_NextPanel", g::NEXT_PANEL),
        (
            "toggleBookmark",
            "Workbench_ToggleBookmark",
            g::TOGGLE_BOOKMARK,
        ),
        ("searchData", "Workbench_SearchData", g::SEARCH_DATA),
        (
            "switchWorkSession",
            "WorkSession_Switch",
            g::SWITCH_WORK_SESSION,
        ),
        ("lock", "Lock_Now", g::LOCK),
        ("assistant", "Assistant_Title", g::ASSISTANT),
        ("localHistory", "LocalHistory_Title", g::LOCAL_HISTORY),
    ];
    const GO_TO_TAB_IDS: [(&str, &str); 9] = [
        ("goToTab1", "Workbench_GoToTab1"),
        ("goToTab2", "Workbench_GoToTab2"),
        ("goToTab3", "Workbench_GoToTab3"),
        ("goToTab4", "Workbench_GoToTab4"),
        ("goToTab5", "Workbench_GoToTab5"),
        ("goToTab6", "Workbench_GoToTab6"),
        ("goToTab7", "Workbench_GoToTab7"),
        ("goToTab8", "Workbench_GoToTab8"),
        ("goToTab9", "Workbench_GoToTab9"),
    ];
    list.extend(
        GO_TO_TAB_IDS
            .iter()
            .zip(g::GO_TO_TAB)
            .map(|(&(id, label), shortcut)| (id, label, shortcut)),
    );
    list.sort_by_key(|(id, _, _)| *id);
    list
}

/// Ready-made sets of bindings, after the clients users come from.
pub fn presets() -> Vec<(&'static str, BTreeMap<String, String>)> {
    let map = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>()
    };
    vec![
        ("GoGoSql", BTreeMap::new()),
        (
            "F5 to run",
            map(&[
                ("execute", "F5"),
                ("executeSelection", "Ctrl+E"),
                ("explain", "Ctrl+L"),
                ("cancel", "Alt+Break"),
                ("toggleComment", "Ctrl+K"),
                ("newQuery", "Ctrl+N"),
            ]),
        ),
        (
            "Alt+X script",
            map(&[
                ("executeCurrent", "Ctrl+Enter"),
                ("executeScript", "Alt+X"),
                ("explain", "Ctrl+Shift+E"),
                ("format", "Ctrl+Shift+F"),
                ("newQuery", "Ctrl+]"),
                ("openAnything", "Ctrl+Shift+R"),
            ]),
        ),
        (
            "Ctrl+Alt+L format",
            map(&[
                ("executeCurrent", "Ctrl+Enter"),
                ("format", "Ctrl+Alt+L"),
                ("openAnything", "Ctrl+Shift+N"),
                ("explain", "Ctrl+Shift+E"),
            ]),
        ),
    ]
}

/// The installed overrides, keyed by the default shortcut they replace. `None` = unbound.
static OVERRIDES: RwLock<Vec<(KeyboardShortcut, Option<KeyboardShortcut>)>> =
    RwLock::new(Vec::new());

/// Installs the user's bindings.
pub fn install(bindings: &BTreeMap<String, String>) {
    let defaults = bindable();
    let mut out = Vec::new();
    for (id, text) in bindings {
        if let Some((_, _, default)) = defaults.iter().find(|(i, _, _)| i == id) {
            let parsed = if text.trim().is_empty() {
                None
            } else {
                match parse(text) {
                    Some(s) => Some(s),
                    None => continue,
                }
            };
            out.push((*default, parsed));
        }
    }
    *OVERRIDES.write() = out;
}

/// The shortcut in force for a default one.
pub fn effective(default: &KeyboardShortcut) -> KeyboardShortcut {
    match OVERRIDES.read().iter().find(|(d, _)| d == default) {
        // An unbound action gets a shortcut no keyboard sends.
        Some((_, None)) => KeyboardShortcut::new(
            Modifiers::CTRL.plus(Modifiers::ALT).plus(Modifiers::SHIFT),
            Key::F35,
        ),
        Some((_, Some(s))) => *s,
        None => *default,
    }
}

/// Reads `Ctrl+Shift+P` (also `Cmd`, `Option`, `Alt`).
pub fn parse(text: &str) -> Option<KeyboardShortcut> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" | "command" => {
                modifiers = modifiers.plus(Modifiers::COMMAND)
            }
            "shift" => modifiers = modifiers.plus(Modifiers::SHIFT),
            "alt" | "option" => modifiers = modifiers.plus(Modifiers::ALT),
            "" => key = Some(Key::Plus),
            other => {
                key = Key::from_name(part).or(match other {
                    "," => Some(Key::Comma),
                    "/" => Some(Key::Slash),
                    "]" => Some(Key::CloseBracket),
                    "[" => Some(Key::OpenBracket),
                    "break" | "pause" => Some(Key::F24),
                    _ => None,
                });
                key?;
            }
        }
    }
    Some(KeyboardShortcut::new(modifiers, key?))
}

/// The shortcut a key press makes, for the "press the new keys" field.
pub fn from_event(modifiers: Modifiers, key: Key) -> KeyboardShortcut {
    let mut m = Modifiers::NONE;
    if modifiers.command || modifiers.ctrl || modifiers.mac_cmd {
        m = m.plus(Modifiers::COMMAND);
    }
    if modifiers.shift {
        m = m.plus(Modifiers::SHIFT);
    }
    if modifiers.alt {
        m = m.plus(Modifiers::ALT);
    }
    KeyboardShortcut::new(m, key)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shortcuts_parse_back() {
        let s = super::parse("Ctrl+Shift+P").unwrap();
        assert!(s.modifiers.shift && s.modifiers.command);
        assert_eq!(s.logical_key, egui::Key::P);
        assert!(super::parse("Ctrl+Nope").is_none());
    }
}
