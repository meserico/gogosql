//! The databases of one server listed together in the object explorer, on engines whose provider
//! names a default database (SQL Server): the database the connection opens first, then the ones
//! the user added with "Add database…".
//!
//! Each added database is read, and worked on, through a **database session** of its own: a
//! session of the same connection whose connection opens that database
//! ([`DatabaseProvider::database_descriptor`]). Nothing ever switches the database of the user's
//! session (no `USE`, so no change of database the driver would have to follow), and every
//! feature reached from a node of that database (data, designer, scripts, editors, diagrams,
//! exports) runs against the right database with the engine's ordinary names.
//!
//! **Composite** (GoF): the connection's session answers for the whole tree, handing each
//! database node, and everything below it, to the session that owns that database.
//! **Proxy** (GoF): a database session is made on first use, opens on first use and closes with
//! the session that made it.
//!
//! Node ids stay hierarchical: every node of a database has an id below its database node
//! ([`MetadataNode::database_id`]), so caches and refreshes drop a database as a subtree.

use super::Session;
use crate::provider::DatabaseProvider;
use gogosql_abstractions::{
    CancellationToken, FULL_NAME_ATTRIBUTE, GgsResult, MetadataNode, MetadataNodeKind, SessionState,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Keeps the explorer's session of one database closed while it is alive, so nothing (a tree
/// read, a row count) reopens it between the confirmation of a DROP DATABASE run through the
/// connection and the end of that run: the explorer's own connection would otherwise keep the
/// database in use. Dropping the hold lets the session open on use again.
pub struct DatabaseHold {
    session: Arc<Session>,
}

impl Drop for DatabaseHold {
    fn drop(&mut self) {
        self.session.held.fetch_sub(1, Ordering::SeqCst);
    }
}

impl DatabaseHold {
    /// The database session it keeps closed.
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }
}

/// The key the explorer's database level is cached under.
const EXPLORER_KEY: &str = "\0explorer";

impl Session {
    /// The database this session's connection opens, where the engine lists databases in the
    /// explorer (for a database session, the database it is positioned on).
    pub fn default_database(&self) -> Option<&str> {
        self.scope.as_deref().or(self.own_database.as_deref())
    }

    /// The database a database session is positioned on; `None` for a connection the user
    /// opened.
    pub fn scope_database(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    /// Whether the explorer lists the server's databases under this connection, and so offers
    /// "Add database…" (never on a database session).
    pub fn lists_databases(&self) -> bool {
        self.own_database.is_some() && self.scope.is_none()
    }

    /// The databases added to the explorer under this connection, in order.
    pub fn explorer_databases(&self) -> Vec<String> {
        self.databases.read().clone()
    }

    /// Whether the explorer lists every database of the server the login can open under this
    /// connection ("Show all databases"), instead of its own and the added ones.
    pub fn shows_all_databases(&self) -> bool {
        self.show_all_databases.load(Ordering::SeqCst)
    }

    /// Turns "Show all databases" on or off for this open connection; the tree reads its roots
    /// again. The added databases are kept for when it is turned off.
    pub fn set_show_all_databases(&self, on: bool) {
        if !self.lists_databases() {
            return;
        }
        if self.show_all_databases.swap(on, Ordering::SeqCst) != on {
            self.metadata_cache.lock().remove(EXPLORER_KEY);
        }
    }

    /// The databases the tree lists beside the connection's own: every one the login can open
    /// when "Show all databases" is on, else the added ones. Blocking (it may read the server).
    fn tree_databases(&self, cancel: &CancellationToken) -> GgsResult<Vec<String>> {
        if !self.shows_all_databases() {
            return Ok(self.explorer_databases());
        }
        Ok(self
            .server_databases(cancel)?
            .unwrap_or_default()
            .into_iter()
            .filter(|name| !self.is_own(name))
            .collect())
    }

    /// Replaces the databases listed under this connection (the default one and repeats are
    /// left out). The sessions of databases no longer listed are closed unless something still
    /// works on them (an editor positioned there).
    pub fn set_explorer_databases(&self, names: &[String]) {
        if !self.lists_databases() {
            return;
        }
        let mut kept: Vec<String> = Vec::with_capacity(names.len());
        for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            if !self.is_own(name) && !kept.iter().any(|k| k.eq_ignore_ascii_case(name)) {
                kept.push(name.to_string());
            }
        }
        let released: Vec<Arc<Session>> = {
            let mut sessions = self.database_sessions.lock();
            let gone: Vec<String> = sessions
                .iter()
                .filter(|(key, session)| {
                    Arc::strong_count(session) == 1
                        && !kept.iter().any(|k| k.to_lowercase() == **key)
                })
                .map(|(key, _)| key.clone())
                .collect();
            gone.iter().filter_map(|key| sessions.remove(key)).collect()
        };
        for session in released {
            session.retired.store(true, Ordering::SeqCst);
            session.close();
        }
        *self.databases.write() = kept;
        self.metadata_cache.lock().remove(EXPLORER_KEY);
    }

