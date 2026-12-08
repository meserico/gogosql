//! A due "Saved export" task, and Run now on one, must never block the frame: starting the run
//! reads the saved exports while the scheduler is locked, and that read must not lock again.

use gogosql_persistence::scheduler::{Recurrence, ScheduledTask, TaskAction};
use gogosql_ui::admin::scheduler;
use gogosql_ui::state::AppState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[test]
fn a_due_export_task_and_run_now_never_hang() {
    // A watchdog: a deadlock would otherwise hang the test run for good.
    let done = Arc::new(AtomicBool::new(false));
    let watched = done.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
        if !watched.load(Ordering::SeqCst) {
            eprintln!("the scheduler tick hung");
            std::process::exit(1);
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let paths = gogosql_core::AppPaths::with_user_data_dir(dir.path());
    let stores = gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
    let mut app = AppState::new(egui::Context::default(), paths, stores);

    // Already due: it starts on the first tick.
    let due = ScheduledTask::new(
        "due export".into(),
        TaskAction::Export {
            saved_export_id: uuid::Uuid::new_v4(),
        },
        Recurrence::Once,
        chrono::Utc::now() - chrono::Duration::minutes(1),
    );
    let due_id = due.id;
    scheduler::upsert(&app, due);
    // The tasks are read off the UI thread; a change made meanwhile waits for them.
    let start = std::time::Instant::now();
    while !scheduler::is_loaded() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the tasks were never read"
        );
        scheduler::tick(&mut app);
        std::thread::sleep(Duration::from_millis(10));
    }
    scheduler::tick(&mut app);

    // Run now on another export task, ticked after the five-second check window.
    let later = ScheduledTask::new(
        "run now export".into(),
        TaskAction::Export {
            saved_export_id: uuid::Uuid::new_v4(),
        },
        Recurrence::Daily,
        chrono::Utc::now() + chrono::Duration::days(1),
    );
    let later_id = later.id;
    scheduler::upsert(&app, later);
    scheduler::run_now(&app, later_id);
    scheduler::tick(&mut app);

    // Both runs failed (the saved export is gone) and were recorded, not lost.
    let tasks = scheduler::tasks(&app);
    for id in [due_id, later_id] {
        let task = tasks.iter().find(|t| t.id == id).unwrap();
        assert_eq!(task.runs.len(), 1, "{} ran once", task.name);
        assert!(!task.runs[0].succeeded);
    }
    app.stores.flush_writes();
    done.store(true, Ordering::SeqCst);
}
