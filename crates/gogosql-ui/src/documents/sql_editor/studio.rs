//! The SQL editor's workbench features: script parameters with a values
//! window, run options (stop on error, commit every N), result titles / chart comments /
//! `/*csv*/` hints, run in a new tab, the current statement underlined, error diagnostics,
//! templates and saved-query keywords, hover cards and Ctrl+click, `*` expansion and JOIN
//! suggestions from foreign keys, the database/schema selector, SQLCMD mode, a dedicated
//! connection, the outline and saved-queries side panel, client statistics and EXPLAIN with
//! options.

use super::SqlEditorDocument;
use crate::commands::{AppCommand, ExecuteScope};
use crate::editor::decorations::Diagnostic;
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::statistics::RunStatistics;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workbench::{self, EditorOp, Engine, prefs, shared, templates};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, GgsResult, MetadataNode, MetadataNodeKind,
    NotificationSeverity, PlanOptions, StatementInfo, StatementRepeat, StatementResult,
    TableDefinition,
};
use gogosql_data::Session;
use gogosql_sql::params::{self, ParameterKind, ParameterValue};
use gogosql_sql::splitter::ScriptRun;
use gogosql_sql::{Dialect, directives, sqlcmd};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Parameter values confirmed in the values window, for the scope and buffer revision the
/// window was built from.
pub(super) struct ApprovedValues {
    scope: ExecuteScope,
    revision: crate::editor::code_editor::Revision,
    values: HashMap<String, String>,
    /// A safety confirmation was asked after the values: only the run that confirmation
    /// starts (a forced one) takes them; a declined confirmation followed by a plain Run asks
    /// for the values again.
    awaiting_confirmation: bool,
}

/// A parameter's row of the values window, with the value remembered for its name.
fn remembered_value(
    remembered: &std::collections::BTreeMap<String, prefs::RememberedValue>,
    name: String,
) -> (String, String, ParameterKind) {
    let r = remembered.get(&name).cloned().unwrap_or_default();
    let kind = match r.kind.as_str() {
        "number" => ParameterKind::Number,
        "raw" => ParameterKind::Raw,
        "null" => ParameterKind::Null,
        _ => ParameterKind::Text,
    };
    (name, r.text, kind)
}

/// What a SQLCMD expansion was made for: a scope of one buffer revision.
type SqlcmdKey = (ExecuteScope, crate::editor::code_editor::Revision);

/// What a saved-query file operation came to.
enum SavedIo {
    Saved,
    /// The file is already there: the user is asked before it is replaced.
    Exists(PathBuf),
    Read(String),
    Deleted,
}

/// A saved-query file operation, queued so none the user asked for is dropped while another
/// runs (**Command** pattern (GoF): each one carries what it needs and runs on its own).
enum SavedOp {
    /// Writes `text`; an existing file only when `overwrite`.
    Write {
        path: PathBuf,
        text: String,
        overwrite: bool,
    },
    Read(PathBuf),
    Delete(PathBuf),
}

impl SavedOp {
    /// Runs the operation (on a background thread).
    fn run(self) -> GgsResult<SavedIo> {
        match self {
            Self::Write {
                path,
                text,
                overwrite,
            } => {
                if !overwrite && path.exists() {
                    return Ok(SavedIo::Exists(path));
                }
                path.parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|_| gogosql_persistence::write_atomic(&path, text.as_bytes()))
                    .map_err(|e| saved_file_error(&path, e))?;
                Ok(SavedIo::Saved)
            }
            Self::Read(path) => std::fs::read_to_string(&path)
                .map(SavedIo::Read)
                .map_err(|e| saved_file_error(&path, e)),
            Self::Delete(path) => {
                std::fs::remove_file(&path).map_err(|e| saved_file_error(&path, e))?;
                Ok(SavedIo::Deleted)
            }
        }
    }
}

/// The file a saved-query name stands for inside `dir`: `/` or `\` separate folders, and the
/// file always ends in `.sql` (added unless the name already ends so), since the panel lists
/// only `.sql` files. `None` for a name with anything but plain parts (a
/// drive, a root, `..`, a `:`), which could leave the folder.
pub(crate) fn saved_query_path(dir: &std::path::Path, name: &str) -> Option<PathBuf> {
    let name = name.trim().replace('\\', "/");
    let mut path = dir.to_path_buf();
    let mut any = false;
    for part in name.split('/').filter(|p| !p.is_empty()) {
        let mut components = std::path::Path::new(part).components();
        match (components.next(), components.next()) {
            // A `:` is a drive or a stream on Windows: refused everywhere, so a name means the
            // same file on every system.
            (Some(std::path::Component::Normal(c)), None) if c == part && !part.contains(':') => {
                path.push(c)
            }
            _ => return None,
        }
        any = true;
    }
    if !any {
        return None;
    }
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
    {
        let mut file = path.file_name()?.to_os_string();
        file.push(".sql");
        path.set_file_name(file);
    }
    Some(path)
}

/// A saved-query file that could not be written, read or deleted (GGS-EDIT-0001).
fn saved_file_error(
    path: &std::path::Path,
    error: std::io::Error,
) -> gogosql_abstractions::GgsError {
    gogosql_abstractions::GgsError::detailed(
        gogosql_abstractions::ErrorDetail::new("Saved_FileFailed")
            .code("GGS-EDIT-0001")
            .arg(path.display())
            .arg(error),
    )
}

/// The most hover cards an editor keeps.
const HOVER_CACHE_LIMIT: usize = 256;

/// The localized name of a kind of catalogue object, as shown on a hover card.
pub(crate) fn node_kind_label(kind: MetadataNodeKind) -> String {
    t(crate::tools::explorer::node_kind_key(kind)).to_string()
}

/// What [`SqlEditorDocument::prepare_run`] hands to the runner.
pub(super) struct PreparedRun {
    pub statements: Vec<StatementInfo>,
    /// `GO n` batches, repeated by the runner instead of copied.
    pub repeats: Vec<StatementRepeat>,
    pub stop_on_error: bool,
}

/// What is derived from the whole buffer, for one revision and dialect.
struct TextCache {
    /// (buffer revision, dialect identity).
    key: (crate::editor::code_editor::Revision, usize),
    statements: Vec<StatementInfo>,
    parameters: Vec<(usize, usize)>,
    /// Built when the outline is first shown for this revision.
    outline: Option<Vec<OutlineRow>>,
}

/// An outline entry with its captions laid out once, when the outline is built, not per frame.
struct OutlineRow {
    item: directives::OutlineItem,
    caption: String,
    /// The captions of `item.children`, in order.
    children: Vec<String>,
}

