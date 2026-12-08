//! The ER diagram (new): the tables of a schema, or the ones the user picked,
//! drawn as boxes with their columns, and a line for every foreign key between two of them.
//! Boxes are laid out automatically and can be dragged; the canvas pans and zooms; the diagram
//! can be saved as a PNG (the frame's pixels, without toasts or dialogs) or as an SVG (written
//! from the same layout, so it stays sharp at any size).
//!
//! Everything comes from the catalogue the engine already describes: `table_definition` gives
//! the columns, the key and the foreign keys. Nothing is written to the database from here.
//!
//! **Strategy** pattern (GoF): [`auto_layout`] is the layout strategy; dragging overrides it
//! box by box, and "Auto layout" puts it back.

use super::canvas::{self, Canvas};
use super::{Document, DocumentId};
use crate::commands::ErScope;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::file_io;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::theme::{PRINT as P, css};
use crate::widgets::{self, IconButton};
use egui::{
    Align2, CornerRadius, FontId, Id, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2, pos2, vec2,
};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ColumnDefinition, ErrorDetail, GgsError,
    MetadataNode, MetadataNodeKind, Notification, NotificationSeverity, TableDefinition,
};
use gogosql_data::Session;
use gogosql_sql::identifiers::IdentifierRules;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// A diagram this large is no longer readable, and reading it would take long: the rest is left
/// out and the user told so.
pub const MAX_TABLES: usize = 150;

/// The most foreign-key hops "Depth" reaches around the picked tables.
pub const MAX_DEPTH: usize = 5;

/// The name a screen reader says for each header colour of [`crate::theme::ER_HEADER_SWATCHES`],
/// in the same order (the array length ties the two together).
const SWATCH_KEYS: [&str; crate::theme::ER_HEADER_SWATCHES.len()] = [
    "Er_Swatch_Lavender",
    "Er_Swatch_Blue",
    "Er_Swatch_Green",
    "Er_Swatch_Yellow",
    "Er_Swatch_Red",
    "Er_Swatch_Orange",
    "Er_Swatch_Grey",
];

const WIDTH: f32 = 230.0;
pub(crate) const HEADER: f32 = 30.0;
pub(crate) const ROW: f32 = 19.0;
const GAP: Vec2 = vec2(90.0, 50.0);

/// One table of the diagram.
#[derive(Debug, Clone)]
pub struct ErTable {
    pub definition: TableDefinition,
    pub position: Pos2,
    /// How the engine matches names: tables are found by [`table_key`] under these rules.
    pub rules: IdentifierRules,
}

impl ErTable {
    pub fn key(&self) -> String {
        table_key(
            self.rules,
            self.definition.schema_name.as_deref(),
            &self.definition.name,
        )
    }

    pub fn size(&self) -> Vec2 {
        vec2(
            WIDTH,
            HEADER + self.definition.columns.len().max(1) as f32 * ROW + 8.0,
        )
    }

    pub fn rect(&self) -> Rect {
        Rect::from_min_size(self.position, self.size())
    }

    pub(crate) fn row_y(&self, column: &str) -> Option<f32> {
        let index = self
            .definition
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(column))?;
        Some(self.position.y + HEADER + (index as f32 + 0.5) * ROW)
    }
}

/// The key a table is found by: schema and name, matched by the engine's identifier `rules`, so
/// two tables differing only in case stay apart where the engine tells them apart.
pub fn table_key(rules: IdentifierRules, schema: Option<&str>, name: &str) -> String {
    format!(
        "{}.{}",
        rules.match_key(schema.unwrap_or_default()),
        rules.match_key(name)
    )
}

/// A line of the diagram: from a table's foreign-key columns to the table it references.
#[derive(Debug, Clone, PartialEq)]
pub struct Relation {
    pub from: usize,
    pub to: usize,
    /// Every (column, referenced column) pair of the key: a composite key links each of them.
    pub pairs: Vec<(String, String)>,
    pub name: String,
}

/// The foreign keys whose two ends are both on the diagram. A key to a table left out (another
/// schema, not picked) has nowhere to go and is not drawn.
pub fn relations(tables: &[ErTable]) -> Vec<Relation> {
    let index: HashMap<String, usize> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| (t.key(), i))
        .collect();
    let mut found = Vec::new();
    for (from, table) in tables.iter().enumerate() {
        for key in &table.definition.foreign_keys {
            // A reference without a schema means the table's own schema.
            let schema = key
                .referenced_schema
                .as_deref()
                .or(table.definition.schema_name.as_deref());
            let target = index
                .get(&table_key(table.rules, schema, &key.referenced_table))
                .or_else(|| index.get(&table_key(table.rules, None, &key.referenced_table)));
            if let Some(&to) = target {
                found.push(Relation {
                    from,
                    to,
                    pairs: if key.columns.is_empty() {
                        vec![(String::new(), String::new())]
                    } else {
                        key.columns
                            .iter()
                            .enumerate()
                            .map(|(i, c)| {
                                (
                                    c.clone(),
                                    key.referenced_columns.get(i).cloned().unwrap_or_default(),
                                )
                            })
                            .collect()
                    },
                    name: key.name.clone(),
                });
            }
        }
    }
    found
}

/// The notice of a diagram file written (a failure is reported by the task service).
fn saved_notice(state: &AppState, path: &std::path::Path) {
    state.notify(
        Notification::new("Er_ExportedTitle", NotificationSeverity::Success)
            .message("Er_Exported", &[&path.display()])
            .dismiss_after(Duration::from_secs(5)),
    );
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The diagram as an SVG document, drawn from the boxes' positions at 100% (light colours, so
/// it prints and reads well wherever it is pasted).
pub fn to_svg(tables: &[ErTable], relations: &[Relation], show_schema: bool) -> String {
    use std::fmt::Write;
    const MARGIN: f32 = 24.0;
    let bounds = canvas::bounds(tables.iter().map(|t| t.rect()));
    let (ox, oy) = if tables.is_empty() {
        (0.0, 0.0)
    } else {
        (bounds.min.x - MARGIN, bounds.min.y - MARGIN)
    };
    let (w, h) = if tables.is_empty() {
        (2.0 * MARGIN, 2.0 * MARGIN)
    } else {
        (
            bounds.width() + 2.0 * MARGIN + 40.0,
            bounds.height() + 2.0 * MARGIN,
        )
    };
    let mut svg = String::new();
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0}" height="{h:.0}" viewBox="0 0 {w:.0} {h:.0}" font-family="Segoe UI, Helvetica, Arial, sans-serif">"#
    );
    let _ = writeln!(
        svg,
        r#"<rect width="100%" height="100%" fill="{}"/>"#,
        css(P.page)
    );
    let _ = writeln!(
        svg,
        r#"<g fill="none" stroke="{}" stroke-width="1.4">"#,
        css(P.accent)
    );
    for relation in relations {
        let (from, to) = (&tables[relation.from], &tables[relation.to]);
        for pair in &relation.pairs {
            let [start, c1, c2, end] = relation_curve(from, to, relation.from == relation.to, pair)
                .map(|p| p - vec2(ox, oy));
            let _ = writeln!(
                svg,
                r#"<path d="M{:.1},{:.1} C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}"><title>{}</title></path>"#,
                start.x,
                start.y,
                c1.x,
                c1.y,
                c2.x,
                c2.y,
                end.x,
                end.y,
                xml_escape(&relation.name)
            );
        }
    }
    let _ = writeln!(svg, "</g>");
    for table in tables {
        let r = table.rect().translate(vec2(-ox, -oy));
        let _ = writeln!(svg, "<g>");
        let _ = writeln!(
            svg,
            r##"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="6" fill="{}" stroke="{}"/>"##,
            r.left(),
            r.top(),
            r.width(),
            r.height(),
            css(P.card),
            css(P.border)
        );
        let _ = writeln!(
            svg,
            r##"<path d="M{x0:.1},{yh:.1} V{y1:.1} Q{x0:.1},{y0:.1} {x1:.1},{y0:.1} H{x2:.1} Q{x3:.1},{y0:.1} {x3:.1},{y1:.1} V{yh:.1} Z" fill="{header}"/>"##,
            header = css(P.header),
            x0 = r.left(),
            x1 = r.left() + 6.0,
            x2 = r.right() - 6.0,
            x3 = r.right(),
            y0 = r.top(),
            y1 = r.top() + 6.0,
            yh = r.top() + HEADER
        );
        let title = match &table.definition.schema_name {
            Some(schema) if show_schema => format!("{schema}.{}", table.definition.name),
            _ => table.definition.name.clone(),
        };
        let _ = writeln!(
            svg,
            r##"<text x="{:.1}" y="{:.1}" font-size="13" font-weight="600" fill="{}" dominant-baseline="middle">{}</text>"##,
            r.left() + 10.0,
            r.top() + HEADER / 2.0,
            css(P.text),
            xml_escape(&title)
        );
        let fk_columns: Vec<&str> = table
            .definition
            .foreign_keys
            .iter()
            .flat_map(|f| f.columns.iter().map(String::as_str))
            .collect();
        for (i, column) in table.definition.columns.iter().enumerate() {
            let y = r.top() + HEADER + (i as f32 + 0.5) * ROW;
            let marker = if column.is_primary_key {
                Some(("PK", P.primary_key))
            } else if fk_columns
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&column.name))
            {
                Some(("FK", P.foreign_key))
            } else {
                None
            };
            if let Some((text, color)) = marker {
                let _ = writeln!(
                    svg,
                    r#"<text x="{:.1}" y="{y:.1}" font-size="8" font-weight="700" fill="{}" dominant-baseline="middle">{text}</text>"#,
                    r.left() + 4.0,
                    css(color)
                );
            }
            let (fill, weight) = (
                if column.is_nullable { P.muted } else { P.text },
                if column.is_primary_key { "600" } else { "400" },
            );
            let _ = writeln!(
                svg,
                r#"<text x="{:.1}" y="{y:.1}" font-size="12" font-weight="{weight}" fill="{}" dominant-baseline="middle">{}</text>"#,
                r.left() + 22.0,
                css(fill),
                xml_escape(&column.name)
            );
            let type_text = if column.is_nullable {
                column.type_name.to_lowercase()
            } else {
                format!("{} *", column.type_name.to_lowercase())
            };
            let _ = writeln!(
                svg,
                r##"<text x="{:.1}" y="{y:.1}" font-size="10" font-family="Consolas, Menlo, monospace" fill="{}" text-anchor="end" dominant-baseline="middle">{}</text>"##,
                r.right() - 8.0,
                css(P.muted),
                xml_escape(&type_text)
            );
        }
        let _ = writeln!(svg, "</g>");
    }
    svg.push_str("</svg>\n");
    svg
}

