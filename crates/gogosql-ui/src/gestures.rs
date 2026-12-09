//! The single definition of every keyboard shortcut the shell offers. Menus
//! show these and the key handling reads the very same values, so a menu can never advertise a
//! shortcut that does nothing.

use egui::{Key, KeyboardShortcut, Modifiers};

/// The modifier carrying commands on this platform: Command on macOS, Control elsewhere.
pub const COMMAND: Modifiers = Modifiers::COMMAND;

/// Undo and Redo belong to the focused text box (egui's, or the SQL editor's own history); listed
/// here so the Edit menu shows the keys that really work.
pub const UNDO: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::Z);
pub const REDO: KeyboardShortcut = KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::Z);

pub const NEW_QUERY: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::N);
pub const NEW_CONNECTION: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::N);
pub const OPEN_FILE: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::O);
pub const SAVE_FILE: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::S);
/// In the ER diagram, Save applies the pending changes of edit mode (the "Apply pending"
/// button): the same keys as saving a file, routed to the diagram as its save action.
pub const ER_APPLY_PENDING: KeyboardShortcut = SAVE_FILE;
pub const SAVE_FILE_AS: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::S);
/// Hides the minimized tool panel sliding over the workspace.
pub const HIDE_MINIMIZED_PANEL: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::NONE, Key::Escape);
pub const RESET_LAYOUT: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::R);
/// F5 executes on every platform (the whole script, or the selection when there is one).
pub const EXECUTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
/// Executes only the selected text (Ctrl+F5).
pub const EXECUTE_SELECTION: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::F5);
/// The statement under the caret.
pub const EXECUTE_CURRENT: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::Enter);
/// The whole script whatever is selected.
pub const EXECUTE_SCRIPT: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::Enter);
pub const EXPLAIN: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::L);
pub const FORMAT: KeyboardShortcut = KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::F);
pub const FIND: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::F);
pub const REPLACE: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::H);
pub const GO_TO_LINE: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::G);
pub const TOGGLE_COMMENT: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::Slash);
pub const UPPER_CASE: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::U);
pub const LOWER_CASE: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::L);
pub const COMPLETE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::CTRL, Key::Space);
pub const PREFERENCES: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::Comma);
pub const CANCEL_EXECUTION: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F5);
/// The routine debugger, routed to the debugger document in front only. Step Into and Step Over
/// have keys of their own; Continue and Stop share Execute's and Cancel's (F5, Shift+F5), so
/// rebinding those moves them too: in a debugger the keys mean what running means there.
pub const DEBUG_STEP_INTO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F11);
pub const DEBUG_STEP_OVER: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F10);
pub const DEBUG_CONTINUE: KeyboardShortcut = EXECUTE;
pub const DEBUG_STOP: KeyboardShortcut = CANCEL_EXECUTION;
/// Open anything: objects, commands, bookmarks, recent files.
pub const OPEN_ANYTHING: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::P);
pub const REOPEN_CLOSED_TAB: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::T);
/// Moves the keyboard focus to the next panel of the dock.
pub const NEXT_PANEL: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::F7);
pub const TOGGLE_BOOKMARK: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::F2);
pub const SEARCH_DATA: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::F);
pub const SWITCH_WORK_SESSION: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::S);
pub const LOCK: KeyboardShortcut = KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::L);
pub const ASSISTANT: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::I);
pub const LOCAL_HISTORY: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::H);

/// Code folding in the SQL editor: the region at the caret, or every region. Shift and the
/// plain Ctrl+letter keys are avoided: Shift turns `[` into `{` on many layouts, and Ctrl+Alt+X
/// would also fire a global Ctrl+X (shortcuts match ignoring extra Alt).
pub const FOLD: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::OpenBracket);
pub const UNFOLD: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::CloseBracket);
pub const FOLD_ALL: KeyboardShortcut = KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::M);
pub const UNFOLD_ALL: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::J);
/// Multiple carets in the SQL editor: one more caret above or below, or on the next occurrence
/// of the selection.
pub const ADD_CURSOR_ABOVE: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::ArrowUp);
pub const ADD_CURSOR_BELOW: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::ALT), Key::ArrowDown);
pub const ADD_NEXT_OCCURRENCE: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::D);
/// Duplicates the caret's line in the SQL editor.
pub const DUPLICATE_LINE: KeyboardShortcut =
    KeyboardShortcut::new(COMMAND.plus(Modifiers::SHIFT), Key::D);
/// The workbench's database and schema pickers of the SQL editor.
pub const PICK_DATABASE: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::Num9);
pub const PICK_SCHEMA: KeyboardShortcut = KeyboardShortcut::new(COMMAND, Key::Num0);