impl OutlineRow {
    fn new(item: directives::OutlineItem) -> Self {
        let caption = format!("{}  {}", item.line, item.label);
        let children = item
            .children
            .iter()
            .map(|c| format!("WITH {}", c.label))
            .collect();
        Self {
            item,
            caption,
            children,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SideTab {
    #[default]
    Outline,
    Saved,
}

/// The values window shown before a run with parameters.
pub(super) struct ParamsPrompt {
    scope: ExecuteScope,
    /// The buffer revision the names were found in: a Run after the text changed finds them
    /// again first.
    revision: crate::editor::code_editor::Revision,
    values: Vec<(String, String, ParameterKind)>,
    focus: bool,
    /// Opened for a run (only Run), or from the menu (Save keeps the values without running).
    for_run: bool,
    /// The run it was opened for keeps the tabs already there ("Run in new tab").
    new_tab: bool,
}

/// The database / schema selector (`gestures::PICK_DATABASE` / `PICK_SCHEMA`).
pub(super) struct Picker {
    schema: bool,
    pending: Option<Pending<Vec<String>>>,
    items: Vec<String>,
    /// `items` in lower case, for the filter (made once when the list arrives).
    lowered: Vec<String>,
    filter: String,
    error: Option<String>,
}

/// A "Load more" reading from a server-side cursor: (tab, limit asked, session, rows).
type CursorFetch = (
    u64,
    usize,
    Arc<Session>,
    Pending<Option<gogosql_data::CursorBatch>>,
);

impl Studio {
    /// Keeps a hover card, dropping the oldest past [`HOVER_CACHE_LIMIT`].
    fn remember_hover(&mut self, word: String, card: Option<String>) {
        if self.hover_cache.insert(word.clone(), card).is_none() {
            self.hover_order.push_back(word);
            while self.hover_order.len() > HOVER_CACHE_LIMIT {
                if let Some(old) = self.hover_order.pop_front() {
                    self.hover_cache.remove(&old);
                }
            }
        }
    }

    /// Another session, database or schema: everything read from the old catalogue no longer
    /// applies. The hover cards are forgotten, and the lookups still running (hover, Ctrl+click,
    /// Expand `*`, JOIN suggestions, name checks) are cancelled and dropped, so none of them
    /// opens or inserts an object of the old catalogue against the new one.
    pub(super) fn forget_session_caches(&mut self) {
        self.hover_cache.clear();
        self.hover_order.clear();
        self.hover_word.clear();
        if let Some((_, pending)) = self.hover_pending.take() {
            pending.cancel();
        }
        if let Some(pending) = self.ctrl_click.take() {
            pending.cancel();
        }
        if let Some(pending) = self.expand.take() {
            pending.cancel();
        }
        if let Some(pending) = self.joins.take() {
            pending.cancel();
        }
        if let Some(pending) = self.unknown_pending.take() {
            pending.cancel();
        }
        self.join_items = None;
    }
}

#[derive(Default)]
pub(super) struct Studio {
    pub sqlcmd: bool,
    pub side: bool,
    side_tab: SideTab,
    params: Option<ParamsPrompt>,
    /// Values the user confirmed, for a scope and buffer revision: every attempt to start that
    /// run (a confirmation asked on the way included) uses them until the run begins or the
    /// values window is cancelled.
    pub(super) approved: Option<ApprovedValues>,
    /// Where the statements of the current run came from in the buffer.
    pub(super) sources: super::source_map::RunSources,
    stats: Option<RunStatistics>,
    history: Vec<RunStatistics>,
    hover_word: String,
    /// Hover cards already read, bounded ([`HOVER_CACHE_LIMIT`], oldest dropped first).
    hover_cache: HashMap<String, Option<String>>,
    hover_order: std::collections::VecDeque<String>,
    hover_pending: Option<(String, Pending<Option<String>>)>,
    ctrl_click: Option<Pending<Option<MetadataNode>>>,
    expand: Option<Pending<Option<(usize, usize, String)>>>,
    /// The buffer revision Expand `*` read its byte range from: a result for another
    /// revision would replace the wrong text, so it is dropped.
    expand_revision: crate::editor::code_editor::Revision,
    joins: Option<Pending<Vec<String>>>,
    join_items: Option<Vec<String>>,
    picker: Option<Picker>,
    use_pending: Option<Pending<Vec<StatementResult>>>,
    /// The tab, which result set of the statement it shows, and the run reading it again.
    load_more: Option<(u64, usize, Pending<Vec<StatementResult>>)>,
    /// A "Load more" reading from a server-side cursor: (tab, limit asked, session, rows).
    cursor_more: Option<CursorFetch>,
    dedicated: Option<Pending<Arc<Session>>>,
    pub owns_session: bool,
    /// The saved queries, each with its label (its path inside the folder), made once.
    saved: Option<Vec<(PathBuf, String)>>,
    /// The saved-queries folder being listed in the background.
    saved_listing: Option<Pending<Vec<(PathBuf, String)>>>,
    /// A saved-query file being written, read or deleted in the background.
    saved_io: Option<Pending<SavedIo>>,
    /// Saved-query operations waiting for the one running, in the order they were asked for.
    saved_queue: std::collections::VecDeque<SavedOp>,
    save_name: String,
    pub diagnostics: Vec<Diagnostic>,
    /// `diagnostics` or `unknown` changed since the editor's copy was made.
    pub(super) diagnostics_dirty: bool,
    /// The buffer split once per change (statement, parameters, outline), never per frame.
    text_cache: Option<TextCache>,
    /// (preferences revision, saved-keywords generation) the triggers and macros were built for.
    triggers_key: Option<(u64, u64)>,
    pub explain_options: Option<PlanOptions>,
    /// Unknown tables and columns found in the text (warnings).
    pub(super) unknown: Vec<Diagnostic>,
    /// When the text (or the session) last changed without the names being checked since.
    pub(super) unknown_due: Option<std::time::Instant>,
    unknown_pending: Option<Pending<Vec<gogosql_data::completion::UnknownName>>>,
    /// SQLCMD expansion (it reads `:r` files) running off the interface thread for a run, for
    /// a scope and buffer revision.
    /// The `bool` is the run's "new tab" flag, handed back to the run it restarts.
    sqlcmd_pending: Option<(SqlcmdKey, bool, Pending<sqlcmd::SqlcmdScript>)>,
    /// The expanded script of a scope and revision: every attempt to start that run (values
    /// window, confirmations) takes it, until the run begins or the text changes.
    sqlcmd_ready: Option<(SqlcmdKey, sqlcmd::SqlcmdScript)>,
}

impl Studio {
    /// A fresh state whose names are checked once the editor is first drawn.
    pub(super) fn checking_names() -> Self {
        Self {
            unknown_due: Some(std::time::Instant::now()),
            ..Default::default()
        }
    }
}

/// How long typing must pause before the names are checked against the catalogue.
pub const UNKNOWN_NAMES_IDLE: std::time::Duration = std::time::Duration::from_millis(700);

/// The warnings for the names the catalogue does not know.
pub fn unknown_diagnostics(found: &[gogosql_data::completion::UnknownName]) -> Vec<Diagnostic> {
    use gogosql_data::completion::UnknownKind;
    found
        .iter()
        .map(|u| Diagnostic {
            start: u.start,
            end: u.end,
            message: match u.kind {
                UnknownKind::Table => tf("Editor_UnknownTable", &[&u.name]),
                UnknownKind::Column => tf(
                    "Editor_UnknownColumn",
                    &[&u.name, &u.table.clone().unwrap_or_default()],
                ),
            },
            error: false,
        })
        .collect()
}

/// The tables a statement reads and their aliases, as (schema, name, alias).
fn sources(session: &Session, text: &str, caret: usize) -> Vec<(Option<String>, String, String)> {
    gogosql_sql::completion::read_sources(text, caret, Some(session.dialect().splitter_options()))
        .into_iter()
        .map(|s| (s.schema_name, s.name, s.alias))
        .collect()
}

/// The catalogue node of a table named in SQL (exact name, schema when given).
fn find_table(
    session: &Session,
    schema: Option<&str>,
    name: &str,
) -> GgsResult<Option<MetadataNode>> {
    let found = session.find_objects(name, 20)?.unwrap_or_default();
    Ok(found
        .into_iter()
        .map(|(n, _)| n)
        .filter(|n| {
            matches!(
                n.kind,
                MetadataNodeKind::Table
                    | MetadataNodeKind::View
                    | MetadataNodeKind::MaterializedView
            )
        })
        .filter(|n| n.name.eq_ignore_ascii_case(name))
        .find(|n| {
            schema.is_none_or(|s| {
                n.schema_name
                    .as_deref()
                    .is_some_and(|x| x.eq_ignore_ascii_case(s))
            })
        }))
}

fn definition(
    session: &Session,
    schema: Option<&str>,
    name: &str,
) -> GgsResult<Option<(MetadataNode, TableDefinition)>> {
    let Some(node) = find_table(session, schema, name)? else {
        return Ok(None);
    };
    Ok(session.table_definition(&node)?.map(|d| (node, d)))
}

/// The schema and name of an identifier the pointer is on, without the quotes of any engine
/// (`"x"`, `[x]`, `` `x` ``). The one reading of a word shared by hover cards and Ctrl+click.
fn split_word(word: &str) -> (Option<String>, String) {
    fn bare(part: &str) -> String {
        let part = part.trim();
        let inner = [('"', '"'), ('[', ']'), ('`', '`')]
            .iter()
            .find_map(|(open, close)| part.strip_prefix(*open)?.strip_suffix(*close));
        inner.unwrap_or(part).to_string()
    }
    match word.rsplit_once('.') {
        Some((s, n)) => (Some(bare(s)), bare(n)),
        None => (None, bare(word)),
    }
}

/// The card shown when the pointer rests on an identifier.
fn hover_card(session: &Session, word: &str) -> GgsResult<Option<String>> {
    let (schema, name) = split_word(word);
    if let Some((node, def)) = definition(session, schema.as_deref(), &name)? {
        let mut out = format!(
            "{} {}\n",
            node_kind_label(node.kind),
            node.qualified_name.clone().unwrap_or(node.name.clone())
        );
        for c in def.columns.iter().take(14) {
            // The key mark comes from the icon font: an emoji has no glyph on every system.
            out.push_str(&format!(
                "  {}{}{}  {}{}\n",
                if c.is_primary_key {
                    crate::icons::KEY
                } else {
                    ""
                },
                if c.is_primary_key { " " } else { "" },
                c.name,
                c.type_name,
                if c.is_nullable { "" } else { " NOT NULL" }
            ));
        }
        if def.columns.len() > 14 {
            out.push_str(&format!("  … +{}\n", def.columns.len() - 14));
        }
        for fk in def.foreign_keys.iter().take(4) {
            out.push_str(&format!(
                "  → {} ({})\n",
                fk.referenced_table,
                fk.columns.join(", ")
            ));
        }
        return Ok(Some(out.trim_end().to_string()));
    }
    let found = session.find_objects(&name, 10)?.unwrap_or_default();
    Ok(found
        .into_iter()
        .find(|(n, _)| n.name.eq_ignore_ascii_case(&name))
        .map(|(n, path)| {
            format!(
                "{} {}\n{}",
                node_kind_label(n.kind),
                n.reference_name().unwrap_or(&n.name),
                path.join(" › ")
            )
        }))
}

/// The `*` of the statement around the caret replaced by its columns: (start, end, columns).
fn expand_star(
    session: &Session,
    text: &str,
    caret: usize,
    statement: &StatementInfo,
) -> GgsResult<Option<(usize, usize, String)>> {
    let dialect = session.dialect();
    let tokens =
        gogosql_sql::tokenizer::tokenize(&statement.text, Some(dialect.splitter_options()));
    let mut previous = "";
    let mut star = None;
    for token in tokens.iter().filter(|t| t.is_significant()) {
        if token.text == "*"
            && (previous.eq_ignore_ascii_case("SELECT")
                || previous == ","
                || previous.eq_ignore_ascii_case("DISTINCT"))
        {
            star = Some(statement.start_offset + token.start);
            break;
        }
        if token.text.eq_ignore_ascii_case("FROM") {
            break;
        }
        previous = token.text;
    }
    let Some(at) = star else { return Ok(None) };
    let tables = sources(session, text, caret);
    let qualify = tables.len() > 1;
    let mut columns = Vec::new();
    for (schema, name, alias) in &tables {
        if let Some((node, def)) = definition(session, schema.as_deref(), name)? {
            for c in &def.columns {
                let col = dialect.quote_identifier(&c.name);
                columns.push(if qualify {
                    format!("{}.{col}", qualifier(dialect.as_ref(), &node, alias))
                } else {
                    col
                });
            }
        }
    }
    if columns.is_empty() {
        return Ok(None);
    }
    Ok(Some((at, at + 1, columns.join(",\n       "))))
}

/// What names a table of the statement in front of a column: its alias as the user wrote it,
/// or else the catalogue's own name of the table (`node`), quoted by the dialect. The name the
/// user typed is never quoted: an engine that folds unquoted names (`Orders` stored as `orders`
/// or `ORDERS`) would read the quoted spelling as another table.
fn qualifier(dialect: &dyn Dialect, node: &MetadataNode, alias: &str) -> String {
    if alias.is_empty() {
        dialect.quote_identifier(&node.name)
    } else {
        alias.to_string()
    }
}

/// JOIN clauses the foreign keys of the statement's tables suggest.
fn suggest_joins(session: &Session, text: &str, caret: usize) -> GgsResult<Vec<String>> {
    let dialect = session.dialect();
    let tables = sources(session, text, caret);
    // Every name a suggested alias could clash with: the statement's tables and aliases, then
    // each alias already suggested (two foreign keys may shorten to the same letters).
    let mut taken: Vec<String> = tables
        .iter()
        .flat_map(|(_, n, a)| [n.to_lowercase(), a.to_lowercase()])
        .filter(|n| !n.is_empty())
        .collect();
    let mut out = Vec::new();
    for (schema, name, alias) in &tables {
        let Some((node, def)) = definition(session, schema.as_deref(), name)? else {
            continue;
        };
        let from = qualifier(dialect.as_ref(), &node, alias);
        for fk in &def.foreign_keys {
            let target = fk.referenced_table.clone();
            let short: String = target
                .chars()
                .filter(|c| c.is_alphanumeric())
                .take(3)
                .collect::<String>()
                .to_lowercase();
            let short = unique_alias(&short, &taken);
            let on: Vec<String> = fk
                .columns
                .iter()
                .zip(&fk.referenced_columns)
                .map(|(c, r)| {
                    format!(
                        "{short}.{} = {from}.{}",
                        dialect.quote_identifier(r),
                        dialect.quote_identifier(c)
                    )
                })
                .collect();
            let table = dialect.qualified_name(
                fk.referenced_schema.as_deref().filter(|s| !s.is_empty()),
                &target,
            );
            let line = format!("JOIN {table} {short} ON {}", on.join(" AND "));
            if !out.contains(&line) {
                out.push(line);
                taken.push(short);
            }
        }
    }
    Ok(out)
}

/// `short` if no name in `taken` (lower case) uses it, else `short` with the first free
/// number after it (`t` for an empty one).
fn unique_alias(short: &str, taken: &[String]) -> String {
    let short = if short.is_empty() { "t" } else { short };
    if !taken.iter().any(|t| t == short) {
        return short.to_string();
    }
    (1..)
        .map(|n| format!("{short}{n}"))
        .find(|c| !taken.contains(c))
        .unwrap_or_default()
}

/// The databases or schemas the selector offers.
fn list_targets(session: &Session, schema: bool) -> GgsResult<Vec<String>> {
    let wanted = if schema {
        MetadataNodeKind::Schema
    } else {
        MetadataNodeKind::Database
    };
    let mut out = Vec::new();
    let mut frontier = session.roots()?;
    for _ in 0..3 {
        let mut next = Vec::new();
        for node in frontier {
            if node.kind == wanted {
                if !out.contains(&node.name) {
                    out.push(node.name.clone());
                }
            } else if node.has_children
                && matches!(
                    node.kind,
                    MetadataNodeKind::Folder | MetadataNodeKind::Database
                )
            {
                let key = node
                    .display_name_key
                    .clone()
                    .unwrap_or_default()
                    .to_lowercase();
                if node.kind == MetadataNodeKind::Database
                    || key.contains("schema")
                    || key.contains("database")
                {
                    next.extend(session.children(&node).unwrap_or_default());
                }
            }
        }
        if next.is_empty() || !out.is_empty() {
            break;
        }
        frontier = next;
    }
    Ok(out)
}

/// The statement that switches the session's database or schema, by engine.
pub fn use_statement(
    engine: Engine,
    dialect: &dyn Dialect,
    name: &str,
    schema: bool,
) -> Option<String> {
    let q = dialect.quote_identifier(name);
    match (engine, schema) {
        (Engine::SqlServer, false) | (Engine::MySql, _) | (Engine::DuckDb, _) => {
            Some(format!("USE {q}"))
        }
        (Engine::PostgreSql, true) => Some(format!("SET search_path TO {q}")),
        (Engine::Oracle, true) => Some(format!("ALTER SESSION SET CURRENT_SCHEMA = {q}")),
        _ => None,
    }
}

fn spawn<T: Send + 'static>(
    state: &AppState,
    session: &Arc<Session>,
    key: &'static str,
    work: impl FnOnce(&Session) -> GgsResult<T> + Send + 'static,
) -> Pending<T> {
    let worker = session.clone();
    let descriptor = BackgroundTaskDescriptor::new(key)
        .category(BackgroundTaskCategory::Metadata)
        .owner(session.id().to_string());
    state.spawn(descriptor, move |_, _| work(&worker))
}

/// Every `.sql` file under `dir` (four folders deep at most), sorted.
pub fn list_sql_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>, depth: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() && depth < 4 {
                walk(&p, out, depth + 1);
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql")) {
                out.push(p);
            }
        }
    }
    walk(dir, &mut out, 0);
    out
}

