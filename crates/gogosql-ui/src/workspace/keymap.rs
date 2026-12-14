//! Customisable shortcuts. Every bindable action has a stable id and its default from
//! [`crate::gestures`]; the user's bindings (Preferences ▸ Keyboard) are kept in the settings as
//! `id -> "Ctrl+Shift+P"` and installed here, so the key handling and the menus read the same
//! value through [`effective`].

use crate::gestures as g;
use egui::{Key, KeyboardShortcut, Modifiers};
use parking_lot::RwLock;
use std::collections::BTreeMap;

/// `(id, label key, default)` of a bindable action.
pub type Bindable = (&'static str, &'static str, KeyboardShortcut);

/// Every bindable action, sorted by id: built once, read by the key handling and every frame of
/// the Keyboard settings.
pub fn bindable() -> &'static [Bindable] {
    static LIST: std::sync::OnceLock<Vec<Bindable>> = std::sync::OnceLock::new();
    LIST.get_or_init(build_bindable)
}

fn build_bindable() -> Vec<Bindable> {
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
        ("duplicateLine", "Editor_DuplicateLine", g::DUPLICATE_LINE),
        ("pickDatabase", "Editor_PickDatabase", g::PICK_DATABASE),
        ("pickSchema", "Editor_PickSchema", g::PICK_SCHEMA),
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
    list.extend(g::GRID_GESTURES.iter().map(|k| (k.id, k.label, k.default)));
    list.sort_by_key(|(id, _, _)| *id);
    list
}

/// A ready-made set of bindings, named by its localization key.
pub type Preset = (&'static str, BTreeMap<String, String>);

/// Ready-made sets of bindings, each named by its localization key (the first is the app's own
/// set, named after the app). Built once; none binds two actions to one key ([`conflicts`]).
pub fn presets() -> &'static [Preset] {
    static LIST: std::sync::OnceLock<Vec<Preset>> = std::sync::OnceLock::new();
    LIST.get_or_init(build_presets)
}

fn build_presets() -> Vec<Preset> {
    let map = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>()
    };
    vec![
        ("GoGoSql", BTreeMap::new()),
        (
            "Keymap_PresetF5",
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
            "Keymap_PresetAltX",
            map(&[
                ("executeCurrent", "Ctrl+Enter"),
                ("executeScript", "Alt+X"),
                ("explain", "Ctrl+Shift+E"),
                ("format", "Ctrl+Shift+F"),
                ("newQuery", "Ctrl+]"),
                ("openAnything", "Ctrl+Shift+R"),
                // Its default is the key this set gives openAnything.
                ("resetLayout", "Ctrl+Alt+Shift+R"),
            ]),
        ),
        (
            "Keymap_PresetCtrlAltL",
            map(&[
                ("executeCurrent", "Ctrl+Enter"),
                ("format", "Ctrl+Alt+L"),
                ("openAnything", "Ctrl+Shift+N"),
                ("explain", "Ctrl+Shift+E"),
                // Their defaults are the keys this set gives format and openAnything.
                ("lock", "Ctrl+Alt+Shift+L"),
                ("newConnection", "Ctrl+Alt+Shift+N"),
            ]),
        ),
    ]
}

/// A set of overrides built from the user's bindings: the one value [`install`] puts in force,
/// and what a test builds on its own without touching the installed set.
#[derive(Debug, Default)]
pub struct Overrides {
    /// Keyed by the default shortcut they replace. `None` = unbound.
    keys: Vec<(KeyboardShortcut, Option<KeyboardShortcut>)>,
    /// The result grid's, keyed by id: the grid's keys share defaults with the editor's
    /// (Find, Undo…), so a default cannot tell them apart.
    grid: Vec<(&'static str, Option<KeyboardShortcut>)>,
}

impl Overrides {
    /// Reads `id -> "Ctrl+Shift+P"` bindings; unknown ids and unreadable keys are skipped.
    pub fn from_bindings(bindings: &BTreeMap<String, String>) -> Self {
        let defaults = bindable();
        let mut out = Self::default();
        for (id, text) in bindings {
            if let Some((bound_id, _, default)) = defaults.iter().find(|(i, _, _)| i == id) {
                let parsed = if text.trim().is_empty() {
                    None
                } else {
                    match parse(text) {
                        Some(s) => Some(s),
                        None => continue,
                    }
                };
                if is_grid(bound_id) {
                    out.grid.push((*bound_id, parsed));
                } else {
                    out.keys.push((*default, parsed));
                }
            }
        }
        out
    }

    /// The shortcut in force for a key of the result grid.
    pub fn grid(&self, gesture: &g::GridGesture) -> KeyboardShortcut {
        match self.grid.iter().find(|(id, _)| *id == gesture.id) {
            Some((_, None)) => unbound(),
            Some((_, Some(s))) => *s,
            None => gesture.default,
        }
    }