/// Places the boxes: related tables next to each other (a walk of the relations from the most
/// connected table), on a grid about as wide as it is tall, each row as tall as its tallest box.
pub fn auto_layout(tables: &mut [ErTable]) {
    let count = tables.len();
    if count == 0 {
        return;
    }
    let links = relations(tables);
    let mut neighbours: Vec<Vec<usize>> = vec![Vec::new(); count];
    for r in &links {
        if r.from != r.to {
            neighbours[r.from].push(r.to);
            neighbours[r.to].push(r.from);
        }
    }
    let mut by_degree: Vec<usize> = (0..count).collect();
    by_degree.sort_by_key(|i| {
        (
            std::cmp::Reverse(neighbours[*i].len()),
            tables[*i].definition.name.to_lowercase(),
        )
    });
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    for start in by_degree {
        if seen[start] {
            continue;
        }
        let mut queue = VecDeque::from([start]);
        seen[start] = true;
        while let Some(i) = queue.pop_front() {
            order.push(i);
            let mut next: Vec<usize> = neighbours[i]
                .iter()
                .copied()
                .filter(|n| !seen[*n])
                .collect();
            next.sort_by_key(|n| std::cmp::Reverse(neighbours[*n].len()));
            next.dedup();
            for n in next {
                if !seen[n] {
                    seen[n] = true;
                    queue.push_back(n);
                }
            }
        }
    }
    let columns = (count as f32).sqrt().ceil().max(1.0) as usize;
    let mut y = 0.0;
    for row in order.chunks(columns) {
        let mut x = 0.0;
        let mut tallest: f32 = 0.0;
        for &i in row {
            tables[i].position = pos2(x, y);
            tallest = tallest.max(tables[i].size().y);
            x += WIDTH + GAP.x;
        }
        y += tallest + GAP.y;
    }
}

/// Only the key columns: primary key and foreign-key columns.
fn keys_only(definition: &TableDefinition) -> TableDefinition {
    let fk: Vec<String> = definition
        .foreign_keys
        .iter()
        .flat_map(|f| f.columns.iter().map(|c| c.to_lowercase()))
        .collect();
    let mut d = definition.clone();
    d.columns
        .retain(|c| c.is_primary_key || fk.contains(&c.name.to_lowercase()));
    d
}

/// The picked tables and those within `depth` foreign-key hops of them, in either direction.
/// Each schema of the picked tables is read once; the graph is walked in memory.
fn neighbours(
    session: &Session,
    picked: &[MetadataNode],
    depth: usize,
    cancel: &gogosql_abstractions::CancellationToken,
) -> gogosql_abstractions::GgsResult<Vec<MetadataNode>> {
    let mut schemas: Vec<Option<String>> = picked.iter().map(|n| n.schema_name.clone()).collect();
    schemas.sort();
    schemas.dedup();
    let mut all: Vec<(MetadataNode, TableDefinition)> = Vec::new();
    for schema in schemas {
        for node in canvas::collect_tables(session, schema.as_deref(), cancel)?
            .into_iter()
            .filter(|n| n.kind == MetadataNodeKind::Table)
            .take(MAX_TABLES * 2)
        {
            cancel.check()?;
            if let Some(d) = session.table_definition(&node)? {
                all.push((node, d));
            }
        }
    }
    let rules = session.dialect().identifier_rules();
    let key_of = |d: &TableDefinition| table_key(rules, d.schema_name.as_deref(), &d.name);
    let mut chosen: std::collections::HashSet<String> = picked
        .iter()
        .map(|n| table_key(rules, n.schema_name.as_deref(), &n.name))
        .collect();
    for _ in 0..depth {
        let mut next = chosen.clone();
        for (_, d) in &all {
            let k = key_of(d);
            for fk in &d.foreign_keys {
                let target = table_key(
                    rules,
                    fk.referenced_schema.as_deref().or(d.schema_name.as_deref()),
                    &fk.referenced_table,
                );
                if chosen.contains(&k) {
                    next.insert(target.clone());
                }
                if chosen.contains(&target) {
                    next.insert(k.clone());
                }
            }
        }
        if next.len() == chosen.len() {
            break;
        }
        chosen = next;
    }
    let mut out: Vec<MetadataNode> = picked.to_vec();
    for (n, d) in all {
        if chosen.contains(&key_of(&d)) && !out.iter().any(|p| p.id == n.id) {
            out.push(n);
        }
    }
    Ok(out)
}

pub struct ErDiagramDocument {
    id: DocumentId,
    session: Arc<Session>,
    scope: ErScope,
    loading: Option<Pending<(Vec<TableDefinition>, usize)>>,
    tables: Vec<ErTable>,
    relations: Vec<Relation>,
    left_out: usize,
    canvas: Canvas,
    moving: Option<usize>,
    fit_pending: bool,
    selected: Option<usize>,
    /// Exporting: the file asked for, then the frame's pixels.
    export_dialog: Option<PendingDialog>,
    svg_dialog: Option<PendingDialog>,
    /// Print… / Export PDF… settings window.
    print_panel: Option<super::er_print::PrintPanel>,
    export_path: Option<PathBuf>,
    export_shot: Option<(Receiver<Arc<egui::ColorImage>>, Rect, f32)>,
    canvas_rect: Rect,
    /// The definitions as read, so "keys only" can be switched off again.
    originals: Vec<TableDefinition>,
    keys_only: bool,
    notation: Notation,
    /// Header colours by table key.
    colors: HashMap<String, [u8; 3]>,
    notes: Vec<crate::admin::er_export::ErNote>,
    moving_note: Option<usize>,
    editing_note: Option<usize>,
    /// Neighbours added around picked tables, in foreign-key hops.
    depth: usize,
    /// The depth of the last read started, so a value that settles where it was reads nothing.
    loaded_depth: usize,
    text_dialog: Option<(PendingDialog, crate::admin::er_export::TextFormat)>,
    /// A layout file being saved (`false`) or opened (`true`).
    layout_dialog: Option<(PendingDialog, bool)>,
    /// Exports and layouts being written in the background.
    file_writes: Vec<crate::tasks::Pending<std::path::PathBuf>>,
    /// Layout files being written, with the notes and colours each one holds.
    layout_writes: Vec<(crate::tasks::Pending<std::path::PathBuf>, LayoutMarks)>,
    /// The notes and colours as last saved to (or read from) a layout file: anything else is
    /// unsaved work, asked about before the tab closes.
    saved_marks: LayoutMarks,
    /// A layout being read in the background.
    layout_read: Option<crate::tasks::Pending<crate::admin::er_export::ErLayout>>,
    /// Edit mode: dragging from one box to another proposes a foreign key, kept as a pending
    /// script until applied.
    edit_mode: bool,
    linking: Option<usize>,
    /// The proposed changes, one entry per changed table.
    pending: Vec<PendingTable>,
    /// What each box draws that is derived from its definition (key, row type texts and
    /// markers), rebuilt when the boxes change rather than every frame.
    boxes: Vec<BoxCache>,
    /// Why the last link drawn was refused (the engine cannot add that foreign key), reported
    /// once by the next frame.
    link_refused: Option<String>,
    /// The "Add column" form, open on one table.
    column_form: Option<ColumnForm>,
}

/// The marker drawn in front of a column of a box.
#[derive(Debug, Clone, Copy, PartialEq)]
enum RowMark {
    None,
    Added,
    Key,
    Link,
}

/// One box's derived drawing data.
#[derive(Debug, Clone, Default)]
struct BoxCache {
    key: String,
    title: String,
    /// Per column: the type text and the marker.
    rows: Vec<(String, RowMark)>,
}

/// The "Add column" form of edit mode.
#[derive(Debug, Clone, Default)]
pub struct ColumnForm {
    pub table: usize,
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
    pub default: String,
    /// What is wrong with the column, already localized.
    pub error: Option<String>,
    /// The engine's types, offered by the type box (read once when the form opens).
    pub types: Vec<String>,
}

/// The changes proposed on one table in edit mode, owned in one place: the table as read, the
/// table as it will be (every column and foreign key added on the diagram), and the engine
/// generator's whole script between the two. A new change regenerates the script, so an engine
/// that rebuilds the table for each change keeps everything proposed before it.
#[derive(Debug, Clone)]
pub struct PendingTable {
    pub key: String,
    /// As read, every column marked existing.
    original: TableDefinition,
    /// As it will be once the script runs.
    pub modified: TableDefinition,
    /// Columns and foreign keys proposed.
    pub changes: usize,
    /// The script, without terminators.
    pub statements: Vec<String>,
    /// Limitations the generator reported for the changes accepted so far.
    limitations: usize,
    /// The script rebuilds the table in its own transaction (see `DdlScript::atomic`).
    pub atomic: bool,
}

impl PendingTable {
    pub fn new(table: &TableDefinition, rules: IdentifierRules) -> Self {
        let mut original = table.clone();
        for c in &mut original.columns {
            c.original_name = Some(c.name.clone());
        }
        Self {
            key: table_key(rules, table.schema_name.as_deref(), &table.name),
            modified: original.clone(),
            original,
            changes: 0,
            statements: Vec::new(),
            limitations: 0,
            atomic: false,
        }
    }

    /// Whether `column` is one added on the diagram.
    pub fn is_added(&self, column: &str) -> bool {
        self.modified
            .columns
            .iter()
            .any(|c| c.original_name.is_none() && c.name == column)
    }

