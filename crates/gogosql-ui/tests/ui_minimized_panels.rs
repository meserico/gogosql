//! Headless UI tests of minimized tool panels: tool tabs minimize instead of closing, the
//! panel goes to the strip on its edge, slides out from there, docks back, survives the saved
//! layout and comes back docked with Reset layout.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_ui::app::GoGoSqlApp;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::docking::ToolKind;

mod common;

fn app() -> (Harness<'static, GoGoSqlApp>, tempfile::TempDir) {
    gogosql_localization::set_culture("en");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let mut h = Harness::builder()
        // Wide enough for every tab of the right column.
        .with_size([3000.0, 800.0])
        .with_step_dt(0.05)
        .build_eframe(move |cc| {
            let paths = gogosql_core::AppPaths::with_user_data_dir(&data);
            let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
            GoGoSqlApp::new(cc, paths, stores)
        });
    common::enter_last_session(&mut h);
    h.run_steps(4);
    (h, dir)
}

fn count(h: &Harness<'_, GoGoSqlApp>, role: Role, label: &str) -> usize {
    h.query_all_by_role_and_label(role, label).count()
}

fn tab_menu(h: &mut Harness<'_, GoGoSqlApp>, title: &str) {
    h.query_all_by(|n| n.role() == Role::Tab && n.label().is_some_and(|l| l.ends_with(title)))
        .next()
        .expect("the tab")
        .click_secondary();
    h.run_steps(3);
}

/// Clicks a menu item by its label.
fn menu_item(h: &mut Harness<'_, GoGoSqlApp>, label: &str) {
    // Wider than the square title buttons (the window's and the tabs' own Minimize).
    h.query_all_by(|n| {
        n.label().is_some_and(|l| l == label) && n.bounding_box().is_some_and(|b| b.width() > 40.0)
    })
    .last()
    .expect("the menu item")
    .click();
}

#[test]
fn tool_tabs_minimize_and_document_tabs_close() {
    let (h, _dir) = app();
    let tools = h
        .query_all_by(|n| {
            n.role() == Role::Tab
                && n.label().is_some_and(|l| {
                    ["Messages", "Properties", "Object explorer", "Notifications"]
                        .iter()
                        .any(|t| l.contains(t))
                })
        })
        .count();
    assert!(tools > 0, "tool tabs are shown");
    assert!(
        count(&h, Role::Button, "Minimize") >= tools,
        "every tool tab has Minimize"
    );
    // The document area (the welcome page) keeps its close button, and only documents do.
    assert!(count(&h, Role::Button, "Close tab") >= 1);
    assert!(count(&h, Role::Button, "Close tab") < tools);
}

#[test]
fn minimize_peek_and_dock_back() {
    let (mut h, _dir) = app();
    let before = count(&h, Role::Button, "Minimize");
    // The last one: the window's own Minimize button on the title bar comes first.
    h.query_all_by_role_and_label(Role::Button, "Minimize")
        .last()
        .expect("a Minimize button")
        .click();
    h.run_steps(4);
    let minimized = h.state().test_minimized();
    assert_eq!(minimized.len(), 1, "the panel went to the strip");
    let kind = minimized[0];
    assert!(!h.state().test_docked(kind));
    assert_eq!(count(&h, Role::Button, "Minimize"), before - 1);

    // The strip icon, named after the panel, slides it out; clicking it again hides it.
    let name = gogosql_ui::i18n::t(kind.title_key());
    h.get_by_role_and_label(Role::Button, name).click();
    h.run_steps(6);
    assert_eq!(h.state().test_peek(), Some(kind));
    assert!(
        count(&h, Role::Button, "Dock") == 1,
        "the overlay shows its Dock button"
    );
    h.get_by_role_and_label(Role::Button, name).click();
    h.run_steps(6);
    assert_eq!(h.state().test_peek(), None);

    // Escape hides it too.
    h.get_by_role_and_label(Role::Button, name).click();
    h.run_steps(6);
    assert_eq!(h.state().test_peek(), Some(kind));
    h.key_press(egui::Key::Escape);
    h.run_steps(4);
    assert_eq!(h.state().test_peek(), None);

    // Restore from the overlay's header docks it back.
    h.get_by_role_and_label(Role::Button, name).click();
    h.run_steps(6);
    h.get_by_role_and_label(Role::Button, "Dock").click();
    h.run_steps(4);
    assert!(h.state().test_minimized().is_empty());
    assert!(h.state().test_docked(kind));
    assert_eq!(h.state().test_peek(), None);
}

#[test]
fn the_tool_tab_menu_offers_minimize_move_and_close() {
    let (mut h, _dir) = app();
    tab_menu(&mut h, "Messages");
    for item in ["Minimize", "Move", "Close"] {
        assert!(
            h.query_all_by(|n| n.label().is_some_and(|l| l == item) && n.role() != Role::Tab)
                .next()
                .is_some(),
            "{item} in the tab menu"
        );
    }
    menu_item(&mut h, "Move");
    h.run_steps(3);
    assert!(h.state().test_moving(), "Move starts the drag");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(!h.state().test_moving(), "Escape cancels it");
    assert!(h.state().test_docked(ToolKind::Messages));

    tab_menu(&mut h, "Messages");
    menu_item(&mut h, "Minimize");
    h.run_steps(3);
    assert_eq!(h.state().test_minimized(), vec![ToolKind::Messages]);

    // The strip icon's menu: Restore and Close.
    h.get_by_role_and_label(Role::Button, "Messages")
        .click_secondary();
    h.run_steps(3);
    assert!(h.query_by_label("Restore").is_some());
    menu_item(&mut h, "Close");
    h.run_steps(3);
    assert!(h.state().test_minimized().is_empty());
    assert!(!h.state().test_docked(ToolKind::Messages));
}

