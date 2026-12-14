//! Headless UI tests of work sessions as the centre of the app: the start page, its cards, the
//! title-bar selector, the Sessions panel, the colour of a new session and the window title.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_persistence::{WorkSessionRecord, WorkSessions};
use gogosql_ui::app::GoGoSqlApp;
use std::path::Path;

mod common;

const ALPHA: uuid::Uuid = uuid::Uuid::from_u128(1);
const BETA: uuid::Uuid = uuid::Uuid::from_u128(2);
const SHOP: uuid::Uuid = uuid::Uuid::from_u128(7);

/// Two saved sessions: "Alpha" (the last one used, with a query tab) and "Beta" (empty).
fn seed(dir: &Path) {
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    let editor = serde_json::json!({
        "kind": "sqlEditor", "title": "Q", "path": null, "text": "select 'alpha'",
        "savedText": "", "caret": 0, "connectionId": null
    });
    let sessions = WorkSessions {
        active: Some(ALPHA),
        sessions: vec![
            WorkSessionRecord {
                id: ALPHA,
                name: "Alpha".into(),
                documents: vec![editor],
                color: Some(0),
                ..Default::default()
            },
            WorkSessionRecord {
                id: BETA,
                name: "Beta".into(),
                color: Some(1),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    stores.work.save(&sessions).unwrap();
}

fn app(dir: &Path) -> Harness<'static, GoGoSqlApp> {
    gogosql_localization::set_culture("en");
    let dir = dir.to_path_buf();
    Harness::builder()
        .with_size([1400.0, 900.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&dir);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        })
}

/// Runs `n` frames and returns the window titles the app sent meanwhile.
fn steps(h: &mut Harness<'_, GoGoSqlApp>, n: usize) -> Vec<String> {
    let mut titles = Vec::new();
    for _ in 0..n {
        h.step();
        if let Some(out) = h.output().viewport_output.get(&egui::ViewportId::ROOT) {
            for c in &out.commands {
                if let egui::ViewportCommand::Title(t) = c {
                    titles.push(t.clone());
                }
            }
        }
    }
    titles
}

fn editor_texts(h: &Harness<'_, GoGoSqlApp>) -> Vec<String> {
    h.query_all_by_role(Role::MultilineTextInput)
        .filter_map(|n| n.value())
        .collect()
}

fn page_shown(h: &Harness<'_, GoGoSqlApp>) -> bool {
    h.query_by_label("New session").is_some()
}

#[test]
fn the_start_page_is_always_shown() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let mut h = app(dir.path());
    steps(&mut h, 6);
    assert!(page_shown(&h), "the sessions page covers the main area");
    assert!(editor_texts(&h).is_empty(), "no session is loaded yet");
    h.get_by_role_and_label(Role::Button, "Beta");
    h.get_by_role_and_label(Role::Button, "New session");
    h.check_accessibility();

    // A card opens its session, with its tabs.
    h.get_by_role_and_label(Role::Button, "Alpha")
        .click_accesskit();
    let titles = steps(&mut h, 8);
    assert!(!page_shown(&h));
    assert!(
        editor_texts(&h).iter().any(|t| t == "select 'alpha'"),
        "{:?}",
        editor_texts(&h)
    );
    assert!(
        titles.iter().any(|t| t == "GoGoSql — Alpha"),
        "window title: {titles:?}"
    );
}

#[test]
fn the_last_session_is_preselected_and_enter_opens_it() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let mut h = app(dir.path());
    steps(&mut h, 6);
    assert!(
        page_shown(&h),
        "the page shows even though a session was used last"
    );
    assert!(
        h.get_by_role_and_label(Role::Button, "Alpha").is_focused(),
        "the last session's card is selected"
    );
    h.key_press(egui::Key::Enter);
    steps(&mut h, 8);
    assert!(!page_shown(&h));
    assert!(editor_texts(&h).iter().any(|t| t == "select 'alpha'"));
}

