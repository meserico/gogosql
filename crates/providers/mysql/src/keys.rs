//! How many columns each table's primary key has, for the grid's rule that part of a
//! composite key is no key (`gogosql_data::identity::incomplete_keys`).
//!
//! The protocol marks each key column of a result (`PRI_KEY_FLAG`) but never says how many the
//! key has, and the connection is busy with the result while it is described. The size is read
//! from a side connection, as `KILL QUERY` is, once per table: **Proxy** (GoF) over
//! `information_schema`, with a bounded cache.

use gogosql_data::DriverColumn;
use mysql::prelude::Queryable;
use mysql::{Conn, Opts};
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Tables remembered before the cache starts again.
const CACHE_LIMIT: usize = 1024;

/// How long a size is trusted: another session may change a table's key at any time. This
/// session's own DDL forgets every size at once ([`KeySizes::forget`]).
const SIZE_LIFETIME: Duration = Duration::from_secs(300);

/// How long a refused side connection is remembered before the next attempt, so an account
/// limited to one connection is not logged into again (and refused again) on every result.
const RETRY_AFTER: Duration = Duration::from_secs(60);

type TableKey = (String, String);

/// A table's key size (`None` when it has none or it could not be read) and when it was read.
type CachedSize = (Option<usize>, Instant);

/// How long the side connection may stay idle before it is closed, so a session does not hold
/// a second server connection (one of the account's `max_user_connections`) for its whole life.
const IDLE_CLOSE: Duration = Duration::from_secs(60);

/// The side connection: opened when first needed and closed after [`IDLE_CLOSE`] without a
/// lookup; the time of its last use and of its last refusal.
#[derive(Default)]
struct Side {
    conn: Option<Conn>,
    used_at: Option<Instant>,
    refused_at: Option<Instant>,
}

/// How long until a connection last used at `used_at` has been idle for `idle`; `None` when it
/// should be closed now (or there is no connection open).
fn idle_left(open: bool, used_at: Option<Instant>, idle: Duration) -> Option<Duration> {
    if !open {
        return None;
    }
    idle.checked_sub(used_at?.elapsed())
        .filter(|d| !d.is_zero())
}