    /// Adds `column` to the table; on error nothing changes and the reason is returned.
    pub fn add_column(
        &mut self,
        dialect: &dyn gogosql_sql::Dialect,
        column: &ColumnDefinition,
    ) -> Result<(), String> {
        let name = column.name.trim();
        if name.is_empty() {
            return Err(t("Er_ColumnNameRequired").to_string());
        }
        if column.type_name.trim().is_empty() {
            return Err(t("Er_ColumnTypeRequired").to_string());
        }
        if self
            .modified
            .columns
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(name))
        {
            return Err(t("Er_ColumnExists").to_string());
        }
        let mut modified = self.modified.clone();
        let mut new = column.clone();
        new.name = name.to_string();
        new.original_name = None;
        modified.columns.push(new);
        self.regenerate(dialect, modified, false, "Er_ColumnNotSupported")
    }

    /// Adds a foreign key to `parent`'s primary key: a column named after the referenced table
    /// and key is used when no other key of the table holds it, otherwise one is added
    /// (returned, so the diagram shows it). The key's name is unique in the table. On error
    /// nothing changes and the reason is returned (no primary key, or what the generator says).
    pub fn add_foreign_key(
        &mut self,
        dialect: &dyn gogosql_sql::Dialect,
        parent: &TableDefinition,
    ) -> Result<Vec<ColumnDefinition>, String> {
        let key: Vec<&ColumnDefinition> = parent.primary_key_columns();
        if key.is_empty() {
            return Err(tf("Er_LinkNoKey", &[&parent.name]));
        }
        let mut modified = self.modified.clone();
        let mut added = Vec::new();
        let mut columns = Vec::new();
        for k in &key {
            let base = format!("{}_{}", parent.name, k.name).to_lowercase();
            let candidates = [
                base.clone(),
                format!("{}{}", parent.name, k.name),
                k.name.clone(),
            ];
            // A column another key already uses is not taken again (two links to the same
            // table, say billing and shipping, need two columns).
            let in_a_key = |name: &str| {
                modified
                    .foreign_keys
                    .iter()
                    .flat_map(|f| f.columns.iter())
                    .chain(columns.iter())
                    .any(|c| c.eq_ignore_ascii_case(name))
            };
            let existing = candidates.iter().find_map(|c| {
                modified
                    .columns
                    .iter()
                    .find(|x| {
                        x.name.eq_ignore_ascii_case(c)
                            && !(x.is_primary_key && c == &k.name)
                            && !in_a_key(&x.name)
                    })
                    .map(|x| x.name.clone())
            });
            let column = match existing {
                Some(c) => c,
                None => {
                    let taken: Vec<&str> =
                        modified.columns.iter().map(|c| c.name.as_str()).collect();
                    let name = if taken.iter().any(|n| n.eq_ignore_ascii_case(&base)) {
                        super::unique_name(&taken, &base, 2)
                    } else {
                        base
                    };
                    let mut new = ColumnDefinition::new(name.clone(), &k.type_name);
                    new.original_name = None;
                    modified.columns.push(new.clone());
                    added.push(new);
                    name
                }
            };
            columns.push(column);
        }
        let base = format!("fk_{}_{}", self.original.name, parent.name).to_lowercase();
        let taken: Vec<&str> = modified
            .foreign_keys
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        let name = if taken.iter().any(|n| n.eq_ignore_ascii_case(&base)) {
            super::unique_name(&taken, &base, 2)
        } else {
            base
        };
        modified
            .foreign_keys
            .push(gogosql_abstractions::ForeignKeyDefinition {
                deferral: Default::default(),
                match_kind: Default::default(),
                name,
                original_name: None,
                columns,
                referenced_schema: parent.schema_name.clone(),
                referenced_table: parent.name.clone(),
                referenced_columns: key.iter().map(|c| c.name.clone()).collect(),
                on_delete: Default::default(),
                on_update: Default::default(),
            });
        self.regenerate(dialect, modified, true, "Er_LinkNotSupported")?;
        Ok(added)
    }

    /// Diffs the changes still proposed against `table`, the table as read again (after an
    /// apply that stopped partway on an engine whose DDL is not transactional, or a refresh):
    /// columns and foreign keys the server already has are no longer proposed, so the next
    /// Apply runs only what is left. Returns whether anything is left to apply.
    pub fn rebase(&mut self, dialect: &dyn gogosql_sql::Dialect, table: &TableDefinition) -> bool {
        let rules = dialect.identifier_rules();
        let mut original = table.clone();
        for c in &mut original.columns {
            c.original_name = Some(c.name.clone());
        }
        let mut modified = original.clone();
        for c in self
            .modified
            .columns
            .iter()
            .filter(|c| c.original_name.is_none())
        {
            if !original
                .columns
                .iter()
                .any(|o| rules.same(&o.name, &c.name))
            {
                modified.columns.push(c.clone());
            }
        }
        for f in self
            .modified
            .foreign_keys
            .iter()
            .filter(|f| f.original_name.is_none())
        {
            if !original
                .foreign_keys
                .iter()
                .any(|o| rules.same(&o.name, &f.name))
            {
                modified.foreign_keys.push(f.clone());
            }
        }
        let left = modified.columns.len() - original.columns.len() + modified.foreign_keys.len()
            - original.foreign_keys.len();
        self.original = original;
        self.limitations = 0;
        self.statements.clear();
        self.changes = 0;
        if left == 0 {
            self.modified = self.original.clone();
            return false;
        }
        if self
            .regenerate(dialect, modified, false, "Er_ColumnNotSupported")
            .is_err()
        {
            self.modified = self.original.clone();
            return false;
        }
        self.changes = left;
        true
    }

    /// Writes the whole script from the table as read to `modified` and keeps it; refused when
    /// the generator writes nothing or, when `strict`, reports a new limitation.
    fn regenerate(
        &mut self,
        dialect: &dyn gogosql_sql::Dialect,
        modified: TableDefinition,
        strict: bool,
        fallback: &str,
    ) -> Result<(), String> {
        let script = dialect
            .ddl()
            .generate_alter(dialect, &self.original, &modified);
        if (strict && script.limitations.len() > self.limitations) || script.statements.is_empty() {
            let reasons: Vec<String> = script
                .limitations
                .iter()
                .map(|l| {
                    let args: Vec<&dyn ToString> =
                        l.arguments.iter().map(|a| a as &dyn ToString).collect();
                    tf(&l.message_key, &args)
                })
                .collect();
            return Err(if reasons.is_empty() {
                t(fallback).to_string()
            } else {
                reasons.join(" ")
            });
        }
        let terminator = dialect.statement_terminator();
        self.statements = script
            .statements
            .iter()
            .map(|s| s.trim_end().trim_end_matches(terminator).to_string())
            .collect();
        self.limitations = script.limitations.len();
        self.atomic = script.atomic;
        self.modified = modified;
        self.changes += 1;
        Ok(())
    }
}

/// The pending script of every changed table, in the order the tables were first changed.
pub fn pending_script(pending: &[PendingTable]) -> String {
    let mut script = pending
        .iter()
        .flat_map(|p| p.statements.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(";\n");
    script.push(';');
    script
}
/// The parts of a diagram only a layout file keeps: its notes and header colours.
#[derive(Debug, Default, Clone, PartialEq)]
struct LayoutMarks {
    notes: Vec<crate::admin::er_export::ErNote>,
    colors: HashMap<String, [u8; 3]>,
}

/// What a screen reader says for a table of the diagram: its name, its columns with their
/// types, and which are keys.
pub fn table_announcement(table: &ErTable) -> String {
    let d = &table.definition;
    let name = match &d.schema_name {
        Some(schema) if !schema.is_empty() => format!("{schema}.{}", d.name),
        _ => d.name.clone(),
    };
    let columns: Vec<String> = d
        .columns
        .iter()
        .map(|c| {
            let mut parts = vec![format!("{} {}", c.name, c.type_name.to_lowercase())];
            if c.is_primary_key {
                parts.push(t("Er_A11yPrimaryKey").to_string());
            }
            if let Some(fk) = d
                .foreign_keys
                .iter()
                .find(|f| f.columns.iter().any(|x| x.eq_ignore_ascii_case(&c.name)))
            {
                parts.push(tf("Er_A11yReferences", &[&fk.referenced_table]));
            }
            if c.is_nullable {
                parts.push(t("Er_A11yNullable").to_string());
            }
            parts.join(", ")
        })
        .collect();
    tf(
        "Er_A11yTable",
        &[&name, &d.columns.len(), &columns.join("; ")],
    )
}

/// What a screen reader says for a relationship line.
pub fn relation_announcement(tables: &[ErTable], relation: &Relation) -> String {
    let name = |i: usize| {
        tables
            .get(i)
            .map(|t| t.definition.name.clone())
            .unwrap_or_default()
    };
    let (from_columns, to_columns): (Vec<&str>, Vec<&str>) = relation
        .pairs
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .unzip();
    tf(
        "Er_A11yRelation",
        &[
            &relation.name,
            &name(relation.from),
            &from_columns.join(", "),
            &name(relation.to),
            &to_columns.join(", "),
        ],
    )
}

/// How relation ends are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Notation {
    #[default]
    Simple,
    CrowsFoot,
    Idef1x,
}

impl Notation {
    fn key(self) -> &'static str {
        match self {
            Self::Simple => "Er_NotationSimple",
            Self::CrowsFoot => "Er_NotationCrowsFoot",
            Self::Idef1x => "Er_NotationIdef1x",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::CrowsFoot => "crowsfoot",
            Self::Idef1x => "idef1x",
        }
    }

    fn from_id(id: &str) -> Self {
        match id {
            "crowsfoot" => Self::CrowsFoot,
            "idef1x" => Self::Idef1x,
            _ => Self::Simple,
        }
    }
}

/// The Bézier points of one column pair's line, in diagram pixels: the one geometry the SVG
/// and PDF exports share (the canvas draws the same curve through [`canvas::link`]).
pub(crate) fn relation_curve(
    from: &ErTable,
    to: &ErTable,
    same: bool,
    pair: &(String, String),
) -> [Pos2; 4] {
    let (fr, tr) = (from.rect(), to.rect());
    let y_from = from
        .row_y(&pair.0)
        .unwrap_or(from.position.y + HEADER / 2.0);
    let y_to = to.row_y(&pair.1).unwrap_or(to.position.y + HEADER / 2.0);
    let (start, sd, end, ed, reach) = if same {
        (
            pos2(fr.right(), y_from),
            1.0,
            pos2(fr.right(), y_to),
            1.0,
            40.0,
        )
    } else {
        let overlap = fr.left() < tr.right() && tr.left() < fr.right();
        let (start, sd, end, ed) = link_ends(fr, tr, y_from, y_to);
        let reach = if overlap {
            36.0 + (y_to - y_from).abs() * 0.08
        } else {
            ((end.x - start.x).abs() * 0.5).max(30.0)
        };
        (start, sd, end, ed, reach)
    };
    [
        start,
        pos2(start.x + reach * sd, start.y),
        pos2(end.x + reach * ed, end.y),
        end,
    ]
}

/// The side of each box a relation line leaves from, as [`canvas::link`] picks it.
fn link_ends(from: Rect, to: Rect, y_from: f32, y_to: f32) -> (Pos2, f32, Pos2, f32) {
    let overlap = from.left() < to.right() && to.left() < from.right();
    if overlap {
        (pos2(from.right(), y_from), 1.0, pos2(to.right(), y_to), 1.0)
    } else if to.center().x >= from.center().x {
        (pos2(from.right(), y_from), 1.0, pos2(to.left(), y_to), -1.0)
    } else {
        (pos2(from.left(), y_from), -1.0, pos2(to.right(), y_to), 1.0)
    }
}

/// Crow's foot / IDEF1X marks at the ends of a relation: `start` is the referencing (many)
/// end, `end` the referenced (one) end.
fn draw_notation(
    painter: &egui::Painter,
    notation: Notation,
    (start, sdir, end, edir): (Pos2, f32, Pos2, f32),
    optional: bool,
    stroke: Stroke,
    zoom: f32,
) {
    let k = 10.0 * zoom;
    match notation {
        Notation::Simple => {}
        Notation::CrowsFoot => {
            // Many: the foot opens towards the box.
            let tip = start + vec2(sdir * k, 0.0);
            for dy in [-k * 0.6, 0.0, k * 0.6] {
                painter.line_segment([tip, pos2(start.x, start.y + dy)], stroke);
            }
            let mark = start + vec2(sdir * k * 1.5, 0.0);
            if optional {
                painter.circle_stroke(mark + vec2(sdir * k * 0.3, 0.0), k * 0.3, stroke);
            } else {
                painter.line_segment(
                    [mark + vec2(0.0, -k * 0.6), mark + vec2(0.0, k * 0.6)],
                    stroke,
                );
            }
            // One (and only one): two bars.
            for step in [0.6, 1.1] {
                let x = end + vec2(edir * k * step, 0.0);
                painter.line_segment([x + vec2(0.0, -k * 0.6), x + vec2(0.0, k * 0.6)], stroke);
            }
        }
        Notation::Idef1x => {
            painter.circle_filled(start + vec2(sdir * k * 0.5, 0.0), k * 0.45, stroke.color);
            if optional {
                let c = end + vec2(edir * k * 0.7, 0.0);
                let d = k * 0.45;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        c + vec2(0.0, -d),
                        c + vec2(d, 0.0),
                        c + vec2(0.0, d),
                        c + vec2(-d, 0.0),
                    ],
                    egui::Color32::TRANSPARENT,
                    stroke,
                ));
            }
        }
    }
}