#[test]
fn the_title_bar_selector_lists_the_sessions_and_switches() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let mut h = app(dir.path());
    steps(&mut h, 6);
    // Inside the last session, as after Enter on the start page.
    h.key_press(egui::Key::Enter);
    steps(&mut h, 8);
    h.get_by_role_and_label(Role::Button, "Switch work session")
        .click_accesskit();
    steps(&mut h, 3);
    h.get_by_role_and_label(Role::Button, "Alpha");
    // The menu's entry, besides the status bar's and the Sessions panel's.
    assert_eq!(h.query_all_by_label_contains("All sessions…").count(), 3);
    h.get_by_role_and_label(Role::Button, "Beta")
        .click_accesskit();
    let titles = steps(&mut h, 8);
    assert!(titles.iter().any(|t| t == "GoGoSql — Beta"), "{titles:?}");
    assert!(
        !editor_texts(&h).iter().any(|t| t == "select 'alpha'"),
        "Beta's tabs are in front"
    );
}

#[test]
fn a_new_session_gets_the_next_unused_colour() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let mut h = app(dir.path());
    steps(&mut h, 8);
    h.get_by_role_and_label(Role::Button, "Switch work session")
        .click_accesskit();
    steps(&mut h, 3);
    h.get_by_label_contains("New session…").click_accesskit();
    steps(&mut h, 4);
    assert!(page_shown(&h));
    h.get_by_role_and_label(Role::TextInput, "Name of the new work session")
        .focus();
    steps(&mut h, 2);
    h.event(egui::Event::Text("Gamma".into()));
    steps(&mut h, 2);
    h.get_by_role_and_label(Role::Button, "Create")
        .click_accesskit();
    let titles = steps(&mut h, 8);
    assert!(titles.iter().any(|t| t == "GoGoSql — Gamma"), "{titles:?}");
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let saved = gogosql_persistence::WorkSessionStore::new(&paths).load();
    let gamma = saved
        .sessions
        .iter()
        .find(|s| s.name == "Gamma")
        .expect("saved");
    assert_eq!(gamma.color, Some(2), "Alpha and Beta take 0 and 1");
}

#[test]
fn the_sessions_panel_lists_every_session() {
    use gogosql_ui::workspace::sessions_view::{SessionSummary, SessionsView, TabRef, TabSummary};
    let summary = |id, name: &str, active, tabs: Vec<TabSummary>| SessionSummary {
        id,
        name: name.into(),
        color: gogosql_ui::theme::SessionColor::Palette(0),
        active,
        last: active,
        tabs,
        connections_line: "Shop".into(),
        counts: String::new(),
        last_used: String::new(),
        saved: vec![(SHOP, "Shop".into())],
    };
    let view = SessionsView {
        sessions: vec![
            summary(
                ALPHA,
                "Alpha",
                true,
                vec![TabSummary::new(TabRef::Live(1), "", "orders.sql".into())],
            ),
            summary(BETA, "Beta", false, Vec::new()),
        ],
        window_title: String::new(),
        parked: Vec::new(),
    };
    struct Screen {
        state: Option<gogosql_ui::state::AppState>,
        tools: gogosql_ui::tools::Tools,
        dir: tempfile::TempDir,
        sent: Vec<gogosql_ui::commands::AppCommand>,
    }
    let mut h = Harness::builder().with_size([400.0, 500.0]).build_ui_state(
        move |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            gogosql_ui::workspace::sessions_view::publish(ui.ctx(), view.clone());
            let state = s.state.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                gogosql_ui::state::AppState::new(ui.ctx().clone(), paths, stores)
            });
            s.tools
                .ui(gogosql_ui::docking::ToolKind::Sessions, ui, state);
            let sent = state.take_commands();
            s.sent.extend(sent);
        },
        Screen {
            state: None,
            tools: Default::default(),
            dir: tempfile::tempdir().unwrap(),
            sent: Vec::new(),
        },
    );
    h.run_steps(4);
    // Rows of a tree, announced as such.
    h.get_by_role_and_label(Role::TreeItem, "Alpha");
    h.get_by_role_and_label(Role::TreeItem, "Beta");
    // The session in front is unfolded: its saved connection and tab show.
    h.get_by_role_and_label(Role::TreeItem, "Shop");
    h.get_by_role_and_label(Role::TreeItem, "orders.sql");
    h.check_accessibility();
    // "Move to session" on the connection offers the other session.
    h.get_by_role_and_label(Role::TreeItem, "Shop")
        .click_secondary();
    h.run_steps(3);
    h.get_by_label(gogosql_ui::i18n::t("Connection_MoveToSession"))
        .hover();
    h.run_steps(3);
    h.get_by_role_and_label(Role::Button, "Beta").click();
    h.run_steps(3);
    assert!(h.state().sent.iter().any(|c| matches!(
        c,
        gogosql_ui::commands::AppCommand::Workbench(
            gogosql_ui::workspace::WorkbenchCommand::MoveConnectionToSession { id, to }
        ) if *id == SHOP && *to == BETA
    )));
}

