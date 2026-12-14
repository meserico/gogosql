//! Headless UI tests of work sessions kept apart: a new session starts with no connections
//! from the default one and switching back shows them again, "Copy connections from" copies
//! them (under new ids), a connection left open in another session is told in the status bar,
//! and deleting a session forgets its connections.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::workspace::{WorkbenchCommand as W, wb};
use std::time::{Duration, Instant};

mod common;

fn sqlite(name: &str) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: name.into(),
        provider_id: ProviderId::new("sqlite"),
        parameters: [("DataSource".to_string(), ":memory:".to_string())]
            .into_iter()
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

fn until(h: &mut Harness<'static, GoGoSqlApp>, mut done: impl FnMut(&mut GoGoSqlApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(h.state_mut()) {
        assert!(Instant::now() < deadline, "timed out");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn names(app: &mut GoGoSqlApp) -> Vec<String> {
    app.test_state()
        .saved_connections
        .iter()
        .map(|d| d.display_name.clone())
        .collect()
}

fn session(app: &mut GoGoSqlApp) -> uuid::Uuid {
    app.test_state().work_session
}

/// The app in its default session, with "alpha" saved there; the explorer's folders of an
/// earlier version ("Old") are in its preferences file.
fn app(dir: &std::path::Path) -> (Harness<'static, GoGoSqlApp>, ConnectionDescriptor) {
    gogosql_localization::set_culture("en");
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("explorer.json"), r#"{"folders":[["Old"]]}"#).unwrap();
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
    let alpha = sqlite("alpha");
    h.state_mut()
        .test_dispatch(AppCommand::SaveConnection(Box::new(alpha.clone())));
    until(&mut h, |app| names(app) == ["alpha"]);
    // The card of the session counts and names its saved connections, open or not.
    h.run_steps(2);
    let view = gogosql_ui::workspace::sessions_view::get(&h.ctx);
    let card = view.active().expect("the session in front");
    assert!(card.counts.starts_with("1 connection"), "{}", card.counts);
    assert_eq!(card.connections_line, "alpha");
    (h, alpha)
}

fn new_session(h: &mut Harness<'static, GoGoSqlApp>, name: &str, copy_from: Option<uuid::Uuid>) {
    let before = session(h.state_mut());
    h.state_mut().test_dispatch(wb(W::NewWorkSession {
        name: name.into(),
        color: None,
        copy_from,
    }));
    until(h, |app| session(app) != before);
    h.run_steps(4);
}

#[test]
fn a_new_session_starts_empty_and_switching_back_brings_the_connections() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = app(dir.path());
    let default = session(h.state_mut());
    let folders = h.state_mut().test_state().connection_folders.user.clone();
    assert_eq!(
        folders,
        vec![vec!["Old".to_string()]],
        "the earlier folders stay with the default session"
    );

    new_session(&mut h, "Prova", None);
    h.run_steps(10);
    assert!(
        names(h.state_mut()).is_empty(),
        "no connection of the default session"
    );
    assert!(
        h.state_mut()
            .test_state()
            .connection_folders
            .user
            .is_empty()
    );
    // Only the Sessions panel lists it, under the default session: the explorer does not.
    assert!(
        h.query_all_by_role_and_label(Role::TreeItem, "alpha")
            .count()
            <= 1,
        "the explorer does not show the default session's connection"
    );
    // A connection saved here belongs to this session only.
    h.state_mut()
        .test_dispatch(AppCommand::SaveConnection(Box::new(sqlite("beta"))));
    until(&mut h, |app| names(app) == ["beta"]);

    h.state_mut()
        .test_dispatch(wb(W::SwitchWorkSession(default)));
    until(&mut h, |app| names(app) == ["alpha"]);
    assert_eq!(
        h.state_mut().test_state().connection_folders.user,
        vec![vec!["Old".to_string()]]
    );
}

#[test]
fn copy_connections_from_copies_them_under_new_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, alpha) = app(dir.path());
    let default = session(h.state_mut());
    // The New session card offers the choice, named for screen readers.
    h.state_mut().test_dispatch(wb(W::StartNewWorkSession));
    h.run_steps(4);
    assert!(
        h.query_by_role_and_label(Role::ComboBox, "Copy connections from")
            .is_some()
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    new_session(&mut h, "Copia", Some(default));
    until(&mut h, |app| names(app) == ["alpha"]);
    let copy = h.state_mut().test_state().saved_connections[0].id;
    assert_ne!(
        copy, alpha.id,
        "the copy has its own id (and its own password)"
    );
}

