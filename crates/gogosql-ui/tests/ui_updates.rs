//! Headless UI tests of the updater, over a fixed release source (never the network): Help →
//! "Check for updates…" queues the manual check, a newer release shows the "available" card
//! with its three choices, "Skip this version" is remembered, and an up-to-date manual check
//! says so.

use std::sync::Arc;

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::commands::{AppCommand, UpdateAction};
use gogosql_ui::state::AppState;
use gogosql_ui::updates::{self, UpdateController};
use gogosql_update::InstallKind;
use gogosql_update::testing::{FixedSource, release};

mod common;

struct Screen {
    app: Option<AppState>,
    dir: tempfile::TempDir,
    source: Arc<FixedSource>,
    titlebar: bool,
    sent: Vec<AppCommand>,
}

fn harness(source: FixedSource, titlebar: bool) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        dir: tempfile::tempdir().unwrap(),
        source: Arc::new(source),
        titlebar,
        sent: Vec::new(),
    };
    Harness::builder().with_size([900.0, 600.0]).build_ui_state(
        |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                let mut app = AppState::new(ui.ctx().clone(), paths, stores);
                // An AppImage that can be replaced, so the card offers the download.
                let image = s.dir.path().join("GoGoSql.AppImage");
                std::fs::write(&image, b"old").unwrap();
                app.updates = UpdateController::from_source(
                    s.source.clone(),
                    InstallKind::AppImage(image),
                    s.dir.path().join("updates"),
                );
                app
            });
            if s.titlebar {
                let rect = ui.max_rect().with_max_y(ui.max_rect().top() + 40.0);
                let menu = gogosql_ui::shell::titlebar::MenuContext {
                    has_editor: false,
                    can_save: false,
                    has_session: false,
                    is_executing: false,
                };
                gogosql_ui::shell::titlebar::show(ui, rect, app, &menu, None);
            }
            updates::show(ui.ctx(), ui.ctx().content_rect(), app);
            for command in app.take_commands() {
                match command {
                    AppCommand::Update(action) => updates::handle(app, action),
                    other => s.sent.push(other),
                }
            }
        },
        screen,
    )
}

/// Runs frames until `done` holds (the check runs on a background task).
fn until(h: &mut Harness<'_, Screen>, done: impl Fn(&Harness<'_, Screen>) -> bool) {
    for _ in 0..200 {
        h.run_steps(2);
        if done(h) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the condition never held");
}

fn newer() -> FixedSource {
    FixedSource {
        release: Some(release(
            "99.0.0",
            &[
                "GoGoSql-99.0.0-x86_64.AppImage",
                "SHA256SUMS",
                "SHA256SUMS.minisig",
            ],
        )),
        ..Default::default()
    }
}

#[test]
fn help_check_for_updates_queues_the_manual_check() {
    let mut h = harness(newer(), true);
    h.run_steps(3);
    h.get_by_label("Help").click();
    h.run_steps(2);
    h.get_by_label("Check for updates…").click();
    h.run_steps(1);
    // The menu's command ran the check: the newer release's card shows.
    until(&mut h, |h| {
        h.query_by_label("GoGoSql 99.0.0 is available").is_some()
    });
    assert_eq!(h.state().source.checks(), 1);
}

#[test]
fn a_newer_release_is_offered_and_can_be_skipped() {
    let mut h = harness(newer(), false);
    h.run_steps(3);
    let app = h.state_mut().app.as_mut().unwrap();
    updates::handle(app, UpdateAction::Check { manual: false });
    until(&mut h, |h| {
        h.query_by_label("GoGoSql 99.0.0 is available").is_some()
    });
    h.get_by_label("Download");
    h.get_by_label("Release notes");
    h.get_by_label("Close");
    h.get_by_label("Skip this version").click();
    h.run_steps(3);
    assert!(h.query_by_label("GoGoSql 99.0.0 is available").is_none());
    let app = h.state_mut().app.as_mut().unwrap();
    assert_eq!(app.settings.ext.updates.skipped_version, "99.0.0");

    // The skipped version is not offered by the quiet check again.
    updates::handle(app, UpdateAction::Check { manual: false });
    until(&mut h, |h| h.state().source.checks() == 2);
    h.run_steps(5);
    assert!(h.query_by_label("GoGoSql 99.0.0 is available").is_none());
}

#[test]
fn a_manual_check_says_when_the_app_is_up_to_date() {
    let mut h = harness(FixedSource::default(), false);
    h.run_steps(3);
    let app = h.state_mut().app.as_mut().unwrap();
    updates::handle(app, UpdateAction::Check { manual: true });
    until(&mut h, |h| {
        h.state()
            .app
            .as_ref()
            .is_some_and(|a| !a.notifications.is_empty())
    });
    let app = h.state().app.as_ref().unwrap();
    assert_eq!(
        app.notifications.history()[0].notification.title_key,
        "Update_UpToDate"
    );
    assert!(!app.updates.card_visible());
}