impl SqlEditorDocument {
    /// A SQL editor with its own connection to `session`'s server.
    pub fn dedicated(id: super::DocumentId, session: Arc<Session>, state: &mut AppState) -> Self {
        let name = crate::workspace::connection_name(session.descriptor());
        let mut doc = Self::new(
            id,
            super::TitleSource::Custom(tf("Editor_DedicatedTitle", &[&name])),
            String::new(),
            None,
        );
        let connections = state.connections.clone();
        let descriptor = session.descriptor().clone();
        let task = BackgroundTaskDescriptor::new("Editor_DedicatedConnecting")
            .category(BackgroundTaskCategory::Connection)
            .args(&[&name]);
        doc.studio.dedicated = Some(state.spawn(task, move |_, cancel| {
            connections.connect(&descriptor, cancel)
        }));
        doc
    }

    /// Runs an editor operation from a menu or a shortcut.
    pub fn workbench_op(&mut self, op: EditorOp, state: &mut AppState) {
        match op {
            EditorOp::InsertUuid => self.editor.insert(&uuid::Uuid::new_v4().to_string()),
            EditorOp::DuplicateLine => self.editor.duplicate_line(),
            EditorOp::InsertText(text) => self.editor.insert(&text),
            EditorOp::OverwriteSavedQuery(path) => self.save_query(path, true, state),
            EditorOp::DeleteSavedQuery(path) => self.saved_file_op(path, true, state),
            EditorOp::RunInNewTab => self.run(ExecuteScope::Default, true, false, state),
            EditorOp::StackResults(stack) => {
                state.settings.ext.stack_results = stack;
                state.save_settings();
            }
            EditorOp::ExplainWith(options) => {
                self.studio.explain_options = Some(options);
                self.explain(state);
            }
            EditorOp::ToggleSqlcmd => {
                // The one owner of the SQLCMD switch: the menu's checkbox comes here too.
                self.studio.sqlcmd = !self.studio.sqlcmd;
                state.notify_simple(
                    NotificationSeverity::Information,
                    if self.studio.sqlcmd {
                        "Editor_SqlcmdOn"
                    } else {
                        "Editor_SqlcmdOff"
                    },
                    None,
                    &[],
                );
            }
            EditorOp::PickDatabase | EditorOp::PickSchema => {
                let schema = op == EditorOp::PickSchema;
                let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
                    state.notify_simple(
                        NotificationSeverity::Warning,
                        "Execution_NoConnection",
                        None,
                        &[],
                    );
                    return;
                };
                let pending = spawn(state, &session, "Editor_ReadingTargets", move |s| {
                    list_targets(s, schema)
                });
                self.studio.picker = Some(Picker {
                    schema,
                    pending: Some(pending),
                    items: Vec::new(),
                    lowered: Vec::new(),
                    filter: String::new(),
                    error: None,
                });
            }
            EditorOp::ManageVariables => {
                // The window with every parameter of the script, values remembered.
                let names = self.parameter_names(ExecuteScope::Script, state);
                if names.is_empty() {
                    state.notify_simple(
                        NotificationSeverity::Information,
                        "Params_None",
                        None,
                        &[],
                    );
                } else {
                    let revision = self.editor.revision();
                    self.open_params(ExecuteScope::Script, revision, names, false, false);
                }
            }
            EditorOp::ToggleSidePanel => self.studio.side = !self.studio.side,
            EditorOp::ShowStatistics => {
                if self.studio.history.is_empty() {
                    state.notify_simple(
                        NotificationSeverity::Information,
                        "Stats_NoRuns",
                        None,
                        &[],
                    );
                } else {
                    self.results.push_statistics(self.studio.history.clone());
                }
            }
            EditorOp::ExpandStar | EditorOp::SuggestJoins => {
                let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
                    state.notify_simple(
                        NotificationSeverity::Warning,
                        "Execution_NoConnection",
                        None,
                        &[],
                    );
                    return;
                };
                let text = self.editor.text().to_string();
                let caret = self.editor.caret_byte();
                let all = session.dialect().split(&text);
                let Some(statement) = crate::editor::text_ops::statement_at(&all, caret).cloned()
                else {
                    return;
                };
                if op == EditorOp::ExpandStar {
                    self.studio.expand_revision = self.editor.revision();
                    self.studio.expand =
                        Some(spawn(state, &session, "Editor_ExpandingStar", move |s| {
                            expand_star(s, &text, caret, &statement)
                        }));
                } else {
                    self.studio.joins =
                        Some(spawn(state, &session, "Editor_SuggestingJoins", move |s| {
                            suggest_joins(s, &text, caret)
                        }));
                }
            }
        }
    }

    // ---- running ----------------------------------------------------------------------------

    fn parameter_names(&self, scope: ExecuteScope, state: &AppState) -> Vec<String> {
        let Some(dialect) = self.dialect(state) else {
            return Vec::new();
        };
        let statements = self.statements_for(scope, dialect.as_ref());
        let mut names = Vec::new();
        for s in &statements {
            for n in
                params::distinct_names(&params::find(&s.text, Some(dialect.splitter_options())))
            {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
        names
    }

    /// The values window for `names`, found in the buffer at `revision`, each with its
    /// remembered value. `for_run`: opened by a run (Run only) rather than from the menu.
    fn open_params(
        &mut self,
        scope: ExecuteScope,
        revision: crate::editor::code_editor::Revision,
        names: Vec<String>,
        for_run: bool,
        new_tab: bool,
    ) {
        let remembered = prefs::read(|p| p.variables.clone());
        let values = names
            .into_iter()
            .map(|n| remembered_value(&remembered, n))
            .collect();
        self.studio.params = Some(ParamsPrompt {
            scope,
            revision,
            values,
            focus: true,
            for_run,
            new_tab,
        });
    }

    /// The statements to run: SQLCMD expanded, parameters replaced. `None` when the run waits
    /// for the values window or cannot start.
    /// `forced`: the run a confirmation started (values approved before it are taken).
    pub(super) fn prepare_run(
        &mut self,
        scope: ExecuteScope,
        new_tab: bool,
        script: ScriptRun,
        dialect: &dyn Dialect,
        forced: bool,
        state: &mut AppState,
    ) -> Option<PreparedRun> {
        let mut stop_on_error = prefs::read(|p| p.stop_on_error);
        let ScriptRun {
            mut statements,
            mut repeats,
        } = script;
        let revision = self.editor.revision();
        let mut sources = super::source_map::RunSources::from_buffer(revision, &statements);
        if self.studio.sqlcmd {
            // The expansion reads files, so it runs as a task; when it is done the run starts
            // again and takes the expanded script.
            let key = (scope, revision);
            // An expansion of other text or another scope is stale.
            if self
                .studio
                .sqlcmd_ready
                .as_ref()
                .is_some_and(|(k, _)| *k != key)
            {
                self.studio.sqlcmd_ready = None;
            }
            let script = match &self.studio.sqlcmd_ready {
                Some((_, script)) => script,
                None => {
                    if self
                        .studio
                        .sqlcmd_pending
                        .as_ref()
                        .is_none_or(|(k, _, _)| *k != key)
                    {
                        // The text as written: its batches and `GO n` are the script's.
                        let source = self
                            .text_for(scope, dialect)
                            .map(|(text, ..)| text.to_string())
                            .unwrap_or_default();
                        let file = self.path.clone();
                        let descriptor = BackgroundTaskDescriptor::new("Editor_SqlcmdExpanding")
                            .category(BackgroundTaskCategory::Query);
                        let pending = state.spawn(descriptor, move |_, _| {
                            sqlcmd::expand(&source, file.as_deref(), &|p| {
                                std::fs::read_to_string(p)
                            })
                            .map_err(Into::into)
                        });
                        self.studio.sqlcmd_pending = Some((key, new_tab, pending));
                    }
                    return None;
                }
            };
            stop_on_error = script.stop_on_error;
            // `GO n`: each batch is split once and kept once; the runner repeats it.
            (statements, repeats) = script.statements(dialect);
            // The expanded script is not the buffer: its positions map to nothing.
            sources = super::source_map::RunSources::detached();
        }
        let options = dialect.splitter_options().clone();
        let found: Vec<Vec<params::Parameter>> = statements
            .iter()
            .map(|s| params::find(&s.text, Some(&options)))
            .collect();
        if found.iter().any(|f| !f.is_empty()) {
            let mut names = Vec::new();
            for f in &found {
                for n in params::distinct_names(f) {
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
            }
            // Values of this scope and text, for every name found, and not left behind by a
            // confirmation the user declined.
            let approved = self.studio.approved.as_ref().filter(|a| {
                a.scope == scope
                    && a.revision == revision
                    && (forced || !a.awaiting_confirmation)
                    && names.iter().all(|n| a.values.contains_key(n))
            });
            let Some(approved) = approved else {
                self.studio.approved = None;
                self.open_params(scope, revision, names, true, new_tab);
                return None;
            };
            let values = &approved.values;
            for (s, f) in statements.iter_mut().zip(&found) {
                if !f.is_empty() {
                    let (text, splices) = params::substitute_mapped(&s.text, f, values);
                    s.text = text;
                    s.length = s.text.len();
                    sources.set_splices(s.index, splices);
                }
            }
        }
        self.studio.sources = sources;
        Some(PreparedRun {
            statements,
            repeats,
            stop_on_error,
        })
    }

    /// The values window; Run writes the values and starts the run again, Save (opened from
    /// the menu) only writes them.
    pub(super) fn params_window(&mut self, ctx: &egui::Context, state: &mut AppState) {
        let Some(mut prompt) = self.studio.params.take() else {
            return;
        };
        let mut open = true;
        let mut run = false;
        let mut save = false;
        let mut cancelled = false;
        let p = Palette::of(ctx);
        egui::Window::new(t("Params_Title"))
            .id(egui::Id::unique(("params", self.id)))
            .open(&mut open)
            .collapsible(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(t("Params_Hint"))
                        .size(12.0)
                        .color(p.ink_muted),
                );
                egui::Grid::new(("params_grid", self.id))
                    .num_columns(3)
                    .show(ui, |ui| {
                        for (i, (name, text, kind)) in prompt.values.iter_mut().enumerate() {
                            ui.label(RichText::new(name.as_str()).monospace());
                            let r = widgets::name_field(
                                ui.add_enabled(
                                    *kind != ParameterKind::Null,
                                    egui::TextEdit::singleline(text).desired_width(200.0),
                                ),
                                name,
                            );
                            if i == 0 && std::mem::take(&mut prompt.focus) {
                                r.request_focus();
                            }
                            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                run = true;
                            }
                            let named = egui::ComboBox::from_id_salt(("pkind", self.id, i))
                                .width(80.0)
                                .selected_text(kind_label(kind))
                                .show_ui(ui, |ui| {
                                    for k in [
                                        ParameterKind::Text,
                                        ParameterKind::Number,
                                        ParameterKind::Raw,
                                        ParameterKind::Null,
                                    ] {
                                        let label = kind_label(&k);
                                        ui.selectable_value(kind, k, label);
                                    }
                                });
                            crate::widgets::name_combo(&named.response, t("A11y_ParamKind"));
                            ui.end_row();
                        }
                    });
                ui.horizontal(|ui| {
                    if ui
                        .add(widgets::AccentButton::new(t("Params_Run")).run())
                        .clicked()
                    {
                        run = true;
                    }
                    if !prompt.for_run
                        && widgets::button(ui, Some(icons::SAVE), t("Params_Save")).clicked()
                    {
                        save = true;
                    }
                    if ui.button(t("Common_Cancel")).clicked() {
                        cancelled = true;
                    }
                });
            });
        // The text changed while the window was open: the names are found again, and a new
        // one is shown for a value before anything runs.
        let revision = self.editor.revision();
        if (run || save) && prompt.revision != revision {
            let names = self.parameter_names(prompt.scope, state);
            let remembered = prefs::read(|p| p.variables.clone());
            let mut values = Vec::with_capacity(names.len());
            let mut added = false;
            for name in names {
                match prompt.values.iter().position(|(n, _, _)| *n == name) {
                    Some(i) => values.push(prompt.values.swap_remove(i)),
                    None => {
                        added = true;
                        values.push(remembered_value(&remembered, name));
                    }
                }
            }
            prompt.values = values;
            prompt.revision = revision;
            if added {
                self.studio.params = Some(prompt);
                return;
            }
        }
        if run || save {
            let dialect = self.dialect(state);
            let mut values = HashMap::new();
            let mut bad = None;
            for (name, text, kind) in &prompt.values {
                let value = ParameterValue {
                    text: text.clone(),
                    kind: kind.clone(),
                };
                let escape = |s: &str| match &dialect {
                    Some(d) => d.escape_literal(s),
                    None => format!("'{}'", s.replace('\'', "''")),
                };
                match value.render(&escape) {
                    Ok(sql) => {
                        values.insert(name.clone(), sql);
                    }
                    Err(_) => bad = Some(name.clone()),
                }
            }
            if let Some(name) = bad {
                state.notify_simple(
                    NotificationSeverity::Warning,
                    "Params_NotANumber",
                    None,
                    std::slice::from_ref(&name),
                );
                self.studio.params = Some(prompt);
                return;
            }
            prefs::update(|p| {
                for (name, text, kind) in &prompt.values {
                    p.variables.insert(
                        name.clone(),
                        prefs::RememberedValue {
                            text: text.clone(),
                            kind: match kind {
                                ParameterKind::Number => "number",
                                ParameterKind::Raw => "raw",
                                ParameterKind::Null => "null",
                                ParameterKind::Text => "text",
                            }
                            .into(),
                        },
                    );
                }
            });
            if run {
                self.studio.approved = Some(ApprovedValues {
                    scope: prompt.scope,
                    revision: prompt.revision,
                    values,
                    awaiting_confirmation: false,
                });
                self.run(prompt.scope, prompt.new_tab, true, state);
            }
        } else if open && !cancelled {
            self.studio.params = Some(prompt);
        } else {
            self.studio.approved = None;
        }
    }

    /// A statement outcome arrives: statistics, diagnostics, titles, charts and format hints.
    pub(super) fn push_result(
        &mut self,
        source: uuid::Uuid,
        result: StatementResult,
        state: &AppState,
    ) {
        if let Some(stats) = &mut self.studio.stats {
            stats.add(&result);
        }
        let statement = result.statement();
        let buffer = self.editor.text();
        // Only through the run's source map: the executed text may differ from the buffer
        // (parameters, SQLCMD), and the buffer may have changed since the run started.
        let (title, chart) = match self
            .studio
            .sources
            .in_buffer(statement, self.editor.revision())
        {
            Some(ref span) => {
                if let StatementResult::Error { error, .. } = &result {
                    // The engine's position when it gave one, the whole statement otherwise.
                    let (start, end) = super::source_map::RunSources::error_span(
                        span,
                        buffer,
                        error.statement_offset,
                    );
                    self.studio.diagnostics_dirty = true;
                    self.studio.diagnostics.push(Diagnostic {
                        start,
                        end,
                        message: crate::results::cards::error_text(error),
                        error: true,
                    });
                }
                let start = buffer.floor_char_boundary(span.start.min(buffer.len()));
                let end = buffer
                    .floor_char_boundary(span.end.min(buffer.len()))
                    .max(start);
                let source = &buffer[start..end];
                (
                    directives::directive(buffer, start, source, "title"),
                    directives::directive(buffer, start, source, "chart")
                        .and_then(|t| directives::ChartDirective::parse(&t)),
                )
            }
            None => (None, None),
        };
        let dialect = self.dialect(state);
        let options = dialect.as_ref().map(|d| d.splitter_options().clone());
        // The results pane writes the hinted text on a background thread.
        let text = directives::format_hint(&result.statement().text, options.as_ref())
            .map(|hint| (hint, dialect, state.find_session(source)));
        self.results
            .push_decorated(Some(source), result, title, text, chart);
    }

    /// A safety confirmation was asked before the run: the values approved for it are kept
    /// only for the run that confirmation starts.
    pub(super) fn awaiting_confirmation(&mut self) {
        if let Some(approved) = &mut self.studio.approved {
            approved.awaiting_confirmation = true;
        }
    }

    /// A run starts: statistics, diagnostics and, for `new_tab`, the tabs kept.
    pub(super) fn begin_run(&mut self, new_tab: bool) {
        self.studio.approved = None;
        self.studio.sqlcmd_ready = None;
        self.studio.stats = Some(RunStatistics::new());
        self.studio.diagnostics.clear();
        self.studio.diagnostics_dirty = true;
        if new_tab {
            for tab in &mut self.results.tabs {
                tab.pinned = true;
            }
        }
    }

    pub(super) fn end_run(&mut self, elapsed: std::time::Duration) {
        if let Some(mut stats) = self.studio.stats.take() {
            stats.elapsed = elapsed;
            self.studio.history.push(stats);
            if self.studio.history.len() > 10 {
                self.studio.history.remove(0);
            }
        }
    }

    /// "Load more" / "Load all": the next rows from the result's server-side cursor when the
    /// session still holds it open; otherwise (an engine without cursors, or a cursor closed by
    /// another run, a write or the end of a transaction) the statement runs again with a larger
    /// limit, and the user is told so.
    pub(super) fn load_more(
        &mut self,
        tab: u64,
        limit: usize,
        session: Arc<Session>,
        state: &mut AppState,
    ) {
        let title = self.title_text();
        let Some(grid) = self.results.grid_mut(tab) else {
            return;
        };
        if !super::runs_again(&session, &grid.result.statement) {
            state.notify_simple(
                NotificationSeverity::Warning,
                "Grid_BatchNotRerun",
                None,
                &[],
            );
            return;
        }
        if let Some(cursor) = grid.result.rows.cursor {
            if session.has_cursor(cursor) {
                let read = grid.result.rows.rows.len();
                let wanted = if limit == 0 {
                    0
                } else {
                    limit.saturating_sub(read).max(1)
                };
                let descriptor =
                    gogosql_abstractions::BackgroundTaskDescriptor::new("Grid_LoadingMore")
                        .category(gogosql_abstractions::BackgroundTaskCategory::Query)
                        .owner(session.id().to_string())
                        .args(&[&crate::workspace::connection_name(session.descriptor())]);
                let (fallback, fallback_session) = (limit, session.clone());
                self.studio.cursor_more = Some((
                    tab,
                    fallback,
                    fallback_session,
                    state.spawn(descriptor, move |_, cancel| {
                        session.fetch_cursor(cursor, wanted, cancel)
                    }),
                ));
                return;
            }
            state.add_message(title, t("Grid_CursorClosedRerun"), false);
        } else {
            // Every engine reads a plain query through a cursor; this one was not (several
            // statements, a call, a write, or a cursor the engine refused to open).
            state.add_message(title, t("Grid_NoCursorRerun"), false);
        }
        let Some(grid) = self.results.grid_mut(tab) else {
            return;
        };
        let sql = grid.result.statement.text.clone();
        let set = grid.result.result_set_index;
        let rows = super::load_more_rows(limit, state);
        self.studio.load_more = Some((
            tab,
            set,
            workbench::query::run(state, session, &sql, rows, "Grid_LoadingMore"),
        ));
    }

    /// Writes `-- chart: …` on the line above the statement that ran at `offset`.
    pub(super) fn save_chart(&mut self, offset: usize, statement: &str, directive: &str) {
        let text = self.editor.text().to_string();
        let offset = locate_statement(&text, offset, statement);
        let line_start = text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
        // A chart comment already right above is replaced.
        let prev_start = text[..line_start.saturating_sub(1)]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let previous = &text[prev_start..line_start.saturating_sub(1).max(prev_start)];
        if line_start > 0
            && previous
                .trim_start()
                .to_lowercase()
                .starts_with("-- chart:")
        {
            self.editor.select_bytes(prev_start, line_start - 1);
            self.editor.insert(directive);
        } else {
            self.editor.select_bytes(line_start, line_start);
            self.editor.insert(&format!("{directive}\n"));
        }
    }

    // ---- per frame --------------------------------------------------------------------------

    /// Polls the background work of the workbench features.
    /// Checks the names of the text against the catalogue once typing pauses (Preferences >
    /// Editor can turn it off); the check runs in the background on the editor's session.
    fn check_unknown_names(&mut self, state: &AppState) {
        if let Some(outcome) = take_finished(&mut self.studio.unknown_pending) {
            // A result for text that changed since is dropped: a new check is due anyway.
            if self.studio.unknown_due.is_none() {
                self.studio.unknown = unknown_diagnostics(&outcome.unwrap_or_default());
                self.studio.diagnostics_dirty = true;
            }
        }
        let Some(due) = self.studio.unknown_due else {
            return;
        };
        let session = self.session.clone().filter(|s| s.is_open());
        let text = self.editor.text();
        if !state.settings.ext.flag_unknown_names || session.is_none() || text.len() > 200_000 {
            self.studio.unknown_due = None;
            if !self.studio.unknown.is_empty() {
                self.studio.unknown.clear();
                self.studio.diagnostics_dirty = true;
            }
            return;
        }
        let idle = due.elapsed();
        if idle < UNKNOWN_NAMES_IDLE || self.studio.unknown_pending.is_some() {
            state
                .ctx
                .request_repaint_after(UNKNOWN_NAMES_IDLE.saturating_sub(idle));
            return;
        }
        self.studio.unknown_due = None;
        let text = text.to_string();
        if let Some(session) = session {
            self.studio.unknown_pending =
                Some(spawn(state, &session, "Editor_CheckingNames", move |s| {
                    gogosql_data::completion::unknown_names(s, &text)
                }));
        }
    }

    pub(super) fn poll_studio(&mut self, state: &mut AppState) {
        self.check_unknown_names(state);
        self.poll_saved(state);
        if let Some((key, new_tab, pending)) = &self.studio.sqlcmd_pending
            && let Some(outcome) = pending.poll()
        {
            let (key, new_tab) = (*key, *new_tab);
            self.studio.sqlcmd_pending = None;
            match outcome {
                Ok(script) => {
                    self.studio.sqlcmd_ready = Some((key, script));
                    state.send(self.forced_run(key.0, new_tab));
                }
                Err(e) => {
                    let detail = state.report(&e, "Editor_SqlcmdFailed");
                    let args: Vec<&dyn ToString> = detail
                        .message_arguments
                        .iter()
                        .map(|a| a as &dyn ToString)
                        .collect();
                    state.add_message(t("Editor_Sqlcmd"), tf(&detail.message_key, &args), true);
                }
            }
        }
        if let Some(outcome) = take_finished(&mut self.studio.dedicated) {
            match outcome {
                Ok(session) => {
                    self.studio.owns_session = true;
                    self.set_session(Some(session));
                }
                Err(e) if !e.is_cancelled() => {
                    state.report(&e, "Editor_DedicatedFailed");
                }
                Err(_) => {}
            }
        }
        if let Some((word, pending)) = &self.studio.hover_pending
            && let Some(outcome) = pending.poll()
        {
            let word = word.clone();
            self.studio.remember_hover(word, outcome.ok().flatten());
            self.studio.hover_pending = None;
        }
        if let Some(outcome) = take_finished(&mut self.studio.ctrl_click) {
            match (outcome, self.session.clone()) {
                (Ok(Some(node)), Some(session)) => {
                    let command = match node.kind {
                        MetadataNodeKind::Table
                        | MetadataNodeKind::View
                        | MetadataNodeKind::MaterializedView => {
                            AppCommand::OpenDataEditor { session, node }
                        }
                        MetadataNodeKind::Procedure | MetadataNodeKind::Function => {
                            AppCommand::OpenRoutineEditor { session, node }
                        }
                        _ => AppCommand::ShowProperties { session, node },
                    };
                    state.send(command);
                }
                (Ok(None), _) => state.notify_simple(
                    NotificationSeverity::Information,
                    "Editor_ObjectNotFound",
                    None,
                    &[],
                ),
                _ => {}
            }
        }
        if let Some(outcome) = take_finished(&mut self.studio.expand) {
            match outcome {
                Ok(Some(_)) if self.editor.revision() != self.studio.expand_revision => state
                    .notify_simple(
                        NotificationSeverity::Information,
                        "Editor_ExpandStarStale",
                        None,
                        &[],
                    ),
                Ok(Some((a, b, columns))) => {
                    self.editor.select_bytes(a, b);
                    self.editor.insert(&columns);
                }
                Ok(None) => state.notify_simple(
                    NotificationSeverity::Information,
                    "Editor_NoStarToExpand",
                    None,
                    &[],
                ),
                Err(e) => {
                    state.report(&e, "Editor_ExpandingStar");
                }
            }
        }
        if let Some(outcome) = take_finished(&mut self.studio.joins) {
            match outcome {
                Ok(items) if !items.is_empty() => self.studio.join_items = Some(items),
                Ok(_) => state.notify_simple(
                    NotificationSeverity::Information,
                    "Editor_NoJoins",
                    None,
                    &[],
                ),
                Err(e) => {
                    state.report(&e, "Editor_SuggestingJoins");
                }
            }
        }
        if let Some(picker) = &mut self.studio.picker
            && let Some(outcome) = take_finished(&mut picker.pending)
        {
            match outcome {
                Ok(items) => {
                    picker.lowered = items.iter().map(|i| i.to_lowercase()).collect();
                    picker.items = items;
                }
                Err(e) => picker.error = Some(e.to_string()),
            }
        }
        if let Some(outcome) = take_finished(&mut self.studio.use_pending) {
            match outcome
                .map_err(|e| e.to_string())
                .and_then(workbench::query::first_result_set)
            {
                Ok(_) => {
                    self.catalogue_changed();
                    if let Some(s) = &self.session {
                        state.send(AppCommand::InvalidateExplorer { session_id: s.id() });
                    }
                }
                Err(e) => state.add_message(self.title_text(), e, true),
            }
        }
        if let Some((tab, limit, session, pending)) = &self.studio.cursor_more
            && let Some(outcome) = pending.poll()
        {
            let (tab, limit, session) = (*tab, *limit, session.clone());
            self.studio.cursor_more = None;
            match outcome {
                Ok(Some(batch)) => {
                    if let Some(grid) = self.results.grid_mut(tab) {
                        grid.append_rows(batch.rows, batch.more);
                    }
                }
                // Closed since (another run, a write, a transaction ended): run it again.
                Ok(None) => self.load_more(tab, limit, session, state),
                Err(e) if e.is_cancelled() => {}
                Err(e) => state.add_message(self.title_text(), e.to_string(), true),
            }
        }
        if let Some((tab, set, pending)) = &self.studio.load_more
            && let Some(outcome) = pending.poll()
        {
            let (tab, set) = (*tab, *set);
            self.studio.load_more = None;
            match outcome
                .map_err(|e| e.to_string())
                .and_then(|results| workbench::query::nth_result_set(results, set))
            {
                Ok(Some(set)) => {
                    if let Some(grid) = self.results.grid_mut(tab) {
                        grid.reload_keeping_edits(set);
                    }
                }
                Ok(None) => {}
                Err(e) => state.add_message(self.title_text(), e, true),
            }
        }
        if self.studio.hover_pending.is_some()
            || self.studio.unknown_pending.is_some()
            || self.studio.dedicated.is_some()
            || self.studio.load_more.is_some()
            || self.studio.cursor_more.is_some()
            || self.studio.expand.is_some()
            || self.studio.joins.is_some()
        {
            state
                .ctx
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn title_text(&self) -> String {
        use super::Document;
        self.title()
    }

    /// Splits the buffer and finds its parameters again when the text or the dialect changed.
    fn refresh_text_cache(&mut self, dialect: Option<&Arc<dyn Dialect>>) {
        let Some(d) = dialect else {
            self.studio.text_cache = None;
            return;
        };
        let key = (self.editor.revision(), Arc::as_ptr(d) as *const () as usize);
        if self
            .studio
            .text_cache
            .as_ref()
            .is_some_and(|c| c.key == key)
        {
            return;
        }
        let text = self.editor.text();
        let parameters = if text.len() < 200_000 {
            params::find(text, Some(d.splitter_options()))
                .into_iter()
                .map(|p| (p.start, p.end))
                .collect()
        } else {
            Vec::new()
        };
        self.studio.text_cache = Some(TextCache {
            key,
            statements: d.split(text),
            parameters,
            outline: None,
        });
    }

    /// Lays the decorations out for this frame (current statement, parameters, triggers…).
    pub(super) fn decorate(&mut self, state: &AppState) {
        prefs::ensure(state);
        self.editor.settings = crate::editor::EditorSettings::from_ext(&state.settings.ext);
        let dialect = self.dialect(state);
        self.refresh_text_cache(dialect.as_ref());
        let mut decorations = std::mem::take(&mut self.editor.decorations);
        let caret = self.editor.caret_byte();
        decorations.current_statement = None;
        match &self.studio.text_cache {
            Some(cache) => {
                if cache.statements.len() > 1
                    && let Some(s) = crate::editor::text_ops::statement_at(&cache.statements, caret)
                {
                    decorations.current_statement =
                        Some((s.start_offset, s.start_offset + s.length));
                }
                if decorations.parameters != cache.parameters {
                    decorations.parameters.clone_from(&cache.parameters);
                }
            }
            None => decorations.parameters.clear(),
        }
        if std::mem::take(&mut self.studio.diagnostics_dirty) {
            decorations.diagnostics.clear();
            decorations
                .diagnostics
                .extend(self.studio.diagnostics.iter().cloned());
            decorations
                .diagnostics
                .extend(self.studio.unknown.iter().cloned());
        }
        let dir = state.paths.user_data_dir().to_path_buf();
        if !shared::get().saved_keywords_loaded {
            shared::reload_keywords(&dir);
        }
        let key = (prefs::revision(), shared::get().saved_keywords_generation);
        if self.studio.triggers_key != Some(key) {
            self.studio.triggers_key = Some(key);
            let prefs = prefs::get();
            decorations.triggers = prefs
                .templates
                .iter()
                .filter(|t| !t.trigger.trim().is_empty())
                .map(|t| (t.trigger.trim().to_string(), t.body.clone()))
                .collect();
            decorations.macros = prefs
                .templates
                .iter()
                .filter_map(|t| Some((templates::parse_shortcut(&t.shortcut)?, t.body.clone())))
                .collect();
            drop(prefs);
            // The bodies were read with the keywords: no file is read while the editor draws.
            let shared = shared::get();
            for k in &shared.saved_keywords {
                if decorations
                    .triggers
                    .iter()
                    .any(|(t, _)| t.eq_ignore_ascii_case(&k.keyword))
                {
                    continue;
                }
                decorations
                    .triggers
                    .push((k.keyword.clone(), k.body.clone()));
            }
        }
        // Copied only when the hovered word or its card changes, not every frame.
        let word = &self.studio.hover_word;
        let card = self.studio.hover_cache.get(word).and_then(|c| c.as_deref());
        let current = decorations
            .hover
            .as_ref()
            .map(|(w, c)| (w.as_str(), c.as_str()));
        if current != card.map(|c| (word.as_str(), c)) {
            decorations.hover = card.map(|c| (word.clone(), c.to_string()));
        }
        self.editor.decorations = decorations;
    }

    /// Reads what the editor reported: the hovered identifier and a Ctrl+click.
    pub(super) fn after_editor(&mut self, output: &crate::editor::EditorOutput, state: &AppState) {
        if output.changed {
            self.studio.diagnostics.clear();
            self.studio.unknown.clear();
            self.studio.diagnostics_dirty = true;
            self.studio.unknown_due = Some(std::time::Instant::now());
        }
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            return;
        };
        if let Some((_, _, word)) = &output.hovered {
            // Copied only when the hovered word changes, not on every frame the pointer rests.
            if *word != self.studio.hover_word {
                self.studio.hover_word.clone_from(word);
            }
            if !self.studio.hover_cache.contains_key(word)
                && self
                    .studio
                    .hover_pending
                    .as_ref()
                    .is_none_or(|(w, _)| w != word)
                && word.len() > 1
            {
                let (w, word) = (word.clone(), word.clone());
                let pending = spawn(state, &session, "Editor_ReadingObject", move |s| {
                    hover_card(s, &w)
                });
                self.studio.hover_pending = Some((word, pending));
            }
        }
        if let Some(word) = &output.ctrl_clicked {
            let word = word.clone();
            self.studio.ctrl_click =
                Some(spawn(state, &session, "Editor_ReadingObject", move |s| {
                    let (schema, name) = split_word(&word);
                    if let Some(node) = find_table(s, schema.as_deref(), &name)? {
                        return Ok(Some(node));
                    }
                    Ok(s.find_objects(&name, 10)?
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(n, _)| n)
                        .find(|n| n.name.eq_ignore_ascii_case(&name)))
                }));
        }
    }

    /// The selector, the JOIN suggestions and the values windows.
    pub(super) fn studio_windows(&mut self, ctx: &egui::Context, state: &mut AppState) {
        self.params_window(ctx, state);
        // Taken out and put back while open: nothing is copied per frame.
        if let Some(items) = self.studio.join_items.take() {
            let mut open = true;
            let mut chosen = None;
            egui::Window::new(t("Editor_SuggestJoins"))
                .id(egui::Id::unique(("joins", self.id)))
                .open(&mut open)
                .collapsible(false)
                .default_width(460.0)
                .show(ctx, |ui| {
                    for (i, item) in items.iter().enumerate() {
                        if ui
                            .add(egui::Button::new(RichText::new(item).monospace()).wrap())
                            .clicked()
                        {
                            chosen = Some(i);
                        }
                    }
                });
            if let Some(i) = chosen {
                self.editor.insert(&format!("\n{}", items[i]));
            }
            if open && chosen.is_none() && self.studio.join_items.is_none() {
                self.studio.join_items = Some(items);
            }
        }
        let Some(mut picker) = self.studio.picker.take() else {
            return;
        };
        let mut open = true;
        let mut chosen: Option<String> = None;
        egui::Window::new(if picker.schema {
            t("Editor_PickSchema")
        } else {
            t("Editor_PickDatabase")
        })
        .id(egui::Id::unique(("picker", self.id)))
        .open(&mut open)
        .collapsible(false)
        .default_width(320.0)
        .show(ctx, |ui| {
            let r = widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut picker.filter).hint_text(t("Columns_Search")),
                ),
                t("Columns_Search"),
            );
            if picker.items.is_empty() && picker.pending.is_none() {
                r.request_focus();
            }
            if picker.pending.is_some() {
                widgets::indeterminate_bar(ui, 120.0, 4.0);
            }
            if let Some(e) = &picker.error {
                ui.colored_label(Palette::of(ui.ctx()).danger, e);
            }
            let needle = picker.filter.to_lowercase();
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (item, _) in picker
                        .items
                        .iter()
                        .zip(&picker.lowered)
                        .filter(|(_, l)| l.contains(&needle))
                    {
                        if ui.selectable_label(false, item).clicked() {
                            chosen = Some(item.clone());
                        }
                    }
                });
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                chosen = picker
                    .items
                    .iter()
                    .zip(&picker.lowered)
                    .find(|(_, l)| l.contains(&needle))
                    .map(|(i, _)| i.clone());
            }
        });
        if let Some(name) = chosen {
            if let Some(session) = self.session.clone().filter(|s| s.is_open()) {
                let dialect = session.dialect();
                match use_statement(
                    workbench::engine_of(&session),
                    dialect.as_ref(),
                    &name,
                    picker.schema,
                ) {
                    Some(sql) => {
                        self.studio.use_pending = Some(workbench::query::run(
                            state,
                            session,
                            &sql,
                            1,
                            "Editor_Switching",
                        ));
                    }
                    None => state.notify_simple(
                        NotificationSeverity::Information,
                        "Editor_SwitchUnsupported",
                        None,
                        &[],
                    ),
                }
            }
        } else if open {
            self.studio.picker = Some(picker);
        }
    }

    /// The side panel: the outline of the script and the saved queries.
    pub(super) fn side_panel(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.studio.side_tab,
                SideTab::Outline,
                t("Outline_Title"),
            );
            ui.selectable_value(&mut self.studio.side_tab, SideTab::Saved, t("Saved_Title"));
        });
        ui.separator();
        match self.studio.side_tab {
            SideTab::Outline => {
                let Some(dialect) = self.dialect(state) else {
                    return;
                };
                self.refresh_text_cache(Some(&dialect));
                let Some(cache) = self.studio.text_cache.as_mut() else {
                    return;
                };
                let items = cache.outline.get_or_insert_with(|| {
                    directives::outline(&cache.statements, Some(dialect.splitter_options()))
                        .into_iter()
                        .map(OutlineRow::new)
                        .collect()
                });
                let items = &*items;
                let caret = self.editor.caret_byte();
                let mut go = None;
                egui::ScrollArea::vertical()
                    .id_salt(("outline", self.id))
                    .show(ui, |ui| {
                        if items.is_empty() {
                            widgets::hint(ui, t("Outline_Empty"));
                        }
                        for row in items {
                            let item = &row.item;
                            let here = caret >= item.start && caret <= item.end;
                            if ui.selectable_label(here, row.caption.as_str()).clicked() {
                                go = Some((item.start, item.start));
                            }
                            for (child, caption) in item.children.iter().zip(&row.children) {
                                ui.horizontal(|ui| {
                                    ui.add_space(14.0);
                                    if ui
                                        .link(
                                            RichText::new(caption.as_str())
                                                .size(12.0)
                                                .color(p.ink_muted),
                                        )
                                        .clicked()
                                    {
                                        go = Some((child.start, child.start));
                                    }
                                });
                            }
                        }
                    });
                if let Some((a, b)) = go {
                    self.editor.select_bytes(a, b);
                    self.editor.focus();
                }
            }
            SideTab::Saved => {
                let dir = shared::saved_queries_dir(state.paths.user_data_dir());
                if self.studio.saved.is_none() && self.studio.saved_listing.is_none() {
                    let folder = dir.clone();
                    let descriptor = BackgroundTaskDescriptor::new("Saved_Listing")
                        .category(BackgroundTaskCategory::General);
                    self.studio.saved_listing = Some(state.spawn(descriptor, move |_, _| {
                        Ok(list_sql_files(&folder)
                            .into_iter()
                            .map(|path| {
                                let rel = path.strip_prefix(&folder).unwrap_or(&path).display();
                                let label = format!("{}  {rel}", icons::SQL_FILE);
                                (path, label)
                            })
                            .collect())
                    }));
                }
                let mut refreshed = false;
                ui.horizontal(|ui| {
                    widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.studio.save_name)
                                .hint_text(t("Saved_NameHint"))
                                .desired_width(150.0),
                        ),
                        t("Saved_NameHint"),
                    );
                    if ui
                        .add(IconButton::new(icons::SAVE, t("Saved_Save")))
                        .clicked()
                        && !self.studio.save_name.trim().is_empty()
                    {
                        match saved_query_path(&dir, &self.studio.save_name) {
                            Some(path) => self.save_query(path, false, state),
                            None => state.notify_simple(
                                NotificationSeverity::Warning,
                                "Saved_BadName",
                                None,
                                &[],
                            ),
                        }
                    }
                    if ui
                        .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                        .clicked()
                    {
                        refreshed = true;
                        shared::reload_keywords(state.paths.user_data_dir());
                    }
                });
                ui.label(
                    RichText::new(t("Saved_KeywordHint"))
                        .size(11.0)
                        .color(p.ink_muted),
                );
                // Borrowed out and put back: nothing is copied per frame.
                let files = self.studio.saved.take().unwrap_or_default();
                let mut action = None;
                egui::ScrollArea::vertical()
                    .id_salt(("saved", self.id))
                    .show(ui, |ui| {
                        if files.is_empty() {
                            widgets::hint(ui, t("Saved_Empty"));
                        }
                        for (path, label) in &files {
                            let r = ui.selectable_label(false, label);
                            // One open per click: a double-click's second click focuses the
                            // tab the first one opened.
                            if r.clicked() {
                                state.send(workbench::cmd(
                                    workbench::StudioCommand::OpenSavedQuery(path.clone()),
                                ));
                            }
                            r.context_menu(|ui| {
                                if ui.button(t("Saved_Insert")).clicked() {
                                    action = Some((path.clone(), false));
                                    ui.close();
                                }
                                if ui.button(t("Saved_Delete")).clicked() {
                                    action = Some((path.clone(), true));
                                    ui.close();
                                }
                            });
                        }
                    });
                // Put back unless the list was dropped meanwhile (Refresh).
                if self.studio.saved_listing.is_none() && self.studio.saved.is_none() && !refreshed
                {
                    self.studio.saved = Some(files);
                }
                match action {
                    // A file is deleted only once the user confirmed it.
                    Some((path, true)) => {
                        let name = path
                            .strip_prefix(&dir)
                            .unwrap_or(&path)
                            .display()
                            .to_string();
                        state.send(AppCommand::ShowConfirmation(Box::new(
                            crate::overlays::confirmation::Confirmation::new(
                                t("Saved_DeleteTitle"),
                                tf("Saved_DeleteMessage", &[&name]),
                                t("Saved_Delete"),
                                vec![workbench::op(EditorOp::DeleteSavedQuery(path))],
                            ),
                        )));
                    }
                    Some((path, false)) => self.saved_file_op(path, false, state),
                    None => {}
                }
            }
        }
    }

    /// Reads a saved-query file into the editor, or deletes it, in the background.
    fn saved_file_op(&mut self, path: PathBuf, delete: bool, state: &mut AppState) {
        let op = if delete {
            SavedOp::Delete(path)
        } else {
            SavedOp::Read(path)
        };
        self.queue_saved_op(op, state);
    }

    /// Writes the editor's text as a saved query in the background; an existing file is
    /// replaced only when `overwrite` (otherwise the user is asked first). The text is the one
    /// in the editor now, even when the write waits behind another operation.
    fn save_query(&mut self, path: PathBuf, overwrite: bool, state: &mut AppState) {
        let text = self.editor.text().to_string();
        self.queue_saved_op(
            SavedOp::Write {
                path,
                text,
                overwrite,
            },
            state,
        );
    }

    /// Starts `op`, or queues it behind the operation running: every operation the user asked
    /// for (a confirmed Delete or Overwrite included) runs, one at a time, in order.
    fn queue_saved_op(&mut self, op: SavedOp, state: &mut AppState) {
        self.studio.saved_queue.push_back(op);
        self.start_next_saved_op(state);
    }

    /// Starts the next queued saved-query operation when none is running.
    fn start_next_saved_op(&mut self, state: &mut AppState) {
        if self.studio.saved_io.is_some() {
            return;
        }
        let Some(op) = self.studio.saved_queue.pop_front() else {
            return;
        };
        let key = match op {
            SavedOp::Write { .. } => "Task_WritingFile",
            SavedOp::Read(_) | SavedOp::Delete(_) => "Saved_Working",
        };
        let descriptor =
            BackgroundTaskDescriptor::new(key).category(BackgroundTaskCategory::General);
        self.studio.saved_io = Some(state.spawn(descriptor, move |_, _| op.run()));
    }

    /// The saved-queries folder listing and file operations, when they finish.
    fn poll_saved(&mut self, state: &mut AppState) {
        if let Some(outcome) = take_finished(&mut self.studio.saved_listing) {
            self.studio.saved = Some(outcome.unwrap_or_default());
        }
        let Some(outcome) = take_finished(&mut self.studio.saved_io) else {
            return;
        };
        // The next queued operation starts as soon as this one is done.
        self.start_next_saved_op(state);
        match outcome {
            Ok(SavedIo::Exists(path)) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                state.send(AppCommand::ShowConfirmation(Box::new(
                    crate::overlays::confirmation::Confirmation::new(
                        t("Saved_OverwriteTitle"),
                        tf("Saved_OverwriteMessage", &[&name]),
                        t("Saved_Overwrite"),
                        vec![workbench::op(EditorOp::OverwriteSavedQuery(path))],
                    ),
                )));
            }
            Ok(SavedIo::Read(text)) => self.editor.insert(&text),
            Ok(SavedIo::Saved) | Ok(SavedIo::Deleted) => {
                if matches!(outcome, Ok(SavedIo::Saved)) {
                    self.studio.save_name.clear();
                }
                self.studio.saved = None;
                shared::reload_keywords(state.paths.user_data_dir());
            }
            Err(e) if !e.is_cancelled() => {
                state.report(&e, "Saved_FileFailed");
            }
            Err(_) => {}
        }
    }

    /// The toolbar's workbench part.
    pub(super) fn studio_toolbar(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let connected = self.session.as_ref().is_some_and(|s| s.is_open());
        ui.menu_button(
            RichText::new(egui_phosphor::regular::DOTS_THREE_OUTLINE).size(16.0),
            |ui| {
                if ui
                    .add_enabled(
                        connected,
                        egui::Button::new(format!("{}  {}", icons::PLAY, t("Editor_RunInNewTab"))),
                    )
                    .clicked()
                {
                    self.workbench_op(EditorOp::RunInNewTab, state);
                    ui.close();
                }
                let analyze = crate::engine_commands::EngineCommand::ExplainAnalyze;
                if self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.is_open() && analyze.applies(s))
                    && ui
                        .button(format!("{}  {}", analyze.icon(), t(analyze.label_key())))
                        .clicked()
                {
                    self.workbench_op(EditorOp::ExplainWith(prefs::analyze_options()), state);
                    ui.close();
                }
                ui.menu_button(t("Plan_ExplainOptions"), |ui| {
                    // A copy of the flags is shown; the preferences are written only on a change.
                    let mut flags = {
                        let p = prefs::get();
                        [
                            p.explain_buffers,
                            p.explain_verbose,
                            p.explain_settings,
                            p.explain_wal,
                        ]
                    };
                    let mut changed = false;
                    for (flag, label) in flags
                        .iter_mut()
                        .zip(["BUFFERS", "VERBOSE", "SETTINGS", "WAL"])
                    {
                        changed |= ui.checkbox(flag, label).changed();
                    }
                    if changed {
                        prefs::update(|p| {
                            [
                                p.explain_buffers,
                                p.explain_verbose,
                                p.explain_settings,
                                p.explain_wal,
                            ] = flags;
                        });
                    }
                });
                ui.separator();
                if ui
                    .add_enabled(connected, egui::Button::new(t("Editor_ExpandStar")))
                    .clicked()
                {
                    self.workbench_op(EditorOp::ExpandStar, state);
                    ui.close();
                }
                if ui
                    .add_enabled(connected, egui::Button::new(t("Editor_SuggestJoins")))
                    .clicked()
                {
                    self.workbench_op(EditorOp::SuggestJoins, state);
                    ui.close();
                }
                if ui.button(t("Params_Title")).clicked() {
                    self.workbench_op(EditorOp::ManageVariables, state);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        connected,
                        egui::Button::new(t("Editor_PickDatabase")).shortcut_text(
                            crate::gestures::text(&crate::gestures::effective(
                                &crate::gestures::PICK_DATABASE,
                            )),
                        ),
                    )
                    .clicked()
                {
                    self.workbench_op(EditorOp::PickDatabase, state);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        connected,
                        egui::Button::new(t("Editor_PickSchema")).shortcut_text(
                            crate::gestures::text(&crate::gestures::effective(
                                &crate::gestures::PICK_SCHEMA,
                            )),
                        ),
                    )
                    .clicked()
                {
                    self.workbench_op(EditorOp::PickSchema, state);
                    ui.close();
                }
                ui.separator();
                if ui.button(t("Editor_InsertUuid")).clicked() {
                    self.workbench_op(EditorOp::InsertUuid, state);
                    ui.close();
                }
                if ui
                    .add(egui::Button::new(t("Editor_DuplicateLine")).shortcut_text(
                        crate::gestures::text(&crate::gestures::effective(
                            &crate::gestures::DUPLICATE_LINE,
                        )),
                    ))
                    .clicked()
                {
                    self.workbench_op(EditorOp::DuplicateLine, state);
                    ui.close();
                }
                let mut sqlcmd = self.studio.sqlcmd;
                // SQL Server only, and still shown while the mode is on so it can be turned off.
                if (sqlcmd
                    || self
                        .session
                        .as_ref()
                        .is_some_and(|s| crate::engine_commands::EngineCommand::Sqlcmd.applies(s)))
                    && ui.checkbox(&mut sqlcmd, t("Editor_Sqlcmd")).changed()
                {
                    self.workbench_op(EditorOp::ToggleSqlcmd, state);
                }
                if ui.button(t("Stats_Title")).clicked() {
                    self.workbench_op(EditorOp::ShowStatistics, state);
                    ui.close();
                }
                ui.separator();
                if ui.button(t("RunOptions_Title")).clicked() {
                    state.send(workbench::cmd(workbench::StudioCommand::ShowRunOptions));
                    ui.close();
                }
                if ui.button(t("Formatter_Title")).clicked() {
                    state.send(workbench::cmd(
                        workbench::StudioCommand::ShowFormatterOptions,
                    ));
                    ui.close();
                }
                if ui.button(t("Templates_Title")).clicked() {
                    state.send(workbench::cmd(workbench::StudioCommand::ManageTemplates));
                    ui.close();
                }
                if ui.button(t("Editor_NewDedicated")).clicked() {
                    state.send(workbench::cmd(workbench::StudioCommand::NewDedicatedQuery));
                    ui.close();
                }
            },
        )
        .response
        .on_hover_text(t("Editor_More"))
        // The button shows a glyph only: its name is said, not the glyph.
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t("Editor_More")));
        if ui
            .add(
                IconButton::new(
                    egui_phosphor::regular::SIDEBAR_SIMPLE,
                    t("Editor_SidePanel"),
                )
                .selected(self.studio.side),
            )
            .clicked()
        {
            self.studio.side = !self.studio.side;
        }
        if self.studio.sqlcmd {
            widgets::soft_badge(ui, "SQLCMD", p.accent);
        }
        if self.studio.owns_session {
            widgets::soft_badge(ui, t("Editor_Dedicated"), p.accent)
                .on_hover_text(t("Editor_DedicatedTip"));
        } else if self.studio.dedicated.is_some() {
            widgets::indeterminate_bar(ui, 40.0, 4.0);
        }
    }

    /// Keys of the workbench: the database and schema pickers (`gestures`, rebindable).
    pub(super) fn studio_keys(&mut self, ui: &Ui, state: &mut AppState) {
        use crate::gestures::{PICK_DATABASE, PICK_SCHEMA, effective};
        let (db, schema) = ui.input_mut(|i| {
            (
                i.consume_shortcut(&effective(&PICK_DATABASE)),
                i.consume_shortcut(&effective(&PICK_SCHEMA)),
            )
        });
        if db {
            self.workbench_op(EditorOp::PickDatabase, state);
        }
        if schema {
            self.workbench_op(EditorOp::PickSchema, state);
        }
    }
}