#[test]
fn escape_cancels_a_pending_deletion_before_leaving_the_page() {
    use gogosql_ui::workspace::{WorkbenchCommand as W, wb};
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let mut h = app(dir.path());
    steps(&mut h, 6);
    h.get_by_role_and_label(Role::Button, "Alpha")
        .click_accesskit();
    steps(&mut h, 8);
    assert!(!page_shown(&h));
    h.state_mut()
        .test_state()
        .send(wb(W::ConfirmDeleteWorkSession(BETA)));
    steps(&mut h, 4);
    let confirm = gogosql_ui::i18n::tf("WorkSession_DeleteConfirm", &[&0, &0]);
    let confirm = confirm.as_str();
    assert!(page_shown(&h));
    assert!(
        h.query_by_label(confirm).is_some(),
        "the confirmation shows"
    );

    h.key_press(egui::Key::Escape);
    steps(&mut h, 4);
    assert!(page_shown(&h), "the first Escape keeps the page");
    assert!(
        h.query_by_label(confirm).is_none(),
        "and cancels the deletion"
    );

    h.key_press(egui::Key::Escape);
    steps(&mut h, 4);
    assert!(!page_shown(&h), "the second Escape leaves the page");
}

#[test]
fn a_new_session_gets_a_custom_colour_from_the_picker() {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    let mut h = app(dir.path());
    steps(&mut h, 8);
    h.get_by_role_and_label(Role::Button, "Switch work session")
        .click_accesskit();
    steps(&mut h, 3);
    h.get_by_label_contains("New session…").click_accesskit();
    steps(&mut h, 4);
    h.get_by_role_and_label(Role::TextInput, "Name of the new work session")
        .focus();
    steps(&mut h, 2);
    h.event(egui::Event::Text("Delta".into()));
    steps(&mut h, 2);
    h.get_by_label("Custom colour…").click_accesskit();
    steps(&mut h, 4);
    h.get_by_label("Coral (#FF7F66)").click_accesskit();
    steps(&mut h, 2);
    h.get_by_role_and_label(Role::Button, "OK")
        .click_accesskit();
    steps(&mut h, 4);
    // Used once, the colour is offered again among the recent ones.
    h.get_by_label("Custom colour…").click_accesskit();
    steps(&mut h, 4);
    assert!(
        h.query_by_label("#FF7F66 (#FF7F66)").is_some(),
        "recent colour"
    );
    // Escape closes the picker only, not the card.
    h.key_press(egui::Key::Escape);
    steps(&mut h, 4);
    assert!(
        h.query_by_label("#FF7F66 (#FF7F66)").is_none(),
        "picker closed"
    );
    h.get_by_role_and_label(Role::Button, "Create")
        .click_accesskit();
    steps(&mut h, 8);
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let saved = gogosql_persistence::WorkSessionStore::new(&paths).load();
    let delta = saved
        .sessions
        .iter()
        .find(|s| s.name == "Delta")
        .expect("saved");
    assert_eq!(delta.custom_color, Some([0xFF, 0x7F, 0x66]));
}
