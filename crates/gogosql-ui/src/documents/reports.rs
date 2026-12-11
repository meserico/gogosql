//! Reports: health
//! reports per engine — sizes, unused indexes, blocking, waits, top queries, SQL Server's
//! Query Store — and the user's own reports (a query shown as a grid, a chart or one value),
//! plus the saved dashboards.

use super::{Document, DocumentId, DocumentStatus};
use crate::i18n::t;
use crate::i18n::tf;
use crate::icons;
use crate::results::chart::{self, ChartState};
use crate::results::grid::{GridEvent, ResultGrid};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workbench::param_prompt::{ParamPrompt, PromptAction};
use crate::workbench::{self, Engine, StudioCommand, prefs, query};
use egui::{Id, RichText, Ui};
use gogosql_abstractions::{ResultSet, StatementResult};
use gogosql_data::Session;
use gogosql_sql::directives::ChartDirective;
use gogosql_sql::params;
use std::sync::Arc;

/// The rows a report reads before "Load more".
const REPORT_ROWS: usize = 10_000;

/// A report: a title, a folder, SQL and how to show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// The stable identity: the localization key of a built-in report, the name of a user's
    /// own. Selection and the remembered parameter values are keyed by it, never by the
    /// translated title.
    pub id: String,
    /// The title shown (translated for a built-in report).
    pub name: String,
    pub folder: String,
    pub sql: String,
    pub view: String,
    pub chart: String,
    pub user: bool,
}

/// A built-in report: its title and folder are localization keys.
fn builtin(name_key: &str, folder_key: &str, sql: &str, view: &str, chart: &str) -> Report {
    Report {
        id: name_key.into(),
        name: t(name_key).to_string(),
        folder: t(folder_key).to_string(),
        sql: sql.into(),
        view: view.into(),
        chart: chart.into(),
        user: false,
    }
}