impl ErDiagramDocument {
    pub fn new(state: &AppState, id: DocumentId, session: Arc<Session>, scope: ErScope) -> Self {
        Self::with_depth(state, id, session, scope, 0)
    }

    /// A diagram that also draws the tables within `depth` foreign-key hops of the picked ones.
    pub fn with_depth(
        state: &AppState,
        id: DocumentId,
        session: Arc<Session>,
        scope: ErScope,
        depth: usize,
    ) -> Self {
        let mut document = Self {
            id,
            session,
            scope,
            loading: None,
            tables: Vec::new(),
            relations: Vec::new(),
            left_out: 0,
            canvas: Canvas::default(),
            moving: None,
            fit_pending: true,
            selected: None,
            export_dialog: None,
            svg_dialog: None,
            print_panel: None,
            export_path: None,
            export_shot: None,
            canvas_rect: Rect::NOTHING,
            originals: Vec::new(),
            keys_only: false,
            notation: Notation::default(),
            colors: HashMap::new(),
            notes: Vec::new(),
            moving_note: None,
            editing_note: None,
            depth: depth.min(MAX_DEPTH),
            loaded_depth: 0,
            text_dialog: None,
            layout_dialog: None,
            file_writes: Vec::new(),
            layout_writes: Vec::new(),
            saved_marks: LayoutMarks::default(),
            layout_read: None,
            edit_mode: false,
            linking: None,
            pending: Vec::new(),
            boxes: Vec::new(),
            link_refused: None,
            column_form: None,
        };
        document.load(state);
        document
    }

