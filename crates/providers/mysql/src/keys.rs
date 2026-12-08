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
use std::collections::HashMap;
use std::sync::Arc;

/// Tables remembered before the cache starts again.
const CACHE_LIMIT: usize = 1024;

type TableKey = (String, String);

/// Key sizes per (schema, table), shared by the connection's commands.
#[derive(Clone)]
pub(crate) struct KeySizes {
    opts: Opts,
    cache: Arc<Mutex<HashMap<TableKey, Option<usize>>>>,
}

impl KeySizes {
    pub(crate) fn new(opts: Opts) -> Self {
        Self {
            opts,
            cache: Arc::default(),
        }
    }

    /// Sets `key_columns` on every key column of `columns`. A table whose size cannot be read
    /// (a temporary table the side connection does not see, a refused connection) keeps
    /// `None`, the driver's flag alone.
    pub(crate) fn fill(&self, columns: &mut [DriverColumn]) {
        let tables: Vec<TableKey> = columns
            .iter()
            .filter_map(|c| c.origin.as_ref())
            .filter(|o| o.is_key)
            .filter_map(|o| Some((o.schema.clone()?, o.table.clone())))
            .collect();
        if tables.is_empty() {
            return;
        }
        let mut cache = self.cache.lock();
        let missing: Vec<&TableKey> = tables.iter().filter(|t| !cache.contains_key(*t)).collect();
        if !missing.is_empty() {
            if cache.len() + missing.len() > CACHE_LIMIT {
                cache.clear();
            }
            match Conn::new(self.opts.clone()) {
                Ok(mut side) => {
                    for (schema, table) in missing {
                        let size = side
                            .exec_first::<u64, _, _>(
                                "SELECT COUNT(*) FROM information_schema.key_column_usage \
                                 WHERE constraint_name = 'PRIMARY' AND table_schema = ? \
                                 AND table_name = ?",
                                (schema.as_str(), table.as_str()),
                            )
                            .ok()
                            .flatten()
                            .and_then(|n| usize::try_from(n).ok())
                            .filter(|n| *n > 0);
                        cache.insert((schema.clone(), table.clone()), size);
                    }
                }
                Err(error) => tracing::warn!(%error, "MySQL key size connection failed"),
            }
        }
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
}