/// The health reports of an engine.
pub fn health_reports(engine: Engine) -> Vec<Report> {
    match engine {
        Engine::PostgreSql => vec![
            builtin(
                "Reports_Builtin_DatabaseSizes",
                "Reports_Folder_Storage",
                "SELECT datname AS database, pg_database_size(datname) AS bytes, pg_size_pretty(pg_database_size(datname)) AS size FROM pg_database WHERE NOT datistemplate ORDER BY 2 DESC",
                "chart",
                "bar x=database y=bytes",
            ),
            builtin(
                "Reports_Builtin_LargestTables",
                "Reports_Folder_Storage",
                "SELECT schemaname || '.' || relname AS table_name, pg_total_relation_size(relid) AS total_bytes, pg_size_pretty(pg_total_relation_size(relid)) AS total, pg_size_pretty(pg_relation_size(relid)) AS data, n_live_tup AS live_rows, n_dead_tup AS dead_rows FROM pg_stat_user_tables ORDER BY 2 DESC LIMIT 50",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_UnusedIndexes",
                "Reports_Folder_Indexes",
                "SELECT s.schemaname, s.relname AS table_name, s.indexrelname AS index_name, s.idx_scan, pg_size_pretty(pg_relation_size(s.indexrelid)) AS size FROM pg_stat_user_indexes s JOIN pg_index i ON i.indexrelid = s.indexrelid WHERE s.idx_scan = 0 AND NOT i.indisunique ORDER BY pg_relation_size(s.indexrelid) DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_CacheHitRatio",
                "Reports_Folder_Performance",
                "SELECT datname AS database, round(100.0 * blks_hit / nullif(blks_hit + blks_read, 0), 2) AS hit_percent FROM pg_stat_database WHERE datname IS NOT NULL ORDER BY 1",
                "chart",
                "bar x=database y=hit_percent",
            ),
            builtin(
                "Reports_Builtin_LongRunningQueries",
                "Reports_Folder_Activity",
                "SELECT pid, usename, state, now() - query_start AS running_for, wait_event_type, wait_event, left(query, 200) AS query FROM pg_stat_activity WHERE state <> 'idle' AND pid <> pg_backend_pid() ORDER BY query_start",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_BlockingLocks",
                "Reports_Folder_Activity",
                "SELECT blocked.pid AS blocked_pid, blocked.usename AS blocked_user, blocking.pid AS blocking_pid, blocking.usename AS blocking_user, left(blocked.query, 120) AS blocked_query, left(blocking.query, 120) AS blocking_query FROM pg_stat_activity blocked JOIN pg_stat_activity blocking ON blocking.pid = ANY(pg_blocking_pids(blocked.pid))",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_TablesNeedingVacuum",
                "Reports_Folder_Maintenance",
                "SELECT schemaname || '.' || relname AS table_name, n_dead_tup, n_live_tup, round(100.0 * n_dead_tup / nullif(n_live_tup + n_dead_tup, 0), 1) AS dead_percent, last_autovacuum, last_autoanalyze FROM pg_stat_user_tables WHERE n_dead_tup > 0 ORDER BY n_dead_tup DESC LIMIT 50",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_TopStatementsPgStatStatements",
                "Reports_Folder_Performance",
                "SELECT left(query, 200) AS query, calls, round(total_exec_time::numeric, 1) AS total_ms, round(mean_exec_time::numeric, 2) AS mean_ms, rows FROM pg_stat_statements ORDER BY total_exec_time DESC LIMIT 50",
                "grid",
                "",
            ),
        ],
        Engine::SqlServer => vec![
            builtin(
                "Reports_Builtin_DatabaseSizes",
                "Reports_Folder_Storage",
                "SELECT DB_NAME(database_id) AS [database], SUM(CAST(size AS bigint)) * 8 / 1024 AS size_mb FROM sys.master_files GROUP BY database_id ORDER BY 2 DESC",
                "chart",
                "bar x=database y=size_mb",
            ),
            builtin(
                "Reports_Builtin_LargestTables",
                "Reports_Folder_Storage",
                "SELECT TOP 50 s.name + '.' + t.name AS table_name, SUM(p.rows) AS row_count, SUM(a.total_pages) * 8 / 1024 AS total_mb FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id JOIN sys.indexes i ON i.object_id = t.object_id JOIN sys.partitions p ON p.object_id = i.object_id AND p.index_id = i.index_id JOIN sys.allocation_units a ON a.container_id = p.partition_id GROUP BY s.name, t.name ORDER BY total_mb DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_TopQueriesByCPU",
                "Reports_Folder_Performance",
                "SELECT TOP 50 qs.total_worker_time / 1000 AS total_cpu_ms, qs.execution_count, qs.total_elapsed_time / 1000 AS total_elapsed_ms, SUBSTRING(st.text, 1, 300) AS query_text FROM sys.dm_exec_query_stats qs CROSS APPLY sys.dm_exec_sql_text(qs.sql_handle) st ORDER BY qs.total_worker_time DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_MissingIndexes",
                "Reports_Folder_Indexes",
                "SELECT TOP 50 d.statement AS table_name, d.equality_columns, d.inequality_columns, d.included_columns, s.user_seeks, s.avg_user_impact FROM sys.dm_db_missing_index_details d JOIN sys.dm_db_missing_index_groups g ON g.index_handle = d.index_handle JOIN sys.dm_db_missing_index_group_stats s ON s.group_handle = g.index_group_handle ORDER BY s.user_seeks * s.avg_user_impact DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_UnusedIndexes",
                "Reports_Folder_Indexes",
                "SELECT OBJECT_SCHEMA_NAME(i.object_id) + '.' + OBJECT_NAME(i.object_id) AS table_name, i.name AS index_name, us.user_seeks, us.user_scans, us.user_lookups, us.user_updates FROM sys.indexes i LEFT JOIN sys.dm_db_index_usage_stats us ON us.object_id = i.object_id AND us.index_id = i.index_id AND us.database_id = DB_ID() WHERE OBJECTPROPERTY(i.object_id, 'IsUserTable') = 1 AND i.type_desc = 'NONCLUSTERED' AND i.is_unique = 0 AND ISNULL(us.user_seeks + us.user_scans + us.user_lookups, 0) = 0 ORDER BY us.user_updates DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_Waits",
                "Reports_Folder_Performance",
                "SELECT TOP 20 wait_type, wait_time_ms, waiting_tasks_count FROM sys.dm_os_wait_stats WHERE wait_type NOT LIKE 'SLEEP%' AND wait_type NOT LIKE 'BROKER%' AND wait_type NOT LIKE 'XE%' ORDER BY wait_time_ms DESC",
                "chart",
                "bar x=wait_type y=wait_time_ms",
            ),
            builtin(
                "Reports_Builtin_Blocking",
                "Reports_Folder_Activity",
                "SELECT r.session_id, r.blocking_session_id, r.wait_type, r.wait_time, r.status, SUBSTRING(t.text, 1, 300) AS query_text FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t WHERE r.blocking_session_id <> 0",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_IndexFragmentation",
                "Reports_Folder_Maintenance",
                "SELECT TOP 50 OBJECT_SCHEMA_NAME(ps.object_id) + '.' + OBJECT_NAME(ps.object_id) AS table_name, i.name AS index_name, ps.avg_fragmentation_in_percent, ps.page_count FROM sys.dm_db_index_physical_stats(DB_ID(), NULL, NULL, NULL, 'LIMITED') ps JOIN sys.indexes i ON i.object_id = ps.object_id AND i.index_id = ps.index_id WHERE ps.page_count > 100 ORDER BY ps.avg_fragmentation_in_percent DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_QueryStoreTopDuration",
                "Reports_Folder_QueryStore",
                "SELECT TOP 50 q.query_id, SUBSTRING(qt.query_sql_text, 1, 300) AS query_text, SUM(rs.count_executions) AS executions, CAST(SUM(rs.avg_duration * rs.count_executions) / 1000.0 AS decimal(18,1)) AS total_duration_ms, CAST(MAX(rs.max_duration) / 1000.0 AS decimal(18,1)) AS max_duration_ms, COUNT(DISTINCT p.plan_id) AS plans FROM sys.query_store_query q JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id JOIN sys.query_store_plan p ON p.query_id = q.query_id JOIN sys.query_store_runtime_stats rs ON rs.plan_id = p.plan_id GROUP BY q.query_id, qt.query_sql_text ORDER BY total_duration_ms DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_QueryStoreRegressedQueries",
                "Reports_Folder_QueryStore",
                "WITH s AS (SELECT p.query_id, p.plan_id, AVG(rs.avg_duration) AS avg_duration, MAX(rs.last_execution_time) AS last_run FROM sys.query_store_plan p JOIN sys.query_store_runtime_stats rs ON rs.plan_id = p.plan_id GROUP BY p.query_id, p.plan_id) SELECT TOP 50 a.query_id, SUBSTRING(qt.query_sql_text, 1, 300) AS query_text, CAST(MIN(a.avg_duration) / 1000.0 AS decimal(18,2)) AS best_plan_ms, CAST(MAX(a.avg_duration) / 1000.0 AS decimal(18,2)) AS worst_plan_ms, COUNT(*) AS plans FROM s a JOIN sys.query_store_query q ON q.query_id = a.query_id JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id GROUP BY a.query_id, qt.query_sql_text HAVING COUNT(*) > 1 ORDER BY MAX(a.avg_duration) / NULLIF(MIN(a.avg_duration), 0) DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_QueryStoreForcedPlans",
                "Reports_Folder_QueryStore",
                "SELECT p.query_id, p.plan_id, p.is_forced_plan, p.force_failure_count, p.last_force_failure_reason_desc, SUBSTRING(qt.query_sql_text, 1, 300) AS query_text FROM sys.query_store_plan p JOIN sys.query_store_query q ON q.query_id = p.query_id JOIN sys.query_store_query_text qt ON qt.query_text_id = q.query_text_id WHERE p.is_forced_plan = 1",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_QueryStoreStatus",
                "Reports_Folder_QueryStore",
                "SELECT actual_state_desc, desired_state_desc, current_storage_size_mb, max_storage_size_mb, query_capture_mode_desc, readonly_reason FROM sys.database_query_store_options",
                "grid",
                "",
            ),
        ],
        Engine::MySql => vec![
            builtin(
                "Reports_Builtin_DatabaseSizes",
                "Reports_Folder_Storage",
                "SELECT table_schema AS `database`, SUM(data_length + index_length) AS bytes FROM information_schema.tables GROUP BY table_schema ORDER BY bytes DESC",
                "chart",
                "bar x=database y=bytes",
            ),
            builtin(
                "Reports_Builtin_LargestTables",
                "Reports_Folder_Storage",
                "SELECT CONCAT(table_schema, '.', table_name) AS table_name, table_rows, data_length, index_length, data_free FROM information_schema.tables WHERE table_type = 'BASE TABLE' ORDER BY data_length + index_length DESC LIMIT 50",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_UnusedIndexes",
                "Reports_Folder_Indexes",
                "SELECT object_schema, object_name, index_name FROM sys.schema_unused_indexes",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_ProcessList",
                "Reports_Folder_Activity",
                "SELECT id, user, host, db, command, time, state, LEFT(info, 200) AS query FROM information_schema.processlist WHERE command <> 'Sleep' ORDER BY time DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_TopStatements",
                "Reports_Folder_Performance",
                "SELECT LEFT(digest_text, 200) AS query, count_star AS calls, ROUND(sum_timer_wait / 1e9, 1) AS total_ms, ROUND(avg_timer_wait / 1e9, 2) AS mean_ms FROM performance_schema.events_statements_summary_by_digest ORDER BY sum_timer_wait DESC LIMIT 50",
                "grid",
                "",
            ),
        ],
        Engine::Oracle => vec![
            builtin(
                "Reports_Builtin_TablespaceUsage",
                "Reports_Folder_Storage",
                "SELECT m.tablespace_name, ROUND(m.used_space * t.block_size / 1048576) AS used_mb, ROUND(m.tablespace_size * t.block_size / 1048576) AS size_mb, ROUND(m.used_percent, 1) AS used_percent FROM dba_tablespace_usage_metrics m JOIN dba_tablespaces t ON t.tablespace_name = m.tablespace_name ORDER BY m.used_percent DESC",
                "chart",
                "bar x=TABLESPACE_NAME y=USED_PERCENT",
            ),
            builtin(
                "Reports_Builtin_LargestSegments",
                "Reports_Folder_Storage",
                "SELECT owner, segment_name, segment_type, ROUND(bytes / 1048576) AS mb FROM dba_segments ORDER BY bytes DESC FETCH FIRST 50 ROWS ONLY",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_TopSQLByElapsedTime",
                "Reports_Folder_Performance",
                "SELECT sql_id, executions, ROUND(elapsed_time / 1000) AS elapsed_ms, SUBSTR(sql_text, 1, 200) AS sql_text FROM v$sql ORDER BY elapsed_time DESC FETCH FIRST 50 ROWS ONLY",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_BlockingSessions",
                "Reports_Folder_Activity",
                "SELECT sid, serial#, username, blocking_session, event, seconds_in_wait FROM v$session WHERE blocking_session IS NOT NULL",
                "grid",
                "",
            ),
        ],
        Engine::Sqlite => vec![
            builtin(
                "Reports_Builtin_Objects",
                "Reports_Folder_Storage",
                "SELECT type, name, tbl_name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_DatabaseFile",
                "Reports_Folder_Storage",
                "SELECT page_count, page_size, page_count * page_size AS bytes, freelist_count FROM pragma_page_count(), pragma_page_size(), pragma_freelist_count()",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_IntegrityCheck",
                "Reports_Folder_Maintenance",
                "PRAGMA integrity_check",
                "grid",
                "",
            ),
        ],
        Engine::DuckDb => vec![
            builtin(
                "Reports_Builtin_Tables",
                "Reports_Folder_Storage",
                "SELECT schema_name, table_name, estimated_size, column_count FROM duckdb_tables() ORDER BY estimated_size DESC",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_DatabaseSize",
                "Reports_Folder_Storage",
                "PRAGMA database_size",
                "grid",
                "",
            ),
            builtin(
                "Reports_Builtin_Settings",
                "Reports_Folder_Configuration",
                "SELECT name, value, description FROM duckdb_settings()",
                "grid",
                "",
            ),
        ],
        Engine::Generic => Vec::new(),
    }
}

