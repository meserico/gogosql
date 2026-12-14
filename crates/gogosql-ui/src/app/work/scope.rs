//! Each work session's own saved connections, connection folders and open connections.
//!
//! The session in front owns what the interface shows: `AppState::saved_connections` is its
//! list (read from its own file, see `WorkSessions::connections_file`),
//! `AppState::connection_folders` its folders, and `AppState::sessions` lists only the
//! connections opened in it. [`enter`] is the one place that puts a session in front; the
//! connections of the others stay open, parked, and are told in the status bar.
//!
//! Copying a session's connections and forgetting them with a deleted session touch the
//! secret store, so both run as background tasks (each password copied through the store,
//! never into a file); their results land in [`poll`].

use super::super::GoGoSqlApp;
use super::super::saved_connections::Change;
use crate::tasks::{Pending, take_finished};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, GgsError};
use gogosql_persistence::{PersistenceError, SessionFolders};
use std::collections::HashMap;
use std::path::PathBuf;

/// The ids and names of a session's saved connections.
pub(super) type Listing = Vec<(uuid::Uuid, String)>;

/// What a copy of one session's connections into another produced.
struct Copied {
    target: uuid::Uuid,
    /// Old and new id of each connection copied.
    ids: Vec<(uuid::Uuid, uuid::Uuid)>,
    /// The target's list after the copy.
    listing: Listing,
    /// A password the secret store refused to take (the connection was copied without it).
    refused: Option<PersistenceError>,
}

/// The saved connections of the sessions not in front, and the copies and deletions running.
#[derive(Default)]
pub(super) struct Scope {
    /// The ids and names of each other session's saved connections (the cards, the delete
    /// confirmation); the session in front is read from `AppState::saved_connections`.
    pub(super) listings: HashMap<uuid::Uuid, Listing>,
    loading: Option<Pending<Vec<(uuid::Uuid, Listing)>>>,
    copies: Vec<Pending<Copied>>,
    deletions: Vec<Pending<usize>>,
    moves: Vec<Pending<Moved>>,
}

/// What moving a connection from one session into another produced: both sessions' lists.
struct Moved {
    from: (uuid::Uuid, Listing),
    to: (uuid::Uuid, Listing),
}

/// The connections file of session `id`.
fn file_of(app: &GoGoSqlApp, id: uuid::Uuid) -> PathBuf {
    app.work.sessions.connections_file(&app.state.paths, id)
}

/// Puts session `id` in front: its saved connections (read again in the background when the
/// file changes), its folders, its explorer layout and its open connections; the session left
/// keeps its list among the others'.
pub(super) fn enter(app: &mut GoGoSqlApp, id: uuid::Uuid) {
    let leaving = app.state.work_session;
    if leaving != id && !leaving.is_nil() {
        let listing = app
            .state
            .saved_connections
            .iter()
            .map(|d| (d.id, d.display_name.clone()))
            .collect();
        app.work.scope.listings.insert(leaving, listing);
    }
    app.state.set_work_session(id);
    let file = file_of(app, id);
    if app.state.stores.connections_file() != file {
        app.state.stores.use_connections_file(file);
        app.state.set_saved_connections(Vec::new());
        app.saved_connections.push(&app.state, Change::Reload);
    }
    app.work.scope.listings.remove(&id);
    let folders = app
        .work
        .sessions
        .sessions
        .iter()
        .find(|s| s.id == id)
        .and_then(|r| r.folders.clone())
        .unwrap_or_default();
    let rev = app.state.connection_folders.rev + 1;
    app.state.connection_folders = crate::tools::folders::ConnectionFolders {
        user: folders.user,
        collapsed: folders.collapsed.into_iter().collect(),
        rev,
    };
    // The explorer shows a connection of this session only.
    if app
        .state
        .explorer_session
        .is_some_and(|s| !app.state.sessions().iter().any(|o| o.id() == s))
    {
        app.state.explorer_session = None;
    }
    super::restore_explorer_layout(app, id);
}

/// The folders of the session in front, as its record keeps them.
pub(super) fn folders_of(app: &GoGoSqlApp) -> SessionFolders {
    let folders = &app.state.connection_folders;
    SessionFolders {
        user: folders.user.clone(),
        collapsed: folders.collapsed.iter().cloned().collect(),
    }
}

/// Reads the lists of every session but the one in front, in the background (start-up).
pub(super) fn load_listings(app: &mut GoGoSqlApp) {
    let stores: Vec<(
        uuid::Uuid,
        std::sync::Arc<gogosql_persistence::ConnectionStore>,
    )> = app
        .work
        .sessions
        .sessions
        .iter()
        .filter(|s| s.id != app.work.active)
        .map(|s| {
            (
                s.id,
                app.state.stores.connection_store_at(file_of(app, s.id)),
            )
        })
        .collect();
    if stores.is_empty() {
        return;
    }
    let task = BackgroundTaskDescriptor::new("WorkSession_ReadingConnections")
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    app.work.scope.loading = Some(app.state.spawn(task, move |_, _| {
        Ok(stores
            .into_iter()
            .map(|(id, store)| {
                let listing = store.listing().unwrap_or_else(|error| {
                    tracing::warn!(target: "gogosql_ui", "A work session's connections could not be read: {error}");
                    Vec::new()
                });
                (id, listing)
            })
            .collect())
    }));
}

