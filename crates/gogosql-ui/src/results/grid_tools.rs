//! The grid's professional tools: record view, selection
//! aggregates, per-column filters (saved per table), quick filters from a value and the top 30
//! values, grouping with counts and duplicates, load more / load all, duplicate and paste rows,
//! set a value on many cells (NULL, DEFAULT, NOW()), SQL expressions in cells (`\func`),
//! undo/redo of pending edits, BLOB load/save, follow a foreign key to the filtered table in
//! either direction, descriptive text beside foreign keys, hide/pin/reorder columns with a
//! searchable column manager, heatmap and value colouring, column formats, find and replace,
//! advanced copy, and a chosen key for results without one (also one table of a join).
//!
//! **Memento** (GoF): undo/redo keep snapshots of the pending edits — never of the rows, which
//! stay exactly what the engine returned.

use super::aggregates::{self, number};
use super::chart::ChartState;
use super::column_filter::{ColumnFilter, Condition, Operator};
use super::copy::{display, display_prefix, full_text};
use super::grid::{GridEvent, ResultGrid, Selection};
use super::text_formats::{self, DelimitedOptions, QuoteMode};
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workbench::prefs;
use egui::{Color32, RichText, Ui};
use egui_phosphor::regular as ph;
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ForeignKeyDefinition, GgsResult,
    MetadataNode, MetadataNodeKind, ResultEditability, ResultIdentity, Value, ValueKind,
};
use gogosql_data::Session;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// A cell holding this prefix is an SQL expression written as is (`\now()` typed in a cell,
/// DEFAULT, NOW()), not a value: see [`crate::documents::sql_editor::spawn_apply`].
pub const EXPRESSION_MARK: &str = "\u{1}sql:";

/// A cell value that is an SQL expression.
pub fn expression(sql: &str) -> Value {
    Value::Text(format!("{EXPRESSION_MARK}{sql}"))
}

/// The expression a cell holds, when it holds one.
pub fn as_expression(value: &Value) -> Option<&str> {
    match value {
        Value::Text(s) => s.strip_prefix(EXPRESSION_MARK),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridMode {
    #[default]
    Grid,
    Record,
    Chart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidePanel {
    #[default]
    None,
    Aggregates,
    Group,
    Columns,
}

/// How a column's values are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnFormat {
    #[default]
    Default,
    UnixSeconds,
    UnixMillis,
    BoolIcons,
    Thousands,
    Hex,
    Percent,
}

impl ColumnFormat {
    pub const ALL: [ColumnFormat; 7] = [
        Self::Default,
        Self::UnixSeconds,
        Self::UnixMillis,
        Self::BoolIcons,
        Self::Thousands,
        Self::Hex,
        Self::Percent,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::Default => "GridFormat_Default",
            Self::UnixSeconds => "GridFormat_UnixSeconds",
            Self::UnixMillis => "GridFormat_UnixMillis",
            Self::BoolIcons => "GridFormat_BoolIcons",
            Self::Thousands => "GridFormat_Thousands",
            Self::Hex => "GridFormat_Hex",
            Self::Percent => "GridFormat_Percent",
        }
    }

    /// The text a value shows in this format; `None` keeps the plain text.
    pub fn apply(self, value: &Value) -> Option<String> {
        let n = number(value);
        match self {
            Self::Default => None,
            Self::UnixSeconds => n.and_then(|s| {
                chrono::DateTime::from_timestamp(s as i64, 0)
                    .map(|d| d.naive_utc().format("%Y-%m-%d %H:%M:%S").to_string())
            }),
            Self::UnixMillis => n.and_then(|ms| {
                chrono::DateTime::from_timestamp_millis(ms as i64)
                    .map(|d| d.naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string())
            }),
            Self::BoolIcons => match value {
                Value::Bool(true) => Some(ph::CHECK_SQUARE.to_string()),
                Value::Bool(false) => Some(ph::SQUARE.to_string()),
                v => n
                    .map(|x| {
                        if x != 0.0 {
                            ph::CHECK_SQUARE
                        } else {
                            ph::SQUARE
                        }
                        .to_string()
                    })
                    .or_else(|| Some(display(v))),
            },
            Self::Thousands => n.map(|x| {
                let s = if x.fract() == 0.0 {
                    format!("{x:.0}")
                } else {
                    format!("{x:.2}")
                };
                let (int, frac) = s
                    .split_once('.')
                    .map(|(a, b)| (a.to_string(), format!(".{b}")))
                    .unwrap_or((s.clone(), String::new()));
                let neg = int.starts_with('-');
                let digits: Vec<char> = int.trim_start_matches('-').chars().collect();
                let mut out = String::new();
                for (i, d) in digits.iter().enumerate() {
                    if i > 0 && (digits.len() - i).is_multiple_of(3) {
                        out.push(' ');
                    }
                    out.push(*d);
                }
                format!("{}{out}{frac}", if neg { "-" } else { "" })
            }),
            Self::Hex => match value {
                Value::Int(i) => Some(format!("0x{i:X}")),
                Value::UInt(u) => Some(format!("0x{u:X}")),
                _ => None,
            },
            Self::Percent => n.map(|x| format!("{:.1}%", x * 100.0)),
        }
    }
}

/// Rows whose cell in a column equals a value get a colour.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorRule {
    pub column: usize,
    pub value: String,
    pub color: Color32,
}

/// Find and replace in the results.
#[derive(Debug, Clone, Default)]
pub struct FindReplace {
    pub open: bool,
    pub replace: bool,
    pub needle: String,
    pub replacement: String,
    pub match_case: bool,
    pub whole_cell: bool,
    pub focus: bool,
    /// (original row, column) of the current match.
    pub current: Option<(usize, usize)>,
    /// `needle` lowercased, and the needle it was made from: lowercased once per change, not
    /// once per cell.
    lower: (String, String),
}

impl FindReplace {
    /// The needle lowercased (kept up to date with `needle`).
    fn lower_needle(&mut self) -> &str {
        if self.lower.0 != self.needle {
            self.lower = (self.needle.clone(), self.needle.to_lowercase());
        }
        &self.lower.1
    }

    /// The match rule for the current settings (`lower_needle` must be current).
    fn matcher(&self) -> Matcher<'_> {
        Matcher {
            needle: &self.needle,
            lower: &self.lower.1,
            match_case: self.match_case,
            whole_cell: self.whole_cell,
        }
    }
}

/// The one rule saying whether a cell matches the find text, used by the painted marks, Find,
/// Replace and Replace All, in the frame or on a background thread. Text is matched where it
/// lies: a cell is never copied or lowercased whole.
#[derive(Clone, Copy, PartialEq)]
pub struct Matcher<'a> {
    needle: &'a str,
    /// `needle` lowercased.
    lower: &'a str,
    match_case: bool,
    whole_cell: bool,
}

/// A [`Matcher`] that owns its text, sent to a background job.
#[derive(Clone)]
struct OwnedMatcher {
    needle: String,
    lower: String,
    match_case: bool,
    whole_cell: bool,
}

impl OwnedMatcher {
    fn of(m: Matcher<'_>) -> Self {
        Self {
            needle: m.needle.to_string(),
            lower: m.lower.to_string(),
            match_case: m.match_case,
            whole_cell: m.whole_cell,
        }
    }

    fn get(&self) -> Matcher<'_> {
        Matcher {
            needle: &self.needle,
            lower: &self.lower,
            match_case: self.match_case,
            whole_cell: self.whole_cell,
        }
    }
}

impl Matcher<'_> {
    pub fn matches(&self, value: &Value) -> bool {
        if self.needle.is_empty() || value.is_null() {
            return false;
        }
        let text: std::borrow::Cow<str> = match value {
            Value::Text(s) | Value::Decimal(s) => s.as_str().into(),
            other => match full_text(other) {
                Some(t) => t.into(),
                None => return false,
            },
        };
        match (self.whole_cell, self.match_case) {
            (true, true) => text == self.needle,
            (true, false) => eq_ci(&text, self.lower),
            (false, true) => text.contains(self.needle),
            (false, false) => contains_ci(&text, self.lower),
        }
    }
}

fn lower_chars(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().flat_map(char::to_lowercase)
}

/// `text` lowercased equals `lower`, without building the lowercased text.
fn eq_ci(text: &str, lower: &str) -> bool {
    if text.is_ascii() && lower.is_ascii() {
        return text.eq_ignore_ascii_case(lower);
    }
    lower_chars(text).eq(lower.chars())
}

/// `text` lowercased contains `lower`, without building the lowercased text.
fn contains_ci(text: &str, lower: &str) -> bool {
    if lower.is_empty() {
        return true;
    }
    if text.is_ascii() && lower.is_ascii() {
        let needle = lower.as_bytes();
        return text
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle));
    }
    text.char_indices().any(|(at, _)| {
        let mut hay = lower_chars(&text[at..]);
        lower.chars().all(|c| hay.next() == Some(c))
    })
}

/// What a background Find or Replace All hands back.
enum FindOut {
    /// The flat index (view row × visible column) of the next match.
    Next(Option<usize>),
    /// Every matching cell.
    ReplaceAll(Vec<(usize, usize)>),
}

/// What a background Find or Replace All was started for: the view, the column layout its
/// flat indexes are read against, the match rule, and the replacement it will write (Replace
/// All only). Any of them changing makes its answer wrong, so the job is cancelled.
struct FindKey {
    generation: u64,
    visible: Arc<[usize]>,
    matcher: OwnedMatcher,
    replacement: Option<String>,
}

impl FindKey {
    /// Whether the key still stands for the grid's current view and find settings.
    fn holds(&self, generation: u64, visible: &Arc<[usize]>, find: &FindReplace) -> bool {
        self.generation == generation
            && (Arc::ptr_eq(&self.visible, visible) || self.visible == *visible)
            && self.matcher.get() == find.matcher()
            && self
                .replacement
                .as_ref()
                .is_none_or(|r| *r == find.replacement)
    }
}

/// The flat cell index (view row × visible column) of the first match walking from `start`.
fn scan_next(
    cells: &(impl aggregates::Cells + ?Sized),
    view: &[usize],
    visible: &[usize],
    start: usize,
    forward: bool,
    matcher: Matcher<'_>,
    stop: &std::sync::atomic::AtomicBool,
) -> Option<usize> {
    let width = visible.len();
    let total = view.len() * width;
    (0..total)
        .take_while(|_| !stop.load(std::sync::atomic::Ordering::Relaxed))
        .map(|step| {
            if forward {
                (start + step) % total
            } else {
                (start + total - step) % total
            }
        })
        .find(|&i| matcher.matches(cells.cell(view[i / width], visible[i % width])))
}

/// Every matching cell of the view, in reading order.
fn scan_all(
    cells: &(impl aggregates::Cells + ?Sized),
    view: &[usize],
    visible: &[usize],
    matcher: Matcher<'_>,
    stop: &std::sync::atomic::AtomicBool,
) -> Vec<(usize, usize)> {
    view.iter()
        .take_while(|_| !stop.load(std::sync::atomic::Ordering::Relaxed))
        .flat_map(|&row| visible.iter().map(move |&c| (row, c)))
        .filter(|&(r, c)| matcher.matches(cells.cell(r, c)))
        .collect()
}

/// A snapshot of the pending edits (never of the rows), with its size in cells so the history
/// can be bounded by memory as well as by depth.
#[derive(Debug, Clone, PartialEq)]
pub struct Memento {
    pub(crate) new_rows: usize,
    pub(crate) changes: HashMap<usize, BTreeMap<usize, Value>>,
    pub(crate) deleted: HashSet<usize>,
    /// The grid's `rows_generation` when taken: the row ids above name rows of that read only.
    pub(crate) rows_generation: u64,
    weight: usize,
}

/// The most undo steps kept.
const UNDO_DEPTH: usize = 200;
/// The most edited cells (and delete marks) kept across all the undo steps: after a paste of
/// many rows, older steps go first so the history never holds hundreds of copies of it.
const UNDO_CELL_BUDGET: usize = 1_000_000;

/// The undo and redo stacks, bounded by [`UNDO_DEPTH`] and [`UNDO_CELL_BUDGET`].
#[derive(Default)]
struct History {
    undo: std::collections::VecDeque<Memento>,
    redo: Vec<Memento>,
    /// Sum of the weights of `undo`.
    weight: usize,
}

impl History {
    fn push_undo(&mut self, m: Memento) {
        self.weight += m.weight;
        self.undo.push_back(m);
        // The newest step always stays, however large.
        while self.undo.len() > 1
            && (self.undo.len() > UNDO_DEPTH || self.weight > UNDO_CELL_BUDGET)
        {
            if let Some(old) = self.undo.pop_front() {
                self.weight -= old.weight;
            }
        }
    }

    fn pop_undo(&mut self) -> Option<Memento> {
        let m = self.undo.pop_back()?;
        self.weight -= m.weight;
        Some(m)
    }

    fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.weight = 0;
    }
}

/// A cell chosen before something slow (a file dialog, a read): the row id with the generation
/// of the rows it was taken from, so a result replaced meanwhile is noticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellTarget {
    pub(crate) row: usize,
    pub(crate) column: usize,
    pub(crate) generation: u64,
}

/// "Choose key…": the table to edit and the columns that identify its rows.
#[derive(Debug, Clone, Default)]
pub struct ChooseKey {
    pub tables: Vec<gogosql_abstractions::SourceTable>,
    pub table: usize,
    pub keys: HashSet<usize>,
    pub remember: bool,
}

/// What a menu asked the grid to do (applied after the table is drawn).
pub enum ToolAction {
    QuickFilter(usize, Operator, String),
    QuickFilterClipboard(usize),
    FilterColumn(usize),
    ClearFilter,
    GroupBy(usize),
    Hide(usize),
    ShowAll,
    Pin(usize),
    Move(usize, i32),
    Heatmap(usize),
    ColorByValue(usize, String),
    ClearColors,
    Format(usize, ColumnFormat),
    DuplicateRows,
    PasteRows,
    SetValue(Value),
    MarkExpression(usize, usize),
    LoadFile(usize, usize),
    SaveFile(usize, usize),
    OpenReferenced(usize, usize),
    /// Opens a query tab that reads the row the foreign key of this cell points at.
    QueryReferenced(usize, usize),
    Referencing(usize),
    CopyAdvanced,
    CopyHtml,
    CopyXml,
    CopyIn,
    ChooseKey,
    DescriptionColumn(usize),
}

/// The tools' state, held by the grid.
#[derive(Default)]
pub struct GridTools {
    pub mode: GridMode,
    pub record_row: usize,
    pub filter: ColumnFilter,
    pub show_filter_bar: bool,
    /// Foreign-key cells show the referenced row's description beside the value (off by
    /// default: the value alone reads more clearly; the corner arrow opens the row).
    pub show_labels: bool,
    pub saved_filter_name: String,
    pub side: SidePanel,
    pub group_columns: Vec<usize>,
    pub group_only_duplicates: bool,
    pub hidden: HashSet<usize>,
    /// Display order of the columns (ordinals); empty means the result's own order.
    pub order: Vec<usize>,
    pub pinned: Vec<usize>,
    pub heatmap: HashSet<usize>,
    /// Min and max per heatmap column over the view of `heat_generation`.
    heat_ranges: HashMap<usize, (f64, f64)>,
    heat_generation: u64,
    pub rules: Vec<ColorRule>,
    /// The value rules' tint per row, for the rules and view they were matched against.
    rule_tints: RuleTints,
    /// The visible columns, for the column choices they were computed from.
    visible: std::cell::RefCell<Option<VisibleCache>>,
    /// Which cells match the find text, for the find settings and view they were tested with.
    find_matches: std::cell::RefCell<FindCache>,
    /// The "Top values" submenu's values, for the column and view they were counted over.
    top_values: std::cell::RefCell<Option<((usize, u64), TopValues)>>,
    /// Top values of a large view being counted in the background, for (column, view).
    top_values_running: aggregates::JobSlot<(usize, u64), Vec<(Value, usize)>>,
    /// A Find or Replace All over a large view, and what it scans for.
    find_running: aggregates::JobSlot<FindKey, FindOut>,
    /// The clipboard being read in the background, and what its text is for.
    clipboard_read: Option<(Pending<Option<String>>, ClipboardUse)>,
    pub formats: HashMap<usize, ColumnFormat>,
    pub find: FindReplace,
    /// The selection aggregates and what they were computed for.
    aggregates: Option<(AggregatesKey, Arc<aggregates::Aggregates>)>,
    /// Aggregates of a large selection being computed in the background, and for what.
    aggregates_running: Option<(AggregatesKey, aggregates::RunningAggregates)>,
    /// The grouping panel's groups and what they were computed for.
    groups: Option<(GroupsKey, Arc<Vec<Group>>)>,
    /// Groups of a large view being counted in the background, and for what.
    groups_running: aggregates::JobSlot<GroupsKey, Vec<Group>>,
    history: History,
    pub chart: Option<ChartState>,
    /// Foreign-key description text per column: key value → description.
    pub descriptions: HashMap<usize, HashMap<String, String>>,
    /// Descriptions being read: the column, whether the result replaces what was read (another
    /// description column was chosen) or adds to it, and the work.
    descriptions_read: Vec<(usize, bool, Pending<Descriptions>)>,
    descriptions_requested: bool,
    /// The rows whose key values were already sent for descriptions: rows appended later
    /// ("Load more") are read on their own.
    descriptions_rows: usize,
    pub column_search: String,
    pub choose_key: Option<ChooseKey>,
    pub advanced_copy: Option<DelimitedOptions>,
    pub(crate) file_dialog: Option<(PendingDialog, CellTarget, bool)>,
    /// "Load from file" reading in the background: the bytes go to the target cell.
    pub(crate) file_load: Option<(Pending<Vec<u8>>, CellTarget)>,
    /// "Save to file" writing in the background.
    file_save: Option<Pending<std::path::PathBuf>>,
    /// The WHERE preview of the column filter, formatted again only when the filter changes.
    where_preview: Option<(ColumnFilter, String)>,
    referencing: Option<Pending<Vec<(MetadataNode, ForeignKeyDefinition)>>>,
    referencing_found: Option<ReferencingFound>,
    /// Rows the next "load more" asks for.
    pub load_limit: usize,
    pub message: Option<String>,
    /// A key remembered for the table was looked for.
    pub key_checked: bool,
}