fn kind_label(kind: &ParameterKind) -> String {
    match kind {
        ParameterKind::Text => t("Params_Text").to_string(),
        ParameterKind::Number => t("Params_Number").to_string(),
        ParameterKind::Raw => t("Params_Raw").to_string(),
        ParameterKind::Null => "NULL".into(),
    }
}

/// The statements of grid changes holding SQL expressions, one per change: each expression is
/// first written as a literal no data can hold (a fresh marker), then that literal is swapped
/// for the expression inside its own change's statement only, so a key or old value with the
/// same text as an expression is never touched.
pub(crate) fn expression_statements(
    dialect: &dyn Dialect,
    result: &gogosql_abstractions::ResultSet,
    changes: &[gogosql_abstractions::RowChange],
    options: gogosql_data::writer::WriteOptions,
) -> GgsResult<Vec<String>> {
    use crate::results::grid_tools::as_expression;
    use gogosql_abstractions::Value;
    let run = uuid::Uuid::new_v4().simple().to_string();
    let mut marked = changes.to_vec();
    let mut swaps: Vec<Vec<(String, String)>> = Vec::with_capacity(changes.len());
    for (i, change) in marked.iter_mut().enumerate() {
        let mut own = Vec::new();
        for (column, value) in change.changed_values.iter_mut() {
            if let Some(expr) = as_expression(value).map(str::to_string) {
                let marker = Value::Text(format!("ggs{run}x{i}x{column}"));
                own.push((dialect.format_literal(&marker), expr));
                *value = marker;
            }
        }
        swaps.push(own);
    }
    let mut statements = gogosql_data::writer::try_preview_with(dialect, result, &marked, options)?;
    for (statement, own) in statements.iter_mut().zip(&swaps) {
        for (literal, expr) in own {
            *statement = statement.replacen(literal.as_str(), expr, 1);
        }
    }
    Ok(statements)
}