    /// The shortcut in force for a default one.
    pub fn key(&self, default: &KeyboardShortcut) -> KeyboardShortcut {
        match self.keys.iter().find(|(d, _)| d == default) {
            // An unbound action gets a shortcut no keyboard sends.
            Some((_, None)) => unbound(),
            Some((_, Some(s))) => *s,
            None => *default,
        }
    }
}

/// Whether a bindable action is a key of the result grid: the grid's keys are read only while
/// the grid has the focus, so they clash only with each other.
fn is_grid(id: &str) -> bool {
    g::GRID_GESTURES.iter().any(|k| k.id == id)
}

/// The one rule for clashing bindings: the actions of `bindings` (over the defaults) that share
/// their shortcut with another action of the same scope, each with the first action it clashes
/// with. Unbound actions never clash. Used by the Keyboard settings and the presets' test.
pub fn conflicts(bindings: &BTreeMap<String, String>) -> BTreeMap<&'static str, &'static str> {
    let overrides = Overrides::from_bindings(bindings);
    let gone = unbound();
    let keys: Vec<(&'static str, bool, KeyboardShortcut)> = bindable()
        .iter()
        .map(|(id, _, default)| {
            let grid = is_grid(id);
            let key = if grid {
                g::GRID_GESTURES
                    .iter()
                    .find(|k| k.id == *id)
                    .map_or(*default, |k| overrides.grid(k))
            } else {
                overrides.key(default)
            };
            (*id, grid, key)
        })
        .filter(|(_, _, key)| *key != gone)
        .collect();
    let mut out = BTreeMap::new();
    for (i, (id, grid, key)) in keys.iter().enumerate() {
        if let Some((other, _, _)) = keys
            .iter()
            .enumerate()
            .find(|(j, (_, g2, k2))| *j != i && g2 == grid && k2 == key)
            .map(|(_, k)| k)
        {
            out.insert(*id, *other);
        }
    }
    out
}

/// The overrides in force.
static INSTALLED: RwLock<Overrides> = RwLock::new(Overrides {
    keys: Vec::new(),
    grid: Vec::new(),
});

/// Installs the user's bindings.
pub fn install(bindings: &BTreeMap<String, String>) {
    *INSTALLED.write() = Overrides::from_bindings(bindings);
}

/// A shortcut no keyboard sends, for an action the user left unbound.
fn unbound() -> KeyboardShortcut {
    KeyboardShortcut::new(
        Modifiers::CTRL.plus(Modifiers::ALT).plus(Modifiers::SHIFT),
        Key::F35,
    )
}

/// The shortcut in force for a key of the result grid.
pub fn effective_grid(gesture: &g::GridGesture) -> KeyboardShortcut {
    INSTALLED.read().grid(gesture)
}

/// The shortcut in force for a default one.
pub fn effective(default: &KeyboardShortcut) -> KeyboardShortcut {
    INSTALLED.read().key(default)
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
                key = Key::from_name(part)
                    .or_else(|| Key::from_name(&part.to_uppercase()))
                    .or(match other {
                        "," => Some(Key::Comma),
                        "/" => Some(Key::Slash),
                        "]" => Some(Key::CloseBracket),
                        "[" => Some(Key::OpenBracket),
                        "break" | "pause" => Some(Key::Pause),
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
    fn neither_the_defaults_nor_a_preset_bind_two_actions_to_one_key() {
        for (name, map) in super::presets() {
            assert_eq!(super::conflicts(map), Default::default(), "preset {name}");
        }
    }

    #[test]
    fn a_binding_taking_another_actions_key_is_a_conflict() {
        let map = std::collections::BTreeMap::from([("format".to_string(), "Ctrl+N".to_string())]);
        let found = super::conflicts(&map);
        assert_eq!(found.get("format"), Some(&"newQuery"));
        assert_eq!(found.get("newQuery"), Some(&"format"));
    }

    #[test]
    fn shortcuts_parse_back() {
        let s = super::parse("Ctrl+Shift+P").unwrap();
        assert!(s.modifiers.shift && s.modifiers.command);
        assert_eq!(s.logical_key, egui::Key::P);
        assert!(super::parse("Ctrl+Nope").is_none());
    }

    /// The Pause/Break key is the key egui-winit sends for it, not an unreachable F24.
    #[test]
    fn break_is_the_pause_key() {
        let s = super::parse("Alt+Break").unwrap();
        assert!(s.modifiers.alt);
        assert_eq!(s.logical_key, egui::Key::Pause);
        assert_eq!(super::parse("Pause").unwrap().logical_key, egui::Key::Pause);
    }

    /// A grid key rebinding is honoured by the grid alone: the editor's Find keeps its key.
    /// Built as a local set: the installed one, which other tests read, is never touched.
    #[test]
    fn grid_rebinding_is_honoured_and_separate() {
        use crate::gestures as g;
        assert!(super::bindable().iter().any(|(id, _, _)| *id == "gridFind"));
        let mut b = std::collections::BTreeMap::new();
        b.insert("gridFind".to_string(), "Ctrl+Shift+G".to_string());
        b.insert("gridDeleteRows".to_string(), String::new());
        let o = super::Overrides::from_bindings(&b);
        let find = o.grid(&g::GRID_FIND);
        assert_eq!(find.logical_key, egui::Key::G);
        assert!(find.modifiers.shift);
        assert_eq!(o.key(&g::FIND), g::FIND);
        assert_eq!(o.grid(&g::GRID_DELETE_ROWS).logical_key, egui::Key::F35);
        assert_eq!(o.grid(&g::GRID_UNDO), g::UNDO);
        let none = super::Overrides::from_bindings(&std::collections::BTreeMap::new());
        assert_eq!(none.grid(&g::GRID_FIND), g::FIND);
    }
}