impl GridTools {
    /// New rows arrived: what was read about the old ones goes; the user's view choices stay
    /// when the columns are the same.
    pub fn on_new_result(&mut self, same_columns: bool) {
        self.history.clear();
        self.descriptions.clear();
        // Dropping the reads cancels them (`Pending` cancels on drop).
        self.descriptions_read.clear();
        self.descriptions_requested = false;
        self.descriptions_rows = 0;
        // The referencing walk was for a row of the old result.
        self.referencing = None;
        self.referencing_found = None;
        self.key_checked = false;
        if !same_columns {
            *self = GridTools::default();
        }
    }
}

/// The "Referencing" window's content: the tables found so far, the row they are for, and
/// whether the walk failed.
struct ReferencingFound {
    tables: Vec<(MetadataNode, ForeignKeyDefinition)>,
    row: usize,
    failed: bool,
}

/// What clipboard text read in the background is for.
#[derive(Debug, Clone, Copy)]
enum ClipboardUse {
    QuickFilter(usize),
    PasteRows,
}

/// A column's most frequent values with their counts.
type TopValues = Arc<Vec<(Value, usize)>>;
/// Key value → description text.
type Descriptions = HashMap<String, String>;

/// See `GridTools::visible`.
struct VisibleCache {
    columns: usize,
    table_generation: u32,
    order: Vec<usize>,
    pinned: Vec<usize>,
    hidden: HashSet<usize>,
    visible: Arc<[usize]>,
}

/// See `GridTools::rule_tints`.
#[derive(Default)]
struct RuleTints {
    view_generation: u64,
    rules: Vec<ColorRule>,
    rows: HashMap<usize, Option<Color32>>,
}

/// See `GridTools::find_matches`.
#[derive(Default)]
struct FindCache {
    key: (String, bool, bool, u64),
    cells: HashMap<(usize, usize), bool>,
}

/// Cached per-cell answers kept for at most this many cells (those scrolled past go first, all
/// at once): a bound on memory however far the user scrolls.
const CELL_CACHE_LIMIT: usize = 16_384;

/// What the selection aggregates depend on: selection, view generation, table generation.
type AggregatesKey = (Option<Selection>, u64, u32);
/// What the groups depend on: grouping columns, view generation.
type GroupsKey = (Vec<usize>, u64);

/// One group of the grouping panel: the full value of each grouping column (`None` for NULL,
/// never confused with the text "NULL", never cut like the grid's display text).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub key: Vec<Option<String>>,
    pub count: usize,
}

impl Group {
    /// The group's label in the panel.
    pub fn label(&self) -> String {
        self.key
            .iter()
            .map(|v| match v {
                None => "NULL".to_string(),
                Some(text) => text.chars().take(64).collect(),
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// The value Replace writes: the cell text after the replacement, read for the column's kind
/// as typed input is, except that a text emptied by the replacement stays an empty text (typed
/// input reads an empty field as NULL; a replacement never makes a NULL).
pub fn parse_replacement(text: &str, kind: ValueKind) -> Value {
    if text.is_empty() {
        return Value::Text(String::new());
    }
    super::grid::parse_input(text, kind)
}

/// Groups `rows` by the values of `columns`. Values are told apart borrowed; only one row per
/// group has its key written out.
pub fn group_rows(
    cells: &(impl aggregates::Cells + ?Sized),
    rows: &[usize],
    columns: &[usize],
    stop: &std::sync::atomic::AtomicBool,
) -> Vec<Group> {
    let mut counts: HashMap<Vec<aggregates::Distinct<'_>>, (usize, usize)> = HashMap::new();
    for &row in rows {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let key = columns
            .iter()
            .map(|&c| aggregates::Distinct::of(cells.cell(row, c)))
            .collect();
        counts.entry(key).or_insert((row, 0)).1 += 1;
    }
    let mut groups: Vec<Group> = counts
        .into_values()
        .map(|(row, count)| Group {
            key: columns
                .iter()
                .map(|&c| full_text(cells.cell(row, c)))
                .collect(),
            count,
        })
        .collect();
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
    groups
}

/// The 30 most frequent values of a column among `rows`.
pub fn top_values(
    cells: &(impl aggregates::Cells + ?Sized),
    rows: &[usize],
    column: usize,
    stop: &std::sync::atomic::AtomicBool,
) -> Vec<(Value, usize)> {
    let mut counts: HashMap<aggregates::Distinct<'_>, (&Value, usize)> = HashMap::new();
    for &row in rows {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let v = cells.cell(row, column);
        counts
            .entry(aggregates::Distinct::of(v))
            .or_insert((v, 0))
            .1 += 1;
    }
    let mut all: Vec<(&Value, usize)> = counts.into_values().collect();
    // Most frequent first; equal counts in value order, so the cut at 30 is the same every run.
    all.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| super::grid::compare_values(a.0, b.0))
    });
    all.truncate(30);
    all.into_iter().map(|(v, n)| (v.clone(), n)).collect()
}

/// Parses tab-separated text (what spreadsheets put on the clipboard) into rows of cells. A
/// cell starting with `"` is quoted, as spreadsheets write a cell holding a tab, a line break or
/// a quote: it runs to the closing quote, `""` standing for one `"`. Empty lines are skipped.
pub fn parse_tsv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut chars = text.chars().peekable();
    let mut at_cell_start = true;
    let mut quoted = false;
    let end_row = |row: &mut Vec<String>, cell: &mut String, rows: &mut Vec<Vec<String>>| {
        row.push(std::mem::take(cell));
        let done = std::mem::take(row);
        if !(done.len() == 1 && done[0].is_empty()) {
            rows.push(done);
        }
    };
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cell.push(ch);
            }
            continue;
        }
        match ch {
            '"' if at_cell_start => {
                quoted = true;
                at_cell_start = false;
            }
            '\t' => {
                row.push(std::mem::take(&mut cell));
                at_cell_start = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                end_row(&mut row, &mut cell, &mut rows);
                at_cell_start = true;
            }
            _ => {
                cell.push(ch);
                at_cell_start = false;
            }
        }
    }
    if !row.is_empty() || !cell.is_empty() {
        end_row(&mut row, &mut cell, &mut rows);
    }
    rows
}

impl ResultGrid {
    /// The columns shown, in display order: pinned first, then the chosen order, hidden left out.
    ///
    /// Computed again only when the column choices or the columns change, not on every call
    /// (the table, the keys and the aggregates each ask for it every frame).
    pub fn visible_columns(&self) -> Arc<[usize]> {
        let n = self.result.columns.len();
        let t = &self.tools;
        if let Some(cache) = t.visible.borrow().as_ref()
            && cache.columns == n
            && cache.table_generation == self.table_generation
            && cache.order == t.order
            && cache.pinned == t.pinned
            && cache.hidden == t.hidden
        {
            return cache.visible.clone();
        }
        let visible: Arc<[usize]> = self.compute_visible_columns().into();
        *t.visible.borrow_mut() = Some(VisibleCache {
            columns: n,
            table_generation: self.table_generation,
            order: t.order.clone(),
            pinned: t.pinned.clone(),
            hidden: t.hidden.clone(),
            visible: visible.clone(),
        });
        visible
    }

    fn compute_visible_columns(&self) -> Vec<usize> {
        let n = self.result.columns.len();
        let mut order: Vec<usize> = if self.tools.order.len() == n {
            self.tools.order.clone()
        } else {
            (0..n).collect()
        };
        // Internal columns (a ROWID the driver added to find rows) are never shown.
        order.retain(|c| !self.tools.hidden.contains(c) && !self.result.columns[*c].hidden);
        let (mut pinned, rest): (Vec<usize>, Vec<usize>) = order
            .into_iter()
            .partition(|c| self.tools.pinned.contains(c));
        pinned.sort_by_key(|c| self.tools.pinned.iter().position(|p| p == c));
        pinned.extend(rest);
        if pinned.is_empty() && n > 0 {
            // Every column hidden would leave nothing to click; the first stays.
            return self.result.shown_ordinals().into_iter().take(1).collect();
        }
        pinned
    }

    // ---- undo / redo ---------------------------------------------------------------------------

    /// Remembers the pending edits before a change.
    pub fn checkpoint(&mut self) {
        let m = self.snapshot();
        self.tools.history.push_undo(m);
        self.tools.history.redo.clear();
    }

    fn restore(&mut self, m: Memento) {
        self.new_rows = m.new_rows;
        self.changes = m.changes;
        self.deleted = m.deleted;
        self.editing = None;
        self.view_dirty = true;
        self.applied_text = None;
    }

    pub(crate) fn snapshot(&self) -> Memento {
        Memento {
            new_rows: self.new_rows,
            changes: self.changes.clone(),
            deleted: self.deleted.clone(),
            rows_generation: self.rows_generation,
            weight: 1 + self.deleted.len() + self.changes.values().map(|c| c.len()).sum::<usize>(),
        }
    }

    pub fn undo(&mut self) {
        if !self.accepts_edits() {
            return;
        }
        if let Some(m) = self.tools.history.pop_undo() {
            let now = self.snapshot();
            self.tools.history.redo.push(now);
            self.restore(m);
        }
    }

