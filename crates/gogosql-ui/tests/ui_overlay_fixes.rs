//! Headless UI tests of the overlay dialogs' behaviour: the lock screen checks the PIN off the
//! UI thread and backs off without sleeping, Preferences never reverts settings changed while it
//! is open, the data search says "No matches" only after a search ran, a transfer repeated on a
//! saved connection goes through the shell's connect (and its password prompt), and a password
//! typed for an "Ask every time" connection is never saved with it.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::connection_options::PASSWORD_SOURCE;
use gogosql_abstractions::{ConnectionDescriptor, ExportHistoryEntry, ProviderId};
use gogosql_ui::commands::AppCommand;
use gogosql_ui::i18n::t;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::state::AppState;
use gogosql_ui::workspace::WorkbenchCommand as W;

mod common;

type Make = Box<dyn Fn(&AppState) -> Box<dyn Overlay>>;
type Setup = Box<dyn Fn(&mut AppState)>;

struct Screen {
    app: Option<AppState>,
    overlay: Option<Box<dyn Overlay>>,
    make: Make,
    setup: Setup,
    commands: Vec<AppCommand>,
    dir: tempfile::TempDir,
}

fn harness(setup: Setup, make: Make) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        overlay: None,
        make,
        setup,
        commands: Vec::new(),
        dir: tempfile::tempdir().unwrap(),
    };
    Harness::builder().with_size([900.0, 700.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                (s.setup)(&mut app);
                app
            });
            let overlay = s.overlay.get_or_insert_with(|| (s.make)(app));
            overlay.ui(ui, app);
            s.commands.extend(app.take_commands());
        },
        screen,
    )
}

/// Runs frames until `done` holds, giving background tasks real time to finish.
fn run_until(h: &mut Harness<'static, Screen>, done: impl Fn(&Harness<'static, Screen>) -> bool) {
    for _ in 0..600 {
        h.run_steps(1);
        if done(h) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the condition was never met");
}

#[test]
fn the_lock_screen_checks_the_pin_without_blocking_the_window() {
    let mut h = harness(
        Box::new(|app| {
            app.settings.ext.lock_pin_hash = gogosql_persistence::salted_hash("2468").unwrap();
        }),
        Box::new(|_| Box::new(gogosql_ui::overlays::lock::LockScreen::default())),
    );
    h.run_steps(3);
    h.get_by_label(t("Lock_Pin")).type_text("1111");
    h.run_steps(1);
    h.get_by_label(t("Lock_Unlock")).click();
    // The salted hash is slow on purpose; the frames go on while it runs.
    let started = std::time::Instant::now();
    h.run_steps(2);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "a frame waited for the PIN check"
    );
    run_until(&mut h, |h| {
        h.query_by_label_contains(t("Lock_Wrong")).is_some()
    });
    assert!(
        !h.state()
            .commands
            .iter()
            .any(|c| matches!(c, AppCommand::Workbench(W::Unlocked)))
    );
    // After the back-off the right PIN unlocks.
    std::thread::sleep(std::time::Duration::from_secs_f64(
        gogosql_ui::overlays::lock::LockScreen::back_off(1) + 0.05,
    ));
    h.run_steps(2);
    h.get_by_label(t("Lock_Pin")).type_text("2468");
    h.run_steps(1);
    h.get_by_label(t("Lock_Unlock")).click();
    run_until(&mut h, |h| {
        h.state()
            .commands
            .iter()
            .any(|c| matches!(c, AppCommand::Workbench(W::Unlocked)))
    });
}

#[test]
fn preferences_keep_settings_changed_while_open() {
    let mut h = harness(
        Box::new(|_| {}),
        Box::new(|app| Box::new(gogosql_ui::overlays::preferences::Preferences::new(app))),
    );
    h.run_steps(3);
    // A reconnect answer remembered elsewhere while the dialog is open.
    h.state_mut()
        .app
        .as_mut()
        .unwrap()
        .settings
        .ext
        .reconnect_answer = "all".into();
    h.run_steps(3);
    let s = h.state_mut();
    let (app, overlay) = (s.app.as_mut().unwrap(), s.overlay.as_mut().unwrap());
    assert_eq!(app.settings.ext.reconnect_answer, "all");
    // Cancel puts back only what the dialog changed.
    overlay.cancel(app);
    assert_eq!(app.settings.ext.reconnect_answer, "all");
}

#[test]
fn the_data_search_says_no_matches_only_after_searching() {
    let mut h = harness(
        Box::new(|_| {}),
        Box::new(|_| {
            Box::new(gogosql_ui::overlays::search::SearchOverlay::new(
                None, false,
            ))
        }),
    );
    h.run_steps(3);
    h.get_by_label(t("Search_TextPlaceholder"))
        .type_text("customer");
    h.run_steps(3);
    assert!(h.query_by_label(t("Search_NoResults")).is_none());
}

/// A saved connection that asks for its password every time.
fn asking() -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "warehouse".into(),
        provider_id: ProviderId::new("postgresql"),
        parameters: [
            ("Host".to_string(), "localhost".to_string()),
            ("Password".to_string(), "typed-now".to_string()),
            (PASSWORD_SOURCE.to_string(), "Ask".to_string()),
        ]
        .into_iter()
        .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

#[test]
fn a_typed_password_of_an_ask_connection_is_never_saved() {
    let dir = tempfile::tempdir().unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    let d = asking();
    // Test and Connect use the descriptor as typed: the password is there.
    assert_eq!(d.parameters["Password"], "typed-now");
    stores.connection_saver().save(&d).ok();
    let saved = stores.load_connections().unwrap();
    let saved = saved.iter().find(|s| s.id == d.id).expect("saved");
    assert!(!saved.parameters.contains_key("Password"));
    assert_eq!(saved.parameters[PASSWORD_SOURCE], "Ask");
    let raw = std::fs::read_to_string(dir.path().join("connections.json")).unwrap();
    assert!(!raw.contains("typed-now"));
}