/// The report in the editor window. `original` names the user report being changed; it is
/// `None` for a new report and for a copy of a built-in one, which then has nothing to delete.
struct Editing {
    report: Report,
    /// The report as the editor opened it: it holds unsaved work while `report` differs.
    baseline: Report,
    original: Option<String>,
    /// Why the last Save was refused.
    error: Option<String>,
}

/// Applies the editor's Save (`saved` is `Some`) or Delete (`None`) to the user's reports.
/// Names are compared trimmed. Saving under the name of another report is refused with that
/// name, so a report is never overwritten by accident; renaming keeps the report's place.
pub fn apply_edit(
    reports: &mut Vec<prefs::UserReport>,
    original: Option<&str>,
    saved: Option<prefs::UserReport>,
) -> Result<(), String> {
    let at = original.and_then(|name| reports.iter().position(|r| r.name.trim() == name.trim()));
    let Some(mut saved) = saved else {
        if let Some(i) = at {
            reports.remove(i);
        }
        return Ok(());
    };
    saved.name = saved.name.trim().to_string();
    let taken = reports
        .iter()
        .enumerate()
        .any(|(i, r)| Some(i) != at && r.name.trim() == saved.name);
    if taken {
        return Err(saved.name);
    }
    match at {
        Some(i) => reports[i] = saved,
        None => reports.push(saved),
    }
    Ok(())
}