    pub fn redo(&mut self) {
        if !self.accepts_edits() {
            return;
        }
        if let Some(m) = self.tools.history.redo.pop() {
            let now = self.snapshot();
            self.tools.history.push_undo(now);
            self.restore(m);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.tools.history.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.tools.history.redo.is_empty()
    }

    /// Forgets the undo history (after apply or a new result).
    pub fn forget_history(&mut self) {
        self.tools.history.clear();
    }

    /// Shows the rows as the chart a `-- chart:` comment asked for.
    pub fn show_chart(&mut self, directive: gogosql_sql::directives::ChartDirective) {
        let (columns, rows) = self.chart_sample();
        self.tools.chart = Some(ChartState::from_directive(&directive, &columns, &rows));
        self.tools.mode = GridMode::Chart;
    }

    /// Reverts the selected cells (or rows) to what was read.
    pub fn revert_selection(&mut self) {
        let Some(sel) = self.selection else { return };
        if !self.begin_edit() {
            return;
        }
        let visible = self.visible_columns();
        let (c0, c1) = sel.cols_range(visible.len());
        for row in self.selected_view_rows() {
            if sel.rows {
                self.changes.remove(&row);
                self.deleted.remove(&row);
            } else if let Some(changes) = self.changes.get_mut(&row) {
                for dc in c0..=c1 {
                    if let Some(c) = visible.get(dc) {
                        changes.remove(c);
                    }
                }
            }
        }
        self.changes.retain(|_, c| !c.is_empty());
        self.view_dirty = true;
    }

    fn selected_view_rows(&self) -> Vec<usize> {
        let Some(sel) = self.selection else {
            return Vec::new();
        };
        let (r0, r1) = sel.rows_range();
        (r0..=r1)
            .filter_map(|v| self.view.get(v).copied())
            .collect()
    }

    /// The selected cells as (original row, column ordinal).
    pub fn selected_cells(&self) -> Vec<(usize, usize)> {
        let (rows, cols) = self.selected_rows_and_columns();
        rows.iter()
            .flat_map(|&r| cols.iter().map(move |&c| (r, c)))
            .collect()
    }

    /// The selection as its rows (original ids, in view order) and its columns (ordinals, in
    /// display order): the cells are their product, never listed one by one.
    fn selected_rows_and_columns(&self) -> (Vec<usize>, Vec<usize>) {
        let Some(sel) = self.selection else {
            return (Vec::new(), Vec::new());
        };
        let visible = self.visible_columns();
        let (c0, c1) = sel.cols_range(visible.len());
        let cols = visible
            .iter()
            .take(c1.min(visible.len().saturating_sub(1)) + 1)
            .skip(c0)
            .copied()
            .collect();
        (self.selected_view_rows(), cols)
    }

    /// The aggregates of the selected cells, computed again only when the selection, the view
    /// (rebuilt after every edit) or the columns change. A selection over more than
    /// [`aggregates::INLINE_CELLS`] cells is summed on a background thread, cancelled when the
    /// selection changes: `None` while it runs.
    pub fn selection_aggregates(
        &mut self,
        ctx: &egui::Context,
    ) -> Option<Arc<aggregates::Aggregates>> {
        let key = (self.selection, self.view_generation, self.table_generation);
        if let Some((cached, a)) = &self.tools.aggregates
            && *cached == key
        {
            return Some(a.clone());
        }
        if let Some((running, job)) = &self.tools.aggregates_running
            && *running == key
        {
            let a = Arc::new(job.poll()?);
            self.tools.aggregates_running = None;
            self.tools.aggregates = Some((key, a.clone()));
            return Some(a);
        }
        // Anything older is dropped, which cancels it.
        self.tools.aggregates_running = None;
        let (view_rows, columns) = self.selected_rows_and_columns();
        let a = if view_rows.len().saturating_mul(columns.len()) > aggregates::INLINE_CELLS {
            let source = self.cell_source(view_rows, columns);
            let job = aggregates::spawn_aggregates(source, ctx);
            self.tools.aggregates_running = Some((key, job));
            return None;
        } else {
            Arc::new(aggregates::compute(
                view_rows
                    .iter()
                    .flat_map(|&r| columns.iter().map(move |&c| (r, c)))
                    .map(|(r, c)| self.value(r, c)),
            ))
        };
        self.tools.aggregates = Some((key, a.clone()));
        Some(a)
    }

    /// Moves a column one place left (`d < 0`) or right among the columns shown: it swaps with
    /// its visible neighbour, never with a hidden column (which would look like nothing moved).
    /// A pinned column moves among the pinned ones; a column never crosses the pinned edge.
    pub fn move_column(&mut self, c: usize, d: i32) {
        let visible = self.visible_columns();
        let Some(pos) = visible.iter().position(|x| *x == c) else {
            return;
        };
        let Some(&neighbour) = pos
            .checked_add_signed(d.signum() as isize)
            .and_then(|to| visible.get(to))
        else {
            return;
        };
        let pinned = |x: usize| self.tools.pinned.contains(&x);
        let list = match (pinned(c), pinned(neighbour)) {
            (true, true) => &mut self.tools.pinned,
            (false, false) => {
                let n = self.result.columns.len();
                if self.tools.order.len() != n {
                    self.tools.order = (0..n).collect();
                }
                &mut self.tools.order
            }
            _ => return,
        };
        if let (Some(a), Some(b)) = (
            list.iter().position(|x| *x == c),
            list.iter().position(|x| *x == neighbour),
        ) {
            list.swap(a, b);
        }
    }

    /// The "Top values" of a column, counted again only when the column or the view changes:
    /// the open submenu is redrawn every frame and must not rescan the rows each time.
    ///
    /// A large view is counted on a background thread: `None` until it is done.
    fn top_values_cached(&self, column: usize, ctx: &egui::Context) -> Option<TopValues> {
        let key = (column, self.view_generation);
        if let Some((cached, values)) = self.tools.top_values.borrow().as_ref()
            && *cached == key
        {
            return Some(values.clone());
        }
        use aggregates::JobPoll;
        let values = match self.tools.top_values_running.poll(|k| *k == key) {
            JobPoll::Running => return None,
            JobPoll::Done(values) => values,
            JobPoll::Idle if self.view.len() > aggregates::INLINE_CELLS => {
                let source = self.cell_source(self.view.clone(), vec![column]);
                let job = aggregates::CellJob::spawn(source, ctx, move |s, stop| {
                    top_values(s, &s.view_rows, column, stop)
                });
                self.tools.top_values_running.start(key, job);
                return None;
            }
            JobPoll::Idle => top_values(self, &self.view, column, &Default::default()),
        };
        let values = Arc::new(values);
        *self.tools.top_values.borrow_mut() = Some((key, values.clone()));
        Some(values)
    }

    /// The grouping panel's groups, computed again only when the grouping columns or the view
    /// change; a large view on a background thread (`None` until it is done).
    fn groups(&mut self, ctx: &egui::Context) -> Option<Arc<Vec<Group>>> {
        let generation = self.view_generation;
        let columns = &self.tools.group_columns;
        if let Some(((cached, g), groups)) = &self.tools.groups
            && cached == columns
            && *g == generation
        {
            return Some(groups.clone());
        }
        use aggregates::JobPoll;
        let same = |k: &GroupsKey| k.0 == *columns && k.1 == generation;
        let cells = self.view.len().saturating_mul(columns.len());
        let groups = match self.tools.groups_running.poll(same) {
            JobPoll::Running => return None,
            JobPoll::Done(groups) => groups,
            JobPoll::Idle if cells > aggregates::INLINE_CELLS => {
                let source = self.cell_source(self.view.clone(), columns.clone());
                let job = aggregates::CellJob::spawn(source, ctx, |s, stop| {
                    group_rows(s, &s.view_rows, &s.columns, stop)
                });
                self.tools
                    .groups_running
                    .start((columns.clone(), generation), job);
                return None;
            }
            JobPoll::Idle => group_rows(self, &self.view, columns, &Default::default()),
        };
        let key = (self.tools.group_columns.clone(), generation);
        let groups = Arc::new(groups);
        self.tools.groups = Some((key, groups.clone()));
        Some(groups)
    }

    /// The cells of `view_rows` × `columns` for a background job: the rows shared, only the
    /// edits it can read copied.
    pub(crate) fn cell_source(
        &self,
        view_rows: Vec<usize>,
        columns: Vec<usize>,
    ) -> aggregates::CellSource {
        let changes = if view_rows.len() < self.changes.len() {
            view_rows
                .iter()
                .filter_map(|r| self.changes.get(r).map(|c| (*r, c.clone())))
                .collect()
        } else {
            self.changes.clone()
        };
        aggregates::CellSource {
            rows: self.result.rows.clone(),
            changes,
            view_rows,
            columns,
        }
    }

    // ---- rows ------------------------------------------------------------------------------------

    /// Copies the selected rows into new rows (keys left empty so the engine gives new ones).
    pub fn duplicate_selected(&mut self) {
        let rows = self.selected_view_rows();
        if rows.is_empty() || !self.begin_edit() {
            return;
        }
        let writable = self.result.identity.writable_ordinals.clone();
        for row in rows {
            let values: Vec<Value> = (0..self.result.columns.len())
                .map(|c| self.value(row, c).clone())
                .collect();
            let new_row = self.push_new_row();
            for c in &writable {
                if !values[*c].is_null() {
                    self.set_value(new_row, *c, values[*c].clone());
                }
            }
        }
        self.view_dirty = true;
    }

    /// Adds the clipboard's tab-separated rows as new rows, cells in the order of the visible
    /// writable columns.
    pub fn paste_rows(&mut self, text: &str) -> usize {
        let rows = parse_tsv(text);
        if rows.is_empty() || !self.begin_edit() {
            return 0;
        }
        let writable: Vec<usize> = self
            .visible_columns()
            .iter()
            .copied()
            .filter(|c| self.result.identity.writable_ordinals.contains(c))
            .collect();
        for cells in &rows {
            let new_row = self.push_new_row();
            for (cell, c) in cells.iter().zip(&writable) {
                let value = super::grid::parse_input(cell, self.result.columns[*c].kind);
                if !value.is_null() {
                    self.set_value(new_row, *c, value);
                }
            }
        }
        self.view_dirty = true;
        rows.len()
    }

    /// Sets a value on every selected writable cell.
    pub fn set_selected(&mut self, value: Value) {
        let cells: Vec<(usize, usize)> = self
            .selected_cells()
            .into_iter()
            .filter(|(r, c)| {
                self.result.identity.writable_ordinals.contains(c) && !self.deleted.contains(r)
            })
            .collect();
        if cells.is_empty() || !self.begin_edit() {
            return;
        }
        for (r, c) in cells {
            self.set_value(r, c, value.clone());
        }
    }

    // ---- filters ---------------------------------------------------------------------------------

    pub fn add_condition(&mut self, column: usize, operator: Operator, value: String) {
        self.tools.filter.conditions.push(Condition {
            column,
            operator,
            value,
            value2: String::new(),
            enabled: true,
        });
        self.tools.show_filter_bar = true;
        self.view_dirty = true;
        self.selection = None;
    }

    fn table_key(&self) -> String {
        self.result
            .identity
            .qualified_name
            .clone()
            .or_else(|| self.result.identity.table_name.clone())
            .unwrap_or_else(|| self.result.statement.text.chars().take(80).collect())
            .to_lowercase()
    }

    /// The filter bar: conditions, AND/OR, SQL preview, saved filters.
    pub fn filter_bar(&mut self, ui: &mut Ui, state: &AppState) {
        let p = Palette::of(ui.ctx());
        let columns = Arc::clone(&self.columns);
        let dialect = self
            .session_id
            .and_then(|id| state.find_session(id))
            .map(|s| s.dialect());
        let mut changed = false;
        let mut remove = None;
        egui::Frame::new()
            .fill(p.surface_raised)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (i, cond) in self.tools.filter.conditions.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        changed |= widgets::name_field(
                            ui.checkbox(&mut cond.enabled, ""),
                            t("Filter_ConditionEnabled"),
                        )
                        .changed();
                        let named = egui::ComboBox::from_id_salt((self.id, "fcol", i))
                            .width(140.0)
                            .selected_text(
                                columns
                                    .get(cond.column)
                                    .map(|c| c.name.as_str())
                                    .unwrap_or(""),
                            )
                            .show_ui(ui, |ui| {
                                for (c, col) in
                                    columns.iter().enumerate().filter(|(_, c)| !c.hidden)
                                {
                                    changed |= ui
                                        .selectable_value(&mut cond.column, c, &col.name)
                                        .changed();
                                }
                            });
                        crate::widgets::name_combo(&named.response, t("Detail_Column"));
                        let named = egui::ComboBox::from_id_salt((self.id, "fop", i))
                            .width(110.0)
                            .selected_text(cond.operator.symbol())
                            .show_ui(ui, |ui| {
                                for op in Operator::ALL {
                                    changed |= ui
                                        .selectable_value(&mut cond.operator, op, op.symbol())
                                        .changed();
                                }
                            });
                        crate::widgets::name_combo(&named.response, t("A11y_Operator"));
                        if cond.operator.takes_value() {
                            changed |= widgets::name_field(
                                ui.add(
                                    egui::TextEdit::singleline(&mut cond.value)
                                        .desired_width(140.0),
                                ),
                                t("Filter_Value"),
                            )
                            .changed();
                            if cond.operator == Operator::Between {
                                ui.label("AND");
                                changed |= widgets::name_field(
                                    ui.add(
                                        egui::TextEdit::singleline(&mut cond.value2)
                                            .desired_width(100.0),
                                    ),
                                    t("Filter_UpperValue"),
                                )
                                .changed();
                            }
                        }
                        if ui
                            .add(IconButton::new(icons::CLOSE, t("Filter_Remove")))
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui
                        .button(format!("{}  {}", icons::PLUS, t("Filter_AddCondition")))
                        .clicked()
                    {
                        // On the first column shown; it filters once a value is typed.
                        let first = self.visible_columns().first().copied().unwrap_or(0);
                        self.add_condition(first, Operator::Eq, String::new());
                    }
                    changed |= ui
                        .radio_value(&mut self.tools.filter.any, false, t("Filter_All"))
                        .changed();
                    changed |= ui
                        .radio_value(&mut self.tools.filter.any, true, t("Filter_Any"))
                        .changed();
                    if ui.button(t("Filter_Clear")).clicked() {
                        self.tools.filter.conditions.clear();
                        changed = true;
                    }
                    widgets::toolbar_separator(ui);
                    // Saved filters for this table.
                    let key = self.table_key();
                    ui.menu_button(t("Filter_Saved"), |ui| {
                        // Read only while the menu is open, not on every frame.
                        let saved = prefs::get().filters.get(&key).cloned().unwrap_or_default();
                        if saved.is_empty() {
                            ui.label(t("Filter_NoneSaved"));
                        }
                        for f in &saved {
                            if ui.button(&f.name).clicked() {
                                self.tools.filter = ColumnFilter::from_saved(f, &columns);
                                changed = true;
                                ui.close();
                            }
                        }
                    });
                    widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.tools.saved_filter_name)
                                .hint_text(t("Filter_Name"))
                                .desired_width(110.0),
                        ),
                        t("Filter_Name"),
                    );
                    if ui.button(t("Filter_Save")).clicked()
                        && !self.tools.saved_filter_name.trim().is_empty()
                    {
                        let saved = self
                            .tools
                            .filter
                            .to_saved(self.tools.saved_filter_name.trim(), &columns);
                        prefs::update(|p| {
                            let list = p.filters.entry(key.clone()).or_default();
                            list.retain(|f| f.name != saved.name);
                            list.push(saved);
                        });
                    }
                });
                let fresh = self
                    .tools
                    .where_preview
                    .as_ref()
                    .is_some_and(|(f, _)| *f == self.tools.filter);
                if !fresh {
                    let sql = self.tools.filter.where_sql(&columns, dialect.as_deref());
                    self.tools.where_preview = Some((self.tools.filter.clone(), sql));
                }
                if let Some((_, sql)) = &self.tools.where_preview
                    && !sql.is_empty()
                {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("WHERE").monospace().color(p.syn_keyword));
                        ui.add(
                            egui::Label::new(RichText::new(sql).monospace().size(12.0))
                                .selectable(true)
                                .truncate(),
                        );
                        if ui
                            .add(IconButton::new(icons::COPY, t("Menu_Edit_Copy")))
                            .clicked()
                        {
                            ui.ctx().copy_text(sql.clone());
                        }
                    });
                }
            });
        if let Some(i) = remove {
            self.tools.filter.conditions.remove(i);
            changed = true;
        }
        if changed {
            self.view_dirty = true;
            self.selection = None;
        }
    }

    // ---- side panels ------------------------------------------------------------------------------

    pub fn side_panel(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        match self.tools.side {
            SidePanel::None => {}
            SidePanel::Aggregates => {
                widgets::section_header(ui, t("Agg_Title"));
                let Some(a) = self.selection_aggregates(ui.ctx()) else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(t("Agg_Computing")).color(p.ink_muted));
                    });
                    return;
                };
                egui::Grid::new((self.id, "agg"))
                    .num_columns(2)
                    .show(ui, |ui| {
                        let mut row = |k: &str, v: String| {
                            ui.label(RichText::new(t(k)).color(p.ink_muted));
                            ui.add(egui::Label::new(v).selectable(true));
                            ui.end_row();
                        };
                        row("Agg_Count", a.count.to_string());
                        row("Agg_Distinct", a.distinct.to_string());
                        row("Agg_Nulls", a.nulls.to_string());
                        row("Agg_Sum", a.sum.map(aggregates::short).unwrap_or_default());
                        row("Agg_Avg", a.avg.map(aggregates::short).unwrap_or_default());
                        row(
                            "Agg_Median",
                            a.median.map(aggregates::short).unwrap_or_default(),
                        );
                        row("Agg_Min", a.min.clone().unwrap_or_default());
                        row("Agg_Max", a.max.clone().unwrap_or_default());
                    });
            }
            SidePanel::Group => {
                widgets::section_header(ui, t("Group_Title"));
                let columns = Arc::clone(&self.columns);
                ui.menu_button(t("Group_Columns"), |ui| {
                    for (i, c) in columns.iter().enumerate().filter(|(_, c)| !c.hidden) {
                        let mut on = self.tools.group_columns.contains(&i);
                        if ui.checkbox(&mut on, &c.name).changed() {
                            if on {
                                self.tools.group_columns.push(i);
                            } else {
                                self.tools.group_columns.retain(|x| *x != i);
                            }
                        }
                    }
                });
                ui.checkbox(
                    &mut self.tools.group_only_duplicates,
                    t("Group_OnlyDuplicates"),
                );
                if self.tools.group_columns.is_empty() {
                    widgets::hint(ui, t("Group_Pick"));
                    return;
                }
                let Some(groups) = self.groups(ui.ctx()) else {
                    crate::widgets::indeterminate_bar(ui, 120.0, 4.0);
                    return;
                };
                let total: usize = groups.iter().map(|g| g.count).sum();
                let shown: Vec<&Group> = groups
                    .iter()
                    .filter(|g| !self.tools.group_only_duplicates || g.count > 1)
                    .collect();
                ui.label(
                    RichText::new(tf("Group_Summary", &[&shown.len(), &total]))
                        .size(12.0)
                        .color(p.ink_muted),
                );
                let mut filter_to: Option<Vec<Option<String>>> = None;
                egui::ScrollArea::vertical()
                    .id_salt((self.id, "groups"))
                    .show(ui, |ui| {
                        egui::Grid::new((self.id, "groupgrid"))
                            .striped(true)
                            .num_columns(3)
                            .show(ui, |ui| {
                                for g in shown.iter().take(1000) {
                                    if ui
                                        .link(g.label())
                                        .on_hover_text(t("Group_FilterTip"))
                                        .clicked()
                                    {
                                        filter_to = Some(g.key.clone());
                                    }
                                    ui.label(g.count.to_string());
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.1}%",
                                            g.count as f64 * 100.0 / total.max(1) as f64
                                        ))
                                        .color(p.ink_muted),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
                if let Some(key) = filter_to {
                    for (c, v) in self.tools.group_columns.clone().into_iter().zip(key) {
                        match v {
                            None => self.add_condition(c, Operator::IsNull, String::new()),
                            Some(v) => self.add_condition(c, Operator::Eq, v),
                        }
                    }
                }
            }
            SidePanel::Columns => {
                widgets::section_header(ui, t("Columns_Title"));
                widgets::search_field(
                    ui,
                    &mut self.tools.column_search,
                    t("Columns_Search"),
                    180.0,
                );
                let n = self.result.columns.len();
                if self.tools.order.len() != n {
                    self.tools.order = (0..n).collect();
                }
                let needle = self.tools.column_search.to_lowercase();
                let mut moves: Option<(usize, i32)> = None;
                // Moves go through `move_column` (the header menu's rule): a column swaps with
                // the next one shown, so a hidden one cannot be moved and is never jumped.
                let visible = self.visible_columns();
                egui::ScrollArea::vertical()
                    .id_salt((self.id, "colmgr"))
                    .show(ui, |ui| {
                        for pos in 0..self.tools.order.len() {
                            let c = self.tools.order[pos];
                            let column = &self.result.columns[c];
                            // Matched in place: no lowercased copy of each name per frame.
                            if column.hidden || !contains_ci(&column.name, &needle) {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                let mut shown = !self.tools.hidden.contains(&c);
                                if ui.checkbox(&mut shown, &column.name).changed() {
                                    if shown {
                                        self.tools.hidden.remove(&c);
                                    } else {
                                        self.tools.hidden.insert(c);
                                    }
                                    self.table_generation += 1;
                                }
                                ui.label(
                                    RichText::new(&column.engine_type_name)
                                        .size(11.0)
                                        .color(p.ink_muted),
                                );
                                let at = visible.iter().position(|x| *x == c);
                                if ui
                                    .add(
                                        IconButton::new(ph::ARROW_UP, t("Columns_MoveUp"))
                                            .enabled(at.is_some_and(|a| a > 0)),
                                    )
                                    .clicked()
                                {
                                    moves = Some((c, -1));
                                }
                                if ui
                                    .add(
                                        IconButton::new(ph::ARROW_DOWN, t("Columns_MoveDown"))
                                            .enabled(at.is_some_and(|a| a + 1 < visible.len())),
                                    )
                                    .clicked()
                                {
                                    moves = Some((c, 1));
                                }
                                let pinned = self.tools.pinned.contains(&c);
                                if ui
                                    .add(
                                        IconButton::new(ph::PUSH_PIN, t("Columns_Pin"))
                                            .selected(pinned),
                                    )
                                    .clicked()
                                {
                                    if pinned {
                                        self.tools.pinned.retain(|x| *x != c);
                                    } else {
                                        self.tools.pinned.push(c);
                                    }
                                    self.table_generation += 1;
                                }
                            });
                        }
                    });
                if let Some((c, d)) = moves {
                    self.move_column(c, d);
                    self.table_generation += 1;
                }
                if ui.button(t("Columns_ShowAll")).clicked() {
                    self.tools.hidden.clear();
                    self.tools.order = (0..n).collect();
                    self.tools.pinned.clear();
                    self.table_generation += 1;
                }
            }
        }
    }

    // ---- toolbar ----------------------------------------------------------------------------------

    pub fn tools_toolbar(&mut self, ui: &mut Ui) {
        let mode = &mut self.tools.mode;
        if ui
            .add(IconButton::new(ph::TABLE, t("Grid_ModeGrid")).selected(*mode == GridMode::Grid))
            .clicked()
        {
            *mode = GridMode::Grid;
        }
        if ui
            .add(
                IconButton::new(ph::LIST_DASHES, t("Grid_ModeRecord"))
                    .selected(*mode == GridMode::Record),
            )
            .clicked()
        {
            *mode = GridMode::Record;
            if let Some(sel) = self.selection {
                self.tools.record_row = sel.cursor.0;
            }
        }
        if ui
            .add(
                IconButton::new(ph::CHART_BAR, t("Grid_ModeChart"))
                    .selected(self.tools.mode == GridMode::Chart),
            )
            .clicked()
        {
            self.tools.mode = GridMode::Chart;
            if self.tools.chart.is_none() {
                let (columns, rows) = self.chart_sample();
                self.tools.chart = Some(ChartState::guess(&columns, &rows));
            }
        }
        widgets::toolbar_separator(ui);
        if ui
            .add(
                IconButton::new(icons::FILTER, t("Filter_Bar"))
                    .selected(self.tools.show_filter_bar),
            )
            .clicked()
        {
            self.tools.show_filter_bar = !self.tools.show_filter_bar;
        }
        for (panel, icon, key) in [
            (SidePanel::Aggregates, ph::SIGMA, "Agg_Title"),
            (SidePanel::Group, ph::STACK, "Group_Title"),
            (SidePanel::Columns, ph::COLUMNS, "Columns_Title"),
        ] {
            if ui
                .add(IconButton::new(icon, t(key)).selected(self.tools.side == panel))
                .clicked()
            {
                self.tools.side = if self.tools.side == panel {
                    SidePanel::None
                } else {
                    panel
                };
            }
        }
        if ui
            .add(
                IconButton::new(icons::SEARCH, t("Grid_FindReplace"))
                    .selected(self.tools.find.open),
            )
            .clicked()
        {
            self.tools.find.open = !self.tools.find.open;
            self.tools.find.focus = true;
        }
        // Only a result with foreign keys has labels to show.
        if !self.references.is_empty()
            && ui
                .add(
                    IconButton::new(ph::TAG, t("Grid_ForeignKeyLabels"))
                        .selected(self.tools.show_labels),
                )
                .clicked()
        {
            self.tools.show_labels = !self.tools.show_labels;
        }
        // An icon-only button: its accessible name is the word the tooltip shows.
        let colors = ui
            .menu_button(RichText::new(ph::PALETTE).size(16.0), |ui| {
                if ui.button(t("Grid_ClearColors")).clicked() {
                    self.tools.heatmap.clear();
                    self.tools.rules.clear();
                    ui.close();
                }
                ui.label(RichText::new(t("Grid_ColorsHint")).size(11.0));
            })
            .response;
        widgets::name_field(colors, t("Grid_Colors")).on_hover_text(t("Grid_Colors"));
        if self.is_editable() {
            widgets::toolbar_separator(ui);
            if ui
                .add(IconButton::new(ph::ARROW_ARC_LEFT, t("Grid_Undo")).enabled(self.can_undo()))
                .clicked()
            {
                self.undo();
            }
            if ui
                .add(IconButton::new(ph::ARROW_ARC_RIGHT, t("Grid_Redo")).enabled(self.can_redo()))
                .clicked()
            {
                self.redo();
            }
        } else if matches!(
            self.result.identity.reason,
            ResultEditability::NoKey | ResultEditability::MultipleTables
        ) && self.editing_allowed
        {
            widgets::toolbar_separator(ui);
            if ui
                .button(format!("{}  {}", icons::KEY, t("Grid_ChooseKey")))
                .clicked()
            {
                self.open_choose_key();
            }
        }
    }

    // ---- find / replace -----------------------------------------------------------------------------

    /// Brings the lowercased needle up to date with what was typed.
    pub fn refresh_find(&mut self) {
        self.tools.find.lower_needle();
    }

    /// Whether a cell is a find match (painted by the table).
    ///
    /// Cached per cell for the find settings and view generation (bumped by every edit): the
    /// visible cells are not tested again on every frame.
    pub fn is_find_match(&self, row: usize, c: usize) -> bool {
        let f = &self.tools.find;
        if !f.open || f.needle.is_empty() {
            return false;
        }
        let mut cache = self.tools.find_matches.borrow_mut();
        let k = &cache.key;
        if k.0 != f.needle
            || k.1 != f.match_case
            || k.2 != f.whole_cell
            || k.3 != self.view_generation
            || cache.cells.len() >= CELL_CACHE_LIMIT
        {
            cache.key = (
                f.needle.clone(),
                f.match_case,
                f.whole_cell,
                self.view_generation,
            );
            cache.cells.clear();
        }
        *cache
            .cells
            .entry((row, c))
            .or_insert_with(|| f.matcher().matches(self.value(row, c)))
    }

    /// Whether a Find or Replace All is scanning in the background.
    pub fn find_running(&self) -> bool {
        self.tools.find_running.is_running()
    }

    /// The key of a background scan started now; `replacement` only for Replace All.
    fn find_key(&self, visible: Arc<[usize]>, replacement: bool) -> FindKey {
        FindKey {
            generation: self.view_generation,
            visible,
            matcher: OwnedMatcher::of(self.tools.find.matcher()),
            replacement: replacement.then(|| self.tools.find.replacement.clone()),
        }
    }

    /// End of frame: cancels the background jobs of a find bar, grouping panel or Top values
    /// menu that was not drawn this frame ([`aggregates::JobSlot::sweep`]).
    pub fn sweep_jobs(&self) {
        self.tools.find_running.sweep();
        self.tools.groups_running.sweep();
        self.tools.top_values_running.sweep();
    }

    /// Moves to the next (or previous) match, walking the cells from the current one and
    /// stopping at the first match: nothing is collected, whatever the size of the view. A view
    /// larger than [`aggregates::INLINE_CELLS`] is walked on a background thread
    /// ([`ResultGrid::poll_find`] takes the answer).
    fn find_next(&mut self, forward: bool, ctx: &egui::Context) {
        self.refresh_find();
        self.tools.find_running.cancel();
        let visible = self.visible_columns();
        let width = visible.len();
        let total = self.view.len() * width;
        if total == 0 {
            self.tools.find.current = None;
            return;
        }
        // The current match as a flat cell index (view row × visible column).
        let at = self.tools.find.current.and_then(|(row, c)| {
            let vr = self.view.iter().position(|r| *r == row)?;
            let dc = visible.iter().position(|x| *x == c)?;
            Some(vr * width + dc)
        });
        let start = match (at, forward) {
            (None, true) => 0,
            (None, false) => total - 1,
            (Some(i), true) => (i + 1) % total,
            (Some(i), false) => (i + total - 1) % total,
        };
        if total > aggregates::INLINE_CELLS {
            let key = self.find_key(visible.clone(), false);
            let matcher = key.matcher.clone();
            let source = self.cell_source(self.view.clone(), visible.to_vec());
            let job = aggregates::CellJob::spawn(source, ctx, move |s, stop| {
                FindOut::Next(scan_next(
                    s,
                    &s.view_rows,
                    &s.columns,
                    start,
                    forward,
                    matcher.get(),
                    stop,
                ))
            });
            self.tools.find_running.start(key, job);
            return;
        }
        let found = scan_next(
            self,
            &self.view,
            &visible,
            start,
            forward,
            self.tools.find.matcher(),
            &Default::default(),
        );
        self.go_to_match(found, &visible);
    }

    /// Selects the match at a flat cell index (none: no match).
    fn go_to_match(&mut self, found: Option<usize>, visible: &[usize]) {
        let width = visible.len();
        let Some(i) = found.filter(|_| width > 0) else {
            self.tools.find.current = None;
            return;
        };
        let (vr, dc) = (i / width, i % width);
        let (Some(&row), Some(&c)) = (self.view.get(vr), visible.get(dc)) else {
            self.tools.find.current = None;
            return;
        };
        self.tools.find.current = Some((row, c));
        self.selection = Some(Selection {
            anchor: (vr, dc),
            cursor: (vr, dc),
            rows: false,
        });
    }

    /// Takes the answer of a background Find or Replace All. One started for another view,
    /// column layout, find text, options or replacement is cancelled (the user runs it again).
    pub fn poll_find(&mut self) {
        self.refresh_find();
        let visible = self.visible_columns();
        let generation = self.view_generation;
        let find = &self.tools.find;
        let aggregates::JobPoll::Done(out) = self
            .tools
            .find_running
            .poll(|k| k.holds(generation, &visible, find))
        else {
            return;
        };
        match out {
            FindOut::Next(found) => self.go_to_match(found, &visible),
            FindOut::ReplaceAll(matches) => {
                let targets: Vec<(usize, usize)> = matches
                    .into_iter()
                    .filter(|&(r, c)| self.can_edit_cell(r, c))
                    .collect();
                self.write_replacements(targets);
            }
        }
    }

    fn replace_text(&self, value: &Value) -> Option<String> {
        let f = &self.tools.find;
        let text = full_text(value)?;
        if f.whole_cell {
            return Some(f.replacement.clone());
        }
        if f.match_case {
            Some(text.replace(&f.needle, &f.replacement))
        } else {
            Some(gogosql_sql::dialect::replace_ci(
                &text,
                &f.needle,
                &f.replacement,
            ))
        }
    }

    fn replace(&mut self, all: bool, ctx: &egui::Context) {
        self.refresh_find();
        self.tools.find_running.cancel();
        let target = |grid: &Self, r: usize, c: usize| {
            grid.can_edit_cell(r, c) && grid.tools.find.matcher().matches(grid.value(r, c))
        };
        let targets: Vec<(usize, usize)> = if all {
            let visible = self.visible_columns();
            if self.view.len() * visible.len() > aggregates::INLINE_CELLS {
                let key = self.find_key(visible.clone(), true);
                let matcher = key.matcher.clone();
                let source = self.cell_source(self.view.clone(), visible.to_vec());
                let job = aggregates::CellJob::spawn(source, ctx, move |s, stop| {
                    FindOut::ReplaceAll(scan_all(s, &s.view_rows, &s.columns, matcher.get(), stop))
                });
                self.tools.find_running.start(key, job);
                return;
            }
            // Only the matching writable cells are kept: no list of every cell is built.
            scan_all(
                self,
                &self.view,
                &visible,
                self.tools.find.matcher(),
                &Default::default(),
            )
            .into_iter()
            .filter(|&(r, c)| self.can_edit_cell(r, c))
            .collect()
        } else {
            // The match remembered from the last Find may no longer match (the text or the
            // options changed since): it is never written blindly. The next match is shown
            // instead, and the next Replace writes it.
            match self.tools.find.current {
                Some((r, c)) if target(self, r, c) => vec![(r, c)],
                _ => {
                    self.find_next(true, ctx);
                    if self.find_running()
                        || self
                            .tools
                            .find
                            .current
                            .is_some_and(|(r, c)| target(self, r, c))
                    {
                        return;
                    }
                    Vec::new()
                }
            }
        };
        let one = !all;
        self.write_replacements(targets);
        if one {
            self.find_next(true, ctx);
        }
    }

    /// Writes the replacement into `targets` as one undo step.
    fn write_replacements(&mut self, targets: Vec<(usize, usize)>) {
        if targets.is_empty() {
            self.tools.message = Some(t("Grid_NothingToReplace").to_string());
            return;
        }
        if !self.begin_edit() {
            return;
        }
        let count = targets.len();
        for (r, c) in targets {
            if let Some(text) = self.replace_text(self.value(r, c)) {
                let value = parse_replacement(&text, self.result.columns[c].kind);
                self.set_value(r, c, value);
            }
        }
        self.tools.message = Some(tf("Grid_Replaced", &[&count]));
    }

    pub fn find_bar(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let ctx = ui.ctx().clone();
        self.poll_find();
        let editable = self.accepts_edits();
        widgets::toolbar(ui, |ui| {
            let r = widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.tools.find.needle)
                        .hint_text(t("Editor_FindPlaceholder"))
                        .desired_width(180.0),
                ),
                t("Editor_FindPlaceholder"),
            );
            self.tools.find.lower_needle();
            if std::mem::take(&mut self.tools.find.focus) {
                r.request_focus();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.find_next(true, &ctx);
                r.request_focus();
            }
            if ui
                .add(IconButton::new(icons::ARROW_UP, t("Editor_FindPrevious")))
                .clicked()
            {
                self.find_next(false, &ctx);
            }
            if ui
                .add(IconButton::new(icons::ARROW_DOWN, t("Editor_FindNext")))
                .clicked()
            {
                self.find_next(true, &ctx);
            }
            ui.checkbox(&mut self.tools.find.match_case, t("Editor_MatchCase"));
            ui.checkbox(&mut self.tools.find.whole_cell, t("Grid_WholeCell"));
            if editable {
                ui.checkbox(&mut self.tools.find.replace, t("Menu_Edit_Replace"));
                if self.tools.find.replace {
                    widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut self.tools.find.replacement)
                                .hint_text(t("Editor_ReplacePlaceholder"))
                                .desired_width(160.0),
                        ),
                        t("Editor_ReplacePlaceholder"),
                    );
                    if ui.button(t("Editor_Replace")).clicked() {
                        self.replace(false, &ctx);
                    }
                    if ui.button(t("Editor_ReplaceAll")).clicked() {
                        self.replace(true, &ctx);
                    }
                }
            }
            if self.find_running() {
                crate::widgets::indeterminate_bar(ui, 60.0, 4.0);
            } else if let Some(m) = &self.tools.message {
                ui.label(RichText::new(m).size(12.0).color(p.ink_muted));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Common_Close")))
                    .clicked()
                {
                    self.tools.find.open = false;
                    self.tools.find_running.cancel();
                }
            });
        });
    }

    // ---- cell look ------------------------------------------------------------------------------

    /// The background a cell gets from the heatmap or a value rule.
    ///
    /// Both are cached against the view generation (bumped by every filter, sort and edit): a
    /// row's rule tint is matched once, not once per frame, and the heatmap's range always
    /// spans the rows shown.
    pub fn cell_tint(&mut self, row: usize, c: usize, p: &Palette) -> Option<Color32> {
        if !self.tools.rules.is_empty() {
            let generation = self.view_generation;
            let tints = &mut self.tools.rule_tints;
            if tints.view_generation != generation
                || tints.rules != self.tools.rules
                || tints.rows.len() >= CELL_CACHE_LIMIT
            {
                tints.view_generation = generation;
                tints.rules.clone_from(&self.tools.rules);
                tints.rows.clear();
            }
            let tint = match self.tools.rule_tints.rows.get(&row) {
                Some(tint) => *tint,
                None => {
                    let tint = self.tools.rules.iter().find_map(|rule| {
                        (display(self.value(row, rule.column)) == rule.value)
                            .then(|| rule.color.gamma_multiply(0.22))
                    });
                    self.tools.rule_tints.rows.insert(row, tint);
                    tint
                }
            };
            if tint.is_some() {
                return tint;
            }
        }
        if self.tools.heat_generation != self.view_generation {
            self.tools.heat_generation = self.view_generation;
            self.tools.heat_ranges.clear();
        }
        if self.tools.heatmap.contains(&c) {
            let range = match self.tools.heat_ranges.get(&c) {
                Some(r) => *r,
                None => {
                    let nums: Vec<f64> = self
                        .view
                        .iter()
                        .filter_map(|r| number(self.value(*r, c)))
                        .collect();
                    let lo = nums.iter().cloned().fold(f64::INFINITY, f64::min);
                    let hi = nums.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                    self.tools.heat_ranges.insert(c, (lo, hi));
                    (lo, hi)
                }
            };
            if let Some(n) = number(self.value(row, c))
                && range.1 > range.0
            {
                let f = ((n - range.0) / (range.1 - range.0)).clamp(0.0, 1.0) as f32;
                return Some(crate::theme::lerp_color(
                    p.data_bar_low,
                    p.accent.gamma_multiply(0.55),
                    f,
                ));
            }
        }
        None
    }

    /// The text a cell shows: its format, an expression, a foreign key's description.
    pub fn cell_text(&self, row: usize, c: usize) -> Option<String> {
        let value = self.value(row, c);
        if let Some(e) = as_expression(value) {
            return Some(format!("ƒ {e}"));
        }
        let base = self.tools.formats.get(&c).and_then(|f| f.apply(value));
        if self.tools.show_labels
            && let Some(map) = self.tools.descriptions.get(&c)
            && !value.is_null()
            && let Some(desc) = map.get(display_prefix(value, usize::MAX).as_ref())
        {
            return Some(format!(
                "{} · {desc}",
                base.unwrap_or_else(|| display_prefix(value, CELL_CHARS).into_owned())
            ));
        }
        base
    }

    // ---- menus -----------------------------------------------------------------------------------

    /// The extra entries of a column header's menu.
    pub fn header_menu(&self, ui: &mut Ui, c: usize, actions: &mut Vec<ToolAction>) {
        ui.separator();
        if ui
            .button(format!("{}  {}", icons::FILTER, t("Filter_OnColumn")))
            .clicked()
        {
            actions.push(ToolAction::FilterColumn(c));
            ui.close();
        }
        if ui
            .button(format!("{}  {}", ph::STACK, t("Group_ByColumn")))
            .clicked()
        {
            actions.push(ToolAction::GroupBy(c));
            ui.close();
        }
        ui.separator();
        if ui
            .button(format!("{}  {}", ph::EYE_SLASH, t("Columns_Hide")))
            .clicked()
        {
            actions.push(ToolAction::Hide(c));
            ui.close();
        }
        let pinned = self.tools.pinned.contains(&c);
        if ui
            .button(format!(
                "{}  {}",
                ph::PUSH_PIN,
                if pinned {
                    t("Columns_Unpin")
                } else {
                    t("Columns_Pin")
                }
            ))
            .clicked()
        {
            actions.push(ToolAction::Pin(c));
            ui.close();
        }
        ui.horizontal(|ui| {
            if ui
                .button(format!("{}  {}", ph::ARROW_LEFT, t("Columns_MoveLeft")))
                .clicked()
            {
                actions.push(ToolAction::Move(c, -1));
                ui.close();
            }
            if ui
                .button(format!("{}  {}", ph::ARROW_RIGHT, t("Columns_MoveRight")))
                .clicked()
            {
                actions.push(ToolAction::Move(c, 1));
                ui.close();
            }
        });
        if !self.tools.hidden.is_empty() && ui.button(t("Columns_ShowAll")).clicked() {
            actions.push(ToolAction::ShowAll);
            ui.close();
        }
        ui.separator();
        let heat = self.tools.heatmap.contains(&c);
        if ui
            .button(format!(
                "{}  {}",
                ph::THERMOMETER,
                if heat {
                    t("Grid_HeatmapOff")
                } else {
                    t("Grid_Heatmap")
                }
            ))
            .clicked()
        {
            actions.push(ToolAction::Heatmap(c));
            ui.close();
        }
        ui.menu_button(
            format!("{}  {}", ph::TEXT_AA, t("GridFormat_Title")),
            |ui| {
                let current = self.tools.formats.get(&c).copied().unwrap_or_default();
                for f in ColumnFormat::ALL {
                    if ui.selectable_label(current == f, t(f.key())).clicked() {
                        actions.push(ToolAction::Format(c, f));
                        ui.close();
                    }
                }
            },
        );
        if self.references.iter().any(|r| r.ordinals == vec![c])
            && ui.button(t("Grid_DescriptionColumn")).clicked()
        {
            actions.push(ToolAction::DescriptionColumn(c));
            ui.close();
        }
    }

    /// The copy formats built by the tools (advanced copy, HTML, XML, `IN (…)`), listed in the
    /// cell menu's single "Copy as" submenu after the plain formats.
    pub fn copy_as_entries(ui: &mut Ui, actions: &mut Vec<ToolAction>) {
        if ui.button(t("Grid_CopyAdvanced")).clicked() {
            actions.push(ToolAction::CopyAdvanced);
            ui.close();
        }
        if ui.button("HTML").clicked() {
            actions.push(ToolAction::CopyHtml);
            ui.close();
        }
        if ui.button("XML").clicked() {
            actions.push(ToolAction::CopyXml);
            ui.close();
        }
        if ui.button("IN (…)").clicked() {
            actions.push(ToolAction::CopyIn);
            ui.close();
        }
    }

    /// The extra entries of a cell's menu.
    pub fn cell_menu(
        &self,
        ui: &mut Ui,
        row: usize,
        c: usize,
        editable: bool,
        actions: &mut Vec<ToolAction>,
    ) {
        let value = self.value(row, c).clone();
        let text = full_text(&value).unwrap_or_default();
        ui.separator();
        ui.menu_button(format!("{}  {}", icons::FILTER, t("Filter_Quick")), |ui| {
            if value.is_null() {
                if ui.button("IS NULL").clicked() {
                    actions.push(ToolAction::QuickFilter(c, Operator::IsNull, String::new()));
                    ui.close();
                }
                if ui.button("IS NOT NULL").clicked() {
                    actions.push(ToolAction::QuickFilter(
                        c,
                        Operator::IsNotNull,
                        String::new(),
                    ));
                    ui.close();
                }
            } else {
                let short: String = text.chars().take(30).collect();
                for op in [
                    Operator::Eq,
                    Operator::Ne,
                    Operator::Gt,
                    Operator::Lt,
                    Operator::Ge,
                    Operator::Le,
                ] {
                    if ui.button(format!("{} {short}", op.symbol())).clicked() {
                        actions.push(ToolAction::QuickFilter(c, op, text.clone()));
                        ui.close();
                    }
                }
                if ui
                    .button(format!("{} {short}", Operator::Contains.symbol()))
                    .clicked()
                {
                    actions.push(ToolAction::QuickFilter(c, Operator::Contains, text.clone()));
                    ui.close();
                }
            }
            if ui.button(t("Filter_FromClipboard")).clicked() {
                actions.push(ToolAction::QuickFilterClipboard(c));
                ui.close();
            }
            ui.menu_button(t("Filter_TopValues"), |ui| {
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        let Some(top) = self.top_values_cached(c, ui.ctx()) else {
                            crate::widgets::indeterminate_bar(ui, 120.0, 4.0);
                            return;
                        };
                        for (v, count) in top.iter() {
                            let (v, count) = (v.clone(), *count);
                            let label = match &v {
                                Value::Null => "NULL".to_string(),
                                v => display(v).chars().take(40).collect(),
                            };
                            if ui.button(format!("{label}   ({count})")).clicked() {
                                if v.is_null() {
                                    actions.push(ToolAction::QuickFilter(
                                        c,
                                        Operator::IsNull,
                                        String::new(),
                                    ));
                                } else {
                                    actions.push(ToolAction::QuickFilter(
                                        c,
                                        Operator::Eq,
                                        full_text(&v).unwrap_or_default(),
                                    ));
                                }
                                ui.close();
                            }
                        }
                    });
            });
            if self.tools.filter.is_active() && ui.button(t("Filter_Clear")).clicked() {
                actions.push(ToolAction::ClearFilter);
                ui.close();
            }
        });
        ui.menu_button(
            format!("{}  {}", ph::PALETTE, t("Grid_ColorByValue")),
            |ui| {
                if ui.button(t("Grid_ColorThisValue")).clicked() {
                    actions.push(ToolAction::ColorByValue(c, display(&value)));
                    ui.close();
                }
                if ui.button(t("Grid_ClearColors")).clicked() {
                    actions.push(ToolAction::ClearColors);
                    ui.close();
                }
            },
        );
        if self.reference_of_pub(c)
            && ui
                .button(format!(
                    "{}  {}",
                    ph::ARROW_SQUARE_OUT,
                    t("Grid_OpenReferenced")
                ))
                .clicked()
        {
            actions.push(ToolAction::OpenReferenced(row, c));
            ui.close();
        }
        if self.result.identity.table_name.is_some()
            && ui
                .button(format!(
                    "{}  {}",
                    ph::ARROW_BEND_DOWN_LEFT,
                    t("Grid_Referencing")
                ))
                .clicked()
        {
            actions.push(ToolAction::Referencing(row));
            ui.close();
        }
        if ui
            .button(format!("{}  {}", ph::FLOPPY_DISK, t("Grid_SaveToFile")))
            .clicked()
        {
            actions.push(ToolAction::SaveFile(row, c));
            ui.close();
        }
        if editable {
            ui.separator();
            let writable = self.can_edit_cell(row, c);
            if writable
                && ui
                    .button(format!("{}  {}", ph::FOLDER_OPEN, t("Grid_LoadFromFile")))
                    .clicked()
            {
                actions.push(ToolAction::LoadFile(row, c));
                ui.close();
            }
            ui.menu_button(format!("{}  {}", icons::EDIT, t("Grid_SetValue")), |ui| {
                if ui.button("NULL").clicked() {
                    actions.push(ToolAction::SetValue(Value::Null));
                    ui.close();
                }
                if ui.button("DEFAULT").clicked() {
                    actions.push(ToolAction::SetValue(expression("DEFAULT")));
                    ui.close();
                }
                for f in ["CURRENT_TIMESTAMP", "CURRENT_DATE"] {
                    if ui.button(f).clicked() {
                        actions.push(ToolAction::SetValue(expression(f)));
                        ui.close();
                    }
                }
                if ui.button(t("Grid_EmptyText")).clicked() {
                    actions.push(ToolAction::SetValue(Value::Text(String::new())));
                    ui.close();
                }
            });
            if writable
                && ui
                    .button(format!("{}  {}", ph::FUNCTION, t("Grid_MarkExpression")))
                    .clicked()
            {
                actions.push(ToolAction::MarkExpression(row, c));
                ui.close();
            }
            if ui
                .button(format!("{}  {}", icons::DUPLICATE, t("Grid_DuplicateRows")))
                .clicked()
            {
                actions.push(ToolAction::DuplicateRows);
                ui.close();
            }
            if ui
                .button(format!("{}  {}", icons::PASTE_ICON, t("Grid_PasteRows")))
                .clicked()
            {
                actions.push(ToolAction::PasteRows);
                ui.close();
            }
        }
    }

    fn reference_of_pub(&self, c: usize) -> bool {
        self.references.iter().any(|r| r.ordinals.contains(&c))
    }

    fn session(&self, state: &AppState) -> Option<Arc<Session>> {
        self.session_id
            .and_then(|id| state.find_session(id))
            .filter(|s| s.is_open())
    }

    /// Applies what a menu asked for.
    pub fn apply_tool_action(&mut self, action: ToolAction, ui: &Ui, state: &mut AppState) {
        match action {
            ToolAction::QuickFilter(c, op, value) => self.add_condition(c, op, value),
            ToolAction::QuickFilterClipboard(c) => {
                self.read_clipboard(state, ClipboardUse::QuickFilter(c));
            }
            ToolAction::FilterColumn(c) => self.add_condition(c, Operator::Eq, String::new()),
            ToolAction::ClearFilter => {
                self.tools.filter.conditions.clear();
                self.view_dirty = true;
            }
            ToolAction::GroupBy(c) => {
                if !self.tools.group_columns.contains(&c) {
                    self.tools.group_columns.push(c);
                }
                self.tools.side = SidePanel::Group;
            }
            ToolAction::Hide(c) => {
                self.tools.hidden.insert(c);
                self.table_generation += 1;
                self.selection = None;
            }
            ToolAction::ShowAll => {
                self.tools.hidden.clear();
                self.table_generation += 1;
            }
            ToolAction::Pin(c) => {
                if self.tools.pinned.contains(&c) {
                    self.tools.pinned.retain(|x| *x != c);
                } else {
                    self.tools.pinned.push(c);
                }
                self.table_generation += 1;
                self.selection = None;
            }
            ToolAction::Move(c, d) => {
                self.move_column(c, d);
                self.table_generation += 1;
                self.selection = None;
            }
            ToolAction::Heatmap(c) => {
                if !self.tools.heatmap.remove(&c) {
                    self.tools.heatmap.insert(c);
                }
            }
            ToolAction::ColorByValue(c, value) => {
                let color =
                    super::chart::SERIES[self.tools.rules.len() % super::chart::SERIES.len()];
                self.tools.rules.push(ColorRule {
                    column: c,
                    value,
                    color,
                });
            }
            ToolAction::ClearColors => {
                self.tools.rules.clear();
                self.tools.heatmap.clear();
            }
            ToolAction::Format(c, f) => {
                self.tools.formats.insert(c, f);
            }
            ToolAction::DuplicateRows => self.duplicate_selected(),
            ToolAction::PasteRows => self.read_clipboard(state, ClipboardUse::PasteRows),
            ToolAction::SetValue(v) => self.set_selected(v),
            ToolAction::MarkExpression(row, c) if self.can_edit_cell(row, c) => {
                let current = self.value(row, c);
                let text = as_expression(current)
                    .map(str::to_string)
                    .or_else(|| full_text(current))
                    .unwrap_or_default();
                self.editing = Some((row, c, format!("\\{text}"), true));
            }
            // A deleted row (or a cell no longer writable) is not edited.
            ToolAction::MarkExpression(..) => {}
            ToolAction::LoadFile(row, c) => {
                self.tools.file_dialog = Some((
                    file_dialogs::open_file(
                        ui.ctx(),
                        DialogPurpose::Other("grid-load".into()),
                        t("Grid_LoadFromFile").to_string(),
                        Vec::new(),
                    ),
                    self.cell_target(row, c),
                    true,
                ));
            }
            ToolAction::SaveFile(row, c) => {
                let ext = match self.value(row, c) {
                    Value::Bytes(b) => sniff_extension(b),
                    _ => "txt",
                };
                self.tools.file_dialog = Some((
                    file_dialogs::save_file(
                        ui.ctx(),
                        DialogPurpose::Other("grid-save".into()),
                        t("Grid_SaveToFile").to_string(),
                        format!("{}.{ext}", self.result.columns[c].name),
                        Vec::new(),
                    ),
                    self.cell_target(row, c),
                    false,
                ));
            }
            ToolAction::OpenReferenced(row, c) => self.open_referenced(state, row, c),
            ToolAction::Referencing(row) => self.find_referencing(state, row),
            ToolAction::CopyAdvanced => {
                self.tools.advanced_copy = Some(DelimitedOptions::default())
            }
            ToolAction::CopyHtml | ToolAction::CopyXml => {
                let (cols, rows) = self.selection_table();
                let cols: Vec<&gogosql_abstractions::ResultColumn> = cols.iter().collect();
                let refs: Vec<Vec<&Value>> = rows.iter().map(|r| r.iter().collect()).collect();
                let text = if matches!(action, ToolAction::CopyHtml) {
                    text_formats::html(&cols, &refs)
                } else {
                    text_formats::xml(&cols, &refs)
                };
                ui.ctx().copy_text(text);
            }
            ToolAction::CopyIn => {
                let cells = self.selected_cells();
                let values: Vec<&Value> = cells.iter().map(|(r, c)| self.value(*r, *c)).collect();
                let dialect = self.session(state).map(|s| s.dialect());
                ui.ctx()
                    .copy_text(text_formats::in_list(&values, dialect.as_deref()));
            }
            ToolAction::ChooseKey => self.open_choose_key(),
            ToolAction::DescriptionColumn(c) => {
                self.tools.show_labels = true;
                self.request_description(state, c, true, 0)
            }
            ToolAction::QueryReferenced(row, c) => self.query_referenced(state, row, c),
        }
    }

    /// The selection's columns and rows (for the text copies).
    pub fn selection_table(&self) -> (Vec<gogosql_abstractions::ResultColumn>, Vec<Vec<Value>>) {
        let Some(sel) = self.selection else {
            return (Vec::new(), Vec::new());
        };
        let visible = self.visible_columns();
        let (c0, c1) = sel.cols_range(visible.len());
        let cols: Vec<usize> = (c0..=c1.min(visible.len().saturating_sub(1)))
            .map(|d| visible[d])
            .collect();
        let columns = cols
            .iter()
            .map(|c| self.result.columns[*c].clone())
            .collect();
        let rows = self
            .selected_view_rows()
            .into_iter()
            .map(|r| cols.iter().map(|c| self.value(r, *c).clone()).collect())
            .collect();
        (columns, rows)
    }

    // ---- background work --------------------------------------------------------------------------

    pub(crate) fn cell_target(&self, row: usize, column: usize) -> CellTarget {
        CellTarget {
            row,
            column,
            generation: self.rows_generation,
        }
    }

    /// Whether a cell chosen earlier still names the same cell: same rows read, the row still
    /// there and not marked deleted.
    pub(crate) fn target_valid(&self, target: CellTarget) -> bool {
        target.generation == self.rows_generation
            && self.row_exists(target.row)
            && !self.deleted.contains(&target.row)
            && target.column < self.result.columns.len()
    }

    /// Polls what the tools wait for: file dialogs, descriptions, referencing tables.
    pub fn poll_tools(&mut self, state: &mut AppState) {
        if let Some((dialog, target, load)) = &self.tools.file_dialog
            && let Some(answer) = dialog.poll()
        {
            let (target, load) = (*target, *load);
            self.tools.file_dialog = None;
            if let Some(path) = answer {
                if !self.target_valid(target) {
                    self.tools.message = Some(t("Grid_RowGone").to_string());
                } else if load {
                    let reading =
                        super::file_io::spawn_read(state, path, super::file_io::MAX_LOAD_BYTES);
                    self.tools.file_load = Some((reading, target));
                } else {
                    let (row, c) = (target.row, target.column);
                    // The write runs on a task, which needs its own copy of the cell.
                    let bytes = match self.value(row, c) {
                        Value::Bytes(b) => b.clone(),
                        v => full_text(v).unwrap_or_default().into_bytes(),
                    };
                    self.tools.file_save = Some(super::file_io::spawn_write(state, path, bytes));
                }
            }
        }
        // A file read that lands while an Apply runs waits for it to end (its target is moved
        // onto the row's new id by `mark_applied`): it is never folded into the applied rows.
        if let Some((reading, target)) = &self.tools.file_load
            && !self.applying
            && let Some(outcome) = reading.poll()
        {
            let target = *target;
            let (row, c) = (target.row, target.column);
            self.tools.file_load = None;
            // A failure was already reported, with its code, by the task service.
            if outcome.is_ok() && !self.target_valid(target) {
                self.tools.message = Some(t("Grid_RowGone").to_string());
            } else if let Ok(bytes) = outcome {
                let value = if self.result.columns[c].kind == ValueKind::Bytes {
                    Value::Bytes(bytes)
                } else {
                    Value::Text(String::from_utf8_lossy(&bytes).into_owned())
                };
                if self.begin_edit() {
                    self.set_value(row, c, value);
                }
            }
        }
        if let Some(outcome) = crate::tasks::take_finished(&mut self.tools.file_save)
            && let Ok(path) = outcome
        {
            self.tools.message = Some(tf("Grid_FileSaved", &[&path.display()]));
        }
        // Descriptions are read for the rows there, then again for rows appended later.
        let rows = self.result.rows.rows.len();
        if self.tools.show_labels
            && !self.references.is_empty()
            && (!self.tools.descriptions_requested || self.tools.descriptions_rows < rows)
        {
            let from = if self.tools.descriptions_requested {
                self.tools.descriptions_rows
            } else {
                0
            };
            self.tools.descriptions_requested = true;
            self.tools.descriptions_rows = rows;
            let singles: Vec<usize> = self
                .references
                .iter()
                .filter(|r| r.ordinals.len() == 1)
                .map(|r| r.ordinals[0])
                .collect();
            for c in singles {
                self.request_description(state, c, false, from);
            }
        }
        let mut done = Vec::new();
        for (i, (c, replace, pending)) in self.tools.descriptions_read.iter().enumerate() {
            if let Some(outcome) = pending.poll() {
                if let Ok(map) = outcome
                    && !map.is_empty()
                {
                    if *replace {
                        self.tools.descriptions.insert(*c, map);
                    } else {
                        self.tools.descriptions.entry(*c).or_default().extend(map);
                    }
                }
                done.push(i);
            }
        }
        for i in done.into_iter().rev() {
            self.tools.descriptions_read.remove(i);
        }
        if let Some(outcome) = crate::tasks::take_finished(&mut self.tools.referencing)
            && let Some(found) = &mut self.tools.referencing_found
        {
            // A failure was reported by the task service; the window says so too rather than
            // claiming that nothing references the row.
            match outcome {
                Ok(tables) => found.tables = tables,
                Err(_) => found.failed = true,
            }
        }
        // Pasted rows wait for a running Apply to end, like a file read.
        if let Some((pending, purpose)) = &self.tools.clipboard_read
            && !(self.applying && matches!(purpose, ClipboardUse::PasteRows))
            && let Some(outcome) = pending.poll()
        {
            let purpose = *purpose;
            self.tools.clipboard_read = None;
            self.use_clipboard(outcome.ok().flatten(), purpose);
        }
    }

    /// Reads the clipboard's text on a background task: the system clipboard can make the
    /// caller wait (on X11 for the selection's owner), which the frame never does. The text is
    /// used by `use_clipboard` when it lands.
    fn read_clipboard(&mut self, state: &AppState, purpose: ClipboardUse) {
        let descriptor = BackgroundTaskDescriptor::new("Grid_ReadingClipboard")
            .category(BackgroundTaskCategory::General);
        let pending = state.spawn(descriptor, |_, _| {
            Ok(crate::editor::clipboard::read_text_blocking())
        });
        self.tools.clipboard_read = Some((pending, purpose));
    }

    /// Uses clipboard text read in the background; no text says so in the footer.
    fn use_clipboard(&mut self, text: Option<String>, purpose: ClipboardUse) {
        let Some(text) = text else {
            self.tools.message = Some(t("Grid_ClipboardUnreadable").to_string());
            return;
        };
        match purpose {
            ClipboardUse::QuickFilter(c) => {
                let values: Vec<String> = text
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
                if values.len() > 1 {
                    self.add_condition(c, Operator::In, super::column_filter::join_list(&values));
                } else if let Some(v) = values.into_iter().next() {
                    self.add_condition(c, Operator::Eq, v);
                } else {
                    self.tools.message = Some(t("Grid_ClipboardUnreadable").to_string());
                }
            }
            ClipboardUse::PasteRows => {
                let n = self.paste_rows(&text);
                self.tools.message = Some(tf("Grid_RowsPasted", &[&n]));
            }
        }
    }

    pub fn is_busy(&self) -> bool {
        !self.tools.descriptions_read.is_empty()
            || self.tools.referencing.is_some()
            || self.tools.clipboard_read.is_some()
            || self.tools.file_dialog.is_some()
            || self.tools.file_load.is_some()
            || self.tools.file_save.is_some()
            || self.copy_job.is_some()
            || self.sort_job.is_some()
    }

    /// Reads, for a single-column foreign key, the text of the referenced row (the first text
    /// column of the referenced table, or the one the user chose).
    ///
    /// Every distinct key value of the rows from `from` on is read (in batches, by `describe`),
    /// except those already described; `ask` cycles to the next text column and reads them all.
    fn request_description(&mut self, state: &AppState, c: usize, ask: bool, from: usize) {
        let Some(reference) = self
            .references
            .iter()
            .find(|r| r.ordinals == vec![c])
            .cloned()
        else {
            return;
        };
        let Some(session) = self.session(state) else {
            return;
        };
        let from = if ask { 0 } else { from };
        let known = if ask {
            None
        } else {
            self.tools.descriptions.get(&c)
        };
        let mut values: Vec<Value> = Vec::new();
        let mut seen = HashSet::new();
        for row in from..self.result.rows.rows.len() {
            let v = self.value(row, c);
            if v.is_null() {
                continue;
            }
            let text = display(v);
            if known.is_some_and(|k| k.contains_key(&text)) {
                continue;
            }
            if seen.insert(text) {
                values.push(v.clone());
            }
        }
        if values.is_empty() {
            return;
        }
        let key = reference.key.clone();
        let chosen = prefs::read(|p| {
            p.description_columns
                .get(&key.referenced_table.to_lowercase())
                .cloned()
        });
        if ask {
            // Cycle through the referenced table's text columns on each request.
            self.tools.message = Some(t("Grid_DescriptionCycling").to_string());
        }
        let cycle = ask;
        let descriptor = BackgroundTaskDescriptor::new("Grid_ReadingDescriptions")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        let options = crate::workbench::query::read_options(state, DESCRIPTION_BATCH);
        let pending = state.spawn(descriptor, move |ctx, cancel| {
            let request = DescribeRequest {
                key,
                values,
                chosen,
                cycle,
                options,
            };
            describe(&session, request, ctx, cancel)
        });
        self.tools.descriptions_read.push((c, ask, pending));
    }

    fn open_referenced(&mut self, state: &mut AppState, row: usize, c: usize) {
        let Some(reference) = self
            .references
            .iter()
            .find(|r| r.ordinals.contains(&c))
            .cloned()
        else {
            return;
        };
        let Some(session) = self.session(state) else {
            return;
        };
        let dialect = session.dialect();
        let filter: Vec<String> = reference
            .key
            .referenced_columns
            .iter()
            .zip(&reference.ordinals)
            .map(|(col, o)| key_condition(dialect.as_ref(), col, self.value(row, *o)))
            .collect();
        let mut node = MetadataNode::new(
            format!(
                "fk/{}/{}",
                reference
                    .key
                    .referenced_schema
                    .as_deref()
                    .unwrap_or_default(),
                reference.key.referenced_table
            ),
            reference.key.referenced_table.clone(),
            MetadataNodeKind::Table,
        );
        node.schema_name = reference
            .key
            .referenced_schema
            .clone()
            .filter(|s| !s.is_empty());
        node.qualified_name = Some(dialect.qualified_name(node.schema_name.as_deref(), &node.name));
        state.send(crate::workbench::cmd(
            crate::workbench::StudioCommand::OpenTableFiltered {
                session: session.id(),
                node: Box::new(node),
                filter: filter.join(" AND "),
            },
        ));
    }

    /// Opens a query tab on the result's connection that reads the referenced row and runs it
    /// (a row preview: it only reads). A key with a NULL part points at nothing.
    fn query_referenced(&mut self, state: &mut AppState, row: usize, c: usize) {
        let Some(reference) = self.reference_of(c).cloned() else {
            return;
        };
        if reference
            .ordinals
            .iter()
            .any(|&o| self.value(row, o).is_null())
        {
            return;
        }
        let Some(session) = self.session(state) else {
            return;
        };
        let values: Vec<&Value> = reference
            .ordinals
            .iter()
            .map(|&o| self.value(row, o))
            .collect();
        let sql = referenced_row_sql(session.dialect().as_ref(), &reference.key, &values);
        state.send(
            crate::commands::EditorRequest {
                session: Some(session),
                sql: Some(sql),
                title: Some(reference.key.referenced_table.clone()),
                run: true,
                path: None,
            }
            .into_command(),
        );
    }

    fn find_referencing(&mut self, state: &mut AppState, row: usize) {
        let Some(session) = self.session(state) else {
            return;
        };
        let Some(table) = self.result.identity.table_name.clone() else {
            return;
        };
        let schema = self.result.identity.schema_name.clone();
        self.tools.referencing_found = Some(ReferencingFound {
            tables: Vec::new(),
            row,
            failed: false,
        });
        let descriptor = BackgroundTaskDescriptor::new("Grid_FindingReferences")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        // Replacing an earlier walk cancels it (`Pending` cancels on drop).
        self.tools.referencing = Some(state.spawn(descriptor, move |_, cancel| {
            referencing_tables(&session, schema.as_deref(), &table, cancel)
        }));
    }

    /// The result's column holding each column `key` references, or `None` when one of them is
    /// not in the result: the rows referencing this one cannot be told apart then.
    pub fn referencing_ordinals(&self, key: &ForeignKeyDefinition) -> Option<Vec<usize>> {
        key.referenced_columns
            .iter()
            .map(|referenced| {
                (0..self.result.columns.len()).find(|&o| {
                    self.result
                        .identity
                        .base_column_name(o)
                        .is_some_and(|n| n.eq_ignore_ascii_case(referenced))
                        || self.result.columns[o].name.eq_ignore_ascii_case(referenced)
                })
            })
            .collect()
    }

    /// The filter selecting the rows of the referencing table that point at `row`, one
    /// condition per key column; `None` when a key column is not in the result (an empty or
    /// partial filter would open the wrong rows).
    pub fn referencing_filter(
        &self,
        dialect: &dyn gogosql_sql::Dialect,
        row: usize,
        key: &ForeignKeyDefinition,
    ) -> Option<String> {
        let ordinals = self.referencing_ordinals(key)?;
        if ordinals.is_empty() {
            return None;
        }
        let conditions: Vec<String> = key
            .columns
            .iter()
            .zip(ordinals)
            .map(|(col, o)| key_condition(dialect, col, self.value(row, o)))
            .collect();
        Some(conditions.join(" AND "))
    }

    /// The window listing the tables that reference this row.
    pub fn referencing_window(&mut self, ctx: &egui::Context, state: &mut AppState) {
        // Taken out while drawn (not copied every frame), put back below while still open.
        let Some(found) = self.tools.referencing_found.take() else {
            return;
        };
        let mut open = true;
        let mut chosen = None;
        egui::Window::new(t("Grid_Referencing"))
            .id(self.id.with("referencing"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                if self.tools.referencing.is_some() {
                    widgets::indeterminate_bar(ui, 120.0, 4.0);
                } else if found.failed {
                    ui.label(t("Grid_ReferencingFailed"));
                } else if found.tables.is_empty() {
                    ui.label(t("Grid_NoReferencing"));
                }
                for (i, (node, key)) in found.tables.iter().enumerate() {
                    let label = format!(
                        "{}  ({})",
                        node.qualified_name.as_deref().unwrap_or(&node.name),
                        key.columns.join(", ")
                    );
                    if self.referencing_ordinals(key).is_some() {
                        if ui.link(label).clicked() {
                            chosen = Some(i);
                        }
                    } else {
                        ui.add_enabled(false, egui::Label::new(label))
                            .on_disabled_hover_text(t("Grid_KeyNotInResult"));
                    }
                }
            });
        if let Some(i) = chosen
            && let Some((node, key)) = found.tables.get(i)
            && let Some(session) = self.session(state)
        {
            let dialect = session.dialect();
            match self.referencing_filter(dialect.as_ref(), found.row, key) {
                Some(filter) => state.send(crate::workbench::cmd(
                    crate::workbench::StudioCommand::OpenTableFiltered {
                        session: session.id(),
                        node: Box::new(node.clone()),
                        filter,
                    },
                )),
                None => self.tools.message = Some(t("Grid_KeyNotInResult").to_string()),
            }
        }
        if !open || chosen.is_some() {
            // Dropping the walk cancels it.
            self.tools.referencing = None;
        } else {
            self.tools.referencing_found = Some(found);
        }
    }

    // ---- choose key ------------------------------------------------------------------------------

    fn open_choose_key(&mut self) {
        let mut tables: Vec<gogosql_abstractions::SourceTable> = Vec::new();
        for o in self.result.identity.origins.iter().flatten() {
            if !tables.iter().any(|t| o.belongs_to(t)) {
                tables.push(o.source_table());
            }
        }
        if tables.is_empty()
            && let Some(table) = self.result.identity.source_table()
        {
            tables.push(table);
        }
        if tables.is_empty() {
            self.tools.message = Some(t("Grid_NoSourceTable").to_string());
            return;
        }
        let keys: HashSet<usize> = self
            .result
            .identity
            .origins
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                o.as_ref()
                    .is_some_and(|o| o.is_key && o.belongs_to(&tables[0]))
            })
            .map(|(i, _)| i)
            .collect();
        self.tools.choose_key = Some(ChooseKey {
            tables,
            table: 0,
            keys,
            remember: true,
        });
    }

    /// Which result columns belong to a table (by the engine's origins).
    fn columns_of_table(&self, table: &gogosql_abstractions::SourceTable) -> Vec<usize> {
        let identity = &self.result.identity;
        if identity.origins.iter().any(|o| o.is_some()) {
            identity
                .origins
                .iter()
                .enumerate()
                .filter(|(_, o)| o.as_ref().is_some_and(|o| o.belongs_to(table)))
                .map(|(i, _)| i)
                .collect()
        } else {
            (0..self.result.columns.len())
                .filter(|o| identity.base_column_name(*o).is_some())
                .collect()
        }
    }

    /// Applies a chosen key: the result becomes editable on that table only.
    pub fn apply_virtual_key(
        &mut self,
        table: &gogosql_abstractions::SourceTable,
        keys: &[usize],
        dialect: &dyn gogosql_sql::Dialect,
    ) {
        let identity = &self.result.identity;
        let members = self.columns_of_table(table);
        let base: Vec<Option<String>> = (0..self.result.columns.len())
            .map(|o| {
                if !members.contains(&o) {
                    return None;
                }
                identity
                    .origins
                    .get(o)
                    .and_then(|x| x.as_ref().map(|x| x.column.clone()))
                    .or_else(|| identity.base_column_name(o).map(str::to_string))
            })
            .collect();
        let writable: Vec<usize> = members
            .iter()
            .copied()
            .filter(|o| !keys.contains(o))
            .filter(|o| {
                identity
                    .origins
                    .get(*o)
                    .and_then(|x| x.as_ref())
                    .is_none_or(|x| x.writable)
            })
            .collect();
        // Always quoted by the engine's dialect: the writers use this name as it is.
        let qualified = dialect.qualified_name_in(
            table.catalog.as_deref(),
            table.schema.as_deref(),
            &table.table,
        );
        self.result.identity = ResultIdentity {
            reason: ResultEditability::Editable,
            qualified_name: Some(qualified),
            catalog_name: table.catalog.clone(),
            schema_name: table.schema.clone(),
            table_name: Some(table.table.clone()),
            key_ordinals: keys.to_vec(),
            writable_ordinals: writable,
            base_column_names: base,
            origins: identity.origins.clone(),
        };
        self.references.clear();
        self.references_requested = false;
        self.table_generation += 1;
    }

    /// The "Choose key…" window.
    pub fn choose_key_window(&mut self, ctx: &egui::Context, state: &AppState) {
        let Some(mut choice) = self.tools.choose_key.take() else {
            return;
        };
        let mut open = true;
        let mut apply = false;
        let p = Palette::of(ctx);
        egui::Window::new(t("Grid_ChooseKey"))
            .id(self.id.with("choosekey"))
            .open(&mut open)
            .collapsible(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(t("Grid_ChooseKeyHint"))
                        .size(12.0)
                        .color(p.ink_muted),
                );
                if choice.tables.len() > 1 {
                    let named = egui::ComboBox::from_id_salt(self.id.with("ck_table"))
                        .selected_text(choice.tables[choice.table].table.clone())
                        .show_ui(ui, |ui| {
                            for (i, table) in choice.tables.iter().enumerate() {
                                let label = table.display_name();
                                if ui.selectable_label(choice.table == i, label).clicked() {
                                    choice.table = i;
                                    choice.keys.clear();
                                }
                            }
                        });
                    crate::widgets::name_combo(&named.response, t("Designer_TableName"));
                }
                let members = self.columns_of_table(&choice.tables[choice.table]);
                for o in members {
                    let mut on = choice.keys.contains(&o);
                    if ui.checkbox(&mut on, &self.result.columns[o].name).changed() {
                        if on {
                            choice.keys.insert(o);
                        } else {
                            choice.keys.remove(&o);
                        }
                    }
                }
                ui.checkbox(&mut choice.remember, t("Grid_RememberKey"));
                ui.label(
                    RichText::new(t("Grid_ChooseKeyWarning"))
                        .size(11.5)
                        .color(p.warning),
                );
                ui.add_enabled_ui(!choice.keys.is_empty(), |ui| {
                    if ui.button(t("Common_Ok")).clicked() {
                        apply = true;
                    }
                });
            });
        if apply {
            let table = choice.tables[choice.table].clone();
            let mut keys: Vec<usize> = choice.keys.iter().copied().collect();
            keys.sort();
            let Some(dialect) = self.session(state).map(|s| s.dialect()) else {
                // Without the engine the table name cannot be quoted: the window stays open.
                self.tools.message = Some(t("Grid_SessionGone").to_string());
                self.tools.choose_key = Some(choice);
                return;
            };
            if choice.remember {
                let names: Vec<String> = keys
                    .iter()
                    .map(|k| self.result.columns[*k].name.clone())
                    .collect();
                let key = table.key();
                prefs::update(|p| {
                    p.virtual_keys.insert(key, names);
                });
            }
            self.apply_virtual_key(&table, &keys, dialect.as_ref());
        } else if open {
            self.tools.choose_key = Some(choice);
        }
    }

    /// A key remembered for this table is applied when the engine gave none.
    pub fn apply_remembered_key(&mut self, dialect: &dyn gogosql_sql::Dialect) {
        if self.result.identity.reason != ResultEditability::NoKey {
            return;
        }
        let Some(table) = self.result.identity.source_table() else {
            return;
        };
        let key = table.key();
        let Some(columns) = prefs::read(|p| p.virtual_keys.get(&key).cloned()) else {
            return;
        };
        let keys: Vec<usize> = columns
            .iter()
            .filter_map(|n| {
                self.result
                    .columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(n))
            })
            .collect();
        if keys.len() == columns.len() && !keys.is_empty() {
            self.apply_virtual_key(&table, &keys, dialect);
        }
    }

    // ---- advanced copy ----------------------------------------------------------------------------

    pub fn advanced_copy_window(&mut self, ctx: &egui::Context) {
        let Some(mut o) = self.tools.advanced_copy.take() else {
            return;
        };
        let mut open = true;
        let mut copy = false;
        egui::Window::new(t("Grid_CopyAdvanced"))
            .id(self.id.with("advcopy"))
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                egui::Grid::new(self.id.with("advgrid"))
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label(t("Copy_Separator"));
                        ui.horizontal(|ui| {
                            let tab = t("Copy_SeparatorTab");
                            for (label, sep) in [(tab, "\t"), (",", ","), (";", ";"), ("|", "|")] {
                                if ui.selectable_label(o.separator == sep, label).clicked() {
                                    o.separator = sep.into();
                                }
                            }
                            let mut custom =
                                if ["\t", ",", ";", "|"].contains(&o.separator.as_str()) {
                                    String::new()
                                } else {
                                    o.separator.clone()
                                };
                            if widgets::name_field(
                                ui.add(egui::TextEdit::singleline(&mut custom).desired_width(40.0)),
                                t("Copy_Separator"),
                            )
                            .changed()
                                && !custom.is_empty()
                            {
                                o.separator = custom;
                            }
                        });
                        ui.end_row();
                        ui.label(t("Copy_Quote"));
                        ui.horizontal(|ui| {
                            for q in ['"', '\''] {
                                if ui.selectable_label(o.quote == q, q.to_string()).clicked() {
                                    o.quote = q;
                                }
                            }
                        });
                        ui.end_row();
                        ui.label(t("Copy_QuoteWhen"));
                        ui.horizontal(|ui| {
                            for (m, k) in [
                                (QuoteMode::Needed, "Copy_QuoteNeeded"),
                                (QuoteMode::Always, "Copy_QuoteAlways"),
                                (QuoteMode::Strings, "Copy_QuoteStrings"),
                                (QuoteMode::Never, "Copy_QuoteNever"),
                            ] {
                                ui.radio_value(&mut o.quote_mode, m, t(k));
                            }
                        });
                        ui.end_row();
                        ui.label(t("Copy_NullText"));
                        widgets::name_field(
                            ui.text_edit_singleline(&mut o.null_text),
                            t("Copy_NullText"),
                        );
                        ui.end_row();
                    });
                ui.checkbox(&mut o.header, t("Copy_Header"));
                ui.checkbox(&mut o.row_numbers, t("Copy_RowNumbers"));
                if ui.button(t("Menu_Edit_Copy")).clicked() {
                    copy = true;
                }
            });
        if copy {
            let (cols, rows) = self.selection_table();
            let cols: Vec<&gogosql_abstractions::ResultColumn> = cols.iter().collect();
            let refs: Vec<Vec<&Value>> = rows.iter().map(|r| r.iter().collect()).collect();
            ctx.copy_text(text_formats::delimited(&cols, &refs, &o));
        } else if open {
            self.tools.advanced_copy = Some(o);
        }
    }

    /// The footer's extras: selection aggregates and load more / load all.
    pub fn footer_extras(&mut self, ui: &mut Ui, events: &mut Vec<GridEvent>) {
        let p = Palette::of(ui.ctx());
        match self.selection_aggregates(ui.ctx()) {
            None => {
                ui.spinner().on_hover_text(t("Agg_Computing"));
            }
            Some(a) if a.count > 1 => {
                let mut parts = vec![tf("Agg_CountShort", &[&a.count])];
                if let Some(sum) = a.sum {
                    parts.push(tf("Agg_SumShort", &[&aggregates::short(sum)]));
                    parts.push(tf(
                        "Agg_AvgShort",
                        &[&aggregates::short(a.avg.unwrap_or_default())],
                    ));
                }
                if let (Some(min), Some(max)) = (&a.min, &a.max) {
                    parts.push(format!("{min} … {max}"));
                }
                ui.label(
                    RichText::new(parts.join("  ·  "))
                        .size(12.0)
                        .color(p.accent),
                )
                .on_hover_text(t("Agg_Title"));
            }
            Some(_) => {}
        }
        if self.result.rows.is_truncated && self.show_export {
            let read = self.result.rows.rows.len();
            let cursor = self.result.rows.cursor.is_some();
            // Without a cursor the statement runs again and its rows replace these: pending
            // edits would have nothing left to point at, so the buttons wait for them. Rows
            // read from a cursor are appended and never move the edits (see `NEW_ROW_BASE`).
            let blocked =
                self.applying || (!cursor && (self.pending_count() > 0 || self.new_rows > 0));
            let tip = if self.applying {
                t("Grid_EditWhileApplying").to_string()
            } else if blocked {
                t("Grid_LoadMoreBlocked").to_string()
            } else if cursor {
                tf("Grid_LoadMoreCursorTip", &[&read])
            } else {
                tf("Grid_LoadMoreTip", &[&(read * 2)])
            };
            if ui
                .add_enabled(!blocked, egui::Button::new(t("Grid_LoadMore")).small())
                .on_hover_text(&tip)
                .on_disabled_hover_text(&tip)
                .clicked()
            {
                events.push(GridEvent::LoadMore(read * 2));
            }
            if ui
                .add_enabled(!blocked, egui::Button::new(t("Grid_LoadAll")).small())
                .on_disabled_hover_text(&tip)
                .clicked()
            {
                events.push(GridEvent::LoadMore(0));
            }
        }
        // The tools' last message (a file saved, a row gone, edits not kept); the find bar
        // shows it instead while it is open.
        if !self.tools.find.open
            && let Some(m) = &self.tools.message
        {
            ui.label(RichText::new(m).size(12.0).color(p.ink_muted));
        }
        if self.tools.filter.is_active() {
            ui.label(
                RichText::new(format!("{} {}", icons::FILTER, t("Filter_Active")))
                    .size(12.0)
                    .color(p.warning),
            );
        }
    }

    /// Whether a row passes the column filter (and the grouping's "only duplicates" has no say:
    /// it only narrows the panel).
    pub fn passes_filter(&self, row: usize, filter: &super::column_filter::CompiledFilter) -> bool {
        filter.matches(|c| self.value(row, c))
    }

    /// The shown columns and the first rows, which is all a chart's first guess of
    /// its axes reads: the whole result is projected only when the chart is drawn.
    fn chart_sample(&self) -> (Vec<gogosql_abstractions::ResultColumn>, Vec<Vec<Value>>) {
        let shown = self.result.shown_ordinals();
        // The rows as read (the view may not be built yet when a `-- chart:` comment asks).
        let rows = self
            .row_ids()
            .take(super::chart::GUESS_ROWS)
            .map(|r| shown.iter().map(|&c| self.value(r, c).clone()).collect())
            .collect();
        let columns = gogosql_abstractions::project_shown(&self.result.columns, &[]).0;
        (columns, rows)
    }

    /// The window of the chart and the record view live in the grid's area.
    pub fn show_chart_view(&mut self, ui: &mut Ui, app: &AppState, events: &mut Vec<GridEvent>) {
        // Charted as the user sees the rows: pending edits in, internal columns out. The rows
        // are projected again only when the view was rebuilt.
        let chart = self.tools.chart.take();
        // Only the charted columns of each row are copied.
        let project = |needed: &dyn Fn(usize) -> Vec<usize>| {
            let shown = self.result.shown_ordinals();
            let columns = gogosql_abstractions::project_shown(&self.result.columns, &[]).0;
            let ordinals: Vec<usize> = needed(columns.len())
                .into_iter()
                .map(|c| shown[c])
                .collect();
            let rows: Vec<Vec<Value>> = self
                .view
                .iter()
                .map(|r| {
                    ordinals
                        .iter()
                        .map(|&c| self.value(*r, c).clone())
                        .collect()
                })
                .collect();
            (columns, rows)
        };
        let mut state = match chart {
            Some(state) => state,
            None => {
                let (columns, rows) = self.chart_sample();
                ChartState::guess(&columns, &rows)
            }
        };
        let event =
            super::chart::show_projected(ui, app, &mut state, self.view_generation, project);
        self.tools.chart = Some(state);
        if let Some(super::chart::ChartEvent::SaveToScript(directive)) = event {
            events.push(GridEvent::SaveChart(directive));
        }
    }
}

