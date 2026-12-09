//! Scheduled jobs kept by the server itself: SQL Server Agent, pgAgent and pg_cron on
//! PostgreSQL (when installed), MySQL/MariaDB events and Oracle `DBMS_SCHEDULER`.
//!
//! **Strategy** (GoF): every scheduler words listing, creating, changing, enabling, running and
//! dropping a job differently; [`JobFlavour`] is the one interface the explorer's Jobs node and
//! the job editor ask, each flavour answering with its own statements. A flavour that cannot do
//! a thing answers `Err` with the localization key of the reason, so the interface shows the
//! action disabled instead of emitting broken SQL. SQLite and DuckDB have no scheduler.
//!
//! Every builder answers complete statements, each meant to be run unsplit (they hold PL/SQL
//! and `DO` blocks).

use crate::admin::Engine;
use gogosql_sql::{Dialect, standard_literal};

/// The id of the explorer's Jobs folder (one per connection, under the roots).
pub const JOBS_FOLDER_ID: &str = "__jobs";
/// The localization key of the Jobs folder.
pub const JOBS_FOLDER_KEY: &str = "Explorer_Jobs";
/// The node attribute naming the flavour of a job (or the flavours of the folder).
pub const FLAVOUR_ATTRIBUTE: &str = "job_flavour";

/// A scheduler an engine offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobFlavour {
    SqlServerAgent,
    PgAgent,
    PgCron,
    MySqlEvents,
    OracleScheduler,
}

/// The unit of a recurring schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntervalUnit {
    Minute,
    Hour,
    Day,
}

impl IntervalUnit {
    pub const ALL: [IntervalUnit; 3] = [Self::Minute, Self::Hour, Self::Day];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Minute => "Jobs_Unit_Minutes",
            Self::Hour => "Jobs_Unit_Hours",
            Self::Day => "Jobs_Unit_Days",
        }
    }

    /// The largest interval each scheduler accepts for the unit.
    fn max(self) -> u32 {
        match self {
            Self::Minute => 59,
            Self::Hour => 23,
            Self::Day => 31,
        }
    }
}

/// When a job runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Schedule {
    /// Every `n` minutes, hours or days.
    Every(u32, IntervalUnit),
    /// The scheduler's own text: a cron line (pg_cron), the clause after `ON SCHEDULE`
    /// (MySQL), a calendar expression (Oracle).
    Native(String),
}

/// What the job editor asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSpec {
    pub name: String,
    pub enabled: bool,
    /// What happens to the schedule.
    pub schedule: ScheduleChange,
    /// The SQL the job runs.
    pub body: String,
    pub description: String,
    /// The database SQL Server Agent runs the step in (other schedulers ignore it). On a change
    /// an empty value leaves the step's database as it is.
    pub database: String,
}

impl Default for JobSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            schedule: ScheduleChange::Keep,
            body: String::new(),
            description: String::new(),
            database: String::new(),
        }
    }
}

/// What a job's schedule becomes. Keeping and removing are told apart: on a change, "keep"
/// leaves the server's schedule alone while "remove" takes it away; on a new job both mean a job
/// without a schedule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ScheduleChange {
    #[default]
    Keep,
    Remove,
    Set(Schedule),
}

impl ScheduleChange {
    /// The schedule to write, when one is given.
    pub fn set(&self) -> Option<&Schedule> {
        match self {
            Self::Set(s) => Some(s),
            _ => None,
        }
    }
}

/// A job as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Job {
    pub name: String,
    pub enabled: bool,
    /// The schedule as the server describes it.
    pub schedule: String,
    pub description: String,
    pub body: String,
    /// The database the first step runs in (SQL Server Agent only; empty elsewhere).
    pub database: String,
    /// The scheduler's own id of the job, where names are not unique (pgAgent's `jobid`);
    /// empty elsewhere.
    pub id: String,
}

impl Job {
    /// A row of a flavour's [`JobFlavour::list_query`]: name, enabled, schedule, description,
    /// body, the first step's database (SQL Server Agent) and the job's id (pgAgent).
    pub fn from_row(row: &[Option<String>]) -> Self {
        let text = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
        Self {
            name: text(0),
            enabled: is_true(&text(1)),
            schedule: text(2),
            description: text(3),
            body: text(4),
            database: text(5),
            id: text(6),
        }
    }
}

/// Whether a value the server gave for a flag means "on".
pub fn is_true(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "t" | "true" | "y" | "yes" | "enabled"
    )
}

/// The query telling which schedulers are installed, one token per row
/// ([`JobFlavour::token`]); `None` where the engine has none.
pub fn detect_query(engine: Engine) -> Option<&'static str> {
    Some(match engine {
        Engine::SqlServer => {
            "SELECT 'agent' AS flavour WHERE OBJECT_ID(N'msdb.dbo.sysjobs') IS NOT NULL"
        }
        Engine::PostgreSql => {
            "SELECT 'pg_cron' AS flavour FROM pg_catalog.pg_extension WHERE extname = 'pg_cron' \
             UNION ALL SELECT 'pgagent' WHERE pg_catalog.to_regclass('pgagent.pga_job') IS NOT NULL"
        }
        Engine::MySql => "SELECT 'events' AS flavour",
        Engine::Oracle => "SELECT 'scheduler' AS flavour FROM dual",
        Engine::Sqlite | Engine::DuckDb | Engine::Generic => return None,
    })
}

/// The flavours named by the rows of [`detect_query`], in a stable order.
pub fn flavours_from(tokens: &[String]) -> Vec<JobFlavour> {
    let mut out: Vec<JobFlavour> = tokens
        .iter()
        .filter_map(|t| JobFlavour::from_token(t))
        .collect();
    out.sort_by_key(|f| f.token());
    out.dedup();
    out
}

/// A T-SQL Unicode literal, through the dialect's own string-literal rule.
fn nlit(d: &dyn Dialect, value: &str) -> String {
    gogosql_sql::unicode_literal(d, value)
}

/// The `cron.job` rows a listed pg_cron job stands for. A job scheduled without a name is listed
/// under its id, so a name that matches no named job addresses the unnamed job with that id.
fn pg_cron_job(d: &dyn Dialect, name: &str) -> String {
    let n = d.escape_literal(name);
    format!(
        "(jobname = {n} OR (jobname IS NULL AND jobid::text = {n} AND NOT EXISTS (SELECT 1 FROM cron.job named WHERE named.jobname = {n})))"
    )
}

/// The HINT the pg_cron guard raises with: the PostgreSQL driver recognises its refusal by it
/// (and finds the job name in the DETAIL), never by the message text.
pub const PG_CRON_NAME_TAKEN_HINT: &str = "gogosql:pg_cron_name_taken";

/// A statement that fails when a pg_cron job of the user already has `name`, so creating or
/// renaming a job never replaces another one (`cron.schedule` updates a job of the same name).
fn pg_cron_name_free(d: &dyn Dialect, name: &str) -> String {
    let n = d.escape_literal(name);
    let hint = d.escape_literal(PG_CRON_NAME_TAKEN_HINT);
    format!(
        "DO {PG_DO}\nBEGIN\n  IF EXISTS (SELECT 1 FROM cron.job WHERE jobname = {n}) THEN\n    RAISE EXCEPTION USING ERRCODE = 'unique_violation', MESSAGE = format('a pg_cron job named %s already exists', {n}), DETAIL = {n}, HINT = {hint};\n  END IF;\nEND\n{PG_DO}"
    )
}

