//! Headless UI test of plugins: a real (WAT) plugin installed in a temporary store, run through
//! the shell's plugin runtime. Its declarative dialog is drawn by the host, filled in and
//! answered with simulated input; an export from the Plugins menu shows the format's settings
//! first and streams the output to the (scripted) file.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_plugins::{Entry, PluginStore};
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::plugins::{self, RunContext};

mod common;

const MANIFEST: &str = r#"{"id":"t.ui","name":"UI test","version":"1",
"permissions":["ui","editor.write","commands","export","grid.read"],
"commands":[{"id":"ask","title":"Ask"}],
"exportFormats":[{"id":"f","title":"Lines","extension":"txt",
  "settings":[{"id":"flag","title":"Shout","type":"bool","default":"false"}]}]}"#;

const DIALOG: &str = r#"{"title":"Plugin question","items":[{"type":"label","text":"Who?"},{"type":"text","id":"name","label":"Name","value":"x"},{"type":"checkbox","id":"vip","label":"VIP","value":false},{"type":"choice","id":"tier","label":"Tier","choices":["a","b"],"value":"a"},{"type":"table","columns":["k"],"rows":[["v"]]}],"buttons":[{"id":"go","label":"Go"},{"id":"no","label":"Never mind"}]}"#;

const PANEL_MANIFEST: &str = r#"{"id":"t.panel","name":"Panel test","version":"1",
"permissions":["ui","editor.write","commands"],"commands":[{"id":"open","title":"Open"}]}"#;
const STEP1: &str = r#"{"title":"Plugin panel","placement":"panel","items":[{"type":"label","text":"Step one"}],"buttons":[{"id":"next","label":"Next"}]}"#;
const STEP2: &str = r#"{"title":"Plugin panel","placement":"panel","items":[{"type":"label","text":"Step two"}],"buttons":[{"id":"done","label":"Done"}]}"#;

/// `open` shows STEP1 as a panel, then STEP2 in the same panel, then inserts STEP2's answer.
fn panel_wasm() -> Vec<u8> {
    let wat = format!(
        r#"(module
      (import "gogosql" "ui_show" (func $ui (param i32 i32) (result i64)))
      (import "gogosql" "editor_insert" (func $insert (param i32 i32) (result i32)))
      (@custom "gogosql.manifest" "{manifest}")
      (memory (export "memory") 4)
      (data (i32.const 64) "{one}")
      (data (i32.const 1024) "{two}")
      (global $next (mut i32) (i32.const 65536))
      (func (export "gogosql_alloc") (param $n i32) (result i32)
        (local $p i32)
        (local.set $p (global.get $next))
        (global.set $next (i32.add (global.get $next) (local.get $n)))
        (local.get $p))
      (func (export "gogosql_command") (param i32 i32) (result i32)
        (local $r i64)
        (local.set $r (call $ui (i32.const 64) (i32.const {one_len})))
        (if (i64.lt_s (local.get $r) (i64.const 0)) (then (return (i32.const 0))))
        (local.set $r (call $ui (i32.const 1024) (i32.const {two_len})))
        (if (i64.lt_s (local.get $r) (i64.const 0)) (then (return (i32.const 0))))
        (drop (call $insert (i32.wrap_i64 (i64.shr_u (local.get $r) (i64.const 32)))
                            (i32.wrap_i64 (local.get $r))))
        (i32.const 0)))"#,
        manifest = escape(PANEL_MANIFEST),
        one = escape(STEP1),
        one_len = STEP1.len(),
        two = escape(STEP2),
        two_len = STEP2.len(),
    );
    wat::parse_str(wat).expect("valid WAT")
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', " ")
}