/// A user date format, parsed once.
type DateItems = std::rc::Rc<[chrono::format::Item<'static>]>;

thread_local! {
    /// The last date format parsed and its items (`None` when it is not valid), so the grid
    /// parses the preference once per change, not once per cell per frame.
    static DATE_FORMAT: std::cell::RefCell<Option<(String, Option<DateItems>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The parsed items of a `strftime` date format, or `None` when it holds an invalid specifier
/// (`%Q`, a trailing `%` while it is being typed): such a format is never used, since chrono
/// fails while writing it.
pub fn date_format_items(format: &str) -> Option<DateItems> {
    DATE_FORMAT.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((cached, items)) = cache.as_ref()
            && cached == format
        {
            return items.clone();
        }
        let items = chrono::format::StrftimeItems::new(format)
            .parse_to_owned()
            .ok()
            .map(DateItems::from);
        *cache = Some((format.to_string(), items.clone()));
        items
    })
}

/// Whether a date format can be used (the preferences mark it otherwise).
pub fn date_format_valid(format: &str) -> bool {
    format.is_empty() || date_format_items(format).is_some()
}

/// Writes a date with parsed items; `None` when a valid specifier still cannot be written for
/// this value (a time zone asked of a date without one).
fn format_date<D: std::fmt::Display>(formatted: D) -> Option<String> {
    use std::fmt::Write;
    let mut out = String::new();
    write!(out, "{formatted}").ok().map(|_| out)
}

/// A cell's text under the user's results preferences (date format, thousands separator).
/// The cell text of a value under the display preferences, at most [`CELL_CHARS`] characters
/// of it (a long text is cut before it is copied).
pub fn display_with<'v>(
    value: &'v Value,
    ext: &gogosql_abstractions::ExtendedSettings,
) -> std::borrow::Cow<'v, str> {
    if !ext.date_format.is_empty()
        && matches!(value, Value::DateTime(_) | Value::DateTimeTz(_))
        && let Some(items) = date_format_items(&ext.date_format)
    {
        let formatted = match value {
            Value::DateTime(d) => format_date(d.format_with_items(items.iter())),
            Value::DateTimeTz(d) => format_date(d.format_with_items(items.iter())),
            _ => None,
        };
        if let Some(f) = formatted {
            return f.into();
        }
    }
    if ext.thousands_separator
        && matches!(
            value,
            Value::Int(_) | Value::UInt(_) | Value::Decimal(_) | Value::Float(_)
        )
    {
        let text = display(value);
        let (int, frac) = match text.split_once('.') {
            Some((a, b)) => (a.to_string(), format!(".{b}")),
            None => (text.clone(), String::new()),
        };
        let neg = int.starts_with('-');
        let digits: Vec<char> = int.trim_start_matches('-').chars().collect();
        if digits.iter().all(|c| c.is_ascii_digit()) {
            let mut out = String::new();
            for (i, d) in digits.iter().enumerate() {
                if i > 0 && (digits.len() - i).is_multiple_of(3) {
                    out.push(',');
                }
                out.push(*d);
            }
            return format!("{}{out}{frac}", if neg { "-" } else { "" }).into();
        }
    }
    display_prefix(value, CELL_CHARS)
}

