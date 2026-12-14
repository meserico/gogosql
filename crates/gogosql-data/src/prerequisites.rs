//! What an administration view needs from the server before it can show anything: an
//! extension, a preloaded library, a role or a grant. Each view that depends on such setup has a
//! check query, run before the view opens; a missing piece comes with its remedy, statements the
//! application can run (after the user confirms) and/or the exact commands or configuration to
//! hand to a DBA when it needs a restart or someone else's privileges.
//!
//! The check query returns one row. Each requirement has a column named after its id holding
//! 1/true when it is met; any other column is a value the remedies can quote as `{column}`
//! (the user name, the current `shared_preload_libraries`, the database).

use crate::admin::{AdminView, Engine};
use crate::driver::DriverConnection;
use gogosql_abstractions::{GgsResult, Value};

/// One piece of setup a view needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// The check query's column telling whether it is met.
    pub id: &'static str,
    /// What is needed, in the user's words.
    pub label_key: &'static str,
    /// Statements that put it in place, run on the connection after confirmation; empty when
    /// only a DBA or a restart can do it.
    pub run: Vec<&'static str>,
    /// Commands or configuration to copy (a restart, a package, another account's grant).
    pub manual: Option<&'static str>,
    /// A missing piece that does not stop the view (it shows less without it).
    pub optional: bool,
}

/// The setup a view depends on and the query that checks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewPrerequisites {
    pub check_sql: &'static str,
    pub requirements: Vec<Requirement>,
}

/// A requirement as found on the server, its remedies filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequirementStatus {
    pub id: &'static str,
    pub label_key: &'static str,
    pub met: bool,
    pub optional: bool,
    /// The statements to run, values substituted, joined as a script; empty for none.
    pub run_sql: String,
    pub manual: Option<String>,
}

impl ViewPrerequisites {
    /// Reads the check row: what is met, and the remedies of what is not.
    pub fn evaluate(&self, columns: &[String], row: &[Value]) -> Vec<RequirementStatus> {
        let value = |name: &str| -> Option<String> {
            columns
                .iter()
                .position(|c| c.eq_ignore_ascii_case(name))
                .and_then(|i| row.get(i))
                .and_then(Value::to_invariant_string)
        };
        let fill = |text: &str| -> String {
            let mut out = text.to_string();
            for column in columns {
                let key = format!("{{{}}}", column.to_lowercase());
                if out.contains(&key) {
                    out = out.replace(&key, &value(column).unwrap_or_default());
                }
            }
            out
        };
        self.requirements
            .iter()
            .map(|r| RequirementStatus {
                id: r.id,
                label_key: r.label_key,
                met: value(r.id).is_some_and(|v| is_true(&v)),
                optional: r.optional,
                run_sql: r.run.iter().map(|s| fill(s)).collect::<Vec<_>>().join("\n"),
                manual: r.manual.map(fill),
            })
            .collect()
    }

    /// Runs the check on a connection.
    pub fn check(&self, conn: &mut dyn DriverConnection) -> GgsResult<Vec<RequirementStatus>> {
        let (columns, rows) = conn.query(self.check_sql, &[])?;
        let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
        Ok(self.evaluate(&names, rows.first().map(Vec::as_slice).unwrap_or(&[])))
    }
}

fn is_true(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "t" | "yes" | "y"
    )
}

/// Whether the view can open: every required piece is there.
pub fn ready(statuses: &[RequirementStatus]) -> bool {
    statuses.iter().all(|s| s.met || s.optional)
}

// The library's settings exist only once it is preloaded, and every login can see them, while
// shared_preload_libraries itself is hidden from logins without pg_read_all_settings.
const PG_STAT_STATEMENTS_CHECK: &str = "WITH libs AS (SELECT coalesce((SELECT setting FROM pg_catalog.pg_settings WHERE name = 'shared_preload_libraries'), '') AS v) SELECT \
EXISTS (SELECT 1 FROM pg_catalog.pg_available_extensions WHERE name = 'pg_stat_statements') AS available, \
EXISTS (SELECT 1 FROM pg_catalog.pg_settings WHERE name LIKE 'pg\\_stat\\_statements.%') AS preloaded, \
EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'pg_stat_statements') AS installed, \
(pg_catalog.pg_has_role(current_user, 'pg_read_all_stats', 'MEMBER') OR (SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user)) AS read_all, \
quote_ident(current_user) AS \"user\", \
CASE WHEN libs.v = '' THEN 'pg_stat_statements' ELSE libs.v || ',pg_stat_statements' END AS new_libraries \
FROM libs";

