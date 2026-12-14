//! The password asked when a connection opens: which connections ask for one, and "Remember
//! password", which keeps it so the next opening does not ask again.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use gogosql_abstractions::connection_options as opts;
use gogosql_abstractions::{ConnectionDescriptor, ProviderId};
use gogosql_data::connection_setup::password_to_ask;
use gogosql_ui::commands::AppCommand;
use gogosql_ui::overlays::Overlay;
use gogosql_ui::overlays::password_prompt::PasswordPrompt;
use gogosql_ui::state::AppState;

mod common;

fn sql_server(parameters: &[(&str, &str)]) -> ConnectionDescriptor {
    ConnectionDescriptor {
        id: uuid::Uuid::new_v4(),
        display_name: "shop".into(),
        provider_id: ProviderId::new("sqlserver"),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        environment: Default::default(),
        is_read_only: false,
    }
}

#[test]
fn a_connection_without_its_password_asks_for_it() {
    let provider = gogosql_provider_sqlserver::provider();
    let saved = sql_server(&[("Authentication", "SqlPassword"), ("Username", "sa")]);
    // Keeps its password but none is saved yet: asked.
    assert_eq!(password_to_ask(provider.as_ref(), &saved), Some("Password"));
    // Its password is there: opens as it is.
    let mut with = saved.clone();
    with.parameters.insert("Password".into(), "x".into());
    assert_eq!(password_to_ask(provider.as_ref(), &with), None);
    // Windows sign-in takes no password: never asked.
    let windows = sql_server(&[("Authentication", "Integrated")]);
    assert_eq!(password_to_ask(provider.as_ref(), &windows), None);
    // A command gives the password: not asked here.
    let mut command = saved.clone();
    command
        .parameters
        .insert(opts::PASSWORD_SOURCE.into(), "Command".into());
    assert_eq!(password_to_ask(provider.as_ref(), &command), None);
}

struct Screen {
    descriptor: ConnectionDescriptor,
    prompt: Option<PasswordPrompt>,
    app: Option<AppState>,
    commands: Vec<AppCommand>,
    dir: tempfile::TempDir,
}

fn harness(descriptor: ConnectionDescriptor) -> Harness<'static, Screen> {
    gogosql_localization::set_culture("en");
    let dir = tempfile::tempdir().unwrap();
    Harness::builder().with_size([500.0, 300.0]).build_ui_state(
        move |ui, s: &mut Screen| {
            if !common::ready(ui) {
                return;
            }
            let app = s.app.get_or_insert_with(|| {
                let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                let stores =
                    gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                AppState::new(ui.ctx().clone(), paths, stores)
            });
            let prompt = s
                .prompt
                .get_or_insert_with(|| PasswordPrompt::new(app, s.descriptor.clone()));
            prompt.ui(ui, app);
            s.commands.extend(app.take_commands());
        },
        Screen {
            descriptor,
            prompt: None,
            app: None,
            commands: Vec::new(),
            dir,
        },
    )
}

#[test]
fn remember_password_keeps_it_with_the_connection() {
    let descriptor = sql_server(&[("Authentication", "SqlPassword"), ("Username", "sa")]);
    let id = descriptor.id;
    let mut h = harness(descriptor);
    h.run_steps(3);
    h.get_by_role_and_label(Role::PasswordInput, "Password")
        .type_text("secret");
    // A connection that keeps its password offers to keep this one.
    h.get_by_label("Remember password");
    h.get_by_label_contains("Kept in the system's secure store");
    h.get_by_label("Connect").click();
    h.run_steps(3);
    let saved = h.state().commands.iter().find_map(|c| match c {
        AppCommand::SaveConnection(d) => Some(d.clone()),
        _ => None,
    });
    let saved = saved.expect("the connection is saved with its password");
    assert_eq!(saved.id, id);
    assert_eq!(
        saved.parameters.get("Password").map(String::as_str),
        Some("secret")
    );
    assert!(!saved.parameters.contains_key(opts::PASSWORD_SOURCE));
}

#[test]
fn without_remember_the_password_is_used_once() {
    let mut descriptor = sql_server(&[("Authentication", "SqlPassword"), ("Username", "sa")]);
    descriptor
        .parameters
        .insert(opts::PASSWORD_SOURCE.into(), "Ask".into());
    let mut h = harness(descriptor);
    h.run_steps(3);
    h.get_by_role_and_label(Role::PasswordInput, "Password")
        .type_text("secret");
    h.get_by_label_contains("Used for this connection only");
    h.get_by_label("Connect").click();
    h.run_steps(3);
    assert!(
        !h.state()
            .commands
            .iter()
            .any(|c| matches!(c, AppCommand::SaveConnection(_))),
        "nothing is saved"
    );
}