/// The most characters of a value a grid cell draws.
pub const CELL_CHARS: usize = 400;

/// One column of a key matched to a value, for the filters that follow a foreign key in
/// either direction: `IS NULL` for NULL (`= NULL` never matches).
/// The query that reads the row a foreign key points at: its table, written by the engine's
/// dialect, filtered on each referenced column by the key's value in the result.
pub(super) fn referenced_row_sql(
    dialect: &dyn gogosql_sql::Dialect,
    key: &ForeignKeyDefinition,
    values: &[&Value],
) -> String {
    let schema = key.referenced_schema.as_deref().filter(|s| !s.is_empty());
    let table = dialect.qualified_name(schema, &key.referenced_table);
    let filter: Vec<String> = key
        .referenced_columns
        .iter()
        .zip(values)
        .map(|(column, value)| key_condition(dialect, column, value))
        .collect();
    format!("SELECT *\nFROM {table}\nWHERE {};", filter.join("\n  AND "))
}

fn key_condition(dialect: &dyn gogosql_sql::Dialect, column: &str, value: &Value) -> String {
    if value.is_null() {
        format!("{} IS NULL", dialect.quote_identifier(column))
    } else {
        format!(
            "{} = {}",
            dialect.quote_identifier(column),
            dialect.format_literal(value)
        )
    }
}