    /// The explorer's first level. Where the engine lists databases: the connection's own
    /// database, then the added ones, then the server's jobs; elsewhere the catalogue's roots.
    pub fn explorer_roots(&self) -> GgsResult<Vec<MetadataNode>> {
        self.explorer_roots_cancellable(&CancellationToken::none())
    }

    /// [`Session::explorer_roots`] that `cancel` stops (see [`Session::roots_cancellable`]).
    pub fn explorer_roots_cancellable(
        &self,
        cancel: &CancellationToken,
    ) -> GgsResult<Vec<MetadataNode>> {
        let Some(own) = self.default_database().map(str::to_string) else {
            return Ok(self
                .provider
                .explorer_roots(self.roots_cancellable(cancel)?, self.descriptor()));
        };
        if let Some(cached) = self.metadata_cache.lock().get(EXPLORER_KEY) {
            return Ok(cached.clone());
        }
        let dialect = self.dialect();
        let mut roots = vec![MetadataNode::database(
            &own,
            dialect.quote_identifier(&own),
            true,
        )];
        for name in self.tree_databases(cancel)? {
            roots.push(MetadataNode::database(
                &name,
                dialect.quote_identifier(&name),
                false,
            ));
        }
        if self.scope.is_none()
            && let Some(folder) = self.jobs_folder(cancel)?
        {
            roots.push(folder);
        }
        self.metadata_cache
            .lock()
            .insert(EXPLORER_KEY.to_string(), roots.clone());
        Ok(roots)
    }

    /// The session positioned on database `name` of this connection's server, made on first
    /// use (it connects when first used); this session itself for its own database. `None` where
    /// the engine does not list databases, and on a database session (which never makes others).
    pub fn database_session(self: &Arc<Self>, name: &str) -> Option<Arc<Session>> {
        if self.is_own(name) && self.default_database().is_some() {
            return Some(self.clone());
        }
        self.other_database_session(name)
    }

    /// Closes this connection's session of database `name` and keeps it closed until the hold
    /// is dropped (see [`DatabaseHold`]). A session busy with a command or holding a
    /// transaction is left open, never interrupted: the drop then fails with the server's own
    /// "in use" error. `None` where there is no such database session to hold (the
    /// connection's own database, an engine that does not list databases).
    pub fn hold_database_closed(&self, name: &str) -> Option<DatabaseHold> {
        let session = self.other_database_session(name)?;
        session.held.fetch_add(1, Ordering::SeqCst);
        if session.state() == SessionState::Open && !session.in_transaction() && !session.is_busy()
        {
            session.close();
        }
        Some(DatabaseHold { session })
    }

    /// The open database sessions of this connection.
    pub fn database_sessions(&self) -> Vec<Arc<Session>> {
        self.database_sessions.lock().values().cloned().collect()
    }

    /// The session a node of the explorer tree belongs to: the database session of its
    /// database when it lies in a database other than this connection's own, else this one.
    /// Every action started from a node goes to that session, so it runs against the node's
    /// database.
    pub fn for_node(self: &Arc<Self>, node: &MetadataNode) -> Arc<Session> {
        self.owner_of(node).unwrap_or_else(|| self.clone())
    }

    /// The database session owning `node`, `None` when this session reads it itself.
    pub(super) fn owner_of(&self, node: &MetadataNode) -> Option<Arc<Session>> {
        let database = node.database_name()?;
        if self.is_own(database) {
            return None;
        }
        self.other_database_session(database)
    }

    /// Whether `node` is the explorer node of this session's own database.
    pub(super) fn is_own_database_node(&self, node: &MetadataNode) -> bool {
        node.kind == MetadataNodeKind::Database
            && node.database_name().is_some_and(|d| self.is_own(d))
            && self.default_database().is_some()
    }

    /// Puts the catalogue's roots under this session's database node, where the explorer
    /// lists databases: their ids (and so every id below them) start with it.
    pub(super) fn place_under_database(&self, roots: &mut [MetadataNode]) {
        let Some(own) = self.default_database() else {
            return;
        };
        let parent = MetadataNode::database_id(own);
        for node in roots.iter_mut() {
            node.id = format!("{parent}/{}", node.id);
            if node.parent_id.is_none() {
                node.parent_id = Some(parent.clone());
            }
        }
        self.stamp_database(roots);
    }

