//! The stores' background writer keeps the order of what it is sent: a history clear is never
//! overtaken by entries queued before it, and queued writes are on disk after a flush.

use gogosql_ui::stores::{HistoryItem, Stores};

fn item(sql: &str) -> HistoryItem {
    HistoryItem {
        id: uuid::Uuid::new_v4(),
        sql: sql.into(),
        connection_id: None,
        connection_name: "local".into(),
        executed_at: chrono::Local::now(),
        duration: std::time::Duration::from_millis(1),
        rows: None,
        succeeded: true,
        error: None,
        database: None,
    }
}

#[test]
fn clearing_the_history_removes_entries_still_queued() {
    let dir = tempfile::tempdir().unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let stores = Stores::open(&paths, gogosql_providers::registry());
    for n in 0..50 {
        stores.add_history(item(&format!("select {n}")));
    }
    stores.clear_history();
    stores.add_history(item("select 'after'"));
    stores.flush_writes();
    let left: Vec<String> = stores
        .history_search()
        .run("", 100)
        .unwrap()
        .into_iter()
        .map(|i| i.sql)
        .collect();
    assert_eq!(left, ["select 'after'"]);
}

#[test]
fn work_sessions_are_written_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let stores = Stores::open(&paths, gogosql_providers::registry());
    let mut sessions = gogosql_persistence::WorkSessions::default();
    let id = uuid::Uuid::new_v4();
    sessions.active = Some(id);
    stores.save_work_sessions(sessions);
    stores.flush_writes();
    assert_eq!(stores.work.load().active, Some(id));
}
