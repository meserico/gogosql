//! Headless UI tests of the preferences work that waits on something: the held external tools of
//! a pack or settings import (shown, then applied only on "Apply them too"), the assistant's key
//! read from the keychain (spinner, coded error with Retry), the plugin store opening, and the
//! PIN hash computed in the background.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::{ExternalTool, GgsError, GgsResult, UserSettings};
use gogosql_ui::overlays::panes::Filter;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::pref_sections::{PrefView, Section, export_import, section_ui};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

mod common;

struct Screen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    section: Section,
    edited: UserSettings,
    view: PrefView,
    /// Draws the footer (settings export and import) instead of a section.
    footer: bool,
}

fn harness(section: Section, edited: UserSettings, view: PrefView) -> Harness<'static, Screen> {
    harness_in(tempfile::tempdir().unwrap(), section, edited, view)
}

fn harness_in(
    dir: tempfile::TempDir,
    section: Section,
    edited: UserSettings,
    view: PrefView,
) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        dir,
        section,
        edited,
        view,
        footer: false,
    };
    Harness::builder()
        .with_size([1000.0, 900.0])
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if s.footer {
                        export_import(ui, &mut s.edited, &mut s.view);
                    } else {
                        let mut filter = Filter {
                            query: String::new(),
                            jump: false,
                        };
                        section_ui(ui, s.section, app, &mut s.edited, &mut s.view, &mut filter);
                    }
                });
                let _ = app.take_commands();
            },
            screen,
        )
}

/// Steps until `done` holds (background threads answer on their own), at most ~60 s: the PIN
/// derivation is slow in a debug build.
fn until(h: &mut Harness<'_, Screen>, mut done: impl FnMut(&Harness<'_, Screen>) -> bool) {
    for _ in 0..1200 {
        h.step();
        if done(h) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("timed out");
}

/// Whether any widget shows `text` (a label's text is its value in the accessibility tree).
fn shows(h: &Harness<'_, Screen>, text: &str) -> bool {
    format!("{:?}", h.root()).contains(text)
}

/// The text box named `label`, plain or password.
fn field<'a>(h: &'a Harness<'_, Screen>, label: &'a str) -> Option<egui_kittest::Node<'a>> {
    h.query_by_role_and_label(Role::PasswordInput, label)
        .or_else(|| h.query_by_role_and_label(Role::TextInput, label))
}

fn spinning(h: &Harness<'_, Screen>) -> bool {
    h.query_by_role(Role::ProgressIndicator).is_some()
}

fn tool(program: &str) -> ExternalTool {
    ExternalTool {
        name: "psql".into(),
        program: program.into(),
        ..Default::default()
    }
}

fn with_my_tool() -> UserSettings {
    let mut s = UserSettings::default();
    s.ext.external_tools.push(tool("psql"));
    s
}

#[test]
fn a_pack_lists_the_changed_tool_and_applies_it_only_when_confirmed() {
    // The card's lines are formatted when the import arrives, before the first frame.
    gogosql_localization::set_culture("en");
    let mut view = PrefView::default();
    let pack = gogosql_ui::workspace::extensions::Pack {
        format: "gogosql-pack".into(),
        version: 1,
        tools: vec![tool("powershell")],
        ..Default::default()
    };
    let edited = with_my_tool();
    view.receive_pack(pack, &edited.ext.external_tools);
    let mut h = harness(Section::Extensions, edited, view);
    h.run_steps(4);
    assert!(shows(&h, "psql starts powershell"));
    assert_eq!(h.state().edited.ext.external_tools[0].program, "psql");
    h.get_by_label("Apply them too").click();
    h.run_steps(3);
    assert_eq!(h.state().edited.ext.external_tools[0].program, "powershell");
    assert!(h.query_by_label("Apply them too").is_none());
}