/// The colour of a value by its type.
pub fn type_color(value: &Value, p: &Palette) -> Color32 {
    match value {
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => p.syn_number,
        Value::Bool(true) => p.success,
        Value::Bool(false) => p.ink_muted,
        Value::Date(_)
        | Value::DateTime(_)
        | Value::DateTimeTz(_)
        | Value::Time(_)
        | Value::Interval(_) => p.success,
        Value::Bytes(_) | Value::Uuid(_) => p.ink_muted,
        _ => p.ink,
    }
}

/// The file extension a blob's first bytes suggest.
pub fn sniff_extension(bytes: &[u8]) -> &'static str {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => "png",
        [0xFF, 0xD8, 0xFF, ..] => "jpg",
        [b'G', b'I', b'F', ..] => "gif",
        [b'%', b'P', b'D', b'F', ..] => "pdf",
        [b'P', b'K', 3, 4, ..] => "zip",
        [b'B', b'M', ..] => "bmp",
        _ => "bin",
    }
}

/// Key values per `IN (…)` list of one description query: every value is read, in batches the
/// engines accept.
const DESCRIPTION_BATCH: usize = 1000;

/// What [`describe`] reads: the key's values, the text column chosen before (or the next one,
/// when `cycle`), and the settings' read options (each batch reads as many rows as it has values).
struct DescribeRequest {
    key: ForeignKeyDefinition,
    values: Vec<Value>,
    chosen: Option<String>,
    cycle: bool,
    options: gogosql_abstractions::ExecutionOptions,
}

