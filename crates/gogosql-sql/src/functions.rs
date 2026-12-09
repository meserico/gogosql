//! The one table of functions that do more than compute a value: they run SQL from a string,
//! read or write server files, change the server or the session, or write data when merely
//! selected. The MCP guard turns an entry into the powers a call needs; the read-only check
//! refuses every call whose entry writes. Keeping one table is what stops the two readers from
//! drifting apart.

use crate::mcp_guard::McpEngine;
use gogosql_abstractions::{McpPower as P, McpPowers};

/// What calling a special function does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Runs SQL built from a string, or reaches another server: anything may happen.
    Dynamic,
    /// Needs these powers.
    Needs(&'static [P]),
}

impl Effect {
    /// Whether the call may change data, the server or files: refused on a read-only connection.
    pub fn writes(self) -> bool {
        match self {
            Self::Dynamic => true,
            Self::Needs(powers) => McpPowers::of(powers).can_write(),
        }
    }
}

/// Packages (Oracle) whose every routine runs SQL from a string or reaches files and networks.
const DYNAMIC_PACKAGES: &[&str] = &[
    "DBMS_SQL",
    "DBMS_SCHEDULER",
    "DBMS_JOB",
    "DBMS_XMLGEN",
    "DBMS_XMLQUERY",
    "DBMS_XMLSTORE",
    "DBMS_JAVA",
    "DBMS_PIPE",
    "DBMS_LOB",
    "UTL_FILE",
    "UTL_HTTP",
    "UTL_TCP",
    "UTL_SMTP",
    "UTL_MAIL",
    "UTL_INADDR",
];