/// Grid changes holding SQL expressions (`\now()`, DEFAULT): the statements are written with
/// literals, the expression's literal is swapped for the expression, and they run in one
/// transaction.
pub fn apply_with_expressions(
    session: &Session,
    result: &gogosql_abstractions::ResultSet,
    changes: &[gogosql_abstractions::RowChange],
    options: gogosql_data::writer::WriteOptions,
    limits: gogosql_data::writer::WriteLimits<'_>,
) -> GgsResult<gogosql_abstractions::RowChangeResult> {
    use gogosql_abstractions::RowChangeKind;
    let dialect = session.dialect();
    let statements = expression_statements(dialect.as_ref(), result, changes, options)?;
    let terminator = dialect.statement_terminator().to_string();
    let command = limits.command();
    session.run_in_transaction(limits.cancel, |conn| {
        let mut affected = 0u64;
        let mut ran = Vec::new();
        for (index, (s, change)) in statements.into_iter().zip(changes).enumerate() {
            let sql = s
                .trim_end()
                .trim_end_matches(terminator.as_str())
                .to_string();
            let rows = conn.execute_with(&sql, &[], &command, limits.cancel)?;
            if options.detect_concurrent_changes
                && change.kind != RowChangeKind::Insert
                && rows == 0
            {
                return Err(gogosql_data::writer::concurrent_change(index + 1, &sql));
            }
            affected += rows.max(0) as u64;
            ran.push(sql);
        }
        Ok(gogosql_abstractions::RowChangeResult {
            affected_rows: affected,
            statements: ran,
        })
    })
}

