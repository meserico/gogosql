//! Headless UI tests of nested connection folders in the explorer's unified layout: a subfolder is
//! created from a folder's menu, a connection moves into a nested folder from its menu (whose
//! "Move to folder" shows the hierarchy), renaming a parent carries what is inside, a drag puts
//! a connection in a folder and a folder never goes into one below it, and deleting a folder
//! that holds connections asks what to do with them (forget, move to the top level, Cancel).

use egui::accesskit::Role;
use egui::{Event, PointerButton, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::connection_options as opts;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::workspace::WorkbenchCommand as W;
use std::time::{Duration, Instant};

mod common;

fn path(text: &str) -> Vec<String> {
    opts::split_folder(text)
}

fn sqlite(name: &str, folder: &str) -> ConnectionDescriptor {
    let mut d = ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), ":memory:".to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    };
    opts::set_connection_folder(&mut d, &path(folder));
    d
}

/// Steps the app until `done` holds (saves land between steps).
fn until(h: &mut Harness<'static, GoGoSqlApp>, mut done: impl FnMut(&mut GoGoSqlApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(h.state_mut()) {
        assert!(Instant::now() < deadline, "timed out");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The app with `connections` saved, the explorer in its unified layout.
fn app(
    dir: &std::path::Path,
    connections: &[ConnectionDescriptor],
) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let data = dir.to_path_buf();
    let mut h = Harness::builder()
        .with_size([1280.0, 860.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    for d in connections {
        h.state_mut()
            .test_dispatch(AppCommand::SaveConnection(Box::new(d.clone())));
    }
    let ids: Vec<uuid::Uuid> = connections.iter().map(|d| d.id).collect();
    until(&mut h, |app| {
        let saved = &app.test_state().saved_connections;
        ids.iter().all(|id| saved.iter().any(|d| d.id == *id))
    });
    // The unified layout lists the folders and connections in the explorer.
    h.state_mut().test_state().settings.ext.explorer_layout =
        gogosql_abstractions::ExplorerLayout::Unified;
    h.run_steps(6);
    assert!(
        folder_item(&h, "Clients").is_some(),
        "the folder tree shows"
    );
    h
}

/// The explorer's tree item of a folder or connection row: the last one of that name, since the
/// Sessions panel above the explorer lists the session's saved connections too.
fn folder_item<'a>(
    h: &'a Harness<'_, GoGoSqlApp>,
    name: &'a str,
) -> Option<egui_kittest::Node<'a>> {
    h.query_all_by_role_and_label(Role::TreeItem, name).last()
}

fn folder_of(h: &mut Harness<'static, GoGoSqlApp>, id: uuid::Uuid) -> Vec<String> {
    h.state_mut()
        .test_state()
        .saved_connections
        .iter()
        .find(|d| d.id == id)
        .map(opts::connection_folder)
        .unwrap_or_default()
}

fn open_folder_menu(h: &mut Harness<'static, GoGoSqlApp>, name: &str) {
    folder_item(h, name)
        .unwrap_or_else(|| panic!("no folder {name}"))
        .click_secondary();
    h.run_steps(3);
}

fn click_text(h: &mut Harness<'static, GoGoSqlApp>, text: &str) {
    h.get_all_by_label_contains(text)
        .find(|n| n.accesskit_node().role() == Role::Button)
        .unwrap_or_else(|| panic!("no `{text}` button"))
        .click();
    h.run_steps(3);
}

fn type_name(h: &mut Harness<'static, GoGoSqlApp>, name: &str) {
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.key_press(egui::Key::Backspace);
    prompt_field(h).type_text(name);
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
}

/// Opens a connection row's actions menu and its "Move to folder" submenu.
fn open_move_menu(h: &mut Harness<'static, GoGoSqlApp>, connection: &str) {
    folder_item(h, connection)
        .unwrap_or_else(|| panic!("no {connection}"))
        .click_secondary();
    h.run_steps(3);
    h.get_by_label_contains("Move to folder").hover();
    h.run_steps(4);
}

fn nested() -> Vec<ConnectionDescriptor> {
    vec![
        sqlite("loose", ""),
        sqlite("acme_db", "Clients/ACME"),
        sqlite("other_db", "Clients"),
    ]
}