/// The effect of calling the routine named by `parts` (upper-case, unquoted, schema first) on
/// `engine`; `None` for an ordinary function.
pub(crate) fn special(engine: McpEngine, parts: &[String]) -> Option<Effect> {
    use Effect::*;
    let bare = parts.last().map_or("", String::as_str);
    let package = parts
        .len()
        .checked_sub(2)
        .and_then(|k| parts.get(k))
        .map_or("", String::as_str);
    let duck = matches!(
        engine,
        McpEngine::DuckDb | McpEngine::Odbc | McpEngine::Other
    );
    let effect = match bare {
        "PG_TERMINATE_BACKEND" | "PG_CANCEL_BACKEND" => {
            Needs(&[P::Sessions, P::PgTerminateBackend])
        }
        // Sequences and transaction ids write; NOTIFY's function form queues a message (the
        // NOTIFY statement needs UPDATE too); a logical message is written to the WAL.
        "NEXTVAL"
        | "SETVAL"
        | "TXID_CURRENT"
        | "PG_CURRENT_XACT_ID"
        | "PG_NOTIFY"
        | "PG_LOGICAL_EMIT_MESSAGE" => Needs(&[P::Update]),
        // Statistics resets and index upkeep change server state even in a read-only
        // transaction.
        "PG_STAT_RESET"
        | "PG_STAT_RESET_SHARED"
        | "PG_STAT_RESET_SINGLE_TABLE_COUNTERS"
        | "PG_STAT_RESET_SINGLE_FUNCTION_COUNTERS"
        | "PG_STAT_RESET_SLRU"
        | "PG_STAT_RESET_REPLICATION_SLOT"
        | "PG_STAT_RESET_SUBSCRIPTION_STATS"
        | "PG_STAT_STATEMENTS_RESET"
        | "BRIN_SUMMARIZE_NEW_VALUES"
        | "BRIN_SUMMARIZE_RANGE"
        | "BRIN_DESUMMARIZE_RANGE"
        | "GIN_CLEAN_PENDING_LIST" => Needs(&[P::Maintenance]),
        "PG_IMPORT_SYSTEM_COLLATIONS" => Needs(&[P::Create]),
        "PG_BACKUP_START" | "PG_BACKUP_STOP" | "PG_START_BACKUP" | "PG_STOP_BACKUP" => {
            Needs(&[P::BackupRestore])
        }
        "DBLINK"
        | "DBLINK_EXEC"
        | "DBLINK_SEND_QUERY"
        | "DBLINK_OPEN"
        | "DBLINK_FETCH"
        | "DBLINK_CONNECT"
        | "DBLINK_CONNECT_U"
        | "QUERY_TO_XML"
        | "QUERY_TO_XML_AND_XMLSCHEMA"
        | "QUERY_TO_XMLSCHEMA"
        | "CURSOR_TO_XML"
        | "QUERY"
        | "QUERY_TABLE"
        | "OPENQUERY"
        | "LOAD_EXTENSION"
        | "POSTGRES_SCAN"
        | "POSTGRES_QUERY"
        | "POSTGRES_EXECUTE"
        | "MYSQL_QUERY"
        | "MYSQL_EXECUTE"
        | "SYS_EXEC"
        | "SYS_EVAL" => Dynamic,
        "PG_RELOAD_CONF"
        | "SET_CONFIG"
        | "PG_ROTATE_LOGFILE"
        | "PG_SWITCH_WAL"
        | "PG_PROMOTE"
        | "PG_CREATE_RESTORE_POINT"
        | "PG_CREATE_LOGICAL_REPLICATION_SLOT"
        | "PG_CREATE_PHYSICAL_REPLICATION_SLOT"
        | "PG_DROP_REPLICATION_SLOT"
        | "PG_LOGICAL_SLOT_GET_CHANGES"
        | "PG_LOGICAL_SLOT_GET_BINARY_CHANGES"
        | "PG_REPLICATION_SLOT_ADVANCE"
        | "PG_REPLICATION_ORIGIN_CREATE"
        | "PG_REPLICATION_ORIGIN_DROP"
        | "PG_REPLICATION_ORIGIN_ADVANCE"
        | "PG_REPLICATION_ORIGIN_SESSION_SETUP"
        | "PG_COPY_LOGICAL_REPLICATION_SLOT"
        | "PG_COPY_PHYSICAL_REPLICATION_SLOT"
        | "PG_WAL_REPLAY_PAUSE"
        | "PG_WAL_REPLAY_RESUME"
        | "PG_LOG_BACKEND_MEMORY_CONTEXTS"
        | "PG_LOG_STANDBY_SNAPSHOT" => Needs(&[P::ServerConfig]),
        "PG_READ_FILE"
        | "PG_READ_BINARY_FILE"
        | "PG_LS_DIR"
        | "PG_STAT_FILE"
        | "PG_LS_LOGDIR"
        | "PG_LS_WALDIR"
        | "PG_LS_TMPDIR"
        | "PG_LS_ARCHIVE_STATUSDIR"
        | "PG_LS_LOGICALSNAPDIR"
        | "PG_LS_LOGICALMAPDIR"
        | "PG_LS_REPLSLOTDIR"
        | "LO_EXPORT"
        | "LOAD_FILE"
        | "READFILE"
        // SQLite's fileio extension: the table-valued function listing a directory.
        | "FSDIR"
        | "OPENROWSET"
        | "OPENDATASOURCE"
        | "FN_GET_AUDIT_FILE"
        | "FN_XE_FILE_TARGET_READ_FILE"
        | "FN_TRACE_GETTABLE" => Needs(&[P::Files]),
        "PG_FILE_WRITE" | "PG_FILE_UNLINK" | "PG_FILE_RENAME" | "PG_FILE_SYNC" | "WRITEFILE" => {
            Needs(&[P::Files, P::Update])
        }
        "LO_IMPORT" => Needs(&[P::Files, P::Insert]),
        "LO_CREATE" | "LO_CREAT" | "LO_FROM_BYTEA" => Needs(&[P::Insert]),
        "LO_PUT" | "LOWRITE" | "LO_TRUNCATE" | "LO_TRUNCATE64" => Needs(&[P::Update]),
        "LO_UNLINK" => Needs(&[P::Delete]),
        "READ_CSV"
        | "READ_CSV_AUTO"
        | "READ_PARQUET"
        | "PARQUET_SCAN"
        | "PARQUET_METADATA"
        | "PARQUET_SCHEMA"
        | "PARQUET_FILE_METADATA"
        | "PARQUET_KV_METADATA"
        | "READ_JSON"
        | "READ_JSON_AUTO"
        | "READ_JSON_OBJECTS"
        | "READ_JSON_OBJECTS_AUTO"
        | "READ_NDJSON"
        | "READ_NDJSON_AUTO"
        | "READ_NDJSON_OBJECTS"
        | "READ_TEXT"
        | "READ_BLOB"
        | "READ_XLSX"
        | "GLOB"
        | "SNIFF_CSV"
        | "SQLITE_SCAN"
        | "SQLITE_ATTACH"
        | "ST_READ"
        | "ST_READ_META"
        | "ST_READOSM"
        | "ST_READSHP"
        | "DELTA_SCAN"
        | "ICEBERG_SCAN"
        | "ICEBERG_METADATA"
        | "ICEBERG_SNAPSHOTS"
            if duck =>
        {
            Needs(&[P::Files])
        }
        "PG_ADVISORY_LOCK"
        | "PG_ADVISORY_XACT_LOCK"
        | "PG_ADVISORY_LOCK_SHARED"
        | "PG_ADVISORY_XACT_LOCK_SHARED"
        | "PG_TRY_ADVISORY_LOCK"
        | "PG_TRY_ADVISORY_XACT_LOCK"
        | "PG_ADVISORY_UNLOCK"
        | "PG_ADVISORY_UNLOCK_ALL"
        | "GET_LOCK"
        | "RELEASE_LOCK"
        | "RELEASE_ALL_LOCKS" => Needs(&[P::Transactions]),
        _ if DYNAMIC_PACKAGES.contains(&package) => Dynamic,
        _ => return None,
    };
    Some(effect)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit cycle 32: the file readers of DuckDB spatial and SQLite fileio need Files.
    #[test]
    fn spatial_and_fileio_readers_need_files() {
        for (engine, name) in [
            (McpEngine::DuckDb, "ST_READOSM"),
            (McpEngine::DuckDb, "ST_READSHP"),
            (McpEngine::Sqlite, "FSDIR"),
        ] {
            assert_eq!(
                special(engine, &[name.to_string()]),
                Some(Effect::Needs(&[P::Files])),
                "{name}"
            );
        }
    }

    fn parts(name: &str) -> Vec<String> {
        name.split('.').map(str::to_string).collect()
    }

    #[test]
    fn one_table_serves_both_readers() {
        let pg = McpEngine::PostgreSql;
        assert_eq!(
            special(pg, &parts("PG_FILE_WRITE")),
            Some(Effect::Needs(&[P::Files, P::Update]))
        );
        assert!(special(pg, &parts("PG_FILE_WRITE")).unwrap().writes());
        assert!(!special(pg, &parts("NEXTVAL")).is_none());
        assert_eq!(
            special(McpEngine::Oracle, &parts("SYS.DBMS_XMLGEN.GETXML")),
            Some(Effect::Dynamic)
        );
        assert_eq!(
            special(McpEngine::DuckDb, &parts("READ_NDJSON_AUTO")),
            Some(Effect::Needs(&[P::Files]))
        );
        // A DuckDB file reader is an ordinary name elsewhere.
        assert_eq!(special(pg, &parts("READ_TEXT")), None);
        assert_eq!(special(pg, &parts("UPPER")), None);
        // Session- and server-level functions found by audit cycle 13.
        for (name, power) in [
            ("PG_STAT_RESET", P::Maintenance),
            ("PG_STAT_RESET_SHARED", P::Maintenance),
            ("PG_STAT_RESET_SINGLE_TABLE_COUNTERS", P::Maintenance),
            ("BRIN_SUMMARIZE_NEW_VALUES", P::Maintenance),
            ("GIN_CLEAN_PENDING_LIST", P::Maintenance),
            ("PG_IMPORT_SYSTEM_COLLATIONS", P::Create),
            ("PG_LOGICAL_EMIT_MESSAGE", P::Update),
            ("PG_NOTIFY", P::Update),
        ] {
            let effect = special(pg, &parts(name)).expect(name);
            assert!(effect.writes(), "{name}");
            assert!(
                matches!(effect, Effect::Needs(p) if p.contains(&power)),
                "{name}"
            );
        }
    }
}
