//! A connection's warnings (a login sent without TLS) reach the user: a warning toast and a line
//! in Messages, both naming the connection.

use gogosql_abstractions::{NotificationSeverity, ServerInfo};
use gogosql_ui::state::AppState;

#[test]
fn a_login_without_tls_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    let mut state = AppState::new(egui::Context::default(), paths, stores);

    let quiet = ServerInfo::new("Microsoft SQL Server", "16.0.1000", "master");
    state.report_connection_notices("prod", &quiet);
    assert!(state.messages.is_empty());
    assert!(state.notifications.history().is_empty());

    let info = quiet.with_notice("Connection_LoginNotEncrypted");
    state.report_connection_notices("prod", &info);
    let history = state.notifications.history();
    assert_eq!(history.len(), 1);
    let notification = &history[0].notification;
    assert_eq!(notification.severity, NotificationSeverity::Warning);
    assert_eq!(notification.title_key, "Connection_SecurityNoticeTitle");
    assert_eq!(
        notification.message_key.as_deref(),
        Some("Connection_LoginNotEncrypted")
    );
    assert_eq!(notification.message_arguments, vec!["prod".to_string()]);
    let line = state.messages.back().unwrap();
    assert!(line.is_error);
    assert_eq!(line.source, "prod");
    assert!(line.text.contains("prod"), "{}", line.text);
}