    fn load(&mut self, state: &AppState) {
        // A refresh replaces the read in flight; the old one stops rather than running on.
        if let Some(previous) = self.loading.take() {
            previous.cancel();
        }
        let session = self.session.clone();
        let scope = self.scope.clone();
        let depth = self.depth;
        self.loaded_depth = depth;
        let descriptor = BackgroundTaskDescriptor::new("Er_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.loading = Some(state.spawn(descriptor, move |ctx, cancel| {
            let nodes: Vec<MetadataNode> = match scope {
                ErScope::Schema(schema) => {
                    canvas::collect_tables(&session, schema.as_deref(), cancel)?
                        .into_iter()
                        .filter(|n| n.kind == MetadataNodeKind::Table)
                        .collect()
                }
                ErScope::Tables(nodes) if depth > 0 && !nodes.is_empty() => {
                    neighbours(&session, &nodes, depth, cancel)?
                }
                ErScope::Tables(nodes) => nodes,
            };
            let total = nodes.len();
            let mut definitions = Vec::new();
            for (i, node) in nodes.iter().take(MAX_TABLES).enumerate() {
                cancel.check()?;
                ctx.report_fraction(i as f64 / total.clamp(1, MAX_TABLES) as f64, None, &[]);
                if let Some(definition) = session.table_definition(node)? {
                    definitions.push(definition);
                }
            }
            Ok((definitions, total.saturating_sub(MAX_TABLES)))
        }));
    }

    /// The pending changes of the table with `key`, started from its definition as read.
    fn pending_entry(&mut self, key: &str) -> Option<&mut PendingTable> {
        let index = match self.pending.iter().position(|p| p.key == key) {
            Some(i) => i,
            None => {
                let rules = self.session.dialect().identifier_rules();
                let original = self
                    .originals
                    .iter()
                    .find(|o| table_key(rules, o.schema_name.as_deref(), &o.name) == key)?;
                self.pending.push(PendingTable::new(original, rules));
                self.pending.len() - 1
            }
        };
        self.pending.get_mut(index)
    }

    /// Drops a pending entry left without changes (its first change was refused).
    fn drop_unchanged(&mut self) {
        self.pending.retain(|p| p.changes > 0);
    }

    /// A foreign key from `from` (the referencing table) to `to`'s primary key, added to the
    /// child table's pending changes ([`PendingTable::add_foreign_key`]); a link onto itself
    /// does nothing, `Err(reason)` when the engine cannot add it.
    fn link(&mut self, from: usize, to: usize) -> Result<(), String> {
        if from == to {
            return Ok(());
        }
        let (Some(child), Some(target)) = (self.boxes.get(from), self.boxes.get(to)) else {
            return Ok(());
        };
        let (child_key, parent_key) = (child.key.clone(), target.key.clone());
        let Some(parent) = self
            .originals
            .iter()
            .find(|o| {
                table_key(
                    self.session.dialect().identifier_rules(),
                    o.schema_name.as_deref(),
                    &o.name,
                ) == parent_key
            })
            .cloned()
        else {
            return Ok(());
        };
        let dialect = self.session.dialect();
        let result = match self.pending_entry(&child_key) {
            Some(entry) => entry.add_foreign_key(dialect.as_ref(), &parent).map(|_| ()),
            None => Ok(()),
        };
        self.drop_unchanged();
        self.apply_keys_only();
        result
    }

    /// Hands the pending script to the apply dialog (the "Apply pending" button and Ctrl+S);
    /// it is cleared, and the diagram read again, once it ran clean.
    fn apply_pending(&self, state: &mut AppState) {
        if self.pending.is_empty() {
            return;
        }
        state.send(
            crate::admin::apply_sql::ApplySql::new(
                self.session.clone(),
                t("Er_PendingScript"),
                pending_script(&self.pending),
            )
            .rollback_on_error(self.pending.iter().any(|p| p.atomic))
            .then(vec![crate::commands::AppCommand::DocumentAction {
                id: self.id,
                action: APPLIED,
            }])
            .on_partial(vec![crate::commands::AppCommand::DocumentAction {
                id: self.id,
                action: REREAD,
            }])
            .boxed(),
        );
    }

    /// Diffs every pending change against the tables as just read, the one rule after any
    /// read: what the server already has (an apply that stopped partway on an engine whose DDL
    /// is not transactional) is no longer proposed, and a table left without changes drops out.
    fn rebase_pending(&mut self) {
        let dialect = self.session.dialect();
        let rules = dialect.identifier_rules();
        let originals = &self.originals;
        self.pending.retain_mut(|p| {
            match originals
                .iter()
                .find(|o| table_key(rules, o.schema_name.as_deref(), &o.name) == p.key)
            {
                Some(table) => p.rebase(dialect.as_ref(), table),
                // The table is gone from the read (dropped, or out of scope): its changes
                // cannot apply.
                None => false,
            }
        });
    }

    /// Forgets the pending script and takes the columns it would have added off the boxes.
    fn clear_pending(&mut self) {
        self.pending.clear();
        self.apply_keys_only();
    }

    /// Columns and foreign keys proposed, over every table.
    fn pending_changes(&self) -> usize {
        self.pending.iter().map(|p| p.changes).sum()
    }

    /// Opens the "Add column" form on table `index`, with the engine's first type proposed.
    fn open_column_form(&mut self, index: usize) {
        let dialect = self.session.dialect();
        let types: Vec<String> = dialect
            .ddl()
            .column_types()
            .iter()
            .map(|t| t.to_string())
            .collect();
        self.column_form = Some(ColumnForm {
            table: index,
            name: String::new(),
            type_name: types.first().cloned().unwrap_or_default(),
            nullable: true,
            default: String::new(),
            error: None,
            types,
        });
    }

    /// The "Add column" form: a row above the canvas, like the note editor's.
    fn column_form_ui(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let id = self.id;
        let Some(form) = &mut self.column_form else {
            return;
        };
        let table_name = self
            .tables
            .get(form.table)
            .map(|t| t.definition.name.clone())
            .unwrap_or_default();
        let mut add = false;
        let mut cancel = false;
        widgets::toolbar(ui, |ui| {
            ui.label(
                RichText::new(tf("Er_AddColumnTo", &[&table_name]))
                    .size(12.0)
                    .color(p.muted),
            );
            let label = ui.label(t("Er_ColumnName"));
            let name = ui
                .add(egui::TextEdit::singleline(&mut form.name).desired_width(140.0))
                .labelled_by(label.id);
            if name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                add = true;
            }
            widgets::editable_combo(
                ui,
                ("er_column_type", id),
                t("Er_ColumnType"),
                &mut form.type_name,
                &form.types,
                140.0,
            );
            ui.checkbox(&mut form.nullable, t("Er_ColumnNullable"));
            let label = ui.label(t("Er_ColumnDefault"));
            ui.add(egui::TextEdit::singleline(&mut form.default).desired_width(120.0))
                .labelled_by(label.id);
            if widgets::button(ui, Some(icons::CHECK), t("Er_AddColumnConfirm")).clicked() {
                add = true;
            }
            if ui
                .add(IconButton::new(icons::CLOSE, t("Common_Cancel")))
                .clicked()
            {
                cancel = true;
            }
            if let Some(error) = &form.error {
                ui.label(RichText::new(error.as_str()).color(p.danger).size(12.0));
            }
        });
        if cancel {
            self.column_form = None;
        } else if add {
            self.submit_column_form();
        }
    }

    /// Adds the column of the form to its table's pending changes and to its box.
    fn submit_column_form(&mut self) {
        let Some(form) = &self.column_form else {
            return;
        };
        let Some(key) = self.boxes.get(form.table).map(|b| b.key.clone()) else {
            self.column_form = None;
            return;
        };
        let mut column = ColumnDefinition::new(form.name.trim(), form.type_name.trim());
        column.is_nullable = form.nullable;
        column.default_expression = Some(form.default.trim().to_string()).filter(|d| !d.is_empty());
        let dialect = self.session.dialect();
        let result = match self.pending_entry(&key) {
            Some(entry) => entry.add_column(dialect.as_ref(), &column),
            None => {
                self.column_form = None;
                return;
            }
        };
        self.drop_unchanged();
        match result {
            Ok(()) => {
                self.column_form = None;
                self.apply_keys_only();
            }
            Err(error) => {
                if let Some(form) = &mut self.column_form {
                    form.error = Some(error);
                }
            }
        }
    }

    /// Puts every box's definition back from the one place that owns it: the pending changes
    /// of its table when there are some, the definition as read otherwise (keys only when the
    /// view asks for it), then recomputes the lines and the drawing cache.
    fn apply_keys_only(&mut self) {
        let rules = self.session.dialect().identifier_rules();
        for t in &mut self.tables {
            let k = t.key();
            let pending = self
                .pending
                .iter()
                .find(|p| p.key == k)
                .map(|p| &p.modified);
            let read = self
                .originals
                .iter()
                .find(|o| table_key(rules, o.schema_name.as_deref(), &o.name) == k);
            if let Some(d) = pending.or(read) {
                t.definition = if self.keys_only {
                    keys_only(d)
                } else {
                    d.clone()
                };
            }
        }
        self.relations = relations(&self.tables);
        self.rebuild_boxes();
    }

    /// Recomputes what the boxes draw from their definitions.
    fn rebuild_boxes(&mut self) {
        let show_schema = !matches!(self.scope, ErScope::Schema(Some(_)));
        self.boxes = self
            .tables
            .iter()
            .map(|table| {
                let key = table.key();
                let d = &table.definition;
                let pending = self.pending.iter().find(|p| p.key == key);
                let title = match &d.schema_name {
                    Some(schema) if show_schema => {
                        format!("{}  {schema}.{}", icons::TABLE, d.name)
                    }
                    _ => format!("{}  {}", icons::TABLE, d.name),
                };
                let rows = d
                    .columns
                    .iter()
                    .map(|column| {
                        let mark = if pending.is_some_and(|p| p.is_added(&column.name)) {
                            RowMark::Added
                        } else if column.is_primary_key {
                            RowMark::Key
                        } else if d.foreign_keys.iter().any(|f| {
                            f.columns
                                .iter()
                                .any(|c| c.eq_ignore_ascii_case(&column.name))
                        }) {
                            RowMark::Link
                        } else {
                            RowMark::None
                        };
                        let type_name = column.type_name.to_lowercase();
                        let text = if column.is_nullable {
                            type_name
                        } else {
                            format!("{type_name} *")
                        };
                        (text, mark)
                    })
                    .collect();
                BoxCache { key, title, rows }
            })
            .collect();
    }

    fn layout(&self) -> crate::admin::er_export::ErLayout {
        use crate::admin::er_export::{ErLayout, ErPlacement};
        ErLayout {
            tables: self
                .tables
                .iter()
                .map(|t| ErPlacement {
                    key: t.key(),
                    x: t.position.x,
                    y: t.position.y,
                    color: self.colors.get(&t.key()).copied(),
                })
                .collect(),
            notes: self.notes.clone(),
            notation: self.notation.id().to_string(),
            keys_only: self.keys_only,
        }
    }

    /// The notes and colours as they are now.
    fn marks(&self) -> LayoutMarks {
        LayoutMarks {
            notes: self.notes.clone(),
            colors: self.colors.clone(),
        }
    }

    /// Notes or colours changed since the layout was last saved or read.
    fn marks_changed(&self) -> bool {
        self.notes != self.saved_marks.notes || self.colors != self.saved_marks.colors
    }

    fn restore_layout(&mut self, layout: crate::admin::er_export::ErLayout) {
        for placement in &layout.tables {
            if let Some(t) = self.tables.iter_mut().find(|t| t.key() == placement.key) {
                t.position = pos2(placement.x, placement.y);
            }
            match placement.color {
                Some(c) => {
                    self.colors.insert(placement.key.clone(), c);
                }
                None => {
                    self.colors.remove(&placement.key);
                }
            }
        }
        self.notes = layout.notes;
        self.saved_marks = self.marks();
        self.notation = Notation::from_id(&layout.notation);
        self.keys_only = layout.keys_only;
        self.apply_keys_only();
        self.fit_pending = true;
    }

    fn poll_files(&mut self, state: &AppState) {
        if let Some((dialog, format)) = &self.text_dialog
            && let Some(answer) = dialog.poll()
        {
            let format = *format;
            self.text_dialog = None;
            if let Some(path) = answer {
                let text = format.render(&self.tables, &self.relations);
                self.file_writes
                    .push(file_io::spawn_write(state, path, text.into_bytes()));
            }
        }
        if let Some((dialog, open)) = &self.layout_dialog
            && let Some(answer) = dialog.poll()
        {
            let open = *open;
            self.layout_dialog = None;
            if let Some(path) = answer {
                if open {
                    let descriptor = BackgroundTaskDescriptor::new("Er_OpenLayout")
                        .category(BackgroundTaskCategory::Import);
                    self.layout_read = Some(state.spawn(descriptor, move |_, _| {
                        let bytes = file_io::read_limited(&path, file_io::MAX_LOAD_BYTES)?;
                        serde_json::from_slice(&bytes).map_err(|e| {
                            GgsError::detailed(
                                ErrorDetail::new("Er_LayoutUnreadable")
                                    .code("GGS-ER-0002")
                                    .technical(e.to_string()),
                            )
                        })
                    }));
                } else {
                    let layout = self.layout();
                    let marks = self.marks();
                    self.layout_writes.push((
                        file_io::spawn_write_with(state, path, move || {
                            serde_json::to_vec_pretty(&layout)
                                .map_err(|e| GgsError::other(e.to_string()))
                        }),
                        marks,
                    ));
                }
            }
        }
        // Failures were reported, with their codes, by the task service.
        if let Some(Ok(layout)) = crate::tasks::take_finished(&mut self.layout_read) {
            self.restore_layout(layout);
        }
        self.file_writes.retain(|write| match write.poll() {
            None => true,
            Some(Ok(path)) => {
                saved_notice(state, &path);
                false
            }
            Some(Err(_)) => false,
        });
        let saved_marks = &mut self.saved_marks;
        self.layout_writes
            .retain_mut(|(write, marks)| match write.poll() {
                None => true,
                Some(Ok(path)) => {
                    *saved_marks = std::mem::take(marks);
                    saved_notice(state, &path);
                    false
                }
                Some(Err(_)) => false,
            });
    }

    fn content_bounds(&self) -> Rect {
        canvas::bounds(self.tables.iter().map(|t| t.rect()))
    }

    fn file_stem(&self) -> String {
        match &self.scope {
            ErScope::Schema(Some(schema)) => schema.clone(),
            _ => crate::workspace::connection_name(self.session.descriptor()),
        }
    }

    fn start_svg_export(&mut self, ctx: &egui::Context) {
        let name = format!("{}.svg", self.file_stem());
        self.svg_dialog = Some(file_dialogs::save_file(
            ctx,
            DialogPurpose::Other("er-svg".into()),
            t("Er_ExportSvg").to_string(),
            name,
            vec![("SVG".into(), vec!["svg".into()])],
        ));
    }

    fn start_export(&mut self, ctx: &egui::Context) {
        let name = format!("{}.png", self.file_stem());
        self.export_dialog = Some(file_dialogs::save_file(
            ctx,
            DialogPurpose::Other("er-png".into()),
            t("Er_ExportPng").to_string(),
            name,
            vec![("PNG".into(), vec!["png".into()])],
        ));
    }

    /// The diagram is fitted into the view, then the frame's pixels inside the canvas are saved.
    fn poll_export(&mut self, ui: &Ui, state: &AppState) {
        if let Some(dialog) = &self.svg_dialog
            && let Some(answer) = dialog.poll()
        {
            self.svg_dialog = None;
            if let Some(path) = answer {
                let svg = to_svg(
                    &self.tables,
                    &self.relations,
                    !matches!(self.scope, ErScope::Schema(Some(_))),
                );
                self.file_writes
                    .push(file_io::spawn_write(state, path, svg.into_bytes()));
            }
        }
        if let Some(dialog) = &self.export_dialog
            && let Some(answer) = dialog.poll()
        {
            self.export_dialog = None;
            if let Some(path) = answer {
                self.export_path = Some(path);
                self.fit_pending = true;
            }
        }
        if let Some((receiver, rect, ppp)) = &self.export_shot
            && let Ok(image) = receiver.try_recv()
        {
            let region = image.region(rect, Some(*ppp));
            let path = self.export_path.take();
            self.export_shot = None;
            if let Some(path) = path {
                let bytes: Vec<u8> = region.pixels().iter().flat_map(|c| c.to_array()).collect();
                let [w, h] = region.resolution();
                self.file_writes
                    .push(file_io::spawn_write_with(state, path, move || {
                        file_io::encode_png(w as u32, h as u32, bytes)
                    }));
            }
        }
        if self.export_path.is_some()
            && self.export_shot.is_none()
            && !self.fit_pending
            && self.canvas_rect.is_positive()
        {
            let (tx, rx) = channel();
            let ctx = ui.ctx().clone();
            // Toasts and dialogs are drawn after the documents: told now, they stay out of the
            // frame the screenshot is taken of.
            crate::shell::suppress_overlays_this_frame(ui.ctx());
            ui.ctx().request_screenshot(move |image| {
                let _ = tx.send(image);
                ctx.request_repaint();
            });
            self.export_shot = Some((rx, self.canvas_rect, ui.ctx().pixels_per_point()));
        }
        if self.export_shot.is_some() || self.export_dialog.is_some() || self.svg_dialog.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
    }

    fn draw(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        let (rect, background) =
            ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        self.canvas_rect = rect;
        if self.fit_pending && !self.tables.is_empty() {
            self.canvas.fit(
                Rect::from_min_size(Pos2::ZERO, rect.size()),
                self.content_bounds(),
            );
            self.fit_pending = false;
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, p.surface_alt);
        let origin = rect.min;
        let zoom = self.canvas.zoom;
        // Lines under the boxes; the selected table's lines stand out.
        for relation in &self.relations {
            let (from, to) = (&self.tables[relation.from], &self.tables[relation.to]);
            let highlighted = self
                .selected
                .is_some_and(|s| s == relation.from || s == relation.to);
            let stroke = Stroke::new(
                if highlighted { 2.2 } else { 1.4 },
                if highlighted {
                    p.accent
                } else {
                    p.accent.gamma_multiply(0.6)
                },
            );
            let from_rect = self.canvas.rect_to_screen(origin, from.rect());
            let to_rect = self.canvas.rect_to_screen(origin, to.rect());
            for (from_column, to_column) in &relation.pairs {
                let y_from = from
                    .row_y(from_column)
                    .unwrap_or(from.position.y + HEADER / 2.0);
                let y_to = to.row_y(to_column).unwrap_or(to.position.y + HEADER / 2.0);
                let y_from = self.canvas.to_screen(origin, pos2(0.0, y_from)).y;
                let y_to = self.canvas.to_screen(origin, pos2(0.0, y_to)).y;
                if relation.from == relation.to {
                    // A table referencing itself: a loop on its right side.
                    let x = from_rect.right();
                    let shape = egui::epaint::CubicBezierShape::from_points_stroke(
                        [
                            pos2(x, y_from),
                            pos2(x + 40.0 * zoom, y_from),
                            pos2(x + 40.0 * zoom, y_to),
                            pos2(x, y_to),
                        ],
                        false,
                        egui::Color32::TRANSPARENT,
                        stroke,
                    );
                    painter.add(shape);
                } else {
                    canvas::link(&painter, from_rect, to_rect, y_from, y_to, stroke);
                    let optional = from
                        .definition
                        .columns
                        .iter()
                        .any(|c| c.name.eq_ignore_ascii_case(from_column) && c.is_nullable);
                    draw_notation(
                        &painter,
                        self.notation,
                        link_ends(from_rect, to_rect, y_from, y_to),
                        optional,
                        stroke,
                        zoom,
                    );
                }
            }
        }
        let mut clicked = None;
        let mut color_change: Option<(String, Option<[u8; 3]>)> = None;
        let mut focus_to: Option<usize> = None;
        let mut focus_step: Option<isize> = None;
        if self.boxes.len() != self.tables.len() {
            self.rebuild_boxes();
        }
        for (index, table) in self.tables.iter().enumerate() {
            let screen = self.canvas.rect_to_screen(origin, table.rect());
            let cache = &self.boxes[index];
            // Boxes out of view are not drawn, but stay in the accessibility tree and in the
            // keyboard's Tab order.
            if screen.intersects(rect) {
                let selected = self.selected == Some(index);
                painter.rect(
                    screen,
                    CornerRadius::same(6),
                    p.surface,
                    Stroke::new(
                        if selected { 2.0 } else { 1.0 },
                        if selected { p.accent } else { p.border },
                    ),
                    egui::StrokeKind::Inside,
                );
                let header = Rect::from_min_size(screen.min, vec2(screen.width(), HEADER * zoom));
                painter.rect_filled(
                    header,
                    CornerRadius {
                        nw: 6,
                        ne: 6,
                        sw: 0,
                        se: 0,
                    },
                    match self.colors.get(&cache.key) {
                        Some([r, g, b]) if ui.visuals().dark_mode => {
                            crate::theme::rgb([*r, *g, *b]).gamma_multiply(0.35)
                        }
                        Some(c) => crate::theme::rgb(*c),
                        None => p.accent_soft,
                    },
                );
                painter.text(
                    header.left_center() + vec2(8.0 * zoom, 0.0),
                    Align2::LEFT_CENTER,
                    &cache.title,
                    FontId::proportional(13.0 * zoom),
                    p.foreground,
                );
                if zoom > 0.45 {
                    for (i, (column, (type_text, mark))) in
                        table.definition.columns.iter().zip(&cache.rows).enumerate()
                    {
                        let top = screen.top() + (HEADER + i as f32 * ROW) * zoom;
                        let row = Rect::from_min_max(
                            pos2(screen.left(), top),
                            pos2(screen.right(), top + ROW * zoom),
                        );
                        let pending_column = *mark == RowMark::Added;
                        let marker = match mark {
                            RowMark::Added => Some((icons::PLUS, p.success)),
                            RowMark::Key => Some((icons::KEY, p.warning)),
                            RowMark::Link => Some((icons::LINK, p.accent)),
                            RowMark::None => None,
                        };
                        if let Some((glyph, color)) = marker {
                            painter.text(
                                row.left_center() + vec2(10.0 * zoom, 0.0),
                                Align2::CENTER_CENTER,
                                glyph,
                                FontId::proportional(11.0 * zoom),
                                color,
                            );
                        }
                        // Nullable columns read quieter than required ones.
                        let name_color = if pending_column {
                            p.success
                        } else if column.is_nullable {
                            p.muted
                        } else {
                            p.foreground
                        };
                        let font = if column.is_primary_key {
                            FontId::new(12.0 * zoom, crate::theme::semibold_family())
                        } else {
                            FontId::proportional(12.0 * zoom)
                        };
                        painter.text(
                            row.left_center() + vec2(22.0 * zoom, 0.0),
                            Align2::LEFT_CENTER,
                            &column.name,
                            font,
                            name_color,
                        );
                        painter.text(
                            row.right_center() - vec2(8.0 * zoom, 0.0),
                            Align2::RIGHT_CENTER,
                            type_text,
                            FontId::monospace(10.0 * zoom),
                            p.muted,
                        );
                    }
                }
            }
            let response = ui.interact(
                screen,
                Id::unique(("er_box", self.id, index)),
                Sense::click_and_drag(),
            );
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::Role::ListItem,
                    true,
                    self.selected == Some(index),
                    table_announcement(table),
                )
            });
            if response.gained_focus() {
                focus_to = Some(index);
            }
            if response.has_focus() {
                let step = ui.input(|i| {
                    if i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::ArrowRight) {
                        Some(1)
                    } else if i.key_pressed(egui::Key::ArrowUp)
                        || i.key_pressed(egui::Key::ArrowLeft)
                    {
                        Some(-1)
                    } else {
                        None
                    }
                });
                if step.is_some() {
                    focus_step = step.map(|s| index as isize + s);
                }
            }
            if response.drag_started() {
                if self.edit_mode {
                    self.linking = Some(index);
                } else {
                    self.moving = Some(index);
                }
            }
            if response.clicked() || response.drag_started() {
                clicked = Some(index);
            }
            let key = &cache.key;
            response.context_menu(|ui| {
                ui.label(RichText::new(t("Er_Color")).size(12.0));
                ui.horizontal(|ui| {
                    for (c, name) in crate::theme::ER_HEADER_SWATCHES
                        .into_iter()
                        .zip(SWATCH_KEYS)
                    {
                        let (r, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, t(name))
                        });
                        ui.painter()
                            .rect_filled(r, CornerRadius::same(4), crate::theme::rgb(c));
                        if resp.clicked() {
                            color_change = Some((key.clone(), Some(c)));
                            ui.close();
                        }
                    }
                });
                if ui.button(t("Er_ColorReset")).clicked() {
                    color_change = Some((key.clone(), None));
                    ui.close();
                }
            });
        }
        if let Some((key, color)) = color_change {
            match color {
                Some(c) => {
                    self.colors.insert(key, c);
                }
                None => {
                    self.colors.remove(&key);
                }
            }
        }
        // Relationships for screen readers: a focusable node in the middle of each line.
        for (i, relation) in self.relations.iter().enumerate() {
            let (Some(from), Some(to)) =
                (self.tables.get(relation.from), self.tables.get(relation.to))
            else {
                continue;
            };
            let a = self.canvas.rect_to_screen(origin, from.rect()).center();
            let b = self.canvas.rect_to_screen(origin, to.rect()).center();
            let response = ui.interact(
                Rect::from_center_size(a.lerp(b, 0.5), vec2(6.0, 6.0)),
                Id::unique(("er_relation", self.id, i)),
                Sense::focusable_noninteractive(),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Label,
                    true,
                    relation_announcement(&self.tables, relation),
                )
            });
            if response.has_focus() {
                painter.circle_stroke(a.lerp(b, 0.5), 6.0, Stroke::new(2.0, p.accent));
            }
        }
        // Arrow keys move the focus from table to table, in the order they are listed.
        if let Some(next) = focus_step
            && !self.tables.is_empty()
        {
            let next = next.rem_euclid(self.tables.len() as isize) as usize;
            ui.memory_mut(|m| m.request_focus(Id::unique(("er_box", self.id, next))));
        }
        // A table reached by the keyboard is selected and brought into view.
        if let Some(index) = focus_to
            && let Some(table) = self.tables.get(index)
        {
            self.selected = Some(index);
            let screen = self.canvas.rect_to_screen(origin, table.rect());
            if !rect.contains_rect(screen) {
                self.canvas.offset += rect.center() - screen.center();
            }
        }
        // Edit mode: a line follows the pointer from the box being linked; released over
        // another box, it proposes the foreign key.
        if let Some(from) = self.linking {
            if let (Some(pointer), Some(table)) =
                (ui.input(|i| i.pointer.hover_pos()), self.tables.get(from))
            {
                let start = self.canvas.rect_to_screen(origin, table.rect()).center();
                painter.line_segment([start, pointer], Stroke::new(2.0, p.accent));
                if !ui.input(|i| i.pointer.primary_down()) {
                    let target = self.tables.iter().position(|t| {
                        self.canvas
                            .rect_to_screen(origin, t.rect())
                            .contains(pointer)
                    });
                    if let Some(to) = target
                        && let Err(reason) = self.link(from, to)
                    {
                        self.link_refused = Some(reason);
                    }
                    self.linking = None;
                }
            } else {
                self.linking = None;
            }
        }
        // Notes: yellow cards, dragged like boxes, double-clicked to edit.
        let note_palette = Palette::of(ui.ctx());
        for (i, note) in self.notes.iter().enumerate() {
            let r = self.canvas.rect_to_screen(
                origin,
                Rect::from_min_size(pos2(note.x, note.y), vec2(180.0, 70.0)),
            );
            if !r.intersects(rect) {
                continue;
            }
            painter.rect(
                r,
                CornerRadius::same(4),
                note_palette.note_fill,
                Stroke::new(1.0, note_palette.note_stroke),
                egui::StrokeKind::Inside,
            );
            // The text stays on its card: a long note is cut at the card's edge.
            painter.with_clip_rect(r.intersect(rect)).text(
                r.left_top() + vec2(6.0, 6.0) * zoom,
                Align2::LEFT_TOP,
                &note.text,
                FontId::proportional(12.0 * zoom),
                note_palette.note_text,
            );
            let response = ui.interact(
                r,
                Id::unique(("er_note", self.id, i)),
                Sense::click_and_drag(),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Label, true, note.text.clone())
            });
            if response.drag_started() {
                self.moving_note = Some(i);
            }
            if response.double_clicked() {
                self.editing_note = Some(i);
            }
        }
        if let Some(i) = self.moving_note {
            let delta = ui.input(|i| i.pointer.delta()) / zoom;
            if let Some(n) = self.notes.get_mut(i) {
                n.x += delta.x;
                n.y += delta.y;
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.moving_note = None;
            }
        }
        if let Some(index) = clicked {
            self.selected = Some(index);
        } else if background.clicked() {
            self.selected = None;
        }
        if let Some(index) = self.moving {
            let delta = ui.input(|i| i.pointer.delta()) / zoom;
            if let Some(table) = self.tables.get_mut(index) {
                table.position += delta;
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.moving = None;
            }
        } else if self.moving_note.is_none() && self.linking.is_none() {
            self.canvas.interact(ui, origin, &background);
        }
        if self.tables.is_empty() && self.loading.is_none() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                t("Er_Empty"),
                FontId::proportional(14.0),
                p.muted,
            );
        }
    }
}

