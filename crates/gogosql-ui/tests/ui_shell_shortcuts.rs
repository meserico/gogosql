//! The shell's shortcuts reach the command they advertise: the `Ctrl+Alt` ones are not taken by
//! the plain `Ctrl` shortcut on the same letter (egui matches ignoring extra Alt and Shift).

use egui::{Key, Modifiers};
use egui_kittest::Harness;
use std::cell::RefCell;
use std::rc::Rc;

fn command_for(modifiers: Modifiers, key: Key) -> Vec<&'static str> {
    command_in(false, modifiers, key)
}

fn command_in(debugger_focused: bool, modifiers: Modifiers, key: Key) -> Vec<&'static str> {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = sent.clone();
    let mut h = Harness::new_ui(move |ui| {
        gogosql_ui::app::consume_shell_shortcuts(ui.ctx(), debugger_focused, |c| {
            log.borrow_mut().push(c.name())
        });
    });
    h.run();
    h.key_press_modifiers(modifiers, key);
    h.run();
    sent.borrow().clone()
}

#[test]
fn ctrl_alt_shortcuts_run_their_own_command() {
    let ctrl_alt = Modifiers::COMMAND.plus(Modifiers::ALT);
    assert_eq!(command_for(ctrl_alt, Key::F), ["SearchData"]);
    assert_eq!(command_for(ctrl_alt, Key::S), ["ShowWorkSessions"]);
    assert_eq!(command_for(ctrl_alt, Key::L), ["Lock"]);
    assert_eq!(command_for(ctrl_alt, Key::H), ["LocalHistory"]);
}

#[test]
fn plain_and_shifted_shortcuts_still_work() {
    assert_eq!(command_for(Modifiers::COMMAND, Key::L), ["Explain"]);
    assert_eq!(command_for(Modifiers::COMMAND, Key::S), ["SaveActive"]);
    assert_eq!(
        command_for(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S),
        ["SaveActiveAs"]
    );
    assert_eq!(command_for(Modifiers::ALT, Key::Num3), ["GoToTab"]);
    assert_eq!(command_for(Modifiers::NONE, Key::F5), ["Execute"]);
}

#[test]
fn a_debugger_in_front_takes_its_own_keys() {
    assert_eq!(
        command_in(true, Modifiers::NONE, Key::F5),
        ["DebuggerContinue"]
    );
    assert_eq!(
        command_in(true, Modifiers::SHIFT, Key::F5),
        ["DebuggerStop"]
    );
    assert_eq!(
        command_in(true, Modifiers::NONE, Key::F10),
        ["DebuggerStepOver"]
    );
    assert_eq!(
        command_in(true, Modifiers::NONE, Key::F11),
        ["DebuggerStepInto"]
    );
    // Elsewhere F5 runs and the step keys do nothing.
    assert_eq!(
        command_in(false, Modifiers::SHIFT, Key::F5),
        ["CancelExecution"]
    );
    assert!(command_in(false, Modifiers::NONE, Key::F11).is_empty());
}