/// Where a statement that ran at `offset` is now: there still when the text there is the
/// statement, otherwise its occurrence nearest to `offset` (the script was edited since), and
/// as a last resort `offset` moved back to a character boundary.
pub(super) fn locate_statement(text: &str, offset: usize, statement: &str) -> usize {
    let offset = text.floor_char_boundary(offset.min(text.len()));
    let statement = statement.trim();
    if statement.is_empty() || text[offset..].trim_start().starts_with(statement) {
        return offset;
    }
    text.match_indices(statement)
        .map(|(i, _)| i)
        .min_by_key(|i| i.abs_diff(offset))
        .unwrap_or(offset)
}

#[cfg(test)]
mod saved_op_tests {
    use super::{SavedIo, SavedOp};

    #[test]
    fn saved_operations_write_refuse_to_overwrite_read_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q").join("a.sql");
        let write = |text: &str, overwrite| SavedOp::Write {
            path: path.clone(),
            text: text.into(),
            overwrite,
        };
        assert!(matches!(write("select 1", false).run(), Ok(SavedIo::Saved)));
        assert!(matches!(
            write("select 2", false).run(),
            Ok(SavedIo::Exists(_))
        ));
        assert!(matches!(write("select 2", true).run(), Ok(SavedIo::Saved)));
        assert!(
            matches!(SavedOp::Read(path.clone()).run(), Ok(SavedIo::Read(t)) if t == "select 2")
        );
        assert!(matches!(
            SavedOp::Delete(path.clone()).run(),
            Ok(SavedIo::Deleted)
        ));
        assert!(SavedOp::Read(path).run().is_err());
    }
}