/// Closes the side connection once it has been idle for [`IDLE_CLOSE`]: a thread that sleeps
/// until the deadline, started when the connection opens and ending with it (or with the
/// session, which owns the only strong reference).
fn spawn_idle_closer(side: std::sync::Weak<Mutex<Side>>) {
    let spawned = std::thread::Builder::new()
        .name("gogosql-mysql-keys-idle".into())
        .spawn(move || {
            let mut wait = IDLE_CLOSE;
            loop {
                std::thread::sleep(wait);
                let Some(side) = side.upgrade() else {
                    return;
                };
                let mut side = side.lock();
                match idle_left(side.conn.is_some(), side.used_at, IDLE_CLOSE) {
                    Some(left) => wait = left,
                    None => {
                        // Closed under the lock, so no lookup is using it.
                        side.conn = None;
                        return;
                    }
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "MySQL key size idle closer not started");
    }
}

/// Key sizes per (schema, table), shared by the connection's commands.
#[derive(Clone)]
pub(crate) struct KeySizes {
    opts: Opts,
    cache: Arc<Mutex<HashMap<TableKey, CachedSize>>>,
    side: Arc<Mutex<Side>>,
}

impl KeySizes {
    pub(crate) fn new(opts: Opts) -> Self {
        Self {
            opts,
            cache: Arc::default(),
            side: Arc::default(),
        }
    }

    /// Sets `key_columns` on every key column of `columns`. A table whose size cannot be read
    /// (a temporary table the side connection does not see, a refused connection) keeps
    /// `None`, the driver's flag alone.
    pub(crate) fn fill(&self, columns: &mut [DriverColumn]) {
        let tables: BTreeSet<TableKey> = columns
            .iter()
            .filter_map(|c| c.origin.as_ref())
            .filter(|o| o.is_key)
            .filter_map(|o| Some((o.schema.clone()?, o.table.clone())))
            .collect();
        if tables.is_empty() {
            return;
        }
        let missing: Vec<TableKey> = {
            let cache = self.cache.lock();
            tables
                .into_iter()
                .filter(|t| {
                    cache
                        .get(t)
                        .is_none_or(|(_, read_at)| read_at.elapsed() >= SIZE_LIFETIME)
                })
                .collect()
        };
        if !missing.is_empty() {
            // The lookups run outside the cache lock: a slow login never holds up the other
            // commands' results.
            let found = self.look_up(&missing);
            let mut cache = self.cache.lock();
            if cache.len() + found.len() > CACHE_LIMIT {
                cache.clear();
            }
            let now = Instant::now();
            cache.extend(found.into_iter().map(|(table, size)| (table, (size, now))));
        }
        let cache = self.cache.lock();
        for origin in columns.iter_mut().filter_map(|c| c.origin.as_mut()) {
            if !origin.is_key {
                continue;
            }
            if let Some(schema) = &origin.schema {
                origin.key_columns = cache
                    .get(&(schema.clone(), origin.table.clone()))
                    .and_then(|(size, _)| *size);
            }
        }
    }

    /// Forgets every size: this session ran DDL, which may have changed a key.
    pub(crate) fn forget(&self) {
        self.cache.lock().clear();
    }

    /// Reads the key size of each table on the side connection, opening it when needed. A
    /// refused connection returns nothing (the tables stay unknown and are asked again later)
    /// and is not retried for [`RETRY_AFTER`].
    fn look_up(&self, missing: &[TableKey]) -> Vec<(TableKey, Option<usize>)> {
        let mut side = self.side.lock();
        if side.conn.is_none() {
            if side.refused_at.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
                return Vec::new();
            }
            match Conn::new(self.opts.clone()) {
                Ok(conn) => {
                    side.conn = Some(conn);
                    side.used_at = Some(Instant::now());
                    side.refused_at = None;
                    spawn_idle_closer(Arc::downgrade(&self.side));
                }
                Err(error) => {
                    tracing::warn!(%error, "MySQL key size connection failed");
                    side.refused_at = Some(Instant::now());
                    return Vec::new();
                }
            }
        }
        let Some(conn) = side.conn.as_mut() else {
            return Vec::new();
        };
        let mut found = Vec::with_capacity(missing.len());
        for (schema, table) in missing {
            let size = match conn.exec_first::<u64, _, _>(
                "SELECT COUNT(*) FROM information_schema.key_column_usage \
                 WHERE constraint_name = 'PRIMARY' AND table_schema = ? \
                 AND table_name = ?",
                (schema.as_str(), table.as_str()),
            ) {
                Ok(count) => count
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n > 0),
                // The server refused this one lookup: the table stays without a size.
                Err(mysql::Error::MySqlError(_)) => None,
                Err(error) => {
                    // A side connection that broke (the server closed it while idle) is opened
                    // again next time; this table stays unknown until then.
                    tracing::warn!(%error, "MySQL key size lookup failed");
                    side.conn = None;
                    return found;
                }
            };
            found.push(((schema.clone(), table.clone()), size));
        }
        side.used_at = Some(Instant::now());
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_clears_every_size() {
        let keys = KeySizes::new(Opts::default());
        keys.cache
            .lock()
            .insert(("db".into(), "t".into()), (Some(2), Instant::now()));
        keys.forget();
        assert!(keys.cache.lock().is_empty());
    }

    #[test]
    fn the_side_connection_is_closed_only_after_being_idle() {
        let now = Some(Instant::now());
        // Just used: it waits about the whole idle time.
        let left = idle_left(true, now, IDLE_CLOSE).unwrap();
        assert!(left > IDLE_CLOSE - Duration::from_secs(5));
        // Idle for longer than the limit: closed now.
        let old = Instant::now().checked_sub(Duration::from_secs(61));
        if old.is_some() {
            assert_eq!(idle_left(true, old, IDLE_CLOSE), None);
        }
        // No connection open: nothing to close.
        assert_eq!(idle_left(false, now, IDLE_CLOSE), None);
    }
}