#[test]
fn repeating_a_transfer_opens_its_connection_through_the_shell() {
    let mut h = harness(
        Box::new(|app| {
            let mut d = asking();
            d.parameters.remove("Password");
            std::sync::Arc::make_mut(&mut app.saved_connections).push(d.clone());
            app.stores
                .exports()
                .add(ExportHistoryEntry {
                    connection_id: d.id,
                    connection_name: d.display_name.clone(),
                    destination_path: "/tmp/out.csv".into(),
                    ..Default::default()
                })
                .unwrap();
        }),
        Box::new(|app| {
            Box::new(
                gogosql_ui::overlays::export_wizard::ExportWizard::new(app, None).showing_history(),
            )
        }),
    );
    run_until(&mut h, |h| {
        h.query_all_by_label_contains(t("ExportHistory_Repeat"))
            .next()
            .is_some()
    });
    h.get_by_role_and_label(
        egui::accesskit::Role::Button,
        &format!(
            "{}  {}",
            gogosql_ui::icons::REFRESH,
            t("ExportHistory_Repeat")
        ),
    )
    .click();
    h.run_steps(2);
    // The shell's own connect (quiet, with its password prompt), not a connect of its own.
    assert!(h.state().commands.iter().any(|c| matches!(
        c,
        AppCommand::Workbench(W::Reconnect { connections, remember: None })
            if connections.len() == 1 && connections[0].display_name == "warehouse"
    )));
}

/// A revision that cannot be read never enables Restore or Copy: restoring it would have
/// replaced the editor's text with nothing.
#[test]
fn a_revision_that_cannot_be_read_cannot_be_restored() {
    let mut h = harness(
        Box::new(|app| {
            let file = app.paths.user_data_dir().join("q.sql");
            app.stores.local_history.add(&file, "select 1").unwrap();
            // The revision becomes unreadable: a folder where its file was.
            let revision = app.stores.local_history.revisions(&file).remove(0).file;
            std::fs::remove_file(&revision).unwrap();
            std::fs::create_dir(&revision).unwrap();
        }),
        Box::new(|app| {
            let file = app.paths.user_data_dir().join("q.sql");
            Box::new(gogosql_ui::overlays::local_history::LocalHistory::new(
                app,
                1,
                file,
                "select 2".into(),
            ))
        }),
    );
    // The read fails once the listing has arrived: the dialog settles with both disabled.
    for _ in 0..100 {
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let restore = h.get_by_label(t("LocalHistory_Restore"));
    assert!(restore.accesskit_node().is_disabled());
    let copy_label = format!("{}  {}", gogosql_ui::icons::COPY, t("LocalHistory_Copy"));
    let copy = h.get_by_label(&copy_label);
    assert!(copy.accesskit_node().is_disabled());
}

/// The section entries of Preferences and the connection editor, and the environment segments,
/// carry their names (and roles) for assistive technology.
#[test]
fn dialog_sidebars_and_environment_segments_are_named() {
    use egui::accesskit::Role;
    fn has(h: &Harness<'static, Screen>, label: &str, role: Role) -> bool {
        h.query_all_by_label(label)
            .any(|n| n.accesskit_node().role() == role)
    }
    let mut h = harness(
        Box::new(|_| {}),
        Box::new(|app| Box::new(gogosql_ui::overlays::preferences::Preferences::new(app))),
    );
    h.run_steps(3);
    assert!(has(&h, t("Settings_General"), Role::Tab));
    let mut h = harness(
        Box::new(|_| {}),
        Box::new(|app| {
            Box::new(gogosql_ui::overlays::connection_editor::ConnectionEditor::new_connection(app))
        }),
    );
    h.run_steps(3);
    // The Safety tab holds the environment picker.
    let safety = t(gogosql_ui::workspace::connection_form::Tab::Safety.title_key());
    h.query_all_by_label(safety)
        .find(|n| n.accesskit_node().role() == Role::Tab)
        .expect("the Safety tab is named")
        .click();
    h.run_steps(3);
    for env in gogosql_abstractions::ConnectionEnvironment::ALL {
        assert!(
            has(&h, t(env.key()), Role::RadioButton),
            "{env:?} segment is named"
        );
    }
}

/// Two fields side by side (Host and Port, User name and Password) end inside the card, at the
/// same right edge as the single-field rows above them.
#[test]
fn paired_connection_fields_fit_the_card() {
    let mut h = harness(
        Box::new(|_| {}),
        Box::new(|app| {
            let d = ConnectionDescriptor {
                id: uuid::Uuid::new_v4(),
                display_name: "server".into(),
                provider_id: ProviderId::new("sqlserver"),
                parameters: Default::default(),
                environment: Default::default(),
                is_read_only: false,
            };
            Box::new(
                gogosql_ui::overlays::connection_editor::ConnectionEditor::from_descriptor(
                    app, &d, false,
                ),
            )
        }),
    );
    h.run_steps(4);
    let edge = h
        .query_all_by_label("Connection name")
        .filter(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .map(|n| n.rect().right())
        .next()
        .expect("the name field");
    for label in ["Host", "Port", "User name", "Password"] {
        for n in h
            .query_all_by_label(label)
            .filter(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        {
            let right = n.rect().right();
            assert!(
                right <= edge + 0.5,
                "`{label}` ends at {right}, past the name field's edge at {edge}"
            );
        }
    }
}
