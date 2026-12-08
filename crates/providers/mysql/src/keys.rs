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

/// How long a refused side connection is remembered before the next attempt, so an account
/// limited to one connection is not logged into again (and refused again) on every result.
const RETRY_AFTER: Duration = Duration::from_secs(60);

type TableKey = (String, String);

/// The side connection: opened once when first needed, and the time of its last refusal.
#[derive(Default)]
struct Side {
    conn: Option<Conn>,
    refused_at: Option<Instant>,
}

/// Key sizes per (schema, table), shared by the connection's commands.
#[derive(Clone)]
pub(crate) struct KeySizes {
    opts: Opts,
    cache: Arc<Mutex<HashMap<TableKey, Option<usize>>>>,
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
                .filter(|t| !cache.contains_key(t))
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
            cache.extend(found);
        }
        let cache = self.cache.lock();
        for origin in columns.iter_mut().filter_map(|c| c.origin.as_mut()) {
            if !origin.is_key {
                continue;
            }
            if let Some(schema) = &origin.schema {
                origin.key_columns = cache
                    .get(&(schema.clone(), origin.table.clone()))
                    .copied()
                    .flatten();
            }
        }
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
                    side.refused_at = None;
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
        found
    }
}