/// Whether `name` is taken by another job of `flavour` among `listed` (the jobs the explorer
/// read), where creating or renaming onto it would replace that job rather than fail (pg_cron).
/// `current` is the job being changed, which may keep its own name.
pub fn name_taken(
    flavour: JobFlavour,
    listed: &[(JobFlavour, Job)],
    current: Option<&Job>,
    name: &str,
) -> bool {
    let name = name.trim();
    flavour == JobFlavour::PgCron
        && current.is_none_or(|c| c.name.trim() != name)
        && listed
            .iter()
            .any(|(f, j)| *f == flavour && j.name.trim() == name)
}

/// The pgAgent job a listed job stands for: by `jobid`, since pgAgent lets two jobs share a
/// name; by name only for a job listed without its id.
fn pgagent_job(d: &dyn Dialect, job: &Job) -> String {
    match job.id.trim().parse::<i64>() {
        Ok(id) => format!("jobid = {id}"),
        Err(_) => format!("jobname = {}", d.escape_literal(job.name.trim())),
    }
}

/// One SQL Server batch running `statements` in a transaction: when one fails (a step's
/// database that does not exist, a schedule the Agent refuses), everything before it is rolled
/// back, so no half-made job is left behind to block the next attempt. Its COMMIT or ROLLBACK
/// would end a transaction of the user's too, so it runs only on a connection with none open
/// ([`JobFlavour::own_transaction`]). `XACT_ABORT`, switched on for the batch, is put back as
/// it was on both ways out: left on, it would change how every later batch of the user's fails.
fn agent_transaction(statements: &[String]) -> String {
    let body = statements
        .iter()
        .map(|s| format!("  {};", s.trim_end_matches(';')))
        .collect::<Vec<_>>()
        .join("\n");
    let restore = "IF @ggs_xact_abort = 0 SET XACT_ABORT OFF;";
    format!(
        "DECLARE @ggs_xact_abort bit = CASE WHEN @@OPTIONS & 16384 = 16384 THEN 1 ELSE 0 END;\nSET XACT_ABORT ON;\nBEGIN TRY\n  BEGIN TRANSACTION;\n{body}\n  COMMIT TRANSACTION;\nEND TRY\nBEGIN CATCH\n  IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;\n  {restore}\n  THROW;\nEND CATCH;\n{restore}"
    )
}

/// Removes every schedule attached to the Agent job named `job`, one by one by id, whoever made
/// them: a schedule the editor replaces must not be left running beside the new one.
fn agent_detach_schedules(d: &dyn Dialect, job: &str) -> String {
    let next = format!(
        "SELECT TOP (1) @schedule_id = js.schedule_id FROM msdb.dbo.sysjobschedules js JOIN msdb.dbo.sysjobs j ON j.job_id = js.job_id WHERE j.name = {} ORDER BY js.schedule_id",
        nlit(d, job)
    );
    format!(
        "DECLARE @schedule_id int;\n  {next};\n  WHILE @schedule_id IS NOT NULL\n  BEGIN\n    EXEC msdb.dbo.sp_detach_schedule @job_name = {}, @schedule_id = @schedule_id, @delete_unused_schedule = 1;\n    SET @schedule_id = NULL;\n    {next};\n  END",
        nlit(d, job)
    )
}

fn sql_bool(on: bool) -> &'static str {
    if on { "true" } else { "false" }
}

/// The schedule as words (the pgAgent schedule name, and the explorer's annotation).
pub fn describe(schedule: &Schedule) -> String {
    match schedule {
        Schedule::Every(n, unit) => {
            let unit = match unit {
                IntervalUnit::Minute => "minute",
                IntervalUnit::Hour => "hour",
                IntervalUnit::Day => "day",
            };
            format!("every {n} {unit}{}", if *n == 1 { "" } else { "s" })
        }
        Schedule::Native(text) => text.trim().to_string(),
    }
}

/// The `DBMS_SCHEDULER` calls turning the job `name` into `spec` (one per line, indented).
/// Without a schedule an Oracle job would run once at once and be dropped, so a removed
/// schedule leaves the job disabled, to be run on demand (as a new job without one is made).
fn oracle_changes(
    d: &dyn Dialect,
    name: &str,
    spec: &JobSpec,
) -> Result<Vec<String>, &'static str> {
    let n = d.escape_literal(name);
    let mut lines = vec![
        format!(
            "  DBMS_SCHEDULER.SET_ATTRIBUTE({n}, 'job_action', {});",
            d.escape_literal(&oracle_action(&spec.body))
        ),
        format!(
            "  DBMS_SCHEDULER.SET_ATTRIBUTE({n}, 'comments', {});",
            d.escape_literal(&spec.description)
        ),
    ];
    let mut enabled = spec.enabled;
    match &spec.schedule {
        ScheduleChange::Set(s) => lines.push(format!(
            "  DBMS_SCHEDULER.SET_ATTRIBUTE({n}, 'repeat_interval', {});",
            oracle_interval(d, Some(s))?
        )),
        ScheduleChange::Remove => {
            lines.push(format!(
                "  DBMS_SCHEDULER.SET_ATTRIBUTE_NULL({n}, 'repeat_interval');"
            ));
            enabled = false;
        }
        ScheduleChange::Keep => {}
    }
    lines.push(format!("  {};", oracle_toggle(&n, enabled)));
    Ok(lines)
}

/// Enables or disables an Oracle job (`name` already a literal). Disabling is forced: without
/// `force` a run in progress (one the scheduler started by itself, a "Run now") makes it fail
/// with ORA-27478; forced, the job is disabled and the run in progress is let finish.
fn oracle_toggle(name: &str, on: bool) -> String {
    if on {
        format!("DBMS_SCHEDULER.ENABLE({name})")
    } else {
        format!("DBMS_SCHEDULER.DISABLE({name}, force => TRUE)")
    }
}

/// Checks an interval against the scheduler's range.
fn interval(n: u32, unit: IntervalUnit) -> Result<(u32, IntervalUnit), &'static str> {
    if n == 0 || n > unit.max() {
        Err("Jobs_IntervalOutOfRange")
    } else {
        Ok((n, unit))
    }
}

/// A cron line for pg_cron.
fn cron(schedule: &Schedule) -> Result<String, &'static str> {
    match schedule {
        Schedule::Native(text) if text.trim().is_empty() => Err("Jobs_ScheduleRequired"),
        Schedule::Native(text) => Ok(text.trim().to_string()),
        Schedule::Every(n, unit) => {
            let (n, unit) = interval(*n, *unit)?;
            Ok(match unit {
                IntervalUnit::Minute => format!("*/{n} * * * *"),
                IntervalUnit::Hour => format!("0 */{n} * * *"),
                IntervalUnit::Day => format!("0 0 */{n} * *"),
            })
        }
    }
}