/// Copies the saved connections of session `from` into session `to` (new ids, passwords
/// through the secret store) and its folders with them. Tabs of `to` that named a copied
/// connection are pointed at the copy when the copy lands.
pub(super) fn copy(app: &mut GoGoSqlApp, from: uuid::Uuid, to: uuid::Uuid) {
    let folders = if from == app.state.work_session {
        Some(folders_of(app))
    } else {
        app.work
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == from)
            .and_then(|r| r.folders.clone())
    };
    if let Some(record) = app.work.sessions.sessions.iter_mut().find(|s| s.id == to) {
        record.folders = folders;
    }
    let source = app.state.stores.connection_store_at(file_of(app, from));
    let target = app.state.stores.connection_store_at(file_of(app, to));
    let task = BackgroundTaskDescriptor::new("WorkSession_CopyingConnections")
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    app.work
        .scope
        .copies
        .push(app.state.spawn(task, move |_, _| {
            let (ids, refused) = source.copy_to(&target)?;
            Ok(Copied {
                target: to,
                ids,
                listing: target.listing()?,
                refused,
            })
        }));
}

/// Session `id` is being deleted: its open connections are closed, and its saved connections
/// are forgotten with their passwords. Called before its record leaves the list.
pub(super) fn forget(app: &mut GoGoSqlApp, id: uuid::Uuid) {
    let open: Vec<uuid::Uuid> = app
        .state
        .parked_connections()
        .into_iter()
        .filter(|(owner, _)| *owner == id)
        .flat_map(|(_, sessions)| sessions.into_iter().map(|s| s.id()))
        .collect();
    for session in open {
        app.disconnect(session);
    }
    app.work.scope.listings.remove(&id);
    let store = app.state.stores.connection_store_at(file_of(app, id));
    let task = BackgroundTaskDescriptor::new("WorkSession_ForgettingConnections")
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    app.work
        .scope
        .deletions
        .push(app.state.spawn(task, move |_, _| store.delete_all()));
}

/// The work session whose saved connections hold connection `id`.
fn session_of(app: &GoGoSqlApp, id: uuid::Uuid) -> Option<uuid::Uuid> {
    if app.state.saved_connections.iter().any(|d| d.id == id) {
        return Some(app.state.work_session);
    }
    app.work
        .scope
        .listings
        .iter()
        .find(|(_, listing)| listing.iter().any(|(c, _)| *c == id))
        .map(|(session, _)| *session)
}

/// Moves saved connection `id` into work session `to` (from whichever session holds it), with
/// the tabs that work on it: an open connection goes on running there, it leaves the reconnect
/// list of the session it leaves for the other's, and it is moved in the background with its
/// id, so its password follows it untouched.
pub(super) fn move_connection(app: &mut GoGoSqlApp, id: uuid::Uuid, to: uuid::Uuid) {
    let Some(from) = session_of(app, id) else {
        return;
    };
    if from == to || !app.work.sessions.sessions.iter().any(|s| s.id == to) {
        return;
    }
    let open = app
        .state
        .all_sessions()
        .iter()
        .any(|s| s.descriptor().id == id);
    app.state.give_connection(id, to);
    super::move_documents(app, id, from, to);
    for record in app.work.sessions.sessions.iter_mut() {
        if record.id == from {
            record.connection_ids.retain(|c| *c != id);
        } else if record.id == to && open && !record.connection_ids.contains(&id) {
            record.connection_ids.push(id);
        }
    }
    if app
        .work
        .opened
        .get_mut(&from)
        .is_some_and(|o| o.remove(&id))
    {
        app.work.opened.entry(to).or_default().insert(id);
    }
    // The explorer shows a connection of the session in front only.
    if app
        .state
        .explorer_session
        .is_some_and(|s| !app.state.sessions().iter().any(|o| o.id() == s))
    {
        app.state.explorer_session = None;
    }
    super::save(app);
    let source = app.state.stores.connection_store_at(file_of(app, from));
    let target = app.state.stores.connection_store_at(file_of(app, to));
    let task = BackgroundTaskDescriptor::new("WorkSession_MovingConnection")
        .category(BackgroundTaskCategory::General)
        .not_cancellable();
    app.work
        .scope
        .moves
        .push(app.state.spawn(task, move |_, _| {
            source.move_to(&target, id)?;
            Ok(Moved {
                from: (from, source.listing()?),
                to: (to, target.listing()?),
            })
        }));
}