const PGAGENT_CHECK: &str = "SELECT \
EXISTS (SELECT 1 FROM pg_catalog.pg_available_extensions WHERE name = 'pgagent') AS available, \
EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'pgagent') AS installed, \
current_database() AS database, current_user AS \"user\", \
coalesce(inet_server_addr()::text, 'localhost') AS host, current_setting('port') AS port";

// pg_current_logfile() is never called here: PostgreSQL checks EXECUTE on every function of
// a statement before running it, so a login without the grant would fail the whole check.
const PG_LOG_CHECK: &str = "SELECT \
current_setting('logging_collector') = 'on' AS collector, \
(pg_catalog.has_function_privilege('pg_catalog.pg_current_logfile()', 'EXECUTE') AND current_setting('log_destination') ~ '(^|,)\\s*(stderr|csvlog|jsonlog)') AS log_file, \
(pg_catalog.pg_has_role(current_user, 'pg_read_server_files', 'MEMBER') OR (SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user)) AS read_files, \
quote_ident(current_user) AS \"user\"";

const ORACLE_CATALOG_CHECK: &str = "SELECT \
CASE WHEN EXISTS (SELECT 1 FROM session_roles WHERE role IN ('SELECT_CATALOG_ROLE', 'DBA')) \
OR EXISTS (SELECT 1 FROM session_privs WHERE privilege = 'SELECT ANY DICTIONARY') THEN 1 ELSE 0 END AS catalog, \
'\"' || USER || '\"' AS \"user\" FROM dual";

const ORACLE_ALERT_CHECK: &str = "SELECT \
CASE WHEN EXISTS (SELECT 1 FROM all_views WHERE owner = 'SYS' AND view_name = 'V_$DIAG_ALERT_EXT') \
OR EXISTS (SELECT 1 FROM session_privs WHERE privilege = 'SELECT ANY DICTIONARY') THEN 1 ELSE 0 END AS alert, \
'\"' || USER || '\"' AS \"user\" FROM dual";