    /// Marks the nodes a database session read with its database, and with their name
    /// qualified by it (which reaches them from a session positioned anywhere on the server).
    pub(super) fn stamp_database(&self, nodes: &mut [MetadataNode]) {
        let Some(database) = self.scope.as_deref() else {
            return;
        };
        let dialect = self.dialect();
        let prefix = dialect.quote_identifier(database);
        for node in nodes.iter_mut() {
            node.attributes.insert(
                gogosql_abstractions::DATABASE_ATTRIBUTE.to_string(),
                database.to_string(),
            );
            if let Some(name) = &node.qualified_name {
                node.attributes
                    .insert(FULL_NAME_ATTRIBUTE.to_string(), format!("{prefix}.{name}"));
            }
        }
    }

    /// A database session opens when first used, again after it was closed while idle, and
    /// again after an open that failed (a database that could not be reached: Retry tries
    /// anew); never once the session that made it closed. A connection lost under it is
    /// reopened by the session's own rules instead.
    pub(super) fn opens_on_use(&self) -> bool {
        if self.scope.is_none()
            || self.retired.load(Ordering::SeqCst)
            || self.held.load(Ordering::SeqCst) > 0
        {
            return false;
        }
        match self.state() {
            SessionState::Disconnected => true,
            SessionState::Broken => {
                !self.reopen_on_use.load(Ordering::SeqCst)
                    && !self.lost_transaction.load(Ordering::SeqCst)
                    && self
                        .connection
                        .try_lock()
                        .is_some_and(|gate| gate.is_none())
            }
            _ => false,
        }
    }

    /// Closes the database sessions with this session (a disconnect): what runs on them is
    /// cancelled and they never open again.
    pub(super) fn retire_database_sessions(&self) {
        let sessions: Vec<Arc<Session>> = self
            .database_sessions
            .lock()
            .drain()
            .map(|(_, s)| s)
            .collect();
        for session in sessions {
            session.retired.store(true, Ordering::SeqCst);
            session.cancel_running();
            session.close();
        }
    }

    /// Searches the databases added to the explorer as well, after this session's own: hits
    /// carry the ids of their database session's tree, under their database node.
    pub(super) fn find_in_databases(
        &self,
        text: &str,
        limit: usize,
        out: &mut Vec<super::FoundNode>,
        cancel: &CancellationToken,
    ) -> GgsResult<()> {
        if !self.lists_databases() {
            return Ok(());
        }
        for name in self.tree_databases(cancel)? {
            if out.len() >= limit {
                break;
            }
            cancel.check()?;
            let Some(session) = self.other_database_session(&name) else {
                continue;
            };
            match session.find_objects_cancellable(text, limit - out.len(), cancel) {
                Ok(Some(found)) => out.extend(found),
                Ok(None) => {}
                Err(error) if error.is_cancelled() => return Err(error),
                // A database that cannot be read (gone, no access) is skipped: its node shows
                // the error when opened.
                Err(error) => {
                    tracing::info!(
                        session = %self.id,
                        database = %name,
                        %error,
                        "search skipped a database"
                    )
                }
            }
        }
        Ok(())
    }

    fn is_own(&self, database: &str) -> bool {
        self.default_database()
            .is_some_and(|own| own.eq_ignore_ascii_case(database))
    }

    fn other_database_session(&self, name: &str) -> Option<Arc<Session>> {
        if !self.lists_databases() || self.is_own(name) {
            return None;
        }
        let mut sessions = self.database_sessions.lock();
        if let Some(session) = sessions.get(&name.to_lowercase()) {
            return Some(session.clone());
        }
        // Spelt as the tree lists it, whatever the case it was asked with.
        let listed = self
            .databases
            .read()
            .iter()
            .find(|d| d.eq_ignore_ascii_case(name))
            .cloned();
        let name = listed.as_deref().unwrap_or(name);
        let mut descriptor = self.provider.database_descriptor(self.descriptor(), name)?;
        descriptor.display_name =
            super::labels::database_label(&self.descriptor().display_name, name);
        let session = Arc::new(Session::build(
            Arc::clone(&self.provider) as Arc<dyn DatabaseProvider>,
            descriptor,
            Some(name.to_string()),
        ));
        sessions.insert(name.to_lowercase(), session.clone());
        Some(session)
    }

    /// Every database of the server the login can open, sorted by name, the connection's own
    /// included, for the "Databases in the tree" dialog and "Show all databases". `None` where
    /// the engine does not list databases. Blocking: run it from a background task.
    pub fn server_databases(&self, cancel: &CancellationToken) -> GgsResult<Option<Vec<String>>> {
        if !self.lists_databases() {
            return Ok(None);
        }
        let catalog = self.provider.catalog();
        let dialect = self.dialect();
        self.with_reader_cancellable(cancel, |conn| {
            catalog.accessible_databases(conn, dialect.as_ref())
        })
    }
}