/// The report list, cached: rebuilt only when the connection, the preferences or the culture
/// change, and regrouped only when the filter changes, so a frame allocates nothing.
#[derive(Default)]
struct ReportList {
    key: Option<(Option<uuid::Uuid>, u64, u64)>,
    reports: Vec<Report>,
    /// The lower-cased titles, parallel to `reports`.
    lower: Vec<String>,
    /// The list labels (icon and title), parallel to `reports`.
    labels: Vec<String>,
    filter: String,
    /// The folders in first-seen order, each with the reports matching the filter.
    groups: Vec<(String, Vec<usize>)>,
}

impl ReportList {
    fn refresh(&mut self, session: Option<&Arc<Session>>, filter: &str) {
        let key = (
            session.map(|s| s.id()),
            prefs::revision(),
            gogosql_localization::version(),
        );
        let stale = self.key != Some(key);
        if stale {
            self.key = Some(key);
            self.reports = session
                .map(|s| health_reports(workbench::engine_of(s)))
                .unwrap_or_default();
            let mine = t("Reports_Mine").to_string();
            self.reports
                .extend(prefs::get().reports.iter().map(|r| Report {
                    id: r.name.clone(),
                    name: r.name.clone(),
                    folder: if r.folder.is_empty() {
                        mine.clone()
                    } else {
                        r.folder.clone()
                    },
                    sql: r.sql.clone(),
                    view: r.view.clone(),
                    chart: r.chart.clone(),
                    user: true,
                }));
            self.lower = self.reports.iter().map(|r| r.name.to_lowercase()).collect();
            self.labels = self
                .reports
                .iter()
                .map(|r| {
                    let icon = match r.view.as_str() {
                        "chart" => egui_phosphor::regular::CHART_BAR,
                        "value" => egui_phosphor::regular::NUMBER_SQUARE_ONE,
                        _ => icons::TABLE,
                    };
                    format!("{icon}  {}", r.name)
                })
                .collect();
        }
        if stale || self.filter != filter {
            filter.clone_into(&mut self.filter);
            let needle = filter.to_lowercase();
            self.groups.clear();
            for (i, r) in self.reports.iter().enumerate() {
                let at = match self.groups.iter().position(|(f, _)| *f == r.folder) {
                    Some(at) => at,
                    None => {
                        self.groups.push((r.folder.clone(), Vec::new()));
                        self.groups.len() - 1
                    }
                };
                if self.lower[i].contains(&needle) {
                    self.groups[at].1.push(i);
                }
            }
        }
    }
}

