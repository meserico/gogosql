//! Object, data and server administration: the dialogs started from
//! the explorer's context menus. Each engine difference is asked of the provider's
//! [`gogosql_data::admin::ObjectAdmin`] strategy; these modules only present and run.

pub mod apply_sql;
pub mod backup;
pub mod data_compare;
pub mod docs;
pub mod er_export;
pub mod explorer_menu;
pub mod fake_data;
pub mod jobs;
pub mod loader;
pub mod multi_query;
pub mod package_editor;
pub mod prerequisites;
pub mod run_log;
pub mod scheduler;
pub mod schema_compare;
pub mod script_stream;
pub mod sequence;
pub mod terminal;
#[cfg(test)]
pub(crate) mod test_support;
pub mod transfer;
pub mod users;

/// Opens a file or folder with the platform's default application.
pub fn open_path(path: &std::path::Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match std::process::Command::new(program).arg(path).spawn() {
        Ok(child) => reap(child),
        Err(error) => {
            tracing::warn!(target: "gogosql_ui", "Could not open {}: {error}", path.display());
        }
    }
}

/// Waits for a detached child on its own thread, so it never lingers as a zombie once it ends.
pub fn reap(mut child: std::process::Child) {
    let spawned = std::thread::Builder::new()
        .name("gogosql-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(error) = spawned {
        tracing::warn!(target: "gogosql_ui", "Could not wait for a child process: {error}");
    }
}