/// A key of the result grid. It has its own bindable id, so rebinding the grid's Find never
/// moves the SQL editor's Find that shares its default (and the other way round). Read it
/// through [`effective_grid`].
#[derive(Clone, Copy, Debug)]
pub struct GridGesture {
    /// Stable id of the binding in the settings.
    pub id: &'static str,
    /// Localization key of its label in Preferences ▸ Keyboard.
    pub label: &'static str,
    pub default: KeyboardShortcut,
}

const fn grid(id: &'static str, label: &'static str, default: KeyboardShortcut) -> GridGesture {
    GridGesture { id, label, default }
}

/// The result grid's keys, read by the grid under the pointer while no text field has the
/// keyboard.
pub const GRID_UNDO: GridGesture = grid("gridUndo", "Grid_Key_Undo", UNDO);
pub const GRID_REDO: GridGesture = grid("gridRedo", "Grid_Key_Redo", REDO);
/// The second Redo key spreadsheets accept.
pub const GRID_REDO_ALT: GridGesture = grid(
    "gridRedoAlt",
    "Grid_Key_RedoAlt",
    KeyboardShortcut::new(COMMAND, Key::Y),
);
pub const GRID_FIND: GridGesture = grid("gridFind", "Grid_Key_Find", FIND);
pub const GRID_REPLACE: GridGesture = grid("gridReplace", "Grid_Key_Replace", REPLACE);
/// Switches between the grid and the record view.
pub const GRID_TOGGLE_RECORD: GridGesture = grid(
    "gridToggleRecord",
    "Grid_Key_ToggleRecord",
    KeyboardShortcut::new(Modifiers::NONE, Key::Tab),
);
/// Opens the editor on the cell holding the cursor.
pub const GRID_EDIT_CELL: GridGesture = grid(
    "gridEditCell",
    "Grid_Key_EditCell",
    KeyboardShortcut::new(Modifiers::NONE, Key::F2),
);
pub const GRID_EDIT_CELL_ALT: GridGesture = grid(
    "gridEditCellAlt",
    "Grid_Key_EditCellAlt",
    KeyboardShortcut::new(Modifiers::NONE, Key::Enter),
);
/// Marks the selected rows deleted (or brings them back).
pub const GRID_DELETE_ROWS: GridGesture = grid(
    "gridDeleteRows",
    "Grid_Key_DeleteRows",
    KeyboardShortcut::new(Modifiers::NONE, Key::Delete),
);
/// Every grid key, for the keyboard preferences.
pub const GRID_GESTURES: [GridGesture; 9] = [
    GRID_UNDO,
    GRID_REDO,
    GRID_REDO_ALT,
    GRID_FIND,
    GRID_REPLACE,
    GRID_TOGGLE_RECORD,
    GRID_EDIT_CELL,
    GRID_EDIT_CELL_ALT,
    GRID_DELETE_ROWS,
];

/// Alt+1 … Alt+9 bring the Nth document tab to the front.
pub const GO_TO_TAB: [KeyboardShortcut; 9] = [
    KeyboardShortcut::new(Modifiers::ALT, Key::Num1),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num2),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num3),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num4),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num5),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num6),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num7),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num8),
    KeyboardShortcut::new(Modifiers::ALT, Key::Num9),
];

/// The shortcut in force for `default`: the user's own binding from the keyboard preferences
/// when there is one (see [`crate::workspace::keymap`]).
pub fn effective(default: &KeyboardShortcut) -> KeyboardShortcut {
    crate::workspace::keymap::effective(default)
}

/// The shortcut in force for a key of the result grid.
pub fn effective_grid(gesture: &GridGesture) -> KeyboardShortcut {
    crate::workspace::keymap::effective_grid(gesture)
}

/// A shortcut written the way the platform writes it (`Ctrl+Shift+N`).
pub fn text(shortcut: &KeyboardShortcut) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let m = shortcut.modifiers;
    let mac = cfg!(target_os = "macos");
    if m.command || m.ctrl || m.mac_cmd {
        parts.push(if mac { "Cmd" } else { "Ctrl" });
    }
    if m.alt {
        parts.push(if mac { "Option" } else { "Alt" });
    }
    if m.shift {
        parts.push("Shift");
    }
    let key = match shortcut.logical_key {
        Key::Enter => "Enter",
        Key::Comma => ",",
        Key::Slash => "/",
        Key::Space => "Space",
        Key::Plus => "+",
        Key::Minus => "-",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        other => other.name(),
    };
    parts.push(key);
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_read_like_the_platform_writes_them() {
        assert_eq!(text(&EXECUTE), "F5");
        if !cfg!(target_os = "macos") {
            assert_eq!(text(&NEW_CONNECTION), "Ctrl+Shift+N");
            assert_eq!(text(&EXECUTE_CURRENT), "Ctrl+Enter");
        }
    }
}