#[test]
fn a_subfolder_is_created_from_the_folder_menu() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path(), &nested());
    open_folder_menu(&mut h, "Clients");
    click_text(&mut h, "New subfolder…");
    // A sibling's name, case folded, is refused.
    prompt_field(&h).type_text("acme");
    h.run_steps(2);
    assert!(
        h.query_by_label("A folder with this name is already here.")
            .is_some()
    );
    type_name(&mut h, "Globex");
    let folders = &h.state_mut().test_state().connection_folders;
    assert!(
        folders.user.contains(&path("Clients/Globex")),
        "{folders:?}"
    );
    h.run_steps(3);
    assert!(folder_item(&h, "Globex").is_some(), "the subfolder shows");
    // Kept with the work session, as its names.
    let file = dir.path().join("work-sessions.json");
    until(&mut h, |_| {
        std::fs::read_to_string(&file).is_ok_and(|raw| raw.contains("\"Globex\""))
    });
}

#[test]
fn move_to_folder_shows_the_hierarchy_and_moves_into_a_nested_folder() {
    let dir = tempfile::tempdir().unwrap();
    let connections = nested();
    let loose = connections[0].id;
    let mut h = app(dir.path(), &connections);
    open_move_menu(&mut h, "loose");
    // The hierarchy: ACME indented below Clients.
    let x = |h: &Harness<'_, GoGoSqlApp>, name: &str| {
        h.get_all_by_label_contains(name)
            .filter(|n| n.accesskit_node().role() == Role::Button)
            .map(|n| n.accesskit_node().label().unwrap_or_default())
            .next()
            .unwrap_or_else(|| panic!("no {name} item"))
    };
    let clients = x(&h, "Clients");
    let acme = x(&h, "ACME");
    assert!(
        acme.starts_with("    ") && !clients.starts_with(' '),
        "{clients:?} / {acme:?}"
    );
    assert!(
        h.query_by_label("(no folder)").is_none(),
        "already at the top"
    );
    click_text(&mut h, "ACME");
    until(&mut h, |app| {
        app.test_state()
            .saved_connections
            .iter()
            .any(|d| d.id == loose && opts::connection_folder(d) == path("Clients/ACME"))
    });
}

#[test]
fn renaming_a_parent_carries_its_contents() {
    let dir = tempfile::tempdir().unwrap();
    let connections = nested();
    let (acme, other) = (connections[1].id, connections[2].id);
    let mut h = app(dir.path(), &connections);
    h.state_mut()
        .test_dispatch(AppCommand::Workbench(W::CreateFolder(path(
            "Clients/Empty",
        ))));
    h.run_steps(2);
    open_folder_menu(&mut h, "Clients");
    click_text(&mut h, "Rename…");
    type_name(&mut h, "Customers");
    until(&mut h, |app| {
        app.test_state()
            .saved_connections
            .iter()
            .any(|d| d.id == acme && opts::connection_folder(d) == path("Customers/ACME"))
    });
    assert_eq!(folder_of(&mut h, other), path("Customers"));
    let folders = &h.state_mut().test_state().connection_folders;
    assert_eq!(folders.user, [path("Customers/Empty")]);
}

/// Presses on `from`, moves in steps to `to` and releases there.
fn drag(h: &mut Harness<'static, GoGoSqlApp>, from: Pos2, to: Pos2) {
    h.event(Event::PointerMoved(from));
    h.step();
    h.event(Event::PointerButton {
        pos: from,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    h.step();
    for i in 1..=10 {
        h.event(Event::PointerMoved(from.lerp(to, i as f32 / 10.0)));
        h.step();
    }
    h.event(Event::PointerButton {
        pos: to,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    h.run_steps(4);
}

#[test]
fn drags_move_connections_and_folders_but_never_into_their_own_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let connections = nested();
    let loose = connections[0].id;
    let mut h = app(dir.path(), &connections);
    let center = |h: &Harness<'_, GoGoSqlApp>, name: &str| {
        folder_item(h, name)
            .or_else(|| h.query_all_by_label_contains(name).next())
            .map(|n| n.rect().center())
            .unwrap_or_else(|| panic!("no {name}"))
    };
    // A connection onto a nested folder.
    let (from, to) = (center(&h, "loose"), center(&h, "ACME"));
    drag(&mut h, from, to);
    until(&mut h, |app| {
        app.test_state()
            .saved_connections
            .iter()
            .any(|d| d.id == loose && opts::connection_folder(d) == path("Clients/ACME"))
    });
    // A folder onto its own subfolder: refused, nothing moves.
    h.run_steps(3);
    let (from, to) = (center(&h, "Clients"), center(&h, "ACME"));
    drag(&mut h, from, to);
    assert_eq!(folder_of(&mut h, loose), path("Clients/ACME"));
    let state = h.state_mut().test_state();
    assert!(!gogosql_ui::tools::folders::can_move_folder(
        state,
        &path("Clients"),
        &path("Clients/ACME")
    ));
    assert!(!gogosql_ui::tools::folders::can_move_folder(
        state,
        &path("Clients"),
        &path("Clients")
    ));
    assert!(gogosql_ui::tools::folders::can_move_folder(
        state,
        &path("Clients/ACME"),
        &[]
    ));
}

fn delete_dialog(h: &mut Harness<'static, GoGoSqlApp>) {
    open_folder_menu(h, "Clients");
    click_text(h, "Delete folder");
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("holds 2 connections and 1 subfolders")
            .is_some(),
        "the dialog states what the folder holds"
    );
}

#[test]
fn deleting_a_folder_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let connections = nested();
    let mut h = app(dir.path(), &connections);
    delete_dialog(&mut h);
    click_text(&mut h, "Cancel");
    h.run_steps(4);
    assert_eq!(folder_of(&mut h, connections[1].id), path("Clients/ACME"));
    assert_eq!(h.state_mut().test_state().saved_connections.len(), 3);
}