/// Reads the description of each key value: `SELECT key, text FROM referenced WHERE key IN (…)`,
/// one query per batch of `DESCRIPTION_BATCH` values.
fn describe(
    session: &Session,
    request: DescribeRequest,
    ctx: &dyn gogosql_abstractions::TaskContext,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<HashMap<String, String>> {
    let DescribeRequest {
        key,
        values,
        chosen,
        cycle,
        options,
    } = request;
    let key = &key;
    let dialect = session.dialect();
    let mut node = MetadataNode::new(
        format!(
            "fkdesc/{}/{}",
            key.referenced_schema.as_deref().unwrap_or_default(),
            key.referenced_table
        ),
        key.referenced_table.clone(),
        MetadataNodeKind::Table,
    );
    node.schema_name = key.referenced_schema.clone().filter(|s| !s.is_empty());
    let Some(definition) = session.table_definition_cancellable(&node, cancel)? else {
        return Ok(HashMap::new());
    };
    let key_column = key.referenced_columns.first().cloned().unwrap_or_default();
    let text_like = |c: &gogosql_abstractions::ColumnDefinition| {
        let t = c.type_name.to_lowercase();
        (t.contains("char") || t.contains("text") || t.contains("string") || t.contains("name"))
            && !c.name.eq_ignore_ascii_case(&key_column)
    };
    let candidates: Vec<String> = definition
        .columns
        .iter()
        .filter(|c| text_like(c))
        .map(|c| c.name.clone())
        .collect();
    let column = match (&chosen, cycle) {
        (Some(current), true) => {
            let i = candidates
                .iter()
                .position(|c| c.eq_ignore_ascii_case(current))
                .map(|i| i + 1)
                .unwrap_or(0);
            candidates.get(i % candidates.len().max(1)).cloned()
        }
        (Some(current), false) => Some(current.clone()),
        (None, _) => candidates.first().cloned(),
    };
    let Some(column) = column else {
        return Ok(HashMap::new());
    };
    if cycle {
        let table = key.referenced_table.to_lowercase();
        let column = column.clone();
        prefs::update(|p| {
            p.description_columns.insert(table, column);
        });
    }
    let table = dialect.qualified_name(node.schema_name.as_deref(), &node.name);
    let k = dialect.quote_identifier(&key_column);
    let d = dialect.quote_identifier(&column);
    let mut map = HashMap::new();
    for batch in values.chunks(DESCRIPTION_BATCH) {
        cancel.check()?;
        let list: Vec<String> = batch.iter().map(|v| dialect.format_literal(v)).collect();
        let sql = format!(
            "SELECT {k}, {d} FROM {table} WHERE {k} IN ({})",
            list.join(", ")
        );
        let request = gogosql_abstractions::ExecutionRequest {
            repeats: Vec::new(),
            statements: dialect.split(&sql),
            options: gogosql_abstractions::ExecutionOptions {
                max_rows: batch.len().max(1),
                ..options.clone()
            },
        };
        session.execute(&request, ctx, cancel, &mut |r| {
            if let gogosql_abstractions::StatementResult::ResultSet(set) = r {
                for row in set.rows.rows.iter() {
                    if let (Some(k), Some(d)) = (row.first(), row.get(1))
                        && !d.is_null()
                    {
                        map.insert(display(k), display(d));
                    }
                }
            }
        })?;
    }
    Ok(map)
}

/// The tables (of the same schema) with a foreign key to `table`: the grid's "Rows referencing
/// this one" and the Properties panel's References tab. One catalogue query finds the keys where
/// the engine has it ([`Session::referencing_keys_cancellable`]), and only the schema's table list
/// is read to give each its node; elsewhere every table's definition is read.
pub(crate) fn referencing_tables(
    session: &Session,
    schema: Option<&str>,
    table: &str,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<Vec<(MetadataNode, ForeignKeyDefinition)>> {
    let tables = all_tables(session, schema, cancel)?;
    let names: Vec<&str> = tables.iter().map(|n| n.name.as_str()).collect();
    let mut probe = MetadataNode::new(String::new(), table, MetadataNodeKind::Table);
    probe.schema_name = schema.map(str::to_string);
    if let Some(keys) = session.referencing_keys_cancellable(&probe, cancel)? {
        return Ok(keys
            .into_iter()
            .filter_map(|found| {
                let node = tables.iter().find(|n| {
                    names_match(&found.table, &n.name, &names)
                        && match (found.schema.as_deref(), schema) {
                            (Some(a), Some(b)) => names_match(a, b, &[]),
                            _ => true,
                        }
                })?;
                Some((node.clone(), found.key))
            })
            .collect());
    }
    let mut out = Vec::new();
    // Every table is searched: the walk runs in the background and stops when cancelled (the
    // window closed, the grid closed or got new rows).
    for node in &tables {
        cancel.check()?;
        let Ok(Some(definition)) = session.table_definition_cancellable(node, cancel) else {
            continue;
        };
        for fk in definition.foreign_keys {
            let same_schema = fk
                .referenced_schema
                .as_deref()
                .filter(|s| !s.is_empty())
                .is_none_or(|s| schema.is_none_or(|x| names_match(s, x, &[])));
            if names_match(&fk.referenced_table, table, &names) && same_schema {
                out.push((node.clone(), fk));
            }
        }
    }
    Ok(out)
}

/// Whether a name written in a reference (a foreign key's target, a schema) names `name`: the
/// same text, or the same letters in another case when `known` (the names the reference could
/// resolve to) holds none with its exact text (the engine folded the case of what was written).
/// `Orders` and `orders`, two tables of an engine with case-sensitive names, are never mixed.
fn names_match(reference: &str, name: &str, known: &[&str]) -> bool {
    reference == name || (reference.eq_ignore_ascii_case(name) && !known.contains(&reference))
}

/// Every table node below the session's roots (for a schema when one is given), walking the
/// catalogue a few levels deep.
pub fn all_tables(
    session: &Session,
    schema: Option<&str>,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<Vec<MetadataNode>> {
    let mut out = Vec::new();
    let mut frontier = session.roots_cancellable(cancel)?;
    for _ in 0..5 {
        let mut next = Vec::new();
        // The schema by its exact name when there is one, in another case otherwise.
        let exact_schema = schema.is_some_and(|s| {
            frontier.iter().any(|n| match n.kind {
                MetadataNodeKind::Schema => n.name == s,
                MetadataNodeKind::Table => n.schema_name.as_deref() == Some(s),
                _ => false,
            })
        });
        let wanted = |name: &str| {
            schema.is_none_or(|s| name == s || (!exact_schema && name.eq_ignore_ascii_case(s)))
        };
        for node in frontier {
            cancel.check()?;
            match node.kind {
                MetadataNodeKind::Table => {
                    if node.schema_name.as_deref().is_none_or(wanted) {
                        out.push(node);
                    }
                }
                MetadataNodeKind::Schema if !wanted(&node.name) => {}
                MetadataNodeKind::Folder
                | MetadataNodeKind::Database
                | MetadataNodeKind::Schema
                    if node.has_children =>
                {
                    // Only folders that can hold tables are opened.
                    let key = node
                        .display_name_key
                        .clone()
                        .unwrap_or_default()
                        .to_lowercase();
                    if (node.kind != MetadataNodeKind::Folder
                        || key.contains("table")
                        || key.is_empty())
                        && let Ok(children) = session.children_cancellable(&node, cancel)
                    {
                        next.extend(children);
                    }
                }
                _ => {}
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_columns() {
        assert_eq!(
            ColumnFormat::UnixSeconds.apply(&Value::Int(0)).as_deref(),
            Some("1970-01-01 00:00:00")
        );
        assert_eq!(
            ColumnFormat::Thousands
                .apply(&Value::Int(1234567))
                .as_deref(),
            Some("1 234 567")
        );
        assert_eq!(
            ColumnFormat::Hex.apply(&Value::Int(255)).as_deref(),
            Some("0xFF")
        );
    }

    #[test]
    fn parses_pasted_rows_and_expressions() {
        assert_eq!(
            parse_tsv("a\tb\nc\td\n"),
            vec![vec!["a", "b"], vec!["c", "d"]]
        );
        assert_eq!(as_expression(&expression("now()")), Some("now()"));
        assert_eq!(sniff_extension(&[0x89, b'P', b'N', b'G']), "png");
    }

    #[test]
    fn pasted_quoted_cells_keep_tabs_line_breaks_and_quotes() {
        assert_eq!(
            parse_tsv("\"a\nb\"\tc\r\n\"say \"\"hi\"\"\"\t\"x\ty\"\n\nlast"),
            vec![vec!["a\nb", "c"], vec!["say \"hi\"", "x\ty"], vec!["last"],]
        );
        // A quote inside an unquoted cell is kept as it is.
        assert_eq!(parse_tsv("5\" pipe\tz"), vec![vec!["5\" pipe", "z"]]);
    }

    #[test]
    fn a_null_key_is_matched_with_is_null() {
        let providers = gogosql_providers::all();
        let dialect = providers[0].dialect();
        let c = key_condition(dialect.as_ref(), "k", &Value::Null);
        assert!(c.ends_with(" IS NULL"), "{c}");
        let c = key_condition(dialect.as_ref(), "k", &Value::Int(3));
        assert!(c.ends_with(" = 3"), "{c}");
    }

    #[test]
    fn groups_keep_full_values_and_tell_null_from_the_text_null() {
        let long = "x".repeat(100);
        let mut g = super::super::grid::tests_support::grid_of(vec![
            vec![Value::Text("NULL".into())],
            vec![Value::Null],
            vec![Value::Text(long.clone())],
        ]);
        g.view = vec![0, 1, 2];
        let groups = group_rows(&g, &g.view, &[0], &Default::default());
        assert_eq!(groups.len(), 3);
        assert!(groups.iter().any(|g| g.key == vec![None]));
        assert!(
            groups
                .iter()
                .any(|g| g.key == vec![Some("NULL".to_string())])
        );
        assert!(groups.iter().any(|g| g.key == vec![Some(long.clone())]));
    }

    #[test]
    fn an_invalid_date_format_falls_back_instead_of_panicking() {
        let d = chrono::NaiveDate::from_ymd_opt(2024, 5, 6)
            .unwrap()
            .and_hms_opt(7, 8, 9)
            .unwrap();
        let value = Value::DateTime(d);
        let mut ext = gogosql_abstractions::ExtendedSettings::default();
        for bad in ["%Q", "%Y-%", "%Z"] {
            ext.date_format = bad.into();
            // Never panics; an unusable format shows the plain text.
            let text = display_with(&value, &ext);
            assert_eq!(text, display(&value), "{bad}");
        }
        assert!(!date_format_valid("%Q"));
        assert!(date_format_valid(""));
        ext.date_format = "%d/%m/%Y".into();
        assert!(date_format_valid(&ext.date_format));
        assert_eq!(display_with(&value, &ext), "06/05/2024");
    }

    /// A one-column (`v`) editable grid over three rows.
    fn editable() -> ResultGrid {
        let mut g = super::super::grid::tests_support::grid_of(vec![
            vec![Value::Text("abc".into())],
            vec![Value::Text("xyz".into())],
            vec![Value::Text("abc".into())],
        ]);
        g.result.identity = gogosql_abstractions::ResultIdentity {
            reason: gogosql_abstractions::ResultEditability::Editable,
            key_ordinals: vec![0],
            writable_ordinals: vec![0],
            ..Default::default()
        };
        g.rebuild_view();
        g
    }

    #[test]
    fn replace_never_writes_a_match_that_no_longer_matches() {
        let mut g = editable();
        g.tools.find.needle = "abc".into();
        g.find_next(true, &egui::Context::default());
        assert_eq!(g.tools.find.current, Some((0, 0)));
        // The needle changes after the Find: the remembered cell is not "abc"-free text any
        // more, it must not be overwritten.
        g.tools.find.needle = "xyz".into();
        g.tools.find.whole_cell = true;
        g.tools.find.replacement = "R".into();
        g.replace(false, &egui::Context::default());
        assert_eq!(
            g.value(0, 0),
            &Value::Text("abc".into()),
            "stale match kept"
        );
        assert_eq!(
            g.tools.find.current,
            Some((1, 0)),
            "moved to the real match"
        );
        g.replace(false, &egui::Context::default());
        assert_eq!(g.value(1, 0), &Value::Text("R".into()));
    }

    #[test]
    fn find_matches_text_in_place_whatever_the_case() {
        let m = Matcher {
            needle: "ÄbC",
            lower: "äbc",
            match_case: false,
            whole_cell: false,
        };
        assert!(m.matches(&Value::Text("xxÄBCyy".into())));
        assert!(m.matches(&Value::Text("äbc".into())));
        assert!(!m.matches(&Value::Text("ab".into())));
        let ascii = Matcher {
            needle: "AbC",
            lower: "abc",
            match_case: false,
            whole_cell: true,
        };
        assert!(ascii.matches(&Value::Text("ABC".into())));
        assert!(!ascii.matches(&Value::Text("ABCD".into())));
        assert!(!ascii.matches(&Value::Null));
    }

    #[test]
    fn a_replacement_that_empties_a_text_writes_an_empty_text() {
        assert_eq!(
            parse_replacement("", ValueKind::Text),
            Value::Text(String::new())
        );
        assert_eq!(parse_replacement("7", ValueKind::Int), Value::Int(7));
        let mut g = editable();
        g.tools.find.needle = "abc".into();
        g.tools.find.replacement = String::new();
        g.replace(true, &egui::Context::default());
        assert_eq!(g.value(0, 0), &Value::Text(String::new()));
    }

    #[test]
    fn find_and_replace_all_over_a_large_view_run_in_the_background() {
        let rows = (0..aggregates::INLINE_CELLS + 10)
            .map(|i| {
                vec![Value::Text(if i == aggregates::INLINE_CELLS + 9 {
                    "needle".into()
                } else {
                    format!("r{i}")
                })]
            })
            .collect();
        let mut g = super::super::grid::tests_support::grid_of(rows);
        g.result.identity = gogosql_abstractions::ResultIdentity {
            reason: gogosql_abstractions::ResultEditability::Editable,
            key_ordinals: vec![0],
            writable_ordinals: vec![0],
            ..Default::default()
        };
        g.rebuild_view();
        let ctx = egui::Context::default();
        let wait = |g: &mut ResultGrid| {
            for _ in 0..500 {
                g.poll_find();
                if !g.find_running() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the background scan never finished");
        };
        g.tools.find.needle = "NEEDLE".into();
        g.find_next(true, &ctx);
        assert!(g.find_running(), "a large view is scanned off the frame");
        wait(&mut g);
        assert_eq!(
            g.tools.find.current,
            Some((aggregates::INLINE_CELLS + 9, 0))
        );
        g.tools.find.replacement = "found".into();
        g.replace(true, &ctx);
        wait(&mut g);
        assert_eq!(
            g.value(aggregates::INLINE_CELLS + 9, 0),
            &Value::Text("found".into())
        );
    }

    #[test]
    fn a_reference_names_a_table_in_another_case_only_when_none_matches_exactly() {
        assert!(names_match("orders", "orders", &["orders", "Orders"]));
        assert!(!names_match("orders", "Orders", &["orders", "Orders"]));
        assert!(names_match("ORDERS", "orders", &["orders"]));
    }

    #[test]
    fn a_deleted_row_is_never_edited() {
        let mut g = editable();
        assert!(g.can_edit_cell(0, 0));
        g.deleted.insert(0);
        assert!(!g.can_edit_cell(0, 0));
        g.tools.find.needle = "abc".into();
        g.tools.find.replacement = "R".into();
        g.replace(true, &egui::Context::default());
        assert_eq!(
            g.value(0, 0),
            &Value::Text("abc".into()),
            "deleted row untouched"
        );
        assert_eq!(g.value(2, 0), &Value::Text("R".into()));
    }

    #[test]
    fn the_referenced_row_query_reads_that_row() {
        let providers = gogosql_providers::all();
        let dialect = providers[0].dialect();
        let key = ForeignKeyDefinition {
            name: "fk".into(),
            columns: vec!["product_id".into(), "variant".into()],
            referenced_schema: Some("shop".into()),
            referenced_table: "product".into(),
            referenced_columns: vec!["id".into(), "variant".into()],
            ..Default::default()
        };
        let sql = referenced_row_sql(
            dialect.as_ref(),
            &key,
            &[&Value::Int(1037), &Value::Text("a'b".into())],
        );
        assert!(sql.starts_with("SELECT *\nFROM "), "{sql}");
        assert!(
            sql.contains(&dialect.qualified_name(Some("shop"), "product")),
            "{sql}"
        );
        assert!(sql.contains("= 1037\n  AND "), "{sql}");
        assert!(sql.ends_with("= 'a''b';"), "{sql}");
    }

    #[test]
    fn referencing_rows_need_every_key_column() {
        let g = editable();
        let providers = gogosql_providers::all();
        let dialect = providers[0].dialect();
        let mut key = ForeignKeyDefinition {
            deferral: Default::default(),
            match_kind: Default::default(),
            name: "fk".into(),
            original_name: None,
            columns: vec!["customer".into()],
            referenced_schema: None,
            referenced_table: "t".into(),
            referenced_columns: vec!["id".into()],
            on_delete: Default::default(),
            on_update: Default::default(),
        };
        // `id` is not among the result's columns (only `v` is): no partial or empty filter.
        assert_eq!(g.referencing_filter(dialect.as_ref(), 0, &key), None);
        key.referenced_columns = vec!["v".into()];
        let filter = g.referencing_filter(dialect.as_ref(), 0, &key).unwrap();
        assert!(
            filter.contains("customer") && filter.contains("'abc'"),
            "{filter}"
        );
        key.columns.push("other".into());
        key.referenced_columns.push("missing".into());
        assert_eq!(g.referencing_filter(dialect.as_ref(), 0, &key), None);
    }

    /// A large one-column grid whose last row holds "needle", editable.
    fn large_needle_grid() -> ResultGrid {
        let last = aggregates::INLINE_CELLS + 9;
        let rows = (0..=last)
            .map(|i| {
                vec![Value::Text(if i == last {
                    "needle".into()
                } else {
                    format!("r{i}")
                })]
            })
            .collect();
        let mut g = super::super::grid::tests_support::grid_of(rows);
        g.result.identity = gogosql_abstractions::ResultIdentity {
            reason: gogosql_abstractions::ResultEditability::Editable,
            key_ordinals: vec![0],
            writable_ordinals: vec![0],
            ..Default::default()
        };
        g.rebuild_view();
        g
    }

    #[test]
    fn a_background_find_is_cancelled_when_what_it_scans_for_changes() {
        let ctx = egui::Context::default();
        let mut g = large_needle_grid();
        g.tools.find.needle = "needle".into();
        g.tools.find.replacement = "x".into();

        // The needle changes while Replace All scans: nothing is written.
        g.replace(true, &ctx);
        assert!(g.find_running());
        g.tools.find.needle = "r1".into();
        g.poll_find();
        assert!(!g.find_running(), "a new needle cancels the scan");

        // The replacement changes: cancelled too.
        g.tools.find.needle = "needle".into();
        g.replace(true, &ctx);
        g.tools.find.replacement = "y".into();
        g.poll_find();
        assert!(!g.find_running());

        // The column layout changes under a Find: its index would point elsewhere.
        g.refresh_find();
        let key = g.find_key(g.visible_columns(), false);
        let generation = g.view_generation;
        assert!(key.holds(generation, &g.visible_columns(), &g.tools.find));
        let other: Arc<[usize]> = vec![1, 0].into();
        assert!(!key.holds(generation, &other, &g.tools.find));

        // Nobody polls it in a frame (the bar closed): the sweep cancels it.
        g.find_next(true, &ctx);
        g.sweep_jobs();
        assert!(g.find_running(), "kept for the frame that started it");
        g.sweep_jobs();
        assert!(!g.find_running());

        assert_eq!(g.changes.len(), 0, "no stale replacement was written");
        assert_eq!(g.tools.find.current, None);
    }

    #[test]
    fn grouping_and_top_values_jobs_end_with_their_panel_or_menu() {
        let ctx = egui::Context::default();
        let mut g = large_needle_grid();
        assert!(g.top_values_cached(0, &ctx).is_none());
        assert!(g.tools.top_values_running.is_running());
        g.tools.group_columns = vec![0];
        assert!(g.groups(&ctx).is_none());
        assert!(g.tools.groups_running.is_running());
        g.sweep_jobs();
        g.sweep_jobs();
        assert!(!g.tools.top_values_running.is_running());
        assert!(!g.tools.groups_running.is_running());
    }

    #[test]
    fn top_values_with_equal_counts_come_in_value_order() {
        let mut g = super::super::grid::tests_support::grid_of(
            ["c", "a", "b", "a", "c", "b", "d"]
                .iter()
                .map(|s| vec![Value::Text((*s).into())])
                .collect(),
        );
        g.rebuild_view();
        let top = top_values(&g, &g.view, 0, &Default::default());
        let order: Vec<&Value> = top.iter().map(|(v, _)| v).collect();
        assert_eq!(
            order,
            ["a", "b", "c", "d"]
                .map(|s| Value::Text(s.into()))
                .iter()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn heat_ranges_and_top_values_follow_the_view() {
        let mut g = editable();
        let top = g.top_values_cached(0, &egui::Context::default()).unwrap();
        assert_eq!(top[0], (Value::Text("abc".into()), 2));
        assert!(
            Arc::ptr_eq(
                &top,
                &g.top_values_cached(0, &egui::Context::default()).unwrap()
            ),
            "cached while the view stays"
        );
        g.set_value(1, 0, Value::Text("abc".into()));
        g.rebuild_view();
        assert_eq!(
            g.top_values_cached(0, &egui::Context::default()).unwrap()[0],
            (Value::Text("abc".into()), 3)
        );
    }

    #[test]
    fn moving_a_column_skips_hidden_ones() {
        let mut g = editable();
        // Three columns: hide the middle one, then move the first right.
        let mut c = g.result.columns[0].clone();
        c.name = "b".into();
        c.ordinal = 1;
        let mut d = c.clone();
        d.name = "c".into();
        d.ordinal = 2;
        g.result.columns.push(c);
        g.result.columns.push(d);
        g.tools.hidden.insert(1);
        assert_eq!(&*g.visible_columns(), [0, 2]);
        g.move_column(0, 1);
        assert_eq!(&*g.visible_columns(), [2, 0]);
        g.move_column(0, 1);
        assert_eq!(&*g.visible_columns(), [2, 0], "already last");
    }
}