#[cfg(test)]
mod qualifier_tests {
    use super::qualifier;

    #[test]
    fn a_table_without_an_alias_is_named_by_the_catalogue_quoted() {
        let providers = gogosql_providers::all();
        let dialect = |id: &str| {
            providers
                .iter()
                .find(|p| p.id().as_str() == id)
                .expect("provider")
                .dialect()
        };
        let node = |name: &str| {
            gogosql_abstractions::MetadataNode::new(
                name,
                name,
                gogosql_abstractions::MetadataNodeKind::Table,
            )
        };
        // PostgreSQL folds `Orders` to `orders`: the catalogue's name is the one quoted.
        let pg = dialect("postgresql");
        assert_eq!(qualifier(pg.as_ref(), &node("orders"), ""), "\"orders\"");
        assert_eq!(
            qualifier(pg.as_ref(), &node("Order Lines"), ""),
            "\"Order Lines\""
        );
        assert_eq!(qualifier(pg.as_ref(), &node("orders"), "o"), "o");
        // Oracle folds the other way: `orders` is stored as `ORDERS`.
        let oracle = dialect("oracle");
        assert_eq!(
            qualifier(oracle.as_ref(), &node("ORDERS"), ""),
            oracle.quote_identifier("ORDERS")
        );
    }
}