/// A pgAgent boolean array of `len` items, true where `on` says so.
fn bool_array(len: usize, on: impl Fn(usize) -> bool) -> String {
    let items: Vec<&str> = (0..len).map(|i| if on(i) { "t" } else { "f" }).collect();
    format!("'{{{}}}'", items.join(","))
}

/// The pgAgent schedule row for a recurring interval (an all-false array means "any").
fn pgagent_schedule(d: &dyn Dialect, schedule: &Schedule) -> Result<String, &'static str> {
    let Schedule::Every(n, unit) = schedule else {
        return Err("Jobs_NativeUnsupported");
    };
    let (n, unit) = interval(*n, *unit)?;
    let n = n as usize;
    let (minutes, hours, monthdays) = match unit {
        IntervalUnit::Minute => (
            bool_array(60, |i| i % n == 0),
            bool_array(24, |_| false),
            bool_array(32, |_| false),
        ),
        IntervalUnit::Hour => (
            bool_array(60, |i| i == 0),
            bool_array(24, |i| i % n == 0),
            bool_array(32, |_| false),
        ),
        IntervalUnit::Day => (
            bool_array(60, |i| i == 0),
            bool_array(24, |i| i == 0),
            bool_array(32, |i| i < 31 && i % n == 0),
        ),
    };
    Ok(format!(
        "INSERT INTO pgagent.pga_schedule (jscjobid, jscname, jscenabled, jscstart, jscminutes, jschours, jscweekdays, jscmonthdays, jscmonths) VALUES (jid, {}, true, now(), {minutes}, {hours}, {}, {monthdays}, {});",
        d.escape_literal(&describe(schedule)),
        bool_array(7, |_| false),
        bool_array(12, |_| false)
    ))
}

/// The SQL Server Agent schedule of a recurring interval.
fn agent_schedule(d: &dyn Dialect, job: &str, schedule: &Schedule) -> Result<String, &'static str> {
    let Schedule::Every(n, unit) = schedule else {
        return Err("Jobs_NativeUnsupported");
    };
    let (n, unit) = interval(*n, *unit)?;
    let timing = match unit {
        IntervalUnit::Minute => {
            format!("@freq_interval = 1, @freq_subday_type = 4, @freq_subday_interval = {n}")
        }
        IntervalUnit::Hour => {
            format!("@freq_interval = 1, @freq_subday_type = 8, @freq_subday_interval = {n}")
        }
        IntervalUnit::Day => {
            format!("@freq_interval = {n}, @freq_subday_type = 1, @active_start_time = 0")
        }
    };
    Ok(format!(
        "EXEC msdb.dbo.sp_add_jobschedule @job_name = {}, @name = {}, @enabled = 1, @freq_type = 4, {timing}",
        nlit(d, job),
        nlit(d, AGENT_SCHEDULE)
    ))
}

/// The name of the Agent schedule the editor makes.
const AGENT_SCHEDULE: &str = "GoGoSql schedule";

/// An Oracle `repeat_interval` (or `NULL`).
fn oracle_interval(d: &dyn Dialect, schedule: Option<&Schedule>) -> Result<String, &'static str> {
    Ok(match schedule {
        None => "NULL".into(),
        Some(Schedule::Native(text)) if text.trim().is_empty() => "NULL".into(),
        Some(Schedule::Native(text)) => d.escape_literal(text.trim()),
        Some(Schedule::Every(n, unit)) => {
            let (n, unit) = interval(*n, *unit)?;
            let freq = match unit {
                IntervalUnit::Minute => "MINUTELY",
                IntervalUnit::Hour => "HOURLY",
                IntervalUnit::Day => "DAILY",
            };
            d.escape_literal(&format!("FREQ={freq};INTERVAL={n}"))
        }
    })
}

/// An Oracle job action: a PL/SQL block as typed, or the statement wrapped in one.
fn oracle_action(body: &str) -> String {
    let body = body.trim();
    let upper = body.to_ascii_uppercase();
    if upper.starts_with("BEGIN") || upper.starts_with("DECLARE") {
        body.to_string()
    } else {
        format!("BEGIN {}; END;", body.trim_end_matches(';').trim_end())
    }
}

/// A MySQL event name: `schema.event` or a bare event of the current database.
fn mysql_name(d: &dyn Dialect, name: &str) -> String {
    match name.trim().split_once('.') {
        Some((schema, event)) => format!(
            "{}.{}",
            d.quote_identifier(schema.trim()),
            d.quote_identifier(event.trim())
        ),
        None => d.quote_identifier(name.trim()),
    }
}

/// The MySQL `ON SCHEDULE` clause.
fn mysql_schedule(schedule: &Schedule) -> Result<String, &'static str> {
    match schedule {
        Schedule::Native(text) if text.trim().is_empty() => Err("Jobs_ScheduleRequired"),
        Schedule::Native(text) => Ok(text.trim().to_string()),
        Schedule::Every(n, unit) => {
            let (n, unit) = interval(*n, *unit)?;
            Ok(format!(
                "EVERY {n} {}",
                match unit {
                    IntervalUnit::Minute => "MINUTE",
                    IntervalUnit::Hour => "HOUR",
                    IntervalUnit::Day => "DAY",
                }
            ))
        }
    }
}

const PG_DO: &str = "$gogosql_job$";

impl JobFlavour {
    pub const ALL: [JobFlavour; 5] = [
        Self::SqlServerAgent,
        Self::PgAgent,
        Self::PgCron,
        Self::MySqlEvents,
        Self::OracleScheduler,
    ];