#[test]
fn a_connection_open_in_another_session_is_told_in_the_status_bar() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, alpha) = app(dir.path());
    h.state_mut()
        .test_dispatch(AppCommand::Connect(alpha.clone()));
    until(&mut h, |app| !app.test_state().sessions().is_empty());
    assert!(
        h.query_by_label_contains("open in other sessions")
            .is_none()
    );

    new_session(&mut h, "Altra", None);
    h.run_steps(6);
    assert!(
        h.state_mut().test_state().sessions().is_empty(),
        "the other session's connection is not shown here"
    );
    assert_eq!(
        h.state_mut().test_state().all_sessions().len(),
        1,
        "it stays open"
    );
    let indicator = h.get_by_role_and_label(Role::Button, "1 connections open in other sessions");
    indicator.click();
    h.run_steps(4);
    assert!(
        h.query_by_label("New session").is_some(),
        "a click shows the sessions page"
    );
}

#[test]
fn deleting_a_session_forgets_its_connections() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = app(dir.path());
    let default = session(h.state_mut());
    new_session(&mut h, "Temp", Some(default));
    until(&mut h, |app| names(app) == ["alpha"]);
    let temp = session(h.state_mut());
    let file = gogosql_persistence::session_dir(
        &gogosql_core::AppPaths::with_user_data_dir(dir.path()),
        temp,
    )
    .join("connections.json");
    assert!(file.exists());

    h.state_mut()
        .test_dispatch(wb(W::SwitchWorkSession(default)));
    until(&mut h, |app| session(app) == default);
    h.state_mut()
        .test_dispatch(wb(W::DeleteWorkSession(temp, true)));
    until(&mut h, |_| !file.exists());
    h.run_steps(4);
    assert_eq!(
        names(h.state_mut()),
        ["alpha"],
        "the default session keeps its own"
    );
}

#[test]
fn closing_every_tab_brings_the_welcome_page_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = app(dir.path());
    h.state_mut()
        .test_dispatch(AppCommand::NewQuery(Default::default()));
    h.run_steps(4);
    h.state_mut().test_dispatch(AppCommand::CloseAllDocuments);
    h.run_steps(6);
    // A session always shows a tab: the welcome page, with what can be done from it.
    assert!(h.query_by_label("What you can do").is_some());
    assert!(h.query_all_by_role(Role::Button).any(|b| {
        b.accesskit_node()
            .label()
            .is_some_and(|l| l.starts_with("Open a script."))
    }));
}

#[test]
fn a_moved_connection_takes_its_tabs_and_stays_open() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, alpha) = app(dir.path());
    let first = session(h.state_mut());
    h.state_mut()
        .test_dispatch(AppCommand::Connect(alpha.clone()));
    until(&mut h, |app| !app.test_state().sessions().is_empty());
    h.state_mut()
        .test_dispatch(AppCommand::NewQuery(Default::default()));
    until(&mut h, |app| app.test_documents_on(alpha.id) >= 1);
    let tabs = h.state_mut().test_documents_on(alpha.id);

    // A second session in front; the first, with its tab, is parked.
    new_session(&mut h, "Altra", None);
    let second = session(h.state_mut());
    assert_eq!(h.state_mut().test_documents_on(alpha.id), 0);
    h.state_mut().test_dispatch(wb(W::MoveConnectionToSession {
        id: alpha.id,
        to: second,
    }));
    // The tabs come along, still bound to the open connection, which this session now shows.
    until(&mut h, |app| app.test_documents_on(alpha.id) == tabs);
    until(&mut h, |app| app.test_state().sessions().len() == 1);
    until(&mut h, |app| names(app) == ["alpha"]);

    // The first session no longer has them.
    h.state_mut().test_dispatch(wb(W::SwitchWorkSession(first)));
    until(&mut h, |app| session(app) == first);
    h.run_steps(4);
    assert_eq!(h.state_mut().test_documents_on(alpha.id), 0);
    assert!(h.state_mut().test_state().sessions().is_empty());
}