#[cfg(test)]
mod locate_tests {
    use super::locate_statement;

    #[test]
    fn finds_the_statement_after_edits_and_never_splits_a_character() {
        let text = "SELECT 1;\nSELECT 2;\n";
        assert_eq!(locate_statement(text, 10, "SELECT 2"), 10);
        let edited = "-- è\nSELECT 1;\nSELECT 2;\n";
        assert_eq!(locate_statement(edited, 10, "SELECT 2"), 16);
        // Unknown text: the offset is kept on a character boundary.
        assert_eq!(locate_statement("aè", 2, "zzz"), 1);
    }
}

#[cfg(test)]
mod saved_query_tests {
    use super::saved_query_path;
    use std::path::Path;

    #[test]
    fn a_saved_query_name_stays_in_its_folder() {
        let dir = Path::new("queries");
        assert_eq!(
            saved_query_path(dir, "reports/monthly"),
            Some(dir.join("reports").join("monthly.sql"))
        );
        assert_eq!(
            saved_query_path(dir, "a\\b.txt"),
            Some(dir.join("a").join("b.txt.sql"))
        );
        assert_eq!(
            saved_query_path(dir, "report.2024"),
            Some(dir.join("report.2024.sql"))
        );
        assert_eq!(
            saved_query_path(dir, "daily.SQL"),
            Some(dir.join("daily.SQL"))
        );
        for bad in [
            "",
            "  ",
            "../x",
            "a/../../x",
            "C:/temp/x",
            "//server/share/x/..",
            ".",
        ] {
            assert_eq!(saved_query_path(dir, bad), None, "{bad}");
        }
    }
}

#[cfg(test)]
mod parameter_tests {
    use super::*;
    use crate::documents::sql_editor::TitleSource;

    fn state(dir: &std::path::Path) -> AppState {
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        AppState::new(egui::Context::default(), paths, stores)
    }

    fn approve(doc: &mut SqlEditorDocument, values: &[(&str, &str)]) {
        doc.studio.params = None;
        doc.studio.approved = Some(ApprovedValues {
            scope: ExecuteScope::Script,
            revision: doc.editor.revision(),
            values: values
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            awaiting_confirmation: false,
        });
    }

    fn prepare(doc: &mut SqlEditorDocument, forced: bool, state: &mut AppState) -> bool {
        let dialect = gogosql_provider_sqlite::SqliteDialect::instance();
        let script = doc.script_for(ExecuteScope::Script, dialect.as_ref());
        doc.prepare_run(
            ExecuteScope::Script,
            false,
            script,
            dialect.as_ref(),
            forced,
            state,
        )
        .is_some()
    }

    /// Expand `*` replaces the byte range it read; text typed while the columns were read
    /// moves that range, so the result is dropped rather than written over other text.
    #[test]
    fn an_expansion_for_an_older_text_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        for edited in [false, true] {
            let mut doc =
                SqlEditorDocument::new(1, TitleSource::Untitled(1), "SELECT * FROM t".into(), None);
            doc.studio.expand_revision = doc.editor.revision();
            doc.studio.expand = Some(state.spawn(
                gogosql_abstractions::BackgroundTaskDescriptor::new("Editor_ExpandingStar"),
                |_, _| Ok(Some((7, 8, "a, b".to_string()))),
            ));
            if edited {
                doc.editor.set_text("-- note\nSELECT * FROM t".into());
            }
            for _ in 0..500 {
                doc.poll_studio(&mut state);
                if doc.studio.expand.is_none() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let expected = if edited {
                "-- note\nSELECT * FROM t"
            } else {
                "SELECT a, b FROM t"
            };
            assert_eq!(doc.editor.text(), expected);
        }
    }

    #[test]
    fn values_are_asked_again_when_a_name_has_none_or_a_confirmation_was_declined() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let mut doc =
            SqlEditorDocument::new(1, TitleSource::Untitled(1), "SELECT :a, :b".into(), None);
        // No values yet: the window opens with both names, for this revision.
        assert!(!prepare(&mut doc, false, &mut state));
        let prompt = doc.studio.params.as_ref().expect("values window");
        assert_eq!(prompt.revision, doc.editor.revision());
        assert_eq!(prompt.values.len(), 2);
        // A name without a value (added while the window was open) asks again.
        approve(&mut doc, &[("a", "1")]);
        assert!(!prepare(&mut doc, false, &mut state));
        assert!(doc.studio.params.is_some());
        // Every value: the run is prepared.
        approve(&mut doc, &[("a", "1"), ("b", "2")]);
        assert!(prepare(&mut doc, false, &mut state));
        // A confirmation came in between: only the run it starts takes the values…
        doc.awaiting_confirmation();
        assert!(prepare(&mut doc, true, &mut state));
        // …a plain Run after declining it asks for them again.
        assert!(!prepare(&mut doc, false, &mut state));
        assert!(doc.studio.params.is_some());
        assert!(doc.studio.approved.is_none());
    }
}

#[cfg(test)]
mod name_tests {
    use super::{split_word, unique_alias};

    #[test]
    fn a_hovered_word_loses_the_quotes_of_every_engine() {
        assert_eq!(split_word("\"s\".\"T\""), (Some("s".into()), "T".into()));
        assert_eq!(
            split_word("[dbo].[Order]"),
            (Some("dbo".into()), "Order".into())
        );
        assert_eq!(split_word("`db`.`t`"), (Some("db".into()), "t".into()));
        assert_eq!(split_word("plain"), (None, "plain".into()));
    }

    #[test]
    fn suggested_aliases_never_clash() {
        let mut taken = vec!["cus".to_string(), "o".to_string()];
        assert_eq!(unique_alias("ord", &taken), "ord");
        assert_eq!(unique_alias("cus", &taken), "cus1");
        taken.push("cus1".into());
        assert_eq!(unique_alias("cus", &taken), "cus2");
        assert_eq!(unique_alias("", &taken), "t");
    }
}