/// The saved dashboards in `dir` as `(title, path)`, sorted by title.
fn list_dashboards(dir: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "json"))
                .map(|p| {
                    let name = p
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (name, p)
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

enum Shown {
    Grid(Box<ResultGrid>),
    Value(String),
    Text(String),
}

pub struct ReportsDocument {
    id: DocumentId,
    session: Option<Arc<Session>>,
    selected: Option<Report>,
    pending: Option<Pending<Vec<StatementResult>>>,
    /// The run waiting for the user's confirmation (report, SQL, rows), run when it is
    /// accepted ([`Document::execute`]).
    asked: Option<(Report, String, usize)>,
    shown: Option<Shown>,
    chart: Option<ChartState>,
    error: Option<String>,
    editing: Option<Editing>,
    filter: String,
    list: ReportList,
    /// The saved dashboards, listed on a background task when the Open dashboard menu opens
    /// and kept while it stays open.
    dashboards: Option<Vec<(String, std::path::PathBuf)>>,
    dashboards_listing: Option<Pending<Vec<(String, std::path::PathBuf)>>>,
    /// The values window of a report with parameters, before it runs.
    prompt: Option<(Report, ParamPrompt)>,
    /// The SQL last run (parameters replaced): what Export and Load more read.
    ran_sql: Option<String>,
}

impl ReportsDocument {
    pub fn new(id: DocumentId, session: Option<Arc<Session>>) -> Self {
        Self {
            id,
            session,
            selected: None,
            pending: None,
            asked: None,
            shown: None,
            chart: None,
            error: None,
            editing: None,
            filter: String::new(),
            list: ReportList::default(),
            dashboards: None,
            dashboards_listing: None,
            prompt: None,
            ran_sql: None,
        }
    }

    /// Runs a report; one with parameters asks for their values first (filled with the ones
    /// given last time).
    fn run(&mut self, report: Report, state: &mut AppState) {
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            self.error = Some(t("Execution_NoConnection").to_string());
            return;
        };
        let dialect = session.dialect();
        let names =
            params::distinct_names(&params::find(&report.sql, Some(dialect.splitter_options())));
        if !names.is_empty() {
            let remembered =
                prefs::read(|p| p.report_params.get(&report.id).cloned()).unwrap_or_default();
            self.prompt = Some((report.clone(), ParamPrompt::new(names, &remembered)));
            // What ran before belongs to the report picked before: it stops and goes, so it is
            // never shown, exported or loaded further as this one.
            self.stop();
            self.selected = Some(report);
            return;
        }
        let sql = report.sql.clone();
        self.start(report, sql, REPORT_ROWS, state);
    }

    /// Stops the run in progress and forgets the result shown: the one place a result stops
    /// belonging to what is selected (another report, another connection).
    fn stop(&mut self) {
        self.asked = None;
        if let Some(p) = self.pending.take() {
            p.cancel();
        }
        self.shown = None;
        self.chart = None;
        self.error = None;
        self.ran_sql = None;
    }

    /// Runs `sql` for `report` once the connection's safety rules let it; a run waiting for
    /// the user's confirmation is kept in `asked` and runs when it is accepted.
    fn start(&mut self, report: Report, sql: String, rows: usize, state: &mut AppState) {
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            self.error = Some(t("Execution_NoConnection").to_string());
            return;
        };
        let run = query::UserRun::new(session, &sql);
        match query::review(state, std::slice::from_ref(&run), self.id) {
            crate::workspace::safety::Verdict::Run => {}
            crate::workspace::safety::Verdict::Asked => {
                self.asked = Some((report, sql, rows));
                return;
            }
            crate::workspace::safety::Verdict::Refused => {
                // Nothing of the earlier run stays under the new choice; the page says why.
                self.stop();
                self.error = Some(t("Reports_Refused").to_string());
                self.selected = Some(report);
                return;
            }
        }
        self.asked = None;
        self.stop();
        self.pending = Some(run.start(state, rows, "Reports_Running"));
        self.ran_sql = Some(sql);
        self.selected = Some(report);
    }

    /// The parameter values window; Run replaces the parameters and runs the report.
    fn prompt_window(&mut self, ctx: &egui::Context, state: &mut AppState) {
        let Some((report, mut prompt)) = self.prompt.take() else {
            return;
        };
        let mut open = true;
        let mut action = PromptAction::None;
        egui::Window::new(tf("Reports_Parameters", &[&report.name]))
            .id(Id::unique(("report_params", self.id)))
            .open(&mut open)
            .collapsible(false)
            .default_width(420.0)
            .show(ctx, |ui| action = prompt.show(ui, self.id));
        match action {
            PromptAction::Run => {
                let dialect = self.session.as_ref().map(|s| s.dialect());
                match prompt.render(dialect.as_deref()) {
                    Err(name) => {
                        state.notify_simple(
                            gogosql_abstractions::NotificationSeverity::Warning,
                            "Params_NotANumber",
                            None,
                            std::slice::from_ref(&name),
                        );
                        self.prompt = Some((report, prompt));
                    }
                    Ok(values) => {
                        let options = dialect.as_ref().map(|d| d.splitter_options().clone());
                        let found = params::find(&report.sql, options.as_ref());
                        let sql = params::substitute(&report.sql, &found, &values);
                        let remembered = prompt.remembered();
                        let id = report.id.clone();
                        prefs::update(|p| {
                            p.report_params.insert(id, remembered);
                        });
                        self.start(report, sql, REPORT_ROWS, state);
                    }
                }
            }
            PromptAction::Cancel => {}
            PromptAction::None if open => self.prompt = Some((report, prompt)),
            PromptAction::None => {}
        }
    }

    /// Opens the export wizard on the report's result (the SQL last run, parameters replaced).
    fn export(&self, state: &mut AppState) {
        let (Some(sql), Some(report)) = (&self.ran_sql, &self.selected) else {
            return;
        };
        state.send(crate::commands::AppCommand::ExportWizard {
            session: self.session.clone(),
            sources: vec![gogosql_abstractions::ExportSource::Query {
                sql: sql.clone(),
                display_name: report.name.clone(),
            }],
        });
    }

    fn poll(&mut self) {
        let Some(pending) = &self.pending else { return };
        let Some(outcome) = pending.poll() else {
            return;
        };
        self.pending = None;
        let report = self.selected.clone();
        match outcome
            .map_err(|e| query::failure_text(&e))
            .and_then(query::first_result_set)
        {
            Ok(Some(set)) => self.show_set(set, report.as_ref()),
            Ok(None) => self.shown = Some(Shown::Text(t("Reports_NoRows").to_string())),
            Err(e) => self.error = Some(e),
        }
    }

    fn show_set(&mut self, set: ResultSet, report: Option<&Report>) {
        let view = report.map(|r| r.view.as_str()).unwrap_or("grid");
        if view == "value" {
            let value = set
                .rows
                .rows
                .first()
                .and_then(|r| r.first())
                .map(crate::results::copy::display)
                .unwrap_or_default();
            self.shown = Some(Shown::Value(value));
            return;
        }
        if view == "chart" {
            let directive = report.and_then(|r| ChartDirective::parse(&r.chart));
            self.chart = Some(match directive {
                Some(d) => ChartState::from_directive(&d, &set.columns, &set.rows.rows),
                None => ChartState::guess(&set.columns, &set.rows.rows),
            });
        }
        let mut grid = ResultGrid::new(Id::unique(("report_grid", self.id)), set);
        grid.editing_allowed = false;
        grid.session_id = self.session.as_ref().map(|s| s.id());
        self.shown = Some(Shown::Grid(Box::new(grid)));
    }

    /// Opens the editor on a new report, or on `report` (a user report keeps its name as the
    /// one Save replaces; a built-in one is saved as a copy).
    fn edit(&mut self, report: Option<Report>) {
        let (report, original) = match report {
            Some(r) if r.user => {
                let original = Some(r.name.clone());
                (r, original)
            }
            Some(r) => (Report { user: true, ..r }, None),
            None => (
                Report {
                    id: String::new(),
                    name: String::new(),
                    folder: String::new(),
                    sql: String::new(),
                    view: "grid".into(),
                    chart: String::new(),
                    user: true,
                },
                None,
            ),
        };
        self.editing = Some(Editing {
            baseline: report.clone(),
            report,
            original,
            error: None,
        });
    }

    fn editor_window(&mut self, ctx: &egui::Context) {
        let Some(mut editing) = self.editing.take() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let mut delete = false;
        let report = &mut editing.report;
        egui::Window::new(t("Reports_Edit"))
            .id(Id::unique(("report_edit", self.id)))
            .open(&mut open)
            .default_width(520.0)
            .show(ctx, |ui| {
                egui::Grid::new(("report_edit_grid", self.id))
                    .num_columns(2)
                    .show(ui, |ui| {
                        let label = ui.label(t("Reports_Name"));
                        ui.text_edit_singleline(&mut report.name)
                            .labelled_by(label.id);
                        ui.end_row();
                        let label = ui.label(t("Reports_Folder"));
                        ui.text_edit_singleline(&mut report.folder)
                            .labelled_by(label.id);
                        ui.end_row();
                        ui.label(t("Reports_View"));
                        ui.horizontal(|ui| {
                            for (v, k) in [
                                ("grid", "Reports_ViewGrid"),
                                ("chart", "Reports_ViewChart"),
                                ("value", "Reports_ViewValue"),
                            ] {
                                if ui.selectable_label(report.view == v, t(k)).clicked() {
                                    report.view = v.into();
                                }
                            }
                        });
                        ui.end_row();
                        if report.view == "chart" {
                            let label = ui.label(t("Reports_Chart"));
                            ui.add(
                                egui::TextEdit::singleline(&mut report.chart)
                                    .hint_text(t("Reports_ChartHint")),
                            )
                            .labelled_by(label.id);
                            ui.end_row();
                        }
                    });
                let label = ui.label(t("Reports_Sql"));
                ui.add(
                    egui::TextEdit::multiline(&mut report.sql)
                        .code_editor()
                        .desired_rows(8)
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(label.id);
                if let Some(e) = &editing.error {
                    ui.colored_label(
                        Palette::of(ui.ctx()).danger,
                        format!("{}  {e}", icons::ERROR),
                    );
                }
                ui.horizontal(|ui| {
                    if ui
                        .add(widgets::AccentButton::new(t("Common_Save")))
                        .clicked()
                        && !report.name.trim().is_empty()
                    {
                        save = true;
                    }
                    if editing.original.is_some() && ui.button(t("Saved_Delete")).clicked() {
                        delete = true;
                    }
                });
            });
        if !(save || delete) {
            if open {
                self.editing = Some(editing);
            }
            return;
        }
        self.finish_editing(editing, save);
    }

    /// Applies the editor's Save (`save`) or Delete to the user's reports; a refused save keeps
    /// the editor open with its reason.
    fn finish_editing(&mut self, mut editing: Editing, save: bool) {
        let report = &editing.report;
        let saved = save.then(|| prefs::UserReport {
            name: report.name.trim().to_string(),
            folder: report.folder.clone(),
            sql: report.sql.clone(),
            view: report.view.clone(),
            chart: report.chart.clone(),
        });
        let name = report.name.trim().to_string();
        let original = editing.original.clone();
        let mut outcome = Ok(());
        prefs::update(|p| {
            outcome = apply_edit(&mut p.reports, original.as_deref(), saved);
            if outcome.is_ok() {
                // The remembered parameter values follow the report.
                let values = original.as_ref().and_then(|o| p.report_params.remove(o));
                if let (true, Some(values)) = (save, values) {
                    p.report_params.insert(name.clone(), values);
                }
            }
        });
        match outcome {
            Err(taken) => {
                editing.error = Some(tf("Reports_NameTaken", &[&taken]));
                self.editing = Some(editing);
            }
            Ok(()) if save => {
                let mut report = editing.report;
                report.name = name.clone();
                report.id = name;
                report.user = true;
                self.selected = Some(report);
            }
            Ok(()) => self.selected = None,
        }
    }
}

impl Document for ReportsDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        t("Reports_Title").to_string()
    }

    fn hash_title(&self, _h: &mut dyn std::hash::Hasher) {
        // A fixed localized caption: only the language changes it.
    }

    fn has_unsaved_work(&self) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|e| e.report != e.baseline)
    }

    /// Save in the close question saves the report being edited (at once: the reports live
    /// in the preferences); a refused name keeps the editor, and the tab, open.
    fn save_work(&mut self, _state: &mut AppState) -> bool {
        match self.editing.take() {
            // A report needs a name: the editor stays open for it, as its own Save does.
            Some(editing) if editing.report.name.trim().is_empty() => {
                self.editing = Some(editing);
                false
            }
            Some(editing) => {
                self.finish_editing(editing, true);
                true
            }
            None => true,
        }
    }

    fn icon(&self) -> &'static str {
        egui_phosphor::regular::CHART_PIE_SLICE
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session.clone()
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        crate::workbench::prefs::ensure(state);
        self.poll();
        if self.pending.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if self.session.as_ref().is_some_and(|s| !s.is_open()) {
            self.session = None;
        }
        self.editor_window(ui.ctx());
        self.prompt_window(ui.ctx(), state);
        widgets::toolbar(ui, |ui| {
            let label = match &self.session {
                Some(s) => format!(
                    "{}  {}",
                    icons::DATABASE,
                    crate::workspace::connection_name(s.descriptor())
                ),
                None => format!("{}  {}", icons::DISCONNECT, t("Editor_NoConnection")),
            };
            let mut chosen = None;
            let named = egui::ComboBox::from_id_salt(("reports_session", self.id))
                .selected_text(label)
                .width(200.0)
                .show_ui(ui, |ui| {
                    for s in state.sessions().iter() {
                        if ui
                            .selectable_label(
                                false,
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                        {
                            chosen = Some(s.clone());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Explorer_ConnectionPicker"));
            if let Some(s) = chosen {
                // What was run or is running belongs to the other connection: it stops, and
                // nothing of it is shown, exported or loaded further under this one.
                self.stop();
                self.session = Some(s);
            }
            widgets::toolbar_separator(ui);
            if ui
                .add(IconButton::new(icons::PLUS, t("Reports_New")))
                .clicked()
            {
                self.edit(None);
            }
            if let Some(report) = self.selected.clone() {
                if ui
                    .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                    .clicked()
                {
                    self.run(report.clone(), state);
                }
                if ui
                    .add(IconButton::new(icons::EDIT, t("Reports_Edit")))
                    .clicked()
                {
                    self.edit(Some(report.clone()));
                }
                if ui
                    .add_enabled(
                        self.ran_sql.is_some() && self.pending.is_none(),
                        IconButton::new(icons::EXPORT, t("Reports_Export")),
                    )
                    .clicked()
                {
                    self.export(state);
                }
                if ui
                    .add(IconButton::new(
                        icons::SQL_FILE,
                        t("DataEditor_OpenInEditor"),
                    ))
                    .clicked()
                {
                    state.send(crate::commands::AppCommand::NewQuery(
                        crate::commands::EditorRequest {
                            session: self.session.clone(),
                            sql: Some(report.sql.clone()),
                            title: Some(report.name.clone()),
                            run: false,
                            path: None,
                        },
                    ));
                }
            }
            widgets::toolbar_separator(ui);
            if ui
                .button(format!(
                    "{}  {}",
                    egui_phosphor::regular::SQUARES_FOUR,
                    t("Dashboard_New")
                ))
                .clicked()
            {
                state.send(workbench::cmd(StudioCommand::NewDashboard));
            }
            let menu = ui.menu_button(t("Dashboard_Open"), |ui| {
                if let Some(listed) = crate::tasks::take_finished(&mut self.dashboards_listing) {
                    // A failed read is reported by the task service; the menu shows none.
                    self.dashboards = Some(listed.unwrap_or_default());
                }
                if self.dashboards.is_none() && self.dashboards_listing.is_none() {
                    let dir = super::dashboard::dashboards_dir(state.paths.user_data_dir());
                    let task =
                        gogosql_abstractions::BackgroundTaskDescriptor::new("Dashboard_Listing")
                            .category(gogosql_abstractions::BackgroundTaskCategory::General);
                    self.dashboards_listing =
                        Some(state.spawn(task, move |_, _| Ok(list_dashboards(&dir))));
                }
                let Some(files) = &self.dashboards else {
                    widgets::indeterminate_bar(ui, 120.0, 4.0);
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(50));
                    return;
                };
                if files.is_empty() {
                    ui.label(t("Dashboard_None"));
                }
                for (name, path) in files.iter() {
                    if ui.button(name.as_str()).clicked() {
                        state.send(workbench::cmd(StudioCommand::OpenDashboard(path.clone())));
                        ui.close();
                    }
                }
            });
            if menu.inner.is_none() {
                // Closed: listed again the next time it opens.
                self.dashboards = None;
                self.dashboards_listing = None;
            }
            if self.pending.is_some() {
                widgets::indeterminate_bar(ui, 60.0, 4.0);
            }
        });
        self.list.refresh(self.session.as_ref(), &self.filter);
        let mut run = None;
        egui::Panel::left(Id::unique(("reports_list", self.id)))
            .resizable(true)
            .default_size(260.0)
            .frame(
                egui::Frame::new()
                    .fill(p.surface_raised)
                    .inner_margin(egui::Margin::same(8)),
            )
            .show(ui, |ui| {
                widgets::search_field(ui, &mut self.filter, t("Columns_Search"), 220.0);
                let list = &self.list;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if list.reports.is_empty() {
                        widgets::hint(ui, t("Reports_None"));
                    }
                    for (folder, members) in &list.groups {
                        egui::CollapsingHeader::new(
                            RichText::new(folder.as_str()).family(crate::theme::semibold_family()),
                        )
                        .id_salt(("report_folder", self.id, folder.as_str()))
                        .default_open(true)
                        .show(ui, |ui| {
                            for &i in members {
                                let r = &list.reports[i];
                                let selected = self.selected.as_ref().is_some_and(|s| s.id == r.id);
                                if ui
                                    .selectable_label(selected, list.labels[i].as_str())
                                    .clicked()
                                {
                                    run = Some(i);
                                }
                            }
                        });
                    }
                });
            });
        if let Some(r) = run.and_then(|i| self.list.reports.get(i).cloned()) {
            self.run(r, state);
        }
        let mut export = false;
        let mut load_more = None;
        egui::CentralPanel::no_frame().show(ui, |ui| {
            if let Some(e) = &self.error {
                ui.colored_label(p.danger, format!("{}  {e}", icons::ERROR));
            }
            match &mut self.shown {
                None if self.pending.is_some() => widgets::placeholder(ui, t("Metadata_Loading")),
                None => widgets::placeholder(ui, t("Reports_Pick")),
                Some(Shown::Text(text)) => widgets::placeholder(ui, text.clone()),
                Some(Shown::Value(v)) => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(RichText::new(v.as_str()).size(48.0).color(p.accent));
                    });
                }
                Some(Shown::Grid(grid)) => {
                    if let Some(chart_state) = &mut self.chart {
                        // A new run drops the chart state, so the projection is made once.
                        egui::Panel::top(Id::unique(("report_chart", self.id)))
                            .resizable(true)
                            .default_size(300.0)
                            .show(ui, |ui| {
                                chart::show_projected(ui, state, chart_state, 0, |needed| {
                                    // Only the charted cells of each row are copied.
                                    let shown = grid.result.shown_ordinals();
                                    let columns = gogosql_abstractions::project_shown(
                                        &grid.result.columns,
                                        &[],
                                    )
                                    .0;
                                    let ordinals: Vec<usize> = needed(columns.len())
                                        .into_iter()
                                        .map(|c| shown[c])
                                        .collect();
                                    let rows = grid
                                        .result
                                        .rows
                                        .rows
                                        .iter()
                                        .map(|r| chart::pick(r, &ordinals))
                                        .collect();
                                    (columns, rows)
                                });
                            });
                    }
                    for event in grid.show(ui, state) {
                        match event {
                            GridEvent::Export => export = true,
                            GridEvent::LoadMore(limit) => load_more = Some(limit),
                            _ => {}
                        }
                    }
                }
            }
        });
        if export {
            self.export(state);
        }
        if let (Some(limit), Some(report), Some(sql)) =
            (load_more, self.selected.clone(), self.ran_sql.clone())
        {
            let rows = super::sql_editor::load_more_rows(limit, state);
            self.start(report, sql, rows, state);
        }
    }

    /// Runs the report the user confirmed (see `start`); nothing else.
    fn execute(&mut self, state: &mut AppState) -> bool {
        match self.asked.take() {
            Some((report, sql, rows)) => {
                self.start(report, sql, rows, state);
                true
            }
            None => false,
        }
    }

    fn on_close(&mut self, _state: &mut AppState) {
        self.prompt = None;
        if let Some(p) = &self.pending {
            p.cancel();
        }
    }

    fn status(&self) -> DocumentStatus {
        DocumentStatus::default()
    }

    fn on_session_closed(&mut self, session_id: uuid::Uuid) {
        if self.session.as_ref().is_some_and(|s| s.id() == session_id) {
            self.session = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str) -> prefs::UserReport {
        prefs::UserReport {
            name: name.into(),
            folder: String::new(),
            sql: "select 1".into(),
            view: "grid".into(),
            chart: String::new(),
        }
    }

    #[test]
    fn picking_a_report_with_parameters_stops_the_run_and_forgets_the_result() {
        use crate::documents::test_support::{raised, state, until_cancelled};
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "r".into(),
            provider_id: gogosql_abstractions::ProviderId::new("sqlite"),
            parameters: [(
                "DataSource".to_string(),
                dir.path().join("r.db").to_string_lossy().into_owned(),
            )]
            .into_iter()
            .collect(),
            environment: Default::default(),
            is_read_only: false,
        };
        let session = state
            .connections
            .connect(&descriptor, &Default::default())
            .expect("sqlite opens");
        let mut doc = ReportsDocument::new(1, Some(session));
        // The report picked before is still running, and an older result is on screen.
        let (cancelled, work) = until_cancelled::<Vec<StatementResult>>();
        doc.pending = Some(state.spawn(
            gogosql_abstractions::BackgroundTaskDescriptor::new("Reports_Running"),
            work,
        ));
        doc.shown = Some(Shown::Value("42".into()));
        doc.ran_sql = Some("select 42".into());
        let report = Report {
            id: "p".into(),
            name: "With parameter".into(),
            folder: String::new(),
            sql: "select :n".into(),
            view: "value".into(),
            chart: String::new(),
            user: true,
        };
        doc.run(report, &mut state);
        assert!(doc.prompt.is_some(), "the values window opens");
        assert!(doc.pending.is_none() && doc.shown.is_none() && doc.ran_sql.is_none());
        assert!(raised(&cancelled), "the earlier run was cancelled");
        assert_eq!(doc.selected.as_ref().map(|r| r.id.as_str()), Some("p"));
    }

    #[test]
    fn a_new_report_never_replaces_the_selected_one() {
        let mut list = vec![user("Sales")];
        apply_edit(&mut list, None, Some(user("Stock"))).unwrap();
        let names: Vec<_> = list.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Sales", "Stock"]);
    }

    #[test]
    fn saving_under_a_taken_name_is_refused_trimmed() {
        let mut list = vec![user("Sales"), user("Stock")];
        assert_eq!(
            apply_edit(&mut list, None, Some(user(" Sales "))),
            Err("Sales".to_string())
        );
        assert_eq!(
            apply_edit(&mut list, Some("Stock"), Some(user("Sales"))),
            Err("Sales".to_string())
        );
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn renaming_keeps_the_place_and_delete_removes_only_the_original() {
        let mut list = vec![user("Sales"), user("Stock")];
        apply_edit(&mut list, Some("Sales"), Some(user(" Revenue "))).unwrap();
        assert_eq!(list[0].name, "Revenue");
        apply_edit(&mut list, Some("Sales"), Some(user("Sales"))).unwrap();
        assert_eq!(list.len(), 3);
        apply_edit(&mut list, Some("Stock"), None).unwrap();
        let names: Vec<_> = list.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Revenue", "Sales"]);
        // A new report has no original: nothing to delete.
        apply_edit(&mut list, None, None).unwrap();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn every_engine_family_has_health_reports() {
        for e in [
            Engine::PostgreSql,
            Engine::SqlServer,
            Engine::MySql,
            Engine::Oracle,
            Engine::Sqlite,
            Engine::DuckDb,
        ] {
            assert!(!health_reports(e).is_empty());
        }
        assert!(
            health_reports(Engine::SqlServer)
                .iter()
                .any(|r| r.id == "Reports_Builtin_QueryStoreStatus")
        );
    }
}
