//! The activity monitor's overview: one sample of the server's counters (connections, active
//! sessions, transactions and I/O) read from the engine's statistics views, and the rates
//! worked out between two samples.
//!
//! **Strategy** (GoF): each engine words the sample differently ([`overview_query`]); the
//! sample is read back by [`Counters::from_rows`], which takes both shapes engines answer in —
//! one row with a column per counter, or one `(name, value)` row per counter (MySQL's
//! `SHOW GLOBAL STATUS`).

use crate::admin::Engine;
use std::collections::HashMap;

/// The query reading one sample; `None` where the engine keeps no server statistics (SQLite,
/// DuckDB).
pub fn overview_query(engine: Engine) -> Option<&'static str> {
    Some(match engine {
        Engine::PostgreSql => {
            "SELECT (SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE backend_type = 'client backend') AS connections, \
             (SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE backend_type = 'client backend' AND state = 'active' AND pid <> pg_catalog.pg_backend_pid()) AS active, \
             (SELECT sum(xact_commit + xact_rollback) FROM pg_catalog.pg_stat_database) AS transactions, \
             (SELECT sum(blks_read) FROM pg_catalog.pg_stat_database) AS reads, \
             (SELECT sum(tup_inserted + tup_updated + tup_deleted) FROM pg_catalog.pg_stat_database) AS writes"
        }
        Engine::MySql => {
            "SHOW GLOBAL STATUS WHERE Variable_name IN ('Threads_connected', 'Threads_running', 'Com_commit', 'Com_rollback', 'Innodb_data_reads', 'Innodb_data_writes')"
        }
        Engine::SqlServer => {
            "SELECT (SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE is_user_process = 1) AS connections, \
             (SELECT COUNT(*) FROM sys.dm_exec_requests r JOIN sys.dm_exec_sessions s ON s.session_id = r.session_id WHERE s.is_user_process = 1 AND r.session_id <> @@SPID) AS active, \
             (SELECT SUM(cntr_value) FROM sys.dm_os_performance_counters WHERE RTRIM(counter_name) = 'Transactions/sec' AND RTRIM(instance_name) = '_Total') AS transactions, \
             (SELECT SUM(num_of_reads) FROM sys.dm_io_virtual_file_stats(NULL, NULL)) AS reads, \
             (SELECT SUM(num_of_writes) FROM sys.dm_io_virtual_file_stats(NULL, NULL)) AS writes"
        }
        Engine::Oracle => {
            "SELECT (SELECT COUNT(*) FROM v$session WHERE type = 'USER') AS connections, \
             (SELECT COUNT(*) FROM v$session WHERE type = 'USER' AND status = 'ACTIVE' AND sid <> SYS_CONTEXT('USERENV', 'SID')) AS active, \
             (SELECT SUM(value) FROM v$sysstat WHERE name IN ('user commits', 'user rollbacks')) AS transactions, \
             (SELECT SUM(value) FROM v$sysstat WHERE name = 'physical reads') AS reads, \
             (SELECT SUM(value) FROM v$sysstat WHERE name = 'physical writes') AS writes FROM dual"
        }
        Engine::Sqlite | Engine::DuckDb | Engine::Generic => return None,
    })
}

/// The raw counters of one sample: the connection counts as they are, the others cumulative
/// since the server started.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Counters {
    pub connections: f64,
    pub active: f64,
    pub transactions: f64,
    pub reads: f64,
    pub writes: f64,
}

impl Counters {
    /// Reads a sample from either shape (see the module documentation); `None` when no
    /// counter is found.
    pub fn from_rows(columns: &[String], rows: &[Vec<Option<String>>]) -> Option<Self> {
        let mut values: HashMap<String, f64> = HashMap::new();
        let number = |v: &Option<String>| v.as_deref().and_then(|s| s.trim().parse::<f64>().ok());
        if columns.len() == 2 && rows.len() > 1
            || columns
                .first()
                .is_some_and(|c| c.eq_ignore_ascii_case("variable_name"))
        {
            for row in rows {
                if let (Some(Some(name)), Some(value)) = (row.first(), row.get(1).and_then(number))
                {
                    values.insert(name.to_ascii_lowercase(), value);
                }
            }
        } else if let Some(row) = rows.first() {
            for (column, value) in columns.iter().zip(row) {
                if let Some(v) = number(value) {
                    values.insert(column.to_ascii_lowercase(), v);
                }
            }
        }
        if values.is_empty() {
            return None;
        }
        let get = |names: &[&str]| names.iter().filter_map(|n| values.get(*n)).sum::<f64>();
        let connections = get(&["connections", "threads_connected"]);
        // MySQL's `Threads_running` counts the thread reading it; the other engines' queries
        // leave their own session out already. The sampling session is not activity.
        let running = values
            .get("threads_running")
            .map_or(0.0, |n| (n - 1.0).max(0.0));
        Some(Self {
            connections,
            // MySQL counts its own daemon threads (the event scheduler) in `Threads_running`
            // but not in `Threads_connected`: active sessions never exceed the connections.
            active: (get(&["active"]) + running).min(connections),
            transactions: get(&["transactions", "com_commit", "com_rollback"]),
            reads: get(&["reads", "innodb_data_reads"]),
            writes: get(&["writes", "innodb_data_writes"]),
        })
    }
}