/// `ask` shows the dialog and inserts the answer into the editor; the export echoes the header
/// (with the settings), every batch and "END".
fn plugin_wasm() -> Vec<u8> {
    let wat = format!(
        r#"(module
      (import "gogosql" "ui_show" (func $ui (param i32 i32) (result i64)))
      (import "gogosql" "editor_insert" (func $insert (param i32 i32) (result i32)))
      (import "gogosql" "output_write" (func $out (param i32 i32) (result i32)))
      (@custom "gogosql.manifest" "{manifest}")
      (memory (export "memory") 4)
      (data (i32.const 16) "END")
      (data (i32.const 64) "{dialog}")
      (global $next (mut i32) (i32.const 65536))
      (func (export "gogosql_alloc") (param $n i32) (result i32)
        (local $p i32)
        (local.set $p (global.get $next))
        (global.set $next (i32.add (global.get $next) (local.get $n)))
        (local.get $p))
      (func (export "gogosql_command") (param i32 i32) (result i32)
        (local $r i64)
        (local.set $r (call $ui (i32.const 64) (i32.const {dialog_len})))
        (if (i64.lt_s (local.get $r) (i64.const 0)) (then (return (i32.const 0))))
        (drop (call $insert (i32.wrap_i64 (i64.shr_u (local.get $r) (i64.const 32)))
                            (i32.wrap_i64 (local.get $r))))
        (i32.const 0))
      (func (export "gogosql_export_begin") (param $p i32) (param $n i32) (result i32)
        (drop (call $out (local.get $p) (local.get $n))) (i32.const 0))
      (func (export "gogosql_export_rows") (param $p i32) (param $n i32) (result i32)
        (drop (call $out (local.get $p) (local.get $n))) (i32.const 0))
      (func (export "gogosql_export_end") (result i32)
        (drop (call $out (i32.const 16) (i32.const 3))) (i32.const 0)))"#,
        manifest = escape(MANIFEST),
        dialog = escape(DIALOG),
        dialog_len = DIALOG.len(),
    );
    wat::parse_str(wat).expect("valid WAT")
}

#[derive(Default)]
struct Screen {
    app: Option<AppState>,
    dir: Option<tempfile::TempDir>,
    /// Entries to start on the next frame: plugin, entry, the grid it sees.
    start: Vec<(&'static str, Entry, Option<String>)>,
    /// Plugins with a panel open (what the shell docks as document tabs).
    panels: Vec<String>,
    inserted: Vec<String>,
}

fn harness() -> Harness<'static, Screen> {
    let dir = tempfile::tempdir().unwrap();
    // Install and enable the plugin before the shell opens the store.
    let wasm_path = dir.path().join("t.wasm");
    std::fs::write(&wasm_path, plugin_wasm()).unwrap();
    let mut store = PluginStore::open(dir.path().join("plugins"));
    store.install(&wasm_path).expect("installs");
    store.get_mut("t.ui").unwrap().state.enabled = true;
    let panel_path = dir.path().join("p.wasm");
    std::fs::write(&panel_path, panel_wasm()).unwrap();
    store.install(&panel_path).expect("installs");
    store.get_mut("t.panel").unwrap().state.enabled = true;
    store.save().unwrap();
    let screen = Screen {
        dir: Some(dir),
        ..Default::default()
    };
    Harness::builder()
        .with_size([900.0, 700.0])
        .with_step_dt(0.05)
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                let dir = s.dir.as_ref().unwrap().path().to_path_buf();
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                for (plugin, entry, grid) in std::mem::take(&mut s.start) {
                    let context = RunContext {
                        grid,
                        ..Default::default()
                    };
                    plugins::run(app, plugin, entry, context);
                }
                s.inserted.extend(plugins::frame(app, ui.ctx()));
                s.panels.extend(plugins::take_new_panels());
                // The panels as the dock would show them: one area each.
                s.panels.retain(|p| plugins::panel_ui(ui, p));
            },
            screen,
        )
}