#[test]
fn the_minimized_state_survives_the_layout_and_reset_docks_everything() {
    let (mut h, _dir) = app();
    h.state_mut()
        .test_dispatch(AppCommand::MinimizeTool(ToolKind::Properties));
    h.state_mut()
        .test_dispatch(AppCommand::MinimizeTool(ToolKind::Explorer));
    h.run_steps(3);
    let json = h.state().test_layout_json().expect("the layout saves");
    h.state_mut().test_dispatch(AppCommand::ResetLayout);
    h.run_steps(3);
    assert!(
        h.state().test_minimized().is_empty(),
        "reset docks everything"
    );
    assert!(h.state().test_docked(ToolKind::Properties));
    assert!(h.state().test_docked(ToolKind::Explorer));

    h.state_mut().test_load_layout(&json);
    h.run_steps(3);
    assert_eq!(
        h.state().test_minimized(),
        vec![ToolKind::Properties, ToolKind::Explorer]
    );
    // The strips draw from the loaded layout.
    assert_eq!(count(&h, Role::Button, "Properties"), 1);
    h.state_mut()
        .test_dispatch(AppCommand::RestoreTool(ToolKind::Explorer));
    h.run_steps(3);
    assert!(h.state().test_docked(ToolKind::Explorer));
}

/// A named layout is saved from the window that manages them, put back after the panels moved,
/// and deleted; the default one offers nothing but Apply.
#[test]
fn a_named_layout_is_saved_put_back_and_deleted() {
    use gogosql_ui::commands::PanelLayoutAction as A;
    let (mut h, _dir) = app();
    let docked = |h: &Harness<'_, GoGoSqlApp>| {
        h.query_all_by(|n| {
            n.role() == Role::Tab && n.label().is_some_and(|l| l.ends_with("Properties"))
        })
        .count()
    };
    let send = |h: &mut Harness<'_, GoGoSqlApp>, c: AppCommand| {
        h.state_mut().test_state().send(c);
        h.run_steps(4);
    };
    send(&mut h, AppCommand::MinimizeTool(ToolKind::Properties));
    assert_eq!(docked(&h), 0);
    send(&mut h, AppCommand::PanelLayout(A::Manage));
    h.run_steps(8);
    assert!(
        h.query_by_label_contains("Delete layout").is_none(),
        "nothing to delete yet"
    );
    h.get_by_label("Save current layout as…").click();
    h.run_steps(8);
    h.get_by_label("Layout name").type_text("Mine");
    h.run_steps(2);
    h.get_by_label("OK").click();
    h.run_steps(10);
    assert_eq!(
        h.state_mut().test_state().settings.ext.panel_layouts.len(),
        1
    );
    assert!(h.query_by_label("Delete layout (Mine)").is_some());
    assert!(h.query_by_label("Delete layout (Default)").is_none());
    h.key_press(egui::Key::Escape);
    h.run_steps(10);
    // The default layout docks every panel; the named one puts the panel back on its strip.
    send(&mut h, AppCommand::ResetLayout);
    assert_eq!(docked(&h), 1);
    send(&mut h, AppCommand::PanelLayout(A::Apply("mine".into())));
    assert_eq!(docked(&h), 0);
    send(
        &mut h,
        AppCommand::PanelLayout(A::Rename {
            from: "Mine".into(),
            to: "Work".into(),
        }),
    );
    send(&mut h, AppCommand::PanelLayout(A::Delete("Work".into())));
    assert!(
        h.state_mut()
            .test_state()
            .settings
            .ext
            .panel_layouts
            .is_empty()
    );
}

#[test]
fn arrows_scroll_the_tabs_that_do_not_fit() {
    let (mut h, _dir) = app();
    assert_eq!(count(&h, Role::Button, "Scroll tabs right"), 0, "they fit");
    h.set_size(egui::vec2(1300.0, 800.0));
    h.run_steps(6);
    let left = |h: &Harness<'_, gogosql_ui::app::GoGoSqlApp>| {
        h.query_all_by(|n| {
            n.role() == Role::Tab && n.label().is_some_and(|l| l.contains("Properties"))
        })
        .next()
        .expect("the Properties tab")
        .rect()
        .left()
    };
    let before = left(&h);
    let press = |h: &mut Harness<'_, gogosql_ui::app::GoGoSqlApp>, name: &str| {
        h.query_all_by_role_and_label(Role::Button, name)
            .last()
            .expect("the arrow of the right column")
            .click();
        h.run_steps(4);
    };
    press(&mut h, "Scroll tabs right");
    let after = left(&h);
    assert!(after < before - 50.0, "scrolled: {before} {after}");
    press(&mut h, "Scroll tabs left");
    assert!((left(&h) - before).abs() < 1.0, "and back");
}