/// The document action sent back once the pending script ran clean.
const APPLIED: &str = "er-applied";
/// The document action sent back when the script stopped partway after changing the server:
/// the diagram is read again and the pending changes diffed against it.
const REREAD: &str = "er-reread";

impl Document for ErDiagramDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn has_unsaved_work(&self) -> bool {
        !self.pending.is_empty() || self.marks_changed()
    }

    /// Save (Ctrl+S, [`crate::gestures::ER_APPLY_PENDING`]) applies the pending changes.
    fn on_action(&mut self, action: &str, state: &mut AppState) {
        match action {
            "save" => self.apply_pending(state),
            APPLIED => {
                self.pending.clear();
                self.session.invalidate(None);
                self.load(state);
            }
            REREAD => {
                self.session.invalidate(None);
                self.load(state);
            }
            _ => {}
        }
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        let (schema, tables) = match &self.scope {
            ErScope::Schema(schema) => (schema.clone(), None),
            ErScope::Tables(tables) => (None, Some(tables.clone())),
        };
        Some(super::snapshot::DocumentSnapshot::ErDiagram {
            connection_id: super::connection_id(&self.session),
            schema,
            tables,
            depth: self.depth,
        })
    }

    fn title(&self) -> String {
        match &self.scope {
            ErScope::Schema(Some(schema)) => tf("Er_Title", &[schema]),
            ErScope::Tables(nodes) if nodes.len() == 1 => tf("Er_Title", &[&nodes[0].name]),
            _ => tf(
                "Er_Title",
                &[&crate::workspace::connection_name(
                    self.session.descriptor(),
                )],
            ),
        }
    }

    fn icon(&self) -> &'static str {
        icons::DIAGRAM
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if let Some(result) = take_finished(&mut self.loading) {
            match result {
                Ok((definitions, left_out)) => {
                    self.originals = definitions.clone();
                    self.rebase_pending();
                    let definitions: Vec<TableDefinition> = if self.keys_only {
                        definitions.iter().map(keys_only).collect()
                    } else {
                        definitions
                    };
                    let rules = self.session.dialect().identifier_rules();
                    // A reload (after applying changes, Refresh) keeps the boxes where they were.
                    let previous: HashMap<String, Pos2> =
                        self.tables.iter().map(|t| (t.key(), t.position)).collect();
                    self.tables = definitions
                        .into_iter()
                        .map(|definition| ErTable {
                            definition,
                            position: Pos2::ZERO,
                            rules,
                        })
                        .collect();
                    let mut placed = !previous.is_empty();
                    for table in &mut self.tables {
                        match previous.get(&table.key()) {
                            Some(at) => table.position = *at,
                            None => placed = false,
                        }
                    }
                    if !placed {
                        auto_layout(&mut self.tables);
                        self.fit_pending = true;
                    }
                    // Pending changes stay drawn across a refresh.
                    self.apply_keys_only();
                    self.left_out = left_out;
                    self.selected = self.selected.filter(|i| *i < self.tables.len());
                    self.column_form = None;
                }
                Err(error) if !error.is_cancelled() => {
                    state.report(&error, "Error_MetadataLoadFailed");
                }
                Err(_) => {}
            }
        }
        if self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        self.poll_export(ui, state);
        self.poll_files(state);
        let stem = self.file_stem();
        if let Some(panel) = &mut self.print_panel {
            let show_schema = !matches!(self.scope, ErScope::Schema(Some(_)));
            if !panel.show(
                ui.ctx(),
                state,
                &self.tables,
                &self.relations,
                show_schema,
                &stem,
            ) {
                self.print_panel = None;
            }
        }
        if self.text_dialog.is_some() || self.layout_dialog.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let mut refresh = false;
        let mut reload = false;
        widgets::toolbar(ui, |ui| {
            ui.label(
                RichText::new(tf(
                    "Er_Summary",
                    &[&self.tables.len(), &self.relations.len()],
                ))
                .color(p.muted)
                .size(12.0),
            );
            if self.left_out > 0 {
                widgets::soft_badge(ui, &tf("Er_LeftOut", &[&self.left_out]), p.warning);
            }
            if self.loading.is_some() {
                widgets::indeterminate_bar(ui, 80.0, 4.0);
            }
            widgets::toolbar_separator(ui);
            if widgets::button(ui, Some(icons::DIAGRAM), t("Er_AutoLayout")).clicked() {
                auto_layout(&mut self.tables);
                self.fit_pending = true;
            }
            if widgets::button(ui, Some(icons::MAXIMIZE), t("Er_Fit")).clicked() {
                self.fit_pending = true;
            }
            let center = self.canvas_rect.center();
            if ui
                .add(IconButton::new(icons::MINIMIZE, t("Er_ZoomOut")))
                .clicked()
            {
                self.canvas.zoom_at(self.canvas_rect.min, center, 1.0 / 1.2);
            }
            ui.label(
                RichText::new(format!("{:.0}%", self.canvas.zoom * 100.0))
                    .size(12.0)
                    .color(p.muted),
            );
            if ui
                .add(IconButton::new(icons::PLUS, t("Er_ZoomIn")))
                .clicked()
            {
                self.canvas.zoom_at(self.canvas_rect.min, center, 1.2);
            }
            widgets::toolbar_separator(ui);
            if widgets::button_enabled(
                ui,
                self.loading.is_none(),
                Some(icons::REFRESH),
                t("Er_Refresh"),
            )
            .clicked()
            {
                refresh = true;
            }
            if widgets::button_enabled(
                ui,
                !self.tables.is_empty() && self.export_path.is_none(),
                Some(icons::EXPORT),
                t("Er_ExportPng"),
            )
            .clicked()
            {
                self.start_export(ui.ctx());
            }
            if widgets::button_enabled(
                ui,
                !self.tables.is_empty() && self.svg_dialog.is_none(),
                Some(icons::EXPORT),
                t("Er_ExportSvg"),
            )
            .clicked()
            {
                self.start_svg_export(ui.ctx());
            }
            if widgets::button_enabled(
                ui,
                !self.tables.is_empty() && self.print_panel.is_none(),
                Some(egui_phosphor::regular::FILE_PDF),
                t("Er_ExportPdf"),
            )
            .clicked()
            {
                self.print_panel = Some(super::er_print::PrintPanel::new(
                    false,
                    Id::unique(("er_print", self.id)),
                ));
            }
            if widgets::button_enabled(
                ui,
                !self.tables.is_empty() && self.print_panel.is_none(),
                Some(egui_phosphor::regular::PRINTER),
                t("Er_Print"),
            )
            .clicked()
            {
                self.print_panel = Some(super::er_print::PrintPanel::new(
                    true,
                    Id::unique(("er_print", self.id)),
                ));
            }
            let busy_files = self.text_dialog.is_some() || self.layout_dialog.is_some();
            ui.add_enabled_ui(!self.tables.is_empty() && !busy_files, |ui| {
                ui.menu_button(format!("{}  {}", icons::EXPORT, t("Er_ExportAs")), |ui| {
                    for format in crate::admin::er_export::TextFormat::ALL {
                        if ui.button(format.label()).clicked() {
                            let name = format!("{}.{}", self.file_stem(), format.extension());
                            self.text_dialog = Some((
                                file_dialogs::save_file(
                                    ui.ctx(),
                                    DialogPurpose::Other("er-text".into()),
                                    format.label().to_string(),
                                    name,
                                    vec![(format.label().into(), vec![format.extension().into()])],
                                ),
                                format,
                            ));
                            ui.close();
                        }
                        if ui
                            .button(format!(
                                "{}  {}",
                                icons::COPY,
                                tf("Er_CopyAs", &[&format.label()])
                            ))
                            .clicked()
                        {
                            ui.ctx()
                                .copy_text(format.render(&self.tables, &self.relations));
                            ui.close();
                        }
                    }
                });
            });
            ui.menu_button(format!("{}  {}", icons::VIEW, t("Er_View")), |ui| {
                for n in [Notation::Simple, Notation::CrowsFoot, Notation::Idef1x] {
                    ui.radio_value(&mut self.notation, n, t(n.key()));
                }
                ui.separator();
                if ui.checkbox(&mut self.keys_only, t("Er_KeysOnly")).changed() {
                    self.apply_keys_only();
                }
                if matches!(self.scope, ErScope::Tables(_)) {
                    ui.separator();
                    ui.horizontal(|ui| {
                        let label = ui.label(t("Er_Depth"));
                        let response = ui
                            .add(egui::DragValue::new(&mut self.depth).range(0..=MAX_DEPTH))
                            .labelled_by(label.id);
                        // The catalogue did not change: the diagram is read again once the
                        // value settles (released, typed, or stepped), never per drag step.
                        if response.drag_stopped()
                            || response.lost_focus()
                            || (response.changed() && !response.dragged() && !response.has_focus())
                        {
                            reload = true;
                        }
                    });
                }
            });
            ui.menu_button(format!("{}  {}", icons::SAVE, t("Er_Layout")), |ui| {
                if ui
                    .add_enabled(!busy_files, egui::Button::new(t("Er_SaveLayout")))
                    .clicked()
                {
                    self.layout_dialog = Some((
                        file_dialogs::save_file(
                            ui.ctx(),
                            DialogPurpose::Other("er-layout".into()),
                            t("Er_SaveLayout").to_string(),
                            format!("{}.ggser", self.file_stem()),
                            vec![("GoGoSql ER".into(), vec!["ggser".into()])],
                        ),
                        false,
                    ));
                    ui.close();
                }
                if ui
                    .add_enabled(!busy_files, egui::Button::new(t("Er_OpenLayout")))
                    .clicked()
                {
                    self.layout_dialog = Some((
                        file_dialogs::open_file(
                            ui.ctx(),
                            DialogPurpose::Other("er-layout".into()),
                            t("Er_OpenLayout").to_string(),
                            vec![("GoGoSql ER".into(), vec!["ggser".into()])],
                        ),
                        true,
                    ));
                    ui.close();
                }
                ui.separator();
                if ui.button(t("Er_AddNote")).clicked() {
                    let at = self.content_bounds();
                    let at = if at.is_positive() {
                        at.left_bottom() + vec2(0.0, 30.0)
                    } else {
                        Pos2::ZERO
                    };
                    self.notes.push(crate::admin::er_export::ErNote {
                        x: at.x,
                        y: at.y,
                        text: t("Er_NewNote").to_string(),
                    });
                    self.editing_note = Some(self.notes.len() - 1);
                    ui.close();
                }
            });
            widgets::toolbar_separator(ui);
            let edit_label = if self.edit_mode {
                t("Er_EditModeOn")
            } else {
                t("Er_EditMode")
            };
            if ui
                .selectable_label(self.edit_mode, format!("{}  {edit_label}", icons::EDIT))
                .on_hover_text(t("Er_EditModeHint"))
                .clicked()
            {
                self.edit_mode = !self.edit_mode;
            }
            if self.edit_mode {
                if widgets::button(ui, Some(icons::TABLE), t("Explorer_NewTable")).clicked() {
                    let schema = match &self.scope {
                        ErScope::Schema(s) => s.clone(),
                        ErScope::Tables(n) => n.first().and_then(|n| n.schema_name.clone()),
                    };
                    state.send(crate::commands::AppCommand::NewTable {
                        session: self.session.clone(),
                        schema,
                    });
                }
                if let Some(i) = self.selected
                    && let Some(table) = self.tables.get(i)
                    && widgets::button(ui, Some(icons::DESIGN), t("Explorer_DesignTable")).clicked()
                {
                    let d = &table.definition;
                    let qualified = self
                        .session
                        .dialect()
                        .qualified_name(d.schema_name.as_deref(), &d.name);
                    let mut node = MetadataNode::new(
                        qualified.clone(),
                        d.name.clone(),
                        MetadataNodeKind::Table,
                    );
                    node.qualified_name = Some(qualified);
                    node.schema_name = d.schema_name.clone();
                    state.send(crate::commands::AppCommand::OpenTableDesigner {
                        session: self.session.clone(),
                        node,
                        tab: crate::documents::table_designer::DesignerTab::Structure,
                    });
                }
                if widgets::button_enabled(
                    ui,
                    self.selected.is_some() && self.column_form.is_none(),
                    Some(icons::PLUS),
                    t("Er_AddColumn"),
                )
                .on_hover_text(t("Er_AddColumnHint"))
                .clicked()
                    && let Some(i) = self.selected
                {
                    self.open_column_form(i);
                }
                let shortcut = crate::gestures::text(&crate::gestures::effective(
                    &crate::gestures::ER_APPLY_PENDING,
                ));
                if ui
                    .add_enabled(
                        !self.pending.is_empty(),
                        egui::Button::new(format!(
                            "{}  {}",
                            icons::PLAY,
                            tf("Er_ApplyPending", &[&self.pending_changes()])
                        )),
                    )
                    .on_hover_text(shortcut)
                    .clicked()
                {
                    self.apply_pending(state);
                }
                if !self.pending.is_empty()
                    && ui
                        .add(IconButton::new(icons::CLEAR, t("Er_ClearPending")))
                        .clicked()
                {
                    self.clear_pending();
                }
            }
        });
        if let Some(i) = self.editing_note {
            let mut close = false;
            let mut delete = false;
            widgets::toolbar(ui, |ui| {
                ui.label(RichText::new(t("Er_Note")).size(12.0).color(p.muted));
                if let Some(note) = self.notes.get_mut(i) {
                    widgets::name_field(
                        ui.add(egui::TextEdit::singleline(&mut note.text).desired_width(360.0)),
                        t("Er_Note"),
                    );
                }
                if ui
                    .add(IconButton::new(icons::DELETE, t("Er_DeleteNote")))
                    .clicked()
                {
                    delete = true;
                }
                if ui
                    .add(IconButton::new(icons::CHECK, t("Common_Ok")))
                    .clicked()
                {
                    close = true;
                }
            });
            if delete && i < self.notes.len() {
                self.notes.remove(i);
                close = true;
            }
            if close {
                self.editing_note = None;
            }
        }
        if self.edit_mode {
            self.column_form_ui(ui);
        } else {
            self.column_form = None;
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.draw(ui));
        if let Some(reason) = self.link_refused.take() {
            state.notify_simple(
                NotificationSeverity::Warning,
                "Er_LinkRefused",
                Some("Er_LinkRefusedReason"),
                &[reason],
            );
        }
        if refresh {
            self.session.invalidate(None);
        }
        if refresh || (reload && self.depth != self.loaded_depth) {
            self.load(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ColumnDefinition, ForeignKeyAction, ForeignKeyDefinition};

    fn table(name: &str, references: &[&str]) -> ErTable {
        ErTable {
            definition: TableDefinition {
                storage: Default::default(),
                triggers: Vec::new(),
                dependents: Default::default(),
                name: name.into(),
                schema_name: Some("main".into()),
                columns: vec![
                    ColumnDefinition::new("id", "int"),
                    ColumnDefinition::new("ref_id", "int"),
                ],
                indexes: Vec::new(),
                constraints: Vec::new(),
                foreign_keys: references
                    .iter()
                    .map(|r| ForeignKeyDefinition {
                        deferral: Default::default(),
                        match_kind: Default::default(),
                        name: format!("fk_{name}_{r}"),
                        original_name: None,
                        columns: vec!["ref_id".into()],
                        referenced_schema: None,
                        referenced_table: (*r).into(),
                        referenced_columns: vec!["id".into()],
                        on_delete: ForeignKeyAction::NoAction,
                        on_update: ForeignKeyAction::NoAction,
                    })
                    .collect(),
            },
            position: Pos2::ZERO,
            rules: IdentifierRules::CASE_INSENSITIVE,
        }
    }

    #[test]
    fn only_keys_between_tables_on_the_diagram_are_drawn() {
        let tables = vec![
            table("orders", &["customers", "elsewhere"]),
            table("customers", &[]),
            table("lines", &["orders", "lines"]),
        ];
        let found = relations(&tables);
        assert_eq!(found.len(), 3);
        assert!(found.iter().any(|r| r.from == 0 && r.to == 1));
        assert!(
            found.iter().any(|r| r.from == 2 && r.to == 2),
            "a table referencing itself"
        );
    }

    #[test]
    fn tables_differing_only_in_case_stay_apart_where_the_engine_tells_them_apart() {
        let exact = |mut t: ErTable| {
            t.rules = IdentifierRules::FOLD_LOWER;
            t
        };
        // PostgreSQL: "Orders" and orders are two tables; each key reaches its own.
        let tables = vec![
            exact(table("Orders", &[])),
            exact(table("orders", &[])),
            exact(table("lines", &["Orders"])),
        ];
        assert_ne!(tables[0].key(), tables[1].key());
        let found = relations(&tables);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].from, found[0].to), (2, 0));
        // Where case is ignored (SQLite), a reference written in another case still lands.
        let tables = vec![table("Orders", &[]), table("lines", &["ORDERS"])];
        assert_eq!(tables[0].key(), table("orders", &[]).key());
        let found = relations(&tables);
        assert_eq!((found[0].from, found[0].to), (1, 0));
    }

    #[test]
    fn a_composite_key_links_every_column_pair() {
        let mut orders = table("orders", &["customers"]);
        orders
            .definition
            .columns
            .push(ColumnDefinition::new("ref_part", "int"));
        orders.definition.foreign_keys[0].columns = vec!["ref_id".into(), "ref_part".into()];
        orders.definition.foreign_keys[0].referenced_columns = vec!["id".into(), "ref_id".into()];
        let found = relations(&[orders, table("customers", &[])]);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].pairs,
            vec![
                ("ref_id".to_string(), "id".to_string()),
                ("ref_part".to_string(), "ref_id".to_string())
            ]
        );
    }

    #[test]
    fn the_svg_has_every_box_and_line_and_escapes_names() {
        let mut tables = vec![table("a<b", &["c"]), table("c", &[])];
        auto_layout(&mut tables);
        let found = relations(&tables);
        let svg = to_svg(&tables, &found, false);
        assert!(svg.starts_with("<svg") && svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("a&lt;b") && !svg.contains("a<b"));
        assert_eq!(svg.matches("<title>").count(), 1);
        assert_eq!(svg.matches("rx=\"6\"").count(), 2);
    }

    #[test]
    fn the_layout_does_not_overlap_and_keeps_related_tables_close() {
        let mut tables: Vec<ErTable> = (0..7).map(|i| table(&format!("t{i}"), &[])).collect();
        tables.push(table("hub", &["t0", "t1", "t2"]));
        auto_layout(&mut tables);
        for (i, a) in tables.iter().enumerate() {
            for b in tables.iter().skip(i + 1) {
                assert!(
                    !a.rect().intersects(b.rect()),
                    "{:?} and {:?}",
                    a.definition.name,
                    b.definition.name
                );
            }
        }
        // The most connected table comes first, its neighbours right after it.
        let hub = tables
            .iter()
            .find(|t| t.definition.name == "hub")
            .map(|t| t.position);
        assert_eq!(hub, Some(Pos2::ZERO));
    }
}