/// The ids and shown names of session `id`'s saved connections: the live list for the one in
/// front.
pub(super) fn saved_names(app: &GoGoSqlApp, id: uuid::Uuid) -> Vec<(uuid::Uuid, String)> {
    if id == app.state.work_session {
        app.state
            .saved_connections
            .iter()
            .map(|d| (d.id, crate::workspace::connection_name(d)))
            .collect()
    } else {
        app.work.scope.listings.get(&id).map_or_else(Vec::new, |l| {
            l.iter()
                .map(|(c, name)| (*c, crate::workspace::stored_connection_name(name, c)))
                .collect()
        })
    }
}

/// Once per frame: takes in the lists read, the copies and the deletions that finished.
pub(super) fn poll(app: &mut GoGoSqlApp) {
    let mut changed = false;
    if let Some(Ok(listings)) = take_finished(&mut app.work.scope.loading) {
        for (id, listing) in listings {
            if id != app.state.work_session {
                app.work.scope.listings.entry(id).or_insert(listing);
            }
        }
        changed = true;
    }
    let mut landed = Vec::new();
    app.work.scope.copies.retain(|p| match p.poll() {
        Some(outcome) => {
            landed.push(outcome);
            false
        }
        None => true,
    });
    for outcome in landed {
        changed = true;
        let copied = match outcome {
            Ok(copied) => copied,
            Err(error) => {
                app.state.report(&error, "WorkSession_CopyFailed");
                continue;
            }
        };
        if let Some(refused) = &copied.refused {
            let error = GgsError::detailed(refused.to_detail(""));
            app.state.report(&error, "WorkSession_CopyFailed");
        }
        if let Some(record) = app
            .work
            .sessions
            .sessions
            .iter_mut()
            .find(|s| s.id == copied.target)
        {
            remap_record(record, &copied.ids);
        }
        if copied.target == app.state.work_session {
            app.saved_connections.push(&app.state, Change::Reload);
        } else {
            app.work
                .scope
                .listings
                .insert(copied.target, copied.listing);
        }
        // A session's file changed: the scheduler reads its index of owners again.
        app.state.session_files_rev += 1;
    }
    let mut moved = Vec::new();
    app.work.scope.moves.retain(|p| match p.poll() {
        Some(outcome) => {
            moved.push(outcome);
            false
        }
        None => true,
    });
    for outcome in moved {
        changed = true;
        match outcome {
            Ok(Moved { from, to }) => {
                for (session, listing) in [from, to] {
                    if session == app.state.work_session {
                        app.saved_connections.push(&app.state, Change::Reload);
                    } else {
                        app.work.scope.listings.insert(session, listing);
                    }
                }
                // The scheduler reads its index of owners again: a task follows its connection.
                app.state.session_files_rev += 1;
            }
            Err(error) => {
                app.state.report(&error, "WorkSession_MoveFailed");
            }
        }
    }
    let mut failures = Vec::new();
    app.work.scope.deletions.retain(|p| match p.poll() {
        Some(Err(error)) => {
            failures.push(error);
            false
        }
        Some(Ok(_)) => false,
        None => true,
    });
    for error in failures {
        app.state.report(&error, "WorkSession_ForgetFailed");
    }
    if changed {
        super::publish(app);
    }
}

/// Points the tabs and open connections of a record at the copies of its connections.
fn remap_record(
    record: &mut gogosql_persistence::WorkSessionRecord,
    ids: &[(uuid::Uuid, uuid::Uuid)],
) {
    if ids.is_empty() {
        return;
    }
    let map: HashMap<String, String> = ids
        .iter()
        .map(|(old, new)| (old.to_string(), new.to_string()))
        .collect();
    for document in &mut record.documents {
        remap_value(document, &map);
    }
    for id in &mut record.connection_ids {
        if let Some((_, new)) = ids.iter().find(|(old, _)| old == id) {
            *id = *new;
        }
    }
}

/// Replaces every string of `value` that is an old connection id with the new one.
fn remap_value(value: &mut serde_json::Value, map: &HashMap<String, String>) {
    match value {
        serde_json::Value::String(text) => {
            if let Some(new) = map.get(text.as_str()) {
                *text = new.clone();
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| remap_value(v, map)),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(|v| remap_value(v, map)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_copied_session_points_its_tabs_at_the_copies() {
        let old = uuid::Uuid::new_v4();
        let new = uuid::Uuid::new_v4();
        let mut record = gogosql_persistence::WorkSessionRecord {
            connection_ids: vec![old],
            documents: vec![
                serde_json::json!({"kind": "sqlEditor", "connectionId": old, "text": "x"}),
            ],
            ..Default::default()
        };
        super::remap_record(&mut record, &[(old, new)]);
        assert_eq!(record.connection_ids, vec![new]);
        assert_eq!(record.documents[0]["connectionId"], serde_json::json!(new));
        assert_eq!(record.documents[0]["text"], "x");
    }
}