/// One point of the overview charts.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sample {
    pub connections: f32,
    pub active: f32,
    pub transactions_per_second: f32,
    pub reads_per_second: f32,
    pub writes_per_second: f32,
}

impl Sample {
    /// The point between two readings `seconds` apart. A counter that went down (the server
    /// restarted, statistics were reset) counts as zero rather than a negative rate.
    pub fn between(before: &Counters, after: &Counters, seconds: f64) -> Self {
        let rate = |a: f64, b: f64| {
            if seconds <= 0.0 {
                0.0
            } else {
                ((b - a).max(0.0) / seconds) as f32
            }
        };
        Self {
            connections: after.connections as f32,
            active: after.active as f32,
            transactions_per_second: rate(before.transactions, after.transactions),
            reads_per_second: rate(before.reads, after.reads),
            writes_per_second: rate(before.writes, after.writes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn one_row_with_named_columns_is_read() {
        let columns: Vec<String> = ["connections", "active", "transactions", "reads", "writes"]
            .iter()
            .map(|c| c.to_string())
            .collect();
        let c =
            Counters::from_rows(&columns, &[vec![s("7"), s("2"), s("100"), s("5"), None]]).unwrap();
        assert_eq!(c.connections, 7.0);
        assert_eq!(c.transactions, 100.0);
        assert_eq!(c.writes, 0.0);
    }

    #[test]
    fn name_value_rows_are_summed_into_counters() {
        let columns = vec!["Variable_name".to_string(), "Value".to_string()];
        let rows = vec![
            vec![s("Threads_connected"), s("12")],
            vec![s("Threads_running"), s("3")],
            vec![s("Com_commit"), s("40")],
            vec![s("Com_rollback"), s("2")],
            vec![s("Innodb_data_reads"), s("9")],
        ];
        let c = Counters::from_rows(&columns, &rows).unwrap();
        assert_eq!(c.connections, 12.0);
        // The thread reading the status is not counted.
        assert_eq!(c.active, 2.0);
        assert_eq!(c.transactions, 42.0);
        assert_eq!(c.reads, 9.0);
        assert!(Counters::from_rows(&columns, &[]).is_none());
        // The event scheduler runs without being connected.
        let daemon = vec![
            vec![s("Threads_connected"), s("1")],
            vec![s("Threads_running"), s("3")],
        ];
        assert_eq!(Counters::from_rows(&columns, &daemon).unwrap().active, 1.0);
    }

    #[test]
    fn rates_are_per_second_and_never_negative() {
        let a = Counters {
            transactions: 100.0,
            reads: 50.0,
            ..Default::default()
        };
        let b = Counters {
            connections: 4.0,
            transactions: 160.0,
            reads: 10.0,
            ..Default::default()
        };
        let p = Sample::between(&a, &b, 2.0);
        assert_eq!(p.transactions_per_second, 30.0);
        assert_eq!(p.reads_per_second, 0.0);
        assert_eq!(p.connections, 4.0);
        assert_eq!(Sample::between(&a, &b, 0.0).transactions_per_second, 0.0);
    }

    #[test]
    fn only_server_engines_have_an_overview() {
        assert!(overview_query(Engine::Sqlite).is_none());
        assert!(overview_query(Engine::DuckDb).is_none());
        for e in [
            Engine::PostgreSql,
            Engine::MySql,
            Engine::SqlServer,
            Engine::Oracle,
        ] {
            assert!(overview_query(e).is_some());
        }
    }
}