#[cfg(test)]
mod foreign_key_tests {
    use super::{IdentifierRules, PendingTable};
    use gogosql_abstractions::{ColumnDefinition, TableDefinition};

    fn table(name: &str, columns: &[(&str, &str, bool)]) -> TableDefinition {
        TableDefinition {
            name: name.into(),
            columns: columns
                .iter()
                .map(|(n, ty, pk)| {
                    let mut c = ColumnDefinition::new(*n, *ty);
                    c.is_primary_key = *pk;
                    c.is_nullable = !pk;
                    c
                })
                .collect(),
            ..Default::default()
        }
    }

    fn link(
        dialect: &dyn gogosql_sql::Dialect,
        child: &TableDefinition,
        parent: &TableDefinition,
    ) -> Result<(Vec<String>, Vec<ColumnDefinition>), String> {
        let mut pending = PendingTable::new(child, IdentifierRules::CASE_INSENSITIVE);
        let added = pending.add_foreign_key(dialect, parent)?;
        Ok((pending.statements, added))
    }

    #[test]
    fn the_link_goes_through_the_engine_generator() {
        let customers = table("customers", &[("id", "INT", true), ("name", "TEXT", false)]);
        let orders = table("orders", &[("id", "INT", true)]);
        let mysql = gogosql_provider_mysql::MySqlDialect::instance();
        let (statements, added) = link(mysql.as_ref(), &orders, &customers).unwrap();
        assert_eq!(
            added.len(),
            1,
            "the missing column is added: {statements:?}"
        );
        assert_eq!(added[0].name, "customers_id");
        let script = statements.join(";\n");
        assert!(script.contains("customers_id"), "{script}");
        assert!(script.to_uppercase().contains("FOREIGN KEY"), "{script}");
        // An existing column named after the key is reused.
        let orders = table(
            "orders",
            &[("id", "INT", true), ("customers_id", "INT", false)],
        );
        let (_, added) = link(mysql.as_ref(), &orders, &customers).unwrap();
        assert!(added.is_empty());
        // No primary key to point at: refused with the reason.
        let plain = table("plain", &[("a", "INT", false)]);
        let reason = link(mysql.as_ref(), &orders, &plain).unwrap_err();
        assert!(reason.contains("plain"), "{reason}");
    }