    /// The word [`detect_query`] answers for the flavour.
    pub fn token(self) -> &'static str {
        match self {
            Self::SqlServerAgent => "agent",
            Self::PgAgent => "pgagent",
            Self::PgCron => "pg_cron",
            Self::MySqlEvents => "events",
            Self::OracleScheduler => "scheduler",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.token().eq_ignore_ascii_case(token.trim()))
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::SqlServerAgent => "Jobs_Flavour_Agent",
            Self::PgAgent => "Jobs_Flavour_PgAgent",
            Self::PgCron => "Jobs_Flavour_PgCron",
            Self::MySqlEvents => "Jobs_Flavour_Events",
            Self::OracleScheduler => "Jobs_Flavour_Scheduler",
        }
    }

    /// Whether the scheduler takes its own schedule text ([`Schedule::Native`]).
    pub fn supports_native(self) -> bool {
        matches!(
            self,
            Self::PgCron | Self::MySqlEvents | Self::OracleScheduler
        )
    }

    /// Whether a job can exist without a schedule (run only on demand).
    pub fn supports_unscheduled(self) -> bool {
        matches!(
            self,
            Self::SqlServerAgent | Self::PgAgent | Self::OracleScheduler
        )
    }

    /// Whether the job keeps a description.
    pub fn supports_description(self) -> bool {
        !matches!(self, Self::PgCron)
    }

    /// One row per job: name, enabled, schedule, description, body.
    pub fn list_query(self) -> &'static str {
        match self {
            Self::SqlServerAgent => {
                "SELECT j.name, j.enabled, ISNULL((SELECT TOP (1) CASE WHEN s.freq_type = 4 AND s.freq_subday_type = 4 THEN CONCAT('every ', s.freq_subday_interval, ' minutes') WHEN s.freq_type = 4 AND s.freq_subday_type = 8 THEN CONCAT('every ', s.freq_subday_interval, ' hours') WHEN s.freq_type = 4 AND s.freq_subday_type = 1 THEN CONCAT('every ', s.freq_interval, ' days') WHEN s.freq_type = 1 THEN 'once' WHEN s.freq_type = 64 THEN 'when the Agent starts' WHEN s.freq_type = 128 THEN 'when the computer is idle' ELSE 'custom' END FROM msdb.dbo.sysjobschedules js JOIN msdb.dbo.sysschedules s ON s.schedule_id = js.schedule_id WHERE js.job_id = j.job_id ORDER BY js.schedule_id), '') AS schedule, ISNULL(j.description, '') AS description, ISNULL((SELECT TOP (1) st.command FROM msdb.dbo.sysjobsteps st WHERE st.job_id = j.job_id ORDER BY st.step_id), '') AS body, ISNULL((SELECT TOP (1) st.database_name FROM msdb.dbo.sysjobsteps st WHERE st.job_id = j.job_id ORDER BY st.step_id), '') AS step_database FROM msdb.dbo.sysjobs j ORDER BY j.name"
            }
            Self::PgAgent => {
                "SELECT j.jobname AS name, j.jobenabled AS enabled, COALESCE((SELECT string_agg(s.jscname, ', ') FROM pgagent.pga_schedule s WHERE s.jscjobid = j.jobid), '') AS schedule, COALESCE(j.jobdesc, '') AS description, COALESCE((SELECT st.jstcode FROM pgagent.pga_jobstep st WHERE st.jstjobid = j.jobid ORDER BY st.jstid LIMIT 1), '') AS body, '' AS step_database, j.jobid::text AS job_id FROM pgagent.pga_job j ORDER BY j.jobname, j.jobid"
            }
            Self::PgCron => {
                "SELECT COALESCE(jobname, jobid::text) AS name, active AS enabled, schedule, '' AS description, command AS body FROM cron.job ORDER BY 1"
            }
            Self::MySqlEvents => {
                "SELECT CONCAT(event_schema, '.', event_name) AS name, CASE WHEN status = 'ENABLED' THEN 1 ELSE 0 END AS enabled, CASE WHEN event_type = 'RECURRING' THEN CONCAT('EVERY ', interval_value, ' ', interval_field) ELSE CONCAT('AT ', execute_at) END AS schedule, COALESCE(event_comment, '') AS description, event_definition AS body FROM information_schema.events ORDER BY event_schema, event_name"
            }
            Self::OracleScheduler => {
                "SELECT owner || '.' || job_name AS name, CASE WHEN enabled = 'TRUE' THEN 1 ELSE 0 END AS enabled, NVL(repeat_interval, ' ') AS schedule, NVL(comments, ' ') AS description, NVL(job_action, ' ') AS body FROM all_scheduler_jobs WHERE owner NOT IN ('SYS', 'SYSTEM', 'ORACLE_OCM', 'EXFSYS', 'XDB', 'DBSNMP', 'AUDSYS', 'GSMADMIN_INTERNAL', 'APEX_PUBLIC_USER') ORDER BY owner, job_name"
            }
        }
    }

    /// Whether the dialog runs the statements in one transaction. PostgreSQL's schedulers keep
    /// their jobs in ordinary tables, so a failed step rolls the whole change back (a pg_cron
    /// rename never loses the job). SQL Server Agent's statements carry their own transaction
    /// (see `agent_transaction`), and MySQL and Oracle commit DDL and scheduler calls on their
    /// own.
    pub fn atomic(self) -> bool {
        matches!(self, Self::PgAgent | Self::PgCron)
    }

    /// Whether the editor's statements open and end a transaction of their own (SQL Server
    /// Agent, see `agent_transaction`): they are then refused while the user has a transaction
    /// open on the connection (GGS-SES-0010), which their COMMIT or ROLLBACK would end too.
    pub fn own_transaction(self) -> bool {
        self == Self::SqlServerAgent
    }

    fn check(self, spec: &JobSpec) -> Result<(), &'static str> {
        if spec.name.trim().is_empty() {
            return Err("Jobs_NameRequired");
        }
        if spec.body.trim().is_empty() {
            return Err("Jobs_BodyRequired");
        }
        if matches!(spec.schedule.set(), Some(Schedule::Native(_))) && !self.supports_native() {
            return Err("Jobs_NativeUnsupported");
        }
        // pgAgent jobs, and pg_cron's name guard, are written inside a
        // `DO $gogosql_job$ … $gogosql_job$` block: no text placed in it may close the quote.
        let quoted: &[&String] = match self {
            Self::PgAgent => &[&spec.body, &spec.name, &spec.description],
            Self::PgCron => &[&spec.name],
            _ => &[],
        };
        if quoted.iter().any(|t| t.contains(PG_DO)) {
            return Err("Jobs_BodyQuote");
        }
        Ok(())
    }

    /// The statements creating a job; [`JobSpec::database`] is where SQL Server Agent runs the
    /// step.
    pub fn create(self, d: &dyn Dialect, spec: &JobSpec) -> Result<Vec<String>, &'static str> {
        self.check(spec)?;
        let name = spec.name.trim();
        if spec.schedule.set().is_none() && !self.supports_unscheduled() {
            return Err("Jobs_ScheduleRequired");
        }
        Ok(match self {
            Self::SqlServerAgent => {
                let mut out = vec![
                    format!(
                        "EXEC msdb.dbo.sp_add_job @job_name = {}, @enabled = {}, @description = {}",
                        nlit(d, name),
                        u8::from(spec.enabled),
                        nlit(d, &spec.description)
                    ),
                    format!(
                        "EXEC msdb.dbo.sp_add_jobstep @job_name = {}, @step_name = {}, @subsystem = N'TSQL', @database_name = {}, @command = {}",
                        nlit(d, name),
                        nlit(d, name),
                        nlit(d, spec.database.trim()),
                        nlit(d, &spec.body)
                    ),
                ];
                if let Some(s) = spec.schedule.set() {
                    out.push(agent_schedule(d, name, s)?);
                }
                out.push(format!(
                    "EXEC msdb.dbo.sp_add_jobserver @job_name = {}",
                    nlit(d, name)
                ));
                vec![agent_transaction(&out)]
            }
            Self::PgAgent => {
                let schedule = match spec.schedule.set() {
                    Some(s) => pgagent_schedule(d, s)?,
                    None => String::new(),
                };
                vec![format!(
                    "DO {PG_DO}\nDECLARE jid integer;\nBEGIN\n  INSERT INTO pgagent.pga_job (jobjclid, jobname, jobdesc, jobenabled) VALUES ((SELECT jclid FROM pgagent.pga_jobclass ORDER BY jclid LIMIT 1), {}, {}, {}) RETURNING jobid INTO jid;\n  INSERT INTO pgagent.pga_jobstep (jstjobid, jstname, jstkind, jstcode, jstdbname, jstenabled) VALUES (jid, {}, 's', {}, current_database(), true);\n  {schedule}\nEND\n{PG_DO}",
                    d.escape_literal(name),
                    d.escape_literal(&spec.description),
                    sql_bool(spec.enabled),
                    d.escape_literal(name),
                    d.escape_literal(&spec.body)
                )]
            }
            Self::PgCron => {
                let line = cron(spec.schedule.set().ok_or("Jobs_ScheduleRequired")?)?;
                // `cron.schedule` with a name already taken replaces that job silently: the
                // guard refuses it first (the editor checks the listed jobs too).
                let mut out = vec![
                    pg_cron_name_free(d, name),
                    format!(
                        "SELECT cron.schedule({}, {}, {})",
                        d.escape_literal(name),
                        d.escape_literal(&line),
                        d.escape_literal(&spec.body)
                    ),
                ];
                if !spec.enabled {
                    out.push(format!(
                        "SELECT cron.alter_job(jobid, active := false) FROM cron.job WHERE {}",
                        pg_cron_job(d, name)
                    ));
                }
                out
            }
            Self::MySqlEvents => {
                let clause = mysql_schedule(spec.schedule.set().ok_or("Jobs_ScheduleRequired")?)?;
                vec![format!(
                    "CREATE EVENT {} ON SCHEDULE {clause} ON COMPLETION PRESERVE {} COMMENT {} DO {}",
                    mysql_name(d, name),
                    if spec.enabled { "ENABLE" } else { "DISABLE" },
                    d.escape_literal(&spec.description),
                    spec.body.trim()
                )]
            }
            Self::OracleScheduler => {
                // A job without a schedule would run once at once and be dropped: it is made
                // disabled and kept, to be run on demand.
                let enabled = spec.enabled && spec.schedule.set().is_some();
                vec![format!(
                    "BEGIN\n  DBMS_SCHEDULER.CREATE_JOB(job_name => {}, job_type => 'PLSQL_BLOCK', job_action => {}, repeat_interval => {}, enabled => {}, auto_drop => FALSE, comments => {});\nEND;",
                    d.escape_literal(name),
                    d.escape_literal(&oracle_action(&spec.body)),
                    oracle_interval(d, spec.schedule.set())?,
                    if enabled { "TRUE" } else { "FALSE" },
                    d.escape_literal(&spec.description)
                )]
            }
        })
    }

    /// The statements changing the job listed as `old` into `spec`: the schedule is kept,
    /// removed or replaced as [`JobSpec::schedule`] says (removing it is refused where the
    /// scheduler needs one). SQL Server Agent's step keeps its database unless
    /// [`JobSpec::database`] names one.
    pub fn alter(
        self,
        d: &dyn Dialect,
        job: &Job,
        spec: &JobSpec,
    ) -> Result<Vec<String>, &'static str> {
        self.check(spec)?;
        let old = job.name.as_str();
        let name = spec.name.trim();
        let renamed = name != old.trim();
        if spec.schedule == ScheduleChange::Remove && !self.supports_unscheduled() {
            return Err("Jobs_ScheduleRequired");
        }
        Ok(match self {
            Self::SqlServerAgent => {
                let mut out = vec![
                    format!(
                        "EXEC msdb.dbo.sp_update_job @job_name = {}{}, @enabled = {}, @description = {}",
                        nlit(d, old),
                        if renamed {
                            format!(", @new_name = {}", nlit(d, name))
                        } else {
                            String::new()
                        },
                        u8::from(spec.enabled),
                        nlit(d, &spec.description)
                    ),
                    format!(
                        "EXEC msdb.dbo.sp_update_jobstep @job_name = {}, @step_id = 1, @command = {}{}",
                        nlit(d, name),
                        nlit(d, &spec.body),
                        if spec.database.trim().is_empty() {
                            String::new()
                        } else {
                            format!(", @database_name = {}", nlit(d, spec.database.trim()))
                        }
                    ),
                ];
                if spec.schedule != ScheduleChange::Keep {
                    out.push(agent_detach_schedules(d, name));
                }
                if let Some(s) = spec.schedule.set() {
                    out.push(agent_schedule(d, name, s)?);
                }
                vec![agent_transaction(&out)]
            }
            Self::PgAgent => {
                let schedule = match &spec.schedule {
                    ScheduleChange::Set(s) => format!(
                        "DELETE FROM pgagent.pga_schedule WHERE jscjobid = jid;\n  {}",
                        pgagent_schedule(d, s)?
                    ),
                    ScheduleChange::Remove => {
                        "DELETE FROM pgagent.pga_schedule WHERE jscjobid = jid;".to_string()
                    }
                    ScheduleChange::Keep => String::new(),
                };
                vec![format!(
                    "DO {PG_DO}\nDECLARE jid integer;\nBEGIN\n  SELECT jobid INTO STRICT jid FROM pgagent.pga_job WHERE {};\n  UPDATE pgagent.pga_job SET jobname = {}, jobdesc = {}, jobenabled = {} WHERE jobid = jid;\n  UPDATE pgagent.pga_jobstep SET jstcode = {} WHERE jstid = (SELECT min(jstid) FROM pgagent.pga_jobstep WHERE jstjobid = jid);\n  {schedule}\nEND\n{PG_DO}",
                    pgagent_job(d, job),
                    d.escape_literal(name),
                    d.escape_literal(&spec.description),
                    sql_bool(spec.enabled),
                    d.escape_literal(&spec.body)
                )]
            }
            Self::PgCron if renamed => {
                // pg_cron cannot rename: the job is scheduled under the new name first and the
                // old one unscheduled last, in one transaction (see [`JobFlavour::atomic`]), so a
                // cron line the server refuses leaves the old job in place.
                spec.schedule.set().ok_or("Jobs_RenameNeedsSchedule")?;
                let mut out = self.create(d, spec)?;
                out.push(self.drop(d, job));
                out
            }
            Self::PgCron => {
                let schedule = match spec.schedule.set() {
                    Some(s) => format!(", schedule := {}", d.escape_literal(&cron(s)?)),
                    None => String::new(),
                };
                vec![format!(
                    "SELECT cron.alter_job(jobid{schedule}, command := {}, active := {}) FROM cron.job WHERE {}",
                    d.escape_literal(&spec.body),
                    sql_bool(spec.enabled),
                    pg_cron_job(d, old.trim())
                )]
            }
            Self::MySqlEvents => {
                let schedule = match spec.schedule.set() {
                    Some(s) => format!(" ON SCHEDULE {}", mysql_schedule(s)?),
                    None => String::new(),
                };
                let rename = if renamed {
                    format!(" RENAME TO {}", mysql_name(d, name))
                } else {
                    String::new()
                };
                vec![format!(
                    "ALTER EVENT {}{schedule}{rename} {} COMMENT {} DO {}",
                    mysql_name(d, old),
                    if spec.enabled { "ENABLE" } else { "DISABLE" },
                    d.escape_literal(&spec.description),
                    spec.body.trim()
                )]
            }
            Self::OracleScheduler => {
                let lines = oracle_changes(d, name, spec)?;
                if renamed {
                    // A rename copies the job under the new name, changes the copy, and drops
                    // the old job last: when anything fails the copy goes and the old job
                    // stays as it was (with its schedule, when the change keeps it).
                    vec![format!(
                        "BEGIN\n  DBMS_SCHEDULER.COPY_JOB({}, {});\n  BEGIN\n{}\n  EXCEPTION WHEN OTHERS THEN\n    DBMS_SCHEDULER.DROP_JOB(job_name => {}, force => TRUE);\n    RAISE;\n  END;\n  DBMS_SCHEDULER.DROP_JOB(job_name => {}, force => TRUE);\nEND;",
                        d.escape_literal(old.trim()),
                        d.escape_literal(name),
                        lines
                            .iter()
                            .map(|l| format!("  {l}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        d.escape_literal(name),
                        d.escape_literal(old.trim()),
                    )]
                } else {
                    vec![format!("BEGIN\n{}\nEND;", lines.join("\n"))]
                }
            }
        })
    }

    /// The statement turning a job on or off.
    pub fn set_enabled(self, d: &dyn Dialect, job: &Job, on: bool) -> String {
        let name = job.name.trim();
        match self {
            Self::SqlServerAgent => format!(
                "EXEC msdb.dbo.sp_update_job @job_name = {}, @enabled = {}",
                nlit(d, name),
                u8::from(on)
            ),
            Self::PgAgent => format!(
                "UPDATE pgagent.pga_job SET jobenabled = {} WHERE {}",
                sql_bool(on),
                pgagent_job(d, job)
            ),
            Self::PgCron => format!(
                "SELECT cron.alter_job(jobid, active := {}) FROM cron.job WHERE {}",
                sql_bool(on),
                pg_cron_job(d, name)
            ),
            Self::MySqlEvents => format!(
                "ALTER EVENT {} {}",
                mysql_name(d, name),
                if on { "ENABLE" } else { "DISABLE" }
            ),
            Self::OracleScheduler => {
                format!("BEGIN {}; END;", oracle_toggle(&d.escape_literal(name), on))
            }
        }
    }

    /// The statement running a job now. pg_cron and MySQL have no such command: the job's
    /// body is run in this session instead (not a MySQL compound `BEGIN … END` body, which
    /// only runs inside a stored program).
    pub fn run_now(self, d: &dyn Dialect, job: &Job) -> Result<String, &'static str> {
        // Agent, pgAgent and the Oracle scheduler all take standard literals.
        let name = job.name.trim();
        match self {
            Self::SqlServerAgent => Ok(format!(
                "EXEC msdb.dbo.sp_start_job @job_name = N{}",
                standard_literal(name)
            )),
            Self::PgAgent => Ok(format!(
                "UPDATE pgagent.pga_job SET jobnextrun = now() WHERE {}",
                pgagent_job(d, job)
            )),
            Self::OracleScheduler => Ok(format!(
                "BEGIN DBMS_SCHEDULER.RUN_JOB(job_name => {}, use_current_session => FALSE); END;",
                standard_literal(name)
            )),
            Self::PgCron | Self::MySqlEvents => {
                let body = job.body.trim();
                if body.is_empty() {
                    Err("Jobs_BodyRequired")
                } else if self == Self::MySqlEvents
                    && body.to_ascii_uppercase().starts_with("BEGIN")
                {
                    Err("Jobs_RunCompound")
                } else {
                    Ok(body.to_string())
                }
            }
        }
    }

    /// The statement deleting a job.
    pub fn drop(self, d: &dyn Dialect, job: &Job) -> String {
        let name = job.name.trim();
        match self {
            Self::SqlServerAgent => {
                format!("EXEC msdb.dbo.sp_delete_job @job_name = {}", nlit(d, name))
            }
            Self::PgAgent => format!("DELETE FROM pgagent.pga_job WHERE {}", pgagent_job(d, job)),
            // The bigint overload: it also removes a job that has no name.
            Self::PgCron => format!(
                "SELECT cron.unschedule(jobid) FROM cron.job WHERE {}",
                pg_cron_job(d, name)
            ),
            Self::MySqlEvents => format!("DROP EVENT {}", mysql_name(d, name)),
            Self::OracleScheduler => format!(
                "BEGIN DBMS_SCHEDULER.DROP_JOB(job_name => {}, force => TRUE); END;",
                d.escape_literal(name)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDialect as AnsiDialect;

    /// A spec setting `schedule`, or keeping the current one.
    /// A listed job with only a name.
    fn named(name: &str) -> Job {
        Job {
            name: name.into(),
            ..Default::default()
        }
    }

    fn spec(schedule: Option<Schedule>) -> JobSpec {
        JobSpec {
            name: "nightly".into(),
            enabled: true,
            schedule: schedule.map_or(ScheduleChange::Keep, ScheduleChange::Set),
            body: "DELETE FROM log WHERE at < now() - interval '1 day'".into(),
            description: "Prune the log".into(),
            database: "shop".into(),
        }
    }

    #[test]
    fn detection_tokens_name_the_flavours() {
        let found = flavours_from(&["pgagent".into(), "pg_cron".into(), "nope".into()]);
        assert_eq!(found, vec![JobFlavour::PgCron, JobFlavour::PgAgent]);
        assert!(detect_query(Engine::Sqlite).is_none());
        assert!(detect_query(Engine::DuckDb).is_none());
        assert!(detect_query(Engine::Oracle).is_some());
    }

    #[test]
    fn rows_become_jobs() {
        let job = Job::from_row(&[
            Some("a".into()),
            Some("t".into()),
            Some("every 5 minutes".into()),
            None,
            Some("SELECT 1".into()),
            Some("shop".into()),
        ]);
        assert!(job.enabled);
        assert_eq!(job.description, "");
        assert_eq!(job.database, "shop");
        assert!(!Job::from_row(&[Some("b".into()), Some("0".into())]).enabled);
    }

    #[test]
    fn agent_jobs_get_a_step_a_schedule_and_a_server() {
        let d = AnsiDialect;
        let sql = JobFlavour::SqlServerAgent
            .create(&d, &spec(Some(Schedule::Every(15, IntervalUnit::Minute))))
            .unwrap();
        assert_eq!(sql.len(), 1);
        let lines: Vec<&str> = sql[0].lines().map(str::trim).collect();
        assert!(lines[4].starts_with("EXEC msdb.dbo.sp_add_job @job_name = N'nightly'"));
        assert!(lines[5].contains("@database_name = N'shop'"));
        assert!(lines[6].contains("@freq_subday_type = 4, @freq_subday_interval = 15"));
        assert!(lines[7].contains("sp_add_jobserver"));
        let err = JobFlavour::SqlServerAgent
            .create(&d, &spec(Some(Schedule::Native("x".into()))))
            .unwrap_err();
        assert_eq!(err, "Jobs_NativeUnsupported");
    }

    #[test]
    fn pg_cron_uses_cron_lines_and_needs_a_schedule() {
        let d = AnsiDialect;
        let sql = JobFlavour::PgCron
            .create(&d, &spec(Some(Schedule::Every(2, IntervalUnit::Hour))))
            .unwrap();
        // A name already taken is refused before cron.schedule could replace that job.
        assert!(sql[0].contains("IF EXISTS (SELECT 1 FROM cron.job WHERE jobname = 'nightly')"));
        assert!(sql[0].contains("RAISE EXCEPTION"));
        assert_eq!(
            sql[1],
            "SELECT cron.schedule('nightly', '0 */2 * * *', 'DELETE FROM log WHERE at < now() - interval ''1 day''')"
        );
        assert_eq!(
            JobFlavour::PgCron.create(&d, &spec(None)).unwrap_err(),
            "Jobs_ScheduleRequired"
        );
        let alter = JobFlavour::PgCron
            .alter(&d, &named("nightly"), &spec(None))
            .unwrap();
        assert!(alter[0].starts_with("SELECT cron.alter_job(jobid, command := "));
        assert!(alter[0].contains(
            "WHERE (jobname = 'nightly' OR (jobname IS NULL AND jobid::text = 'nightly'"
        ));
        // A job scheduled without a name is listed (and addressed) by its id; dropping it uses
        // the bigint overload, which needs no name.
        let drop = JobFlavour::PgCron.drop(&d, &named("42"));
        assert!(
            drop.starts_with("SELECT cron.unschedule(jobid) FROM cron.job WHERE (jobname = '42'")
        );
        assert!(
            JobFlavour::PgCron
                .set_enabled(&d, &named("42"), false)
                .contains("jobid::text = '42'")
        );
    }

    #[test]
    fn removing_a_schedule_is_not_keeping_it() {
        let d = AnsiDialect;
        let remove = JobSpec {
            schedule: ScheduleChange::Remove,
            ..spec(None)
        };
        let agent = JobFlavour::SqlServerAgent
            .alter(&d, &named("nightly"), &remove)
            .unwrap();
        assert!(agent.iter().any(|s| s.contains("sp_detach_schedule")));
        assert!(!agent.iter().any(|s| s.contains("sp_add_jobschedule")));
        assert!(agent[0].contains("@step_id = 1, @command = N'DELETE"));
        assert!(agent[0].contains("@database_name = N'shop'"));
        let unnamed = JobSpec {
            database: String::new(),
            ..spec(None)
        };
        let agent = JobFlavour::SqlServerAgent
            .alter(&d, &named("nightly"), &unnamed)
            .unwrap();
        assert!(!agent[0].contains("@database_name"));
        let kept = JobFlavour::SqlServerAgent
            .alter(&d, &named("nightly"), &spec(None))
            .unwrap();
        assert!(!kept.iter().any(|s| s.contains("sp_detach_schedule")));
        let pga = JobFlavour::PgAgent
            .alter(&d, &named("nightly"), &remove)
            .unwrap();
        assert!(pga[0].contains("DELETE FROM pgagent.pga_schedule WHERE jscjobid = jid;"));
        let ora = JobFlavour::OracleScheduler
            .alter(&d, &named("nightly"), &remove)
            .unwrap();
        assert!(ora[0].contains("SET_ATTRIBUTE_NULL('nightly', 'repeat_interval')"));
        assert!(ora[0].contains("DBMS_SCHEDULER.DISABLE('nightly', force => TRUE)"));
        for f in [JobFlavour::PgCron, JobFlavour::MySqlEvents] {
            assert_eq!(
                f.alter(&d, &named("nightly"), &remove).unwrap_err(),
                "Jobs_ScheduleRequired"
            );
        }
    }

    #[test]
    fn an_oracle_rename_copies_then_drops_the_old_job_last() {
        let d = AnsiDialect;
        let sql = JobFlavour::OracleScheduler
            .alter(&d, &named("HR.OLD_JOB"), &spec(None))
            .unwrap();
        assert_eq!(sql.len(), 1);
        let block = &sql[0];
        let copy = block.find("COPY_JOB('HR.OLD_JOB', 'nightly')").unwrap();
        let undo = block
            .find("EXCEPTION WHEN OTHERS THEN\n    DBMS_SCHEDULER.DROP_JOB(job_name => 'nightly'")
            .unwrap();
        let drop_old = block
            .find("DROP_JOB(job_name => 'HR.OLD_JOB', force => TRUE)")
            .unwrap();
        assert!(copy < undo && undo < drop_old);
        // Keeping the schedule touches no repeat_interval: the copy has the old one.
        assert!(!block.contains("repeat_interval"));
        assert!(block.contains("DBMS_SCHEDULER.ENABLE('nightly')"));
    }

    #[test]
    fn pgagent_refuses_a_name_or_description_closing_the_quote() {
        let d = AnsiDialect;
        for field in [0, 1] {
            let mut s = spec(Some(Schedule::Every(1, IntervalUnit::Hour)));
            if field == 0 {
                s.name = "x$gogosql_job$; DROP TABLE t; --".into();
            } else {
                s.description = "$gogosql_job$".into();
            }
            assert_eq!(
                JobFlavour::PgAgent.create(&d, &s).unwrap_err(),
                "Jobs_BodyQuote"
            );
        }
    }

    #[test]
    fn pgagent_schedules_are_boolean_arrays() {
        let d = AnsiDialect;
        let sql = JobFlavour::PgAgent
            .create(&d, &spec(Some(Schedule::Every(30, IntervalUnit::Minute))))
            .unwrap();
        assert!(sql[0].starts_with("DO $gogosql_job$"));
        let minutes = bool_array(60, |i| i % 30 == 0);
        assert!(sql[0].contains(&minutes));
        assert!(minutes.starts_with("'{t,f"));
        assert_eq!(minutes.matches('t').count(), 2);
        let bad = JobFlavour::PgAgent
            .create(&d, &spec(Some(Schedule::Every(90, IntervalUnit::Minute))))
            .unwrap_err();
        assert_eq!(bad, "Jobs_IntervalOutOfRange");
    }

    #[test]
    fn mysql_events_quote_schema_and_name() {
        let d = AnsiDialect;
        let mut s = spec(Some(Schedule::Every(1, IntervalUnit::Day)));
        s.name = "shop.nightly".into();
        let sql = JobFlavour::MySqlEvents.create(&d, &s).unwrap();
        assert!(sql[0].starts_with(
            "CREATE EVENT \"shop\".\"nightly\" ON SCHEDULE EVERY 1 DAY ON COMPLETION PRESERVE ENABLE"
        ));
        assert_eq!(
            JobFlavour::MySqlEvents.set_enabled(&d, &named("shop.nightly"), false),
            "ALTER EVENT \"shop\".\"nightly\" DISABLE"
        );
        let job = Job {
            name: "shop.nightly".into(),
            body: "BEGIN DO SLEEP(1); END".into(),
            ..Default::default()
        };
        assert_eq!(
            JobFlavour::MySqlEvents.run_now(&d, &job).unwrap_err(),
            "Jobs_RunCompound"
        );
    }

    #[test]
    fn oracle_wraps_statements_in_a_block() {
        let d = AnsiDialect;
        let sql = JobFlavour::OracleScheduler
            .create(&d, &spec(Some(Schedule::Every(6, IntervalUnit::Hour))))
            .unwrap();
        assert!(sql[0].contains("repeat_interval => 'FREQ=HOURLY;INTERVAL=6'"));
        assert!(sql[0].contains("job_action => 'BEGIN DELETE FROM log"));
        let unscheduled = JobFlavour::OracleScheduler.create(&d, &spec(None)).unwrap();
        assert!(unscheduled[0].contains("enabled => FALSE"));
        let renamed = JobFlavour::OracleScheduler
            .alter(&d, &named("old_job"), &spec(None))
            .unwrap();
        assert!(renamed[0].contains("DROP_JOB(job_name => 'old_job', force => TRUE)"));
        let job = Job {
            name: "SCOTT.NIGHTLY".into(),
            ..Default::default()
        };
        assert!(
            JobFlavour::OracleScheduler
                .run_now(&d, &job)
                .unwrap()
                .contains("RUN_JOB(job_name => 'SCOTT.NIGHTLY'")
        );
        // A run in flight must make neither the disable nor the delete fail with ORA-27478.
        assert_eq!(
            JobFlavour::OracleScheduler.set_enabled(&d, &job, false),
            "BEGIN DBMS_SCHEDULER.DISABLE('SCOTT.NIGHTLY', force => TRUE); END;"
        );
        assert_eq!(
            JobFlavour::OracleScheduler.drop(&d, &job),
            "BEGIN DBMS_SCHEDULER.DROP_JOB(job_name => 'SCOTT.NIGHTLY', force => TRUE); END;"
        );
    }

    #[test]
    fn every_flavour_drops_and_toggles() {
        let d = AnsiDialect;
        for f in JobFlavour::ALL {
            assert!(!f.drop(&d, &named("x")).is_empty());
            assert!(!f.set_enabled(&d, &named("x"), true).is_empty());
            assert_eq!(JobFlavour::from_token(f.token()), Some(f));
            assert!(!f.list_query().is_empty());
        }
    }

    #[test]
    fn agent_changes_run_in_one_transaction_and_replace_every_schedule() {
        let d = AnsiDialect;
        let created = JobFlavour::SqlServerAgent
            .create(&d, &spec(Some(Schedule::Every(5, IntervalUnit::Minute))))
            .unwrap();
        assert_eq!(created.len(), 1);
        assert!(created[0].contains("\nSET XACT_ABORT ON;\nBEGIN TRY"));
        // XACT_ABORT is put back as it was, after a failure (before THROW) and after success.
        assert_eq!(
            created[0]
                .matches("IF @ggs_xact_abort = 0 SET XACT_ABORT OFF;")
                .count(),
            2
        );
        assert!(created[0].ends_with("END CATCH;\nIF @ggs_xact_abort = 0 SET XACT_ABORT OFF;"));
        assert!(JobFlavour::SqlServerAgent.own_transaction());
        assert!(!JobFlavour::PgCron.own_transaction());
        assert!(created[0].contains("ROLLBACK TRANSACTION"));
        assert!(
            created[0].find("sp_add_job ").unwrap() < created[0].find("sp_add_jobserver").unwrap()
        );
        let changed = JobFlavour::SqlServerAgent
            .alter(
                &d,
                &named("nightly"),
                &spec(Some(Schedule::Every(15, IntervalUnit::Minute))),
            )
            .unwrap();
        assert_eq!(changed.len(), 1);
        // Every schedule of the job goes by id, not only one with a given name.
        assert!(changed[0].contains("@schedule_id = @schedule_id"));
        assert!(changed[0].contains("ORDER BY js.schedule_id"));
        assert!(
            changed[0].find("sp_detach_schedule").unwrap()
                < changed[0].find("sp_add_jobschedule").unwrap()
        );
        assert!(!JobFlavour::SqlServerAgent.atomic());
        assert!(JobFlavour::PgCron.atomic() && JobFlavour::PgAgent.atomic());
    }

    #[test]
    fn a_pg_cron_rename_schedules_the_new_name_before_dropping_the_old() {
        let d = AnsiDialect;
        let mut renamed = spec(Some(Schedule::Native("*/5 * * * *".into())));
        renamed.name = "fresh".into();
        let sql = JobFlavour::PgCron
            .alter(&d, &named("nightly"), &renamed)
            .unwrap();
        assert!(sql[0].contains("WHERE jobname = 'fresh')"));
        assert!(sql[1].starts_with("SELECT cron.schedule('fresh'"));
        assert!(sql.last().unwrap().starts_with("SELECT cron.unschedule"));
    }

    #[test]
    fn a_pg_cron_name_taken_by_another_listed_job_is_refused() {
        let listed = vec![
            (JobFlavour::PgCron, named("nightly")),
            (JobFlavour::PgCron, named("cleanup")),
            (JobFlavour::PgAgent, named("weekly")),
        ];
        let cleanup = named("cleanup");
        // Renaming onto another job, or creating one with its name.
        assert!(name_taken(
            JobFlavour::PgCron,
            &listed,
            Some(&cleanup),
            "nightly"
        ));
        assert!(name_taken(JobFlavour::PgCron, &listed, None, " nightly "));
        // Keeping its own name, a free name, another scheduler's job.
        assert!(!name_taken(
            JobFlavour::PgCron,
            &listed,
            Some(&cleanup),
            "cleanup"
        ));
        assert!(!name_taken(JobFlavour::PgCron, &listed, None, "fresh"));
        assert!(!name_taken(JobFlavour::PgCron, &listed, None, "weekly"));
        // Schedulers that refuse a duplicate name on their own are not second-guessed.
        assert!(!name_taken(JobFlavour::PgAgent, &listed, None, "weekly"));
    }

    #[test]
    fn pgagent_jobs_are_addressed_by_id() {
        let d = AnsiDialect;
        let job = Job {
            name: "twin".into(),
            id: "7".into(),
            ..Default::default()
        };
        assert!(
            JobFlavour::PgAgent
                .drop(&d, &job)
                .ends_with("WHERE jobid = 7")
        );
        assert!(
            JobFlavour::PgAgent
                .set_enabled(&d, &job, true)
                .ends_with("WHERE jobid = 7")
        );
        assert!(
            JobFlavour::PgAgent
                .run_now(&d, &job)
                .unwrap()
                .ends_with("WHERE jobid = 7")
        );
        let alter = JobFlavour::PgAgent.alter(&d, &job, &spec(None)).unwrap();
        assert!(alter[0].contains("INTO STRICT jid FROM pgagent.pga_job WHERE jobid = 7"));
        let row: Vec<Option<String>> = ["twin", "1", "", "", "", "", "7"]
            .iter()
            .map(|s| Some(s.to_string()))
            .collect();
        assert_eq!(Job::from_row(&row).id, "7");
    }

    #[test]
    fn agent_schedules_are_described_by_their_frequency_type() {
        let q = JobFlavour::SqlServerAgent.list_query();
        assert!(q.contains("WHEN s.freq_type = 4 AND s.freq_subday_type = 1 THEN CONCAT('every ', s.freq_interval, ' days')"));
        assert!(q.contains("ELSE 'custom' END"));
    }
}