#[test]
fn a_settings_import_lists_the_changed_tool_and_applies_it_only_when_confirmed() {
    gogosql_localization::set_culture("en");
    let mut view = PrefView::default();
    let mut edited = with_my_tool();
    let mut file = edited.clone();
    file.ext.external_tools[0].program = "powershell".into();
    view.receive_settings(file, &mut edited);
    assert_eq!(edited.ext.external_tools[0].program, "psql", "held back");
    let mut h = harness(Section::General, edited, view);
    h.state_mut().footer = true;
    h.run_steps(4);
    assert!(shows(&h, "psql starts powershell"));
    h.get_by_label("Apply them too").click();
    h.run_steps(3);
    assert_eq!(h.state().edited.ext.external_tools[0].program, "powershell");
}

/// A keychain whose first read waits for the test, then fails; later reads answer a key.
struct Keychain {
    release: AtomicBool,
    reads: AtomicUsize,
}

impl gogosql_persistence::SecretStore for Keychain {
    fn is_available(&self) -> bool {
        true
    }
    fn location_key(&self) -> &str {
        "test"
    }
    fn get(&self, _key: &str) -> GgsResult<Option<String>> {
        if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
            while !self.release.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            return Err(GgsError::other("the keychain is locked"));
        }
        Ok(Some("sk-test".into()))
    }
    fn set(&self, _: &str, _: &str) -> GgsResult<()> {
        Ok(())
    }
    fn delete(&self, _: &str) -> GgsResult<()> {
        Ok(())
    }
}

#[test]
fn the_api_key_loads_in_the_background_and_a_failed_read_offers_retry() {
    let keychain = Arc::new(Keychain {
        release: AtomicBool::new(false),
        reads: AtomicUsize::new(0),
    });
    let view = PrefView::with_secrets(gogosql_ui::stores::AppSecrets::new(keychain.clone()));
    let mut h = harness(Section::Assistant, UserSettings::default(), view);
    h.run_steps(3);
    assert!(spinning(&h), "a spinner while the keychain answers");
    assert!(field(&h, "API key").is_none());
    keychain.release.store(true, Ordering::SeqCst);
    until(&mut h, |h| h.query_by_label("Retry").is_some());
    assert!(shows(&h, "GGS-AI-0006"));
    assert!(!spinning(&h));
    h.get_by_label("Retry").click();
    until(&mut h, |h| field(h, "API key").is_some());
    assert_eq!(keychain.reads.load(Ordering::SeqCst), 2);
}

/// The plugin folder holds a FIFO named like a module: opening the store blocks on it until the
/// test writes, so the spinner is seen for certain.
#[cfg(unix)]
#[test]
fn the_plugin_manager_shows_a_spinner_until_the_store_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let gate = plugins.join("gate.wasm");
    let made = std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .expect("mkfifo runs");
    assert!(made.success());
    let mut h = harness_in(
        dir,
        Section::Plugins,
        UserSettings::default(),
        PrefView::default(),
    );
    h.run_steps(4);
    assert!(spinning(&h), "the store opens in the background");
    std::fs::write(&gate, b"not a module").unwrap();
    until(&mut h, |h| !spinning(h));
    assert!(shows(&h, "gate.wasm"), "the broken module is listed");
}

#[test]
fn set_pin_hashes_in_the_background() {
    let mut h = harness(
        Section::Privacy,
        UserSettings::default(),
        PrefView::default(),
    );
    h.run_steps(3);
    field(&h, "Lock with PIN").expect("the PIN box").click();
    h.run_steps(1);
    h.event(egui::Event::Text("4821".into()));
    h.run_steps(2);
    h.get_by_label("Set PIN").click();
    h.step();
    h.step();
    assert!(spinning(&h) || !h.state().edited.ext.lock_pin_hash.is_empty());
    until(&mut h, |h| !h.state().edited.ext.lock_pin_hash.is_empty());
    // "PIN set" goes to the dialog's footer message, drawn by the dialog itself.
    until(&mut h, |h| !spinning(h));
}