    #[test]
    fn engines_that_rebuild_still_get_a_script_or_a_reason() {
        let customers = table("customers", &[("id", "INTEGER", true)]);
        let orders = table("orders", &[("id", "INTEGER", true)]);
        for dialect in [
            gogosql_provider_sqlite::SqliteDialect::instance()
                as std::sync::Arc<dyn gogosql_sql::Dialect>,
            gogosql_provider_duckdb::DuckDbDialect::instance(),
        ] {
            match link(dialect.as_ref(), &orders, &customers) {
                Ok((statements, _)) => assert!(!statements.is_empty()),
                Err(reason) => assert!(!reason.is_empty()),
            }
        }
    }

    /// A rebuild engine: the second link from the same table keeps the first, because the
    /// table's whole script is written again from every change proposed on it.
    #[test]
    fn two_links_from_one_table_keep_both_keys_on_sqlite() {
        let sqlite = gogosql_provider_sqlite::SqliteDialect::instance();
        let customers = table("customers", &[("id", "INTEGER", true)]);
        let products = table("products", &[("id", "INTEGER", true)]);
        let orders = table("orders", &[("id", "INTEGER", true)]);
        let mut pending = PendingTable::new(&orders, IdentifierRules::CASE_INSENSITIVE);
        pending
            .add_foreign_key(sqlite.as_ref(), &customers)
            .unwrap();
        pending.add_foreign_key(sqlite.as_ref(), &products).unwrap();
        let mut column = ColumnDefinition::new("note", "TEXT");
        column.is_nullable = true;
        pending.add_column(sqlite.as_ref(), &column).unwrap();
        assert_eq!(pending.changes, 3);
        let script = super::pending_script(std::slice::from_ref(&pending));
        assert!(script.contains("fk_orders_customers"), "{script}");
        assert!(script.contains("fk_orders_products"), "{script}");
        assert!(script.contains("note"), "{script}");
        // The script runs and leaves both keys.
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE customers (id INTEGER PRIMARY KEY);
             CREATE TABLE products (id INTEGER PRIMARY KEY);
             CREATE TABLE orders (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
        db.execute_batch(&script).unwrap();
        let keys: Vec<String> = db
            .prepare("SELECT \"table\" FROM pragma_foreign_key_list('orders') ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(keys, ["customers", "products"]);
    }

    /// Two links to the same table (billing and shipping) get two columns and two key names.
    #[test]
    fn a_second_link_to_the_same_table_gets_its_own_column_and_name() {
        let mysql = gogosql_provider_mysql::MySqlDialect::instance();
        let customers = table("customers", &[("id", "INT", true)]);
        let orders = table("orders", &[("id", "INT", true)]);
        let mut pending = PendingTable::new(&orders, IdentifierRules::CASE_INSENSITIVE);
        let first = pending.add_foreign_key(mysql.as_ref(), &customers).unwrap();
        let second = pending.add_foreign_key(mysql.as_ref(), &customers).unwrap();
        assert_eq!(first[0].name, "customers_id");
        assert_eq!(second[0].name, "customers_id2");
        let names: Vec<&str> = pending
            .modified
            .foreign_keys
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, ["fk_orders_customers", "fk_orders_customers2"]);
    }
}