/// The setup `view` depends on for `engine`; `None` when it needs nothing beyond the login.
pub fn for_view(engine: Engine, view: AdminView) -> Option<ViewPrerequisites> {
    use AdminView::*;
    Some(match (engine, view) {
        (Engine::PostgreSql, ExpensiveQueries) => ViewPrerequisites {
            check_sql: PG_STAT_STATEMENTS_CHECK,
            requirements: vec![
                Requirement {
                    id: "available",
                    label_key: "Prereq_PgStatStatementsAvailable",
                    run: vec![],
                    manual: Some(
                        "# The extension ships with the server's contrib package, e.g.\n\
                         sudo apt install postgresql-contrib      # Debian/Ubuntu\n\
                         sudo dnf install postgresql-contrib      # Fedora/RHEL",
                    ),
                    optional: false,
                },
                Requirement {
                    id: "preloaded",
                    label_key: "Prereq_PgStatStatementsPreload",
                    run: vec![],
                    manual: Some(
                        "-- needs a server restart; as a superuser (keep any library already listed):\n\
                         ALTER SYSTEM SET shared_preload_libraries = '{new_libraries}';\n\
                         -- or in postgresql.conf:\n\
                         shared_preload_libraries = '{new_libraries}'\n\
                         -- then restart PostgreSQL, e.g. sudo systemctl restart postgresql",
                    ),
                    optional: false,
                },
                Requirement {
                    id: "installed",
                    label_key: "Prereq_PgStatStatementsExtension",
                    run: vec!["CREATE EXTENSION IF NOT EXISTS pg_stat_statements;"],
                    manual: None,
                    optional: false,
                },
                Requirement {
                    id: "read_all",
                    label_key: "Prereq_PgReadAllStats",
                    run: vec!["GRANT pg_read_all_stats TO {user};"],
                    manual: Some("-- as a superuser:\nGRANT pg_read_all_stats TO {user};"),
                    optional: true,
                },
            ],
        },
        (Engine::PostgreSql, ScheduledJobs) => ViewPrerequisites {
            check_sql: PGAGENT_CHECK,
            requirements: vec![
                Requirement {
                    id: "available",
                    label_key: "Prereq_PgAgentAvailable",
                    run: vec![],
                    manual: Some(
                        "# Install pgAgent on the database server, e.g.\n\
                         sudo apt install pgagent                 # Debian/Ubuntu\n\
                         sudo dnf install pgagent_16              # PGDG repository on RHEL",
                    ),
                    optional: false,
                },
                Requirement {
                    id: "installed",
                    label_key: "Prereq_PgAgentExtension",
                    run: vec!["CREATE EXTENSION IF NOT EXISTS pgagent;"],
                    manual: Some(
                        "# Jobs run only while the pgAgent daemon is connected:\n\
                         pgagent hostaddr={host} port={port} dbname={database} user={user}",
                    ),
                    optional: false,
                },
            ],
        },
        (Engine::PostgreSql, ServerLog) => ViewPrerequisites {
            check_sql: PG_LOG_CHECK,
            requirements: vec![
                Requirement {
                    id: "collector",
                    label_key: "Prereq_PgLoggingCollector",
                    run: vec![],
                    manual: Some(
                        "-- needs a server restart; as a superuser:\n\
                         ALTER SYSTEM SET logging_collector = on;\n\
                         -- or in postgresql.conf:\n\
                         logging_collector = on\n\
                         -- then restart PostgreSQL",
                    ),
                    optional: false,
                },
                Requirement {
                    id: "log_file",
                    label_key: "Prereq_PgLogFile",
                    run: vec![],
                    manual: Some(
                        "-- as a superuser: write the log to a file, and let this login find it\n\
                         ALTER SYSTEM SET log_destination = 'stderr';\n\
                         SELECT pg_reload_conf();\n\
                         GRANT EXECUTE ON FUNCTION pg_catalog.pg_current_logfile() TO {user};",
                    ),
                    optional: false,
                },
                Requirement {
                    id: "read_files",
                    label_key: "Prereq_PgReadServerFiles",
                    run: vec!["GRANT pg_read_server_files TO {user};"],
                    manual: Some("-- as a superuser:\nGRANT pg_read_server_files TO {user};"),
                    optional: false,
                },
            ],
        },
        (Engine::Oracle, ServerLog) => ViewPrerequisites {
            check_sql: ORACLE_ALERT_CHECK,
            requirements: vec![Requirement {
                id: "alert",
                label_key: "Prereq_OracleAlertLog",
                run: vec!["GRANT SELECT ON SYS.V_$DIAG_ALERT_EXT TO {user}"],
                manual: Some(
                    "-- connected AS SYSDBA:\n\
                     GRANT SELECT ON SYS.V_$DIAG_ALERT_EXT TO {user};",
                ),
                optional: false,
            }],
        },
        (
            Engine::Oracle,
            ServerVariables | DatabaseSizes | Locks | UsersAndRoles | ExpensiveQueries | Waits,
        ) => ViewPrerequisites {
            check_sql: ORACLE_CATALOG_CHECK,
            requirements: vec![Requirement {
                id: "catalog",
                label_key: "Prereq_OracleCatalogRole",
                run: vec!["GRANT SELECT_CATALOG_ROLE TO {user}"],
                manual: Some(
                    "-- as a DBA; the role is active from the next connection:\n\
                     GRANT SELECT_CATALOG_ROLE TO {user};",
                ),
                optional: false,
            }],
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_the_check_row_and_fills_the_remedies() {
        let p = for_view(Engine::PostgreSql, AdminView::ExpensiveQueries).unwrap();
        let columns: Vec<String> = [
            "available",
            "preloaded",
            "installed",
            "read_all",
            "user",
            "new_libraries",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let row = vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(false),
            Value::Text("\"app user\"".into()),
            Value::Text("auto_explain,pg_stat_statements".into()),
        ];
        let s = p.evaluate(&columns, &row);
        assert!(s[0].met && !s[1].met && !s[2].met);
        assert!(!ready(&s));
        assert!(
            s[1].manual
                .as_deref()
                .unwrap()
                .contains("shared_preload_libraries = 'auto_explain,pg_stat_statements'")
        );
        assert_eq!(
            s[2].run_sql,
            "CREATE EXTENSION IF NOT EXISTS pg_stat_statements;"
        );
        assert_eq!(s[3].run_sql, "GRANT pg_read_all_stats TO \"app user\";");
        assert!(s[3].optional);

        let all = vec![Value::Int(1); 4];
        assert!(ready(&p.evaluate(&columns[..4], &all)));
    }

    #[test]
    fn only_server_setup_views_have_prerequisites() {
        assert!(for_view(Engine::PostgreSql, AdminView::Locks).is_none());
        assert!(for_view(Engine::Oracle, AdminView::ServerLog).is_some());
        assert!(for_view(Engine::Oracle, AdminView::UsersAndRoles).is_some());
        assert!(for_view(Engine::Oracle, AdminView::ScheduledJobs).is_none());
        assert!(for_view(Engine::MySql, AdminView::ExpensiveQueries).is_none());
    }
}