#[test]
fn deleting_a_folder_can_move_its_contents_to_the_top_level() {
    let dir = tempfile::tempdir().unwrap();
    let connections = nested();
    let (acme, other) = (connections[1].id, connections[2].id);
    let mut h = app(dir.path(), &connections);
    delete_dialog(&mut h);
    click_text(&mut h, "Move the contents to the top level");
    until(&mut h, |app| {
        app.test_state()
            .saved_connections
            .iter()
            .any(|d| d.id == acme && opts::connection_folder(d) == path("ACME"))
    });
    assert!(folder_of(&mut h, other).is_empty());
    assert_eq!(h.state_mut().test_state().saved_connections.len(), 3);
}

#[test]
fn deleting_a_folder_can_forget_its_contents_once_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let connections = nested();
    let loose = connections[0].id;
    let mut h = app(dir.path(), &connections);
    delete_dialog(&mut h);
    // Going ahead waits for the box stating how many connections are forgotten.
    h.get_by_label_contains("Forget the 2 connections inside")
        .click();
    h.run_steps(2);
    click_text(&mut h, "Delete the contents too");
    until(&mut h, |app| app.test_state().saved_connections.len() == 1);
    assert_eq!(h.state_mut().test_state().saved_connections[0].id, loose);
}

#[test]
fn an_empty_folder_is_deleted_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path(), &nested());
    h.state_mut()
        .test_dispatch(AppCommand::Workbench(W::CreateFolder(path("Spare"))));
    h.run_steps(3);
    open_folder_menu(&mut h, "Spare");
    click_text(&mut h, "Delete folder");
    h.run_steps(3);
    assert!(h.query_by_label_contains("What should happen").is_none());
    assert!(
        h.state_mut()
            .test_state()
            .connection_folders
            .user
            .is_empty()
    );
}

/// The field of the name prompt (the explorer's filter is a text field too).
fn prompt_field<'a>(h: &'a Harness<'_, GoGoSqlApp>) -> egui_kittest::Node<'a> {
    h.query_all_by_role(Role::TextInput)
        .find(|n| {
            let label = n.accesskit_node().label().unwrap_or_default();
            label == "New subfolder" || label == "Rename folder"
        })
        .expect("the name prompt")
}

#[test]
fn renaming_an_open_connection_renames_it_in_its_editor() {
    let dir = tempfile::tempdir().unwrap();
    let shop = sqlite("Shop PRE", "Clients");
    let mut h = app(dir.path(), std::slice::from_ref(&shop));
    h.state_mut()
        .test_dispatch(AppCommand::Connect(shop.clone()));
    until(&mut h, |app| !app.test_state().sessions().is_empty());
    h.state_mut()
        .test_dispatch(AppCommand::NewQuery(Default::default()));
    h.run_steps(6);
    let combo = |h: &Harness<'_, GoGoSqlApp>, name: &str| {
        h.query_all_by(|n| {
            n.role() == Role::ComboBox
                && [n.value(), n.label()]
                    .into_iter()
                    .flatten()
                    .any(|text| text.contains(name))
        })
        .count()
    };
    assert!(combo(&h, "Shop PRE") > 0, "the editor names its connection");
    h.state_mut()
        .test_dispatch(gogosql_ui::workspace::wb(W::RenameConnection {
            id: shop.id,
            name: "Shop PROD".into(),
        }));
    h.run_steps(6);
    assert!(combo(&h, "Shop PROD") > 0, "and by its new name");
    assert_eq!(combo(&h, "Shop PRE"), 0);
}