/// Steps until `done` holds (the plugin works on its own thread), at most ~5 s.
fn until(h: &mut Harness<'_, Screen>, mut done: impl FnMut(&Harness<'_, Screen>) -> bool) {
    for _ in 0..100 {
        h.step();
        if done(h) {
            h.run_steps(2);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("timed out");
}

#[test]
fn plugin_dialogs_and_menu_exports_run_through_the_shell() {
    let mut h = harness();
    h.run_steps(2);
    // The plugin folder is opened in the background on first use.
    until(&mut h, |h| {
        plugins::offers(h.state().app.as_ref().unwrap())
            .iter()
            .any(|o| o.title == "Ask")
    });

    // ---- a declarative dialog, answered by the user -------------------------------------
    h.state_mut()
        .start
        .push(("t.ui", Entry::Command("ask".into()), None));
    until(&mut h, |h| h.query_by_label("Go").is_some());
    assert!(h.query_by_label("Who?").is_some());
    let name = h.get_by_role(Role::TextInput);
    name.focus();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text("Ann".into()));
    h.run_steps(2);
    h.get_by_label("VIP").click();
    h.run_steps(2);
    h.get_by_role(Role::ComboBox).click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "b").click();
    h.run_steps(2);
    h.get_by_label("Go").click();
    until(&mut h, |h| !h.state().inserted.is_empty());
    let answer: serde_json::Value = serde_json::from_str(&h.state().inserted[0]).unwrap();
    assert_eq!(
        answer,
        serde_json::json!({"button": "go", "values": {"name": "Ann", "vip": true, "tier": "b"}})
    );
    assert!(h.query_by_label("Go").is_none(), "the dialog closed");

    // ---- an export from the menu: settings first, then the file, streamed ----------------
    let rows: Vec<Vec<String>> = (0..2500).map(|i| vec![i.to_string()]).collect();
    let grid = serde_json::json!({"columns": ["n"], "rows": rows}).to_string();
    let path = h.state().dir.as_ref().unwrap().path().join("out.txt");
    gogosql_ui::file_dialogs::script_answers([Some(path.clone())]);
    h.state_mut()
        .start
        .push(("t.ui", Entry::Export("f".into()), Some(grid)));
    until(&mut h, |h| h.query_by_label("Shout").is_some());
    h.get_by_label("Shout").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "OK").click();
    until(&mut h, |_| {
        std::fs::read_to_string(&path).is_ok_and(|t| t.ends_with("END"))
    });
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(r#""settings":{"flag":true}"#),
        "{}",
        &text[..120]
    );
    assert!(
        text.contains(r#"["998"],["999"]][["1000"],"#),
        "batches of 1000"
    );

    a_panel_dialog_stays_open_and_updates_in_place(&mut h);
    a_run_waiting_on_its_dialog_is_stopped(&mut h);
}

/// Stop, as the Plugins menu's entry for a running plugin does it: the run's dialog closes and
/// the run ends as stopped, not failed.
fn a_run_waiting_on_its_dialog_is_stopped(h: &mut Harness<'_, Screen>) {
    h.state_mut().inserted.clear();
    h.state_mut()
        .start
        .push(("t.ui", Entry::Command("ask".into()), None));
    until(h, |h| h.query_by_label("Go").is_some());
    let running = plugins::running();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].1, "UI test");
    plugins::stop_run(running[0].0);
    until(h, |_| plugins::running().is_empty());
    assert!(h.query_by_label("Go").is_none(), "the dialog closed");
    assert!(h.state().inserted.is_empty(), "nothing was inserted");
}

/// A `"placement": "panel"` dialog stays open and updates in place. Part of the one test: the
/// plugin store and runtime are process-wide, so parallel harnesses would share them.
fn a_panel_dialog_stays_open_and_updates_in_place(h: &mut Harness<'_, Screen>) {
    h.state_mut()
        .start
        .push(("t.panel", Entry::Command("open".into()), None));
    h.state_mut().inserted.clear();
    until(h, |h| h.query_by_label("Step one").is_some());
    assert_eq!(h.state().panels, ["t.panel"], "one panel, opened once");
    assert_eq!(
        plugins::panel_title("t.panel").as_deref(),
        Some("Plugin panel")
    );
    h.get_by_label("Next").click();
    // The plugin's next ui_show redraws the same panel.
    until(h, |h| h.query_by_label("Step two").is_some());
    assert!(h.query_by_label("Step one").is_none());
    assert_eq!(h.state().panels, ["t.panel"], "no second panel");
    h.get_by_label("Done").click();
    until(h, |h| !h.state().inserted.is_empty());
    let answer: serde_json::Value = serde_json::from_str(&h.state().inserted[0]).unwrap();
    assert_eq!(answer["button"], "done");
    // Answered and finished, the panel stays, its buttons disabled until the next ui_show.
    h.run_steps(2);
    assert!(
        h.query_by_label("Step two").is_some(),
        "the panel stays open"
    );
    assert!(h.get_by_label("Done").accesskit_node().is_disabled());
    plugins::close_panel("t.panel");
    h.run_steps(2);
    assert!(h.state().panels.is_empty());
    assert!(plugins::panel_title("t.panel").is_none());
}
