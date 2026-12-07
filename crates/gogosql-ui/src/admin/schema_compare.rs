//! "Compare schemas": the tables, views, materialized views, procedures, functions, sequences
//! and triggers of a schema or database against those of another connection's (or the same
//! one's), each marked Identical, Different, Only in source or Only in target. An object selected
//! shows its source and target DDL side by side, line differences highlighted, and the statements
//! that bring the target in line; the checked objects of the kinds shown make the migration
//! script, applied to the target through [`super::apply_sql::ApplySql`].
//!
//! Tables are compared by the target engine's DDL generator: the source definition, its types
//! translated when the engines differ, is diffed against the target's with `generate_alter`, so
//! "Different" means exactly "the generator has statements to run". The other objects are
//! compared by their CREATE scripts (same engine only) and replaced by drop and create.
//!
//! The migration script is a list of statements, each a complete batch: it is never joined and
//! split again, since routine bodies (PostgreSQL `$$` bodies, SQL Server batches, MySQL compound
//! statements, Oracle PL/SQL blocks) contain semicolons. [`render_script`] writes it out per
//! dialect (`GO`, `/`, `DELIMITER`) only for display, the editor and files.

use super::apply_sql::ApplySql;
use super::explorer_menu::{collect_tables, open_query};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, GgsResult, MetadataNode, MetadataNodeKind,
    ScriptKind, TableDefinition,
};
use gogosql_data::Session;
use gogosql_data::admin::Engine;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Identical,
    Different,
    OnlySource,
    OnlyTarget,
}

impl Status {
    fn key(self) -> &'static str {
        match self {
            Self::Identical => "Compare_Identical",
            Self::Different => "Compare_Different",
            Self::OnlySource => "Compare_OnlySource",
            Self::OnlyTarget => "Compare_OnlyTarget",
        }
    }

    /// A stable name for machine-readable output (the MCP tool).
    pub fn code(self) -> &'static str {
        match self {
            Self::Identical => "identical",
            Self::Different => "different",
            Self::OnlySource => "onlyInSource",
            Self::OnlyTarget => "onlyInTarget",
        }
    }
}

/// One object compared: its DDL on each side and the statements that bring the target in line.
pub struct Row {
    pub kind: MetadataNodeKind,
    pub name: String,
    pub status: Status,
    pub source_ddl: String,
    pub target_ddl: String,
    /// Complete statements (batches), each run on its own; never joined with `;`.
    pub script: Vec<String>,
    /// Checked for the migration script.
    pub include: bool,
}

/// What the comparison leaves out or looks past: objects by name, and differences in the
/// definitions that are not worth a migration. Applied to the statuses and to the script alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareOptions {
    /// Name patterns left out of the comparison, separated by commas (`*` and `?` wildcards,
    /// case ignored): `tmp_*, audit_log`.
    pub exclude: String,
    pub ignore_whitespace: bool,
    pub ignore_comments: bool,
    pub ignore_case: bool,
    pub ignore_column_order: bool,
    pub ignore_collation: bool,
    pub ignore_permissions: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            exclude: String::new(),
            ignore_whitespace: true,
            ignore_comments: false,
            ignore_case: true,
            ignore_column_order: true,
            ignore_collation: false,
            ignore_permissions: false,
        }
    }
}

/// `*` and `?` wildcards, case ignored.
fn wildcard(pattern: &[char], text: &[char]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            wildcard(&pattern[1..], text) || (!text.is_empty() && wildcard(pattern, &text[1..]))
        }
        (Some('?'), Some(_)) => wildcard(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) => p == t && wildcard(&pattern[1..], &text[1..]),
        _ => false,
    }
}

/// The text without `--` and `/* */` comments; quoted text is kept as it is.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                out.push(c);
            }
            '-' if chars.peek() == Some(&'-') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for n in chars.by_ref() {
                    if last == '*' && n == '/' {
                        break;
                    }
                    last = n;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// The text without its `COLLATE name` clauses.
fn strip_collation(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        if word.eq_ignore_ascii_case("collate") {
            words.next();
        } else {
            out.push(word);
        }
    }
    out.join(" ")
}

/// Whether a statement grants, revokes or hands over ownership.
fn is_permission(statement: &str) -> bool {
    let head = statement.trim_start().to_ascii_uppercase();
    head.starts_with("GRANT ")
        || head.starts_with("REVOKE ")
        || head.starts_with("DENY ")
        || (head.starts_with("ALTER ") && head.contains(" OWNER TO "))
}

impl CompareOptions {
    /// Whether an object called `name` is left out.
    pub fn excludes(&self, name: &str) -> bool {
        let text: Vec<char> = name.to_lowercase().chars().collect();
        self.exclude
            .split([',', ';'])
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .any(|p| {
                let pattern: Vec<char> = p.to_lowercase().chars().collect();
                wildcard(&pattern, &text)
            })
    }

    /// A definition as compared: without the schema it was written in, and without what the
    /// options look past.
    pub fn normalize(&self, ddl: &str, schemas: &[&str]) -> String {
        let mut text = if self.ignore_comments {
            strip_comments(ddl)
        } else {
            ddl.to_string()
        };
        if self.ignore_permissions {
            text = text
                .split_inclusive('\n')
                .filter(|line| !is_permission(line))
                .collect();
        }
        if self.ignore_collation {
            text = strip_collation(&text);
        }
        for schema in schemas.iter().filter(|s| !s.is_empty()) {
            let schema = schema.to_ascii_lowercase();
            for quoted in [
                format!("\"{schema}\"."),
                format!("[{schema}]."),
                format!("`{schema}`."),
                format!("{schema}."),
            ] {
                // Found without case (ASCII, so byte offsets stay put); the rest keeps its case
                // unless case is ignored.
                while let Some(at) = text.to_ascii_lowercase().find(&quoted) {
                    text.replace_range(at..at + quoted.len(), "");
                }
            }
        }
        if self.ignore_case {
            text = text.to_lowercase();
        }
        if self.ignore_whitespace {
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            text.lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        }
    }

    /// Two expressions (a type, a default) the options make equal.
    fn same_expression(&self, left: &str, right: &str) -> bool {
        self.normalize(left, &[]) == self.normalize(right, &[])
    }

    /// Brings the wanted table's details to the target's where the options say the difference
    /// does not count, so the DDL generator writes nothing for it.
    fn equalize(&self, wanted: &mut TableDefinition, existing: &TableDefinition) {
        for column in &mut wanted.columns {
            let Some(there) = existing
                .columns
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(&column.name))
            else {
                continue;
            };
            if self.same_expression(&column.type_name, &there.type_name) {
                column.type_name = there.type_name.clone();
            }
            for (mine, theirs) in [
                (&mut column.default_expression, &there.default_expression),
                (&mut column.computed_expression, &there.computed_expression),
                (&mut column.engine_attributes, &there.engine_attributes),
            ] {
                if let (Some(a), Some(b)) = (mine.as_deref(), theirs.as_deref())
                    && self.same_expression(a, b)
                {
                    *mine = theirs.clone();
                }
            }
            if self.ignore_comments {
                column.comment = there.comment.clone();
            }
        }
    }

    /// Whether the columns both sides share come in a different order.
    fn column_order_differs(&self, wanted: &TableDefinition, existing: &TableDefinition) -> bool {
        if self.ignore_column_order {
            return false;
        }
        let shared = |of: &TableDefinition, other: &TableDefinition| -> Vec<String> {
            of.columns
                .iter()
                .filter(|c| {
                    other
                        .columns
                        .iter()
                        .any(|o| o.name.eq_ignore_ascii_case(&c.name))
                })
                .map(|c| c.name.to_lowercase())
                .collect()
        };
        shared(wanted, existing) != shared(existing, wanted)
    }

    /// The statements of a script, without grants when permissions are ignored.
    fn script(&self, statements: Vec<String>) -> Vec<String> {
        if self.ignore_permissions {
            statements
                .into_iter()
                .filter(|s| !is_permission(s))
                .collect()
        } else {
            statements
        }
    }
}

pub struct SchemaCompare {
    /// The source connection, and the schema (or database) compared on it.
    source_id: Option<uuid::Uuid>,
    source_container: String,
    /// The explorer node the dialog was opened on, with its session: used as the source while
    /// the source is still that connection and schema.
    node: Option<(uuid::Uuid, MetadataNode)>,
    options: CompareOptions,
    target: Option<uuid::Uuid>,
    target_container: String,
    include_drops: bool,
    hide_identical: bool,
    loading: Option<Pending<Vec<Row>>>,
    rows: Vec<Row>,
    selected: Option<usize>,
    error: Option<String>,
    /// A DDL script used as the source instead of the connection.
    source_file: Option<std::path::PathBuf>,
    file_dialog: Option<crate::file_dialogs::PendingDialog>,
    /// Statements of the file that are not CREATE TABLE / INDEX.
    file_skipped: usize,
    /// The object kinds listed and scripted (the type filter).
    kinds: Vec<MetadataNodeKind>,
    /// The source and target schema of the last comparison, ignored by the DDL diff.
    schemas: [String; 2],
    /// The side-by-side diff of the selected row, computed once per selection.
    diff: Option<(usize, Vec<DiffLine>)>,
    save_dialog: Option<crate::file_dialogs::PendingDialog>,
}

/// The kinds the type filter offers, with their labels.
const FILTER_KINDS: [(MetadataNodeKind, &str); 7] = [
    (MetadataNodeKind::Table, "Metadata_Tables"),
    (MetadataNodeKind::View, "Capability_Views"),
    (
        MetadataNodeKind::MaterializedView,
        "Capability_MaterializedViews",
    ),
    (MetadataNodeKind::Procedure, "Capability_StoredProcedures"),
    (MetadataNodeKind::Function, "Capability_Functions"),
    (MetadataNodeKind::Sequence, "Capability_Sequences"),
    (MetadataNodeKind::Trigger, "Capability_Triggers"),
];

/// The schema (or database) name an explorer node stands for.
fn container_name(node: &MetadataNode) -> String {
    match node.kind {
        MetadataNodeKind::Schema | MetadataNodeKind::Database => node.name.clone(),
        _ => node.schema_name.clone().unwrap_or_default(),
    }
}

impl SchemaCompare {
    /// Opened on an explorer node: its connection and schema are the source.
    pub fn new(source: Arc<Session>, node: MetadataNode) -> Self {
        let container = container_name(&node);
        let mut compare = Self::from_menu(Some(source.clone()));
        compare.source_container = container.clone();
        compare.target_container = container;
        compare.node = Some((source.id(), node));
        compare
    }

    /// Opened from the Database menu: source and target connection and schema are chosen in
    /// the dialog (both start on `session`, the connection in front).
    pub fn from_menu(session: Option<Arc<Session>>) -> Self {
        let id = session.as_ref().map(|s| s.id());
        Self {
            source_id: id,
            source_container: String::new(),
            node: None,
            options: CompareOptions::default(),
            target: id,
            target_container: String::new(),
            include_drops: false,
            hide_identical: true,
            loading: None,
            rows: Vec::new(),
            selected: None,
            error: None,
            source_file: None,
            file_dialog: None,
            file_skipped: 0,
            kinds: FILTER_KINDS.iter().map(|(k, _)| *k).collect(),
            schemas: Default::default(),
            diff: None,
            save_dialog: None,
        }
    }

    fn shown(&self, row: &Row) -> bool {
        self.kinds.contains(&row.kind) && !(self.hide_identical && row.status == Status::Identical)
    }

    /// Compares the tables of a DDL script with the target: the script is the source.
    fn compare_file(&mut self, state: &AppState, target: Arc<Session>, path: std::path::PathBuf) {
        let container = self.target_container.trim().to_string();
        let include_drops = self.include_drops;
        let options = self.options.clone();
        let descriptor = BackgroundTaskDescriptor::new("Admin_CompareSchemas")
            .category(BackgroundTaskCategory::Metadata)
            .owner(target.id().to_string());
        self.rows.clear();
        self.selected = None;
        self.diff = None;
        self.error = None;
        self.schemas = [String::new(), container.clone()];
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let read = gogosql_sql::ddl_reader::read(&text);
        self.file_skipped = read.skipped_statements;
        let source_defs = read.tables;
        self.loading = Some(state.spawn(descriptor, move |_, _| {
            let target_root = find_container(&target, &container)?;
            let target_defs = match target_root {
                Some(n) => definitions(&target, &collect_tables(&target, &n)?)?,
                None => Vec::new(),
            };
            // A script is written for the target's engine: no type translation.
            let engine = Engine::of(&target.provider().id());
            Ok(diff_with(
                target.dialect(),
                engine,
                &target,
                source_defs,
                target_defs,
                &container,
                include_drops,
                &options,
            ))
        }));
    }

    fn compare(&mut self, state: &AppState, source: Arc<Session>, target: Arc<Session>) {
        let source_container = self.source_container.trim().to_string();
        // The explorer node stands for the source while it still is that connection and schema.
        let node = self
            .node
            .as_ref()
            .filter(|(session, node)| {
                *session == source.id()
                    && container_name(node).eq_ignore_ascii_case(&source_container)
            })
            .map(|(_, node)| node.clone());
        let container = self.target_container.trim().to_string();
        let include_drops = self.include_drops;
        let options = self.options.clone();
        let descriptor = BackgroundTaskDescriptor::new("Admin_CompareSchemas")
            .category(BackgroundTaskCategory::Metadata)
            .owner(source.id().to_string());
        self.rows.clear();
        self.selected = None;
        self.diff = None;
        self.error = None;
        self.schemas = [source_container.clone(), container.clone()];
        self.loading = Some(state.spawn(descriptor, move |_, _| {
            let node = match node {
                Some(node) => node,
                None => find_container(&source, &source_container)?.ok_or_else(|| {
                    gogosql_abstractions::GgsError::other(tf(
                        "Compare_SchemaNotFound",
                        &[&source_container],
                    ))
                })?,
            };
            compare_live_with(
                &source,
                &node,
                &target,
                &container,
                include_drops,
                true,
                &options,
            )
        }));
    }
}

/// The comparison behind the document: the tables under `node` on the source against those of
/// `container` on the target (indexes, keys, constraints and columns through the target's DDL
/// generator). With `objects`, views, materialized views, procedures, functions, sequences and
/// triggers are compared too, by their CREATE scripts, when both sides are the same engine
/// (routine code is not translated between engines). A Template Method: the document and the
/// MCP tool supply only the inputs.
pub fn compare_live(
    source: &Session,
    node: &MetadataNode,
    target: &Session,
    container: &str,
    include_drops: bool,
    objects: bool,
) -> GgsResult<Vec<Row>> {
    compare_live_with(
        source,
        node,
        target,
        container,
        include_drops,
        objects,
        &CompareOptions::default(),
    )
}

/// [`compare_live`] with exclusion options.
pub fn compare_live_with(
    source: &Session,
    node: &MetadataNode,
    target: &Session,
    container: &str,
    include_drops: bool,
    objects: bool,
    options: &CompareOptions,
) -> GgsResult<Vec<Row>> {
    let kept = |nodes: Vec<MetadataNode>| -> Vec<MetadataNode> {
        nodes
            .into_iter()
            .filter(|n| !options.excludes(&n.name))
            .collect()
    };
    let source_defs = definitions(source, &kept(collect_tables(source, node)?))?;
    let target_root = find_container(target, container)?;
    let target_defs = match &target_root {
        Some(n) => definitions(target, &kept(collect_tables(target, n)?))?,
        None => Vec::new(),
    };
    let mut rows = diff(
        source,
        target,
        source_defs,
        target_defs,
        container,
        include_drops,
        options,
    );
    if objects && source.provider().id() == target.provider().id() {
        rows.extend(diff_objects(
            source,
            node,
            target,
            target_root.as_ref(),
            include_drops,
            options,
        )?);
        rows.sort_by_key(|a| (a.kind, a.name.to_lowercase()));
    }
    Ok(rows)
}

/// The kinds compared by script beside tables.
const SCRIPTED: [MetadataNodeKind; 6] = [
    MetadataNodeKind::View,
    MetadataNodeKind::MaterializedView,
    MetadataNodeKind::Procedure,
    MetadataNodeKind::Function,
    MetadataNodeKind::Sequence,
    MetadataNodeKind::Trigger,
];

/// The views, routines, sequences and triggers under a schema or database node.
fn collect_objects(session: &Session, node: &MetadataNode) -> GgsResult<Vec<MetadataNode>> {
    fn walk(
        session: &Session,
        node: &MetadataNode,
        depth: usize,
        out: &mut Vec<MetadataNode>,
    ) -> GgsResult<()> {
        if SCRIPTED.contains(&node.kind) {
            out.push(node.clone());
            return Ok(());
        }
        if depth > 3
            || !node.has_children
            || node.is_relation()
            || !matches!(
                node.kind,
                MetadataNodeKind::Folder | MetadataNodeKind::Schema | MetadataNodeKind::Database
            )
        {
            return Ok(());
        }
        for child in session.children(node)? {
            walk(session, &child, depth + 1, out)?;
        }
        Ok(())
    }
    let mut out = Vec::new();
    // An engine without schemas (SQLite) roots its tree in folders: the container is all of them.
    if node.kind == MetadataNodeKind::Folder && node.parent_id.is_none() {
        for root in session.roots()? {
            walk(session, &root, 0, &mut out)?;
        }
    } else {
        walk(session, node, 0, &mut out)?;
    }
    Ok(out)
}

/// The input arguments of a PostgreSQL identity argument list, lowercased: what tells overloads
/// apart. Procedures list IN explicitly and OUT parameters appear too, so both are dropped.
fn input_arguments(identity: &str) -> String {
    let inner = identity.trim();
    let inner = inner
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .unwrap_or(inner);
    let lower = inner.to_lowercase();
    let (mut depth, mut start, mut out) = (0usize, 0, String::with_capacity(lower.len()));
    let push = |arg: &str, out: &mut String| {
        let arg = arg.trim();
        if arg.is_empty() || arg.starts_with("out ") {
            return;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(arg.strip_prefix("in ").unwrap_or(arg));
    };
    for (i, c) in lower.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                push(&lower[start..i], &mut out);
                start = i + 1;
            }
            _ => {}
        }
    }
    push(&lower[start..], &mut out);
    out
}

/// The header of a PostgreSQL routine definition (`pg_get_functiondef`): the CREATE line with
/// every parameter (names, modes, defaults) and the RETURNS line, i.e. all that CREATE OR
/// REPLACE cannot change in place. Borrowed from the script, nothing is allocated.
fn routine_header(ddl: &str) -> &str {
    let mut end = 0;
    for line in ddl.split_inclusive('\n') {
        let head = line.trim_start().to_ascii_uppercase();
        if end > 0 && !head.starts_with("RETURNS") {
            break;
        }
        end += line.len();
    }
    &ddl[..end]
}

/// A script compared without layout, case or the schema it was written in.
fn normalized(ddl: &str, schemas: &[&str]) -> String {
    let mut text = ddl.to_lowercase();
    for schema in schemas.iter().filter(|s| !s.is_empty()) {
        let schema = schema.to_lowercase();
        for quoted in [
            format!("\"{schema}\"."),
            format!("[{schema}]."),
            format!("`{schema}`."),
            format!("{schema}."),
        ] {
            text = text.replace(&quoted, "");
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn diff_objects(
    source: &Session,
    node: &MetadataNode,
    target: &Session,
    target_root: Option<&MetadataNode>,
    include_drops: bool,
    options: &CompareOptions,
) -> GgsResult<Vec<Row>> {
    let kept = |nodes: Vec<MetadataNode>| -> Vec<MetadataNode> {
        nodes
            .into_iter()
            .filter(|n| !options.excludes(&n.name))
            .collect()
    };
    let left = kept(collect_objects(source, node)?);
    let right = match target_root {
        Some(n) => kept(collect_objects(target, n)?),
        None => Vec::new(),
    };
    let script = |s: &Session, n: &MetadataNode, kind| s.script(n, kind).ok().flatten();
    let dialect = target.dialect();
    let engine = Engine::of(&target.provider().id());
    // A PostgreSQL routine is identified by its arguments too (overloads): the tree's
    // annotation holds `pg_get_function_identity_arguments`.
    let signature = |n: &MetadataNode| -> Option<String> {
        (engine == Engine::PostgreSql
            && matches!(
                n.kind,
                MetadataNodeKind::Function | MetadataNodeKind::Procedure
            ))
        .then(|| n.annotation.clone().unwrap_or_default())
    };
    let label = |n: &MetadataNode| match signature(n) {
        Some(args) => format!("{}{args}", n.name),
        None => n.name.clone(),
    };
    // A PostgreSQL function and procedure share one namespace: a routine that changed kind is
    // the same object (its header differs, so it is dropped and created again).
    let same_name = |a: &MetadataNode, b: &MetadataNode| {
        (a.kind == b.kind || (signature(a).is_some() && signature(b).is_some()))
            && a.name.eq_ignore_ascii_case(&b.name)
    };
    let same = |a: &MetadataNode, b: &MetadataNode| {
        same_name(a, b)
            && signature(a).map(|s| input_arguments(&s))
                == signature(b).map(|s| input_arguments(&s))
    };
    // A routine whose signature changed: the only unmatched overload of its name on each side.
    let unmatched_left = |r: &MetadataNode| !left.iter().any(|l| same(l, r));
    let renamed = |l: &MetadataNode| -> Option<&MetadataNode> {
        signature(l)?;
        if right.iter().any(|r| same(l, r)) {
            return None;
        }
        let lonely_left = left
            .iter()
            .filter(|o| same_name(o, l) && !right.iter().any(|r| same(o, r)))
            .count()
            == 1;
        let mut candidates = right
            .iter()
            .filter(|r| same_name(l, r) && unmatched_left(r));
        let candidate = candidates.next()?;
        (lonely_left && candidates.next().is_none()).then_some(candidate)
    };
    let schemas = [
        container_schema(node),
        target_root.map_or("", container_schema),
    ];
    let split = |kind, ddl: &str| options.script(batches(engine, dialect.as_ref(), kind, ddl));
    // The source's CREATE, written for the target schema.
    let create = |kind, ddl: &str| {
        split(
            kind,
            &retarget(ddl, schemas[0], schemas[1], dialect.as_ref()),
        )
    };
    let mut rows = Vec::new();
    let mut paired: Vec<&MetadataNode> = Vec::new();
    for l in &left {
        let source_ddl = script(source, l, ScriptKind::Create).unwrap_or_default();
        let exact = right.iter().find(|r| same(l, r));
        match exact.or_else(|| renamed(l)) {
            None => rows.push(Row {
                kind: l.kind,
                name: label(l),
                status: Status::OnlySource,
                script: create(l.kind, &source_ddl),
                source_ddl,
                target_ddl: String::new(),
                include: true,
            }),
            Some(r) => {
                if exact.is_none() {
                    paired.push(r);
                }
                let target_ddl = script(target, r, ScriptKind::Create).unwrap_or_default();
                let identical = exact.is_some()
                    && options.normalize(&source_ddl, &schemas)
                        == options.normalize(&target_ddl, &schemas);
                let mut statements = Vec::new();
                if !identical {
                    // Same signature: PostgreSQL's CREATE OR REPLACE swaps the body in place
                    // (keeping grants and dependants); anything else is dropped first, or the
                    // new signature would only add an overload beside the old one.
                    // CREATE OR REPLACE also refuses a changed result (return type, OUT
                    // parameters) or renamed parameters, so a changed header drops first too.
                    let replace = exact.is_some()
                        && signature(l).is_some()
                        && normalized(routine_header(&source_ddl), &schemas)
                            == normalized(routine_header(&target_ddl), &schemas);
                    if !replace && let Some(drop) = script(target, r, ScriptKind::Drop) {
                        statements.extend(split(r.kind, &drop));
                    }
                    statements.extend(create(l.kind, &source_ddl));
                }
                rows.push(Row {
                    kind: l.kind,
                    name: label(l),
                    status: if identical {
                        Status::Identical
                    } else {
                        Status::Different
                    },
                    script: statements,
                    source_ddl,
                    target_ddl,
                    include: !identical,
                });
            }
        }
    }
    for r in right
        .iter()
        .filter(|r| unmatched_left(r) && !paired.iter().any(|p| std::ptr::eq(*p, *r)))
    {
        rows.push(Row {
            kind: r.kind,
            name: label(r),
            status: Status::OnlyTarget,
            source_ddl: String::new(),
            target_ddl: script(target, r, ScriptKind::Create).unwrap_or_default(),
            script: script(target, r, ScriptKind::Drop)
                .map(|d| split(r.kind, &d))
                .unwrap_or_default(),
            include: include_drops,
        });
    }
    Ok(rows)
}

/// The schema (or database) a container node stands for.
fn container_schema(node: &MetadataNode) -> &str {
    node.schema_name.as_deref().unwrap_or(&node.name)
}

/// Rewrites the schema qualifier `from` (bare or quoted, any case) into the quoted `to`, so a
/// script read from the source schema creates its object, and refers to its siblings, in the
/// target.
///
/// Which qualifiers name the schema is decided by [`gogosql_sql::name_resolver`]: literals and
/// comments are left alone, and a correlation name spelled like the schema (an alias, a CTE, a
/// derived table, in its scope or an enclosing one) keeps its references (`s.col`) untouched.
fn retarget(ddl: &str, from: &str, to: &str, dialect: &dyn gogosql_sql::Dialect) -> String {
    if from.is_empty() || to.is_empty() || from.eq_ignore_ascii_case(to) {
        return ddl.to_string();
    }
    let ranges =
        gogosql_sql::name_resolver::schema_references(ddl, Some(dialect.splitter_options()), from);
    if ranges.is_empty() {
        return ddl.to_string();
    }
    let replacement = dialect.quote_identifier(to);
    let mut out = String::with_capacity(ddl.len() + ranges.len() * replacement.len());
    let mut copied = 0;
    for range in ranges {
        out.push_str(&ddl[copied..range.start]);
        out.push_str(&replacement);
        copied = range.end;
    }
    out.push_str(&ddl[copied..]);
    out
}

/// Whether an Oracle statement is a PL/SQL unit, which keeps its final `;` and ends with `/`.
fn is_plsql(sql: &str) -> bool {
    let mut words = sql.split_whitespace().map(|w| w.to_ascii_uppercase());
    match words.next().as_deref() {
        Some("DECLARE" | "BEGIN") => true,
        Some("CREATE") => {
            let mut w = words.next();
            if w.as_deref() == Some("OR") {
                words.next();
                w = words.next();
            }
            if matches!(w.as_deref(), Some("EDITIONABLE" | "NONEDITIONABLE")) {
                w = words.next();
            }
            let w = w.unwrap_or_default();
            ["PROCEDURE", "FUNCTION", "TRIGGER", "PACKAGE", "TYPE"]
                .iter()
                .any(|k| w == *k || w.starts_with(&format!("{k}(")))
        }
        _ => false,
    }
}

/// Text cut at the lines that are exactly a batch separator (`GO`, `/`).
fn split_on_lines(text: &str, separator: impl Fn(&str) -> bool) -> Vec<String> {
    let mut chunks = vec![String::new()];
    for line in text.lines() {
        if separator(line.trim()) {
            chunks.push(String::new());
        } else if let Some(last) = chunks.last_mut() {
            last.push_str(line);
            last.push('\n');
        }
    }
    chunks
}

/// An object script as the statements to run one by one on `engine`: SQL Server batches (cut at
/// `GO`), Oracle units (cut at `/`, PL/SQL kept whole), MySQL routines whole (their body is one
/// compound statement), everything else split by the dialect's own rules, which know `$$` bodies.
pub fn batches(
    engine: Engine,
    dialect: &dyn gogosql_sql::Dialect,
    kind: MetadataNodeKind,
    ddl: &str,
) -> Vec<String> {
    let chunks = match engine {
        Engine::SqlServer => split_on_lines(ddl, |l| l.eq_ignore_ascii_case("go")),
        Engine::Oracle => split_on_lines(ddl, |l| l == "/"),
        _ => vec![ddl.to_string()],
    };
    let routine = matches!(
        kind,
        MetadataNodeKind::Procedure | MetadataNodeKind::Function | MetadataNodeKind::Trigger
    );
    let mut out = Vec::new();
    for chunk in &chunks {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        let whole = match engine {
            Engine::SqlServer => true,
            Engine::Oracle => is_plsql(chunk),
            Engine::MySql => routine && !chunk.to_ascii_uppercase().contains("DELIMITER"),
            _ => false,
        };
        if whole {
            out.push(chunk.to_string());
        } else {
            out.extend(
                dialect
                    .split(chunk)
                    .into_iter()
                    .map(|s| s.text)
                    .filter(|t| !t.trim().is_empty()),
            );
        }
    }
    out
}

/// Where a kind's statements go in the script: what others depend on first.
fn rank(kind: MetadataNodeKind) -> u8 {
    match kind {
        MetadataNodeKind::Sequence => 0,
        MetadataNodeKind::Table => 1,
        MetadataNodeKind::View => 2,
        MetadataNodeKind::MaterializedView => 3,
        MetadataNodeKind::Function => 4,
        MetadataNodeKind::Procedure => 5,
        MetadataNodeKind::Trigger => 6,
        _ => 7,
    }
}

/// The migration script of the chosen rows, in dependency order: drops of what is only in the
/// target first (dependants before what they depend on), then the rest (sequences, tables,
/// views, routines, triggers). Each entry is one statement or batch, to be run on its own.
pub fn sync_statements<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Vec<String> {
    let mut chosen: Vec<&Row> = rows
        .into_iter()
        .filter(|r| r.include && r.status != Status::Identical)
        .collect();
    chosen.sort_by_key(|r| {
        let drop = r.status == Status::OnlyTarget;
        (!drop, if drop { 7 - rank(r.kind) } else { rank(r.kind) })
    });
    chosen
        .iter()
        .flat_map(|r| r.script.iter().cloned())
        .collect()
}

/// The statements written out as a script `engine`'s tools run: `GO` after each SQL Server
/// batch, `/` after each Oracle PL/SQL unit, `;` elsewhere. For a file (`for_file`), MySQL
/// statements with `;` inside (routine bodies) are wrapped in `DELIMITER $$` … `DELIMITER ;`.
pub fn render_script(engine: Engine, statements: &[String], for_file: bool) -> String {
    let mut out = String::new();
    let mysql_delimiter = for_file
        && engine == Engine::MySql
        && statements
            .iter()
            .any(|s| s.trim().trim_end_matches(';').contains(';'));
    if mysql_delimiter {
        out.push_str("DELIMITER $$\n\n");
    }
    for statement in statements {
        let text = statement.trim();
        match engine {
            Engine::SqlServer => {
                out.push_str(text);
                out.push_str("\nGO\n\n");
            }
            Engine::Oracle if is_plsql(text) => {
                out.push_str(text);
                if !text.ends_with(';') {
                    out.push(';');
                }
                out.push_str("\n/\n\n");
            }
            _ => {
                out.push_str(text.trim_end_matches(';').trim_end());
                out.push_str(if mysql_delimiter { "$$\n\n" } else { ";\n\n" });
            }
        }
    }
    if mysql_delimiter {
        out.push_str("DELIMITER ;\n");
    }
    out
}

/// Runs the statements on `session` one at a time (no splitting), stopping at the first error,
/// which is returned with the statement that raised it.
pub fn apply_statements(
    session: &Session,
    statements: &[String],
    cancel: &gogosql_abstractions::CancellationToken,
) -> Result<(), String> {
    let request = gogosql_abstractions::ExecutionRequest {
        statements: super::apply_sql::prepared(session, statements),
        options: gogosql_abstractions::ExecutionOptions {
            max_rows: 500,
            command_timeout_seconds: 0,
            stop_on_error: true,
            ..Default::default()
        },
    };
    let mut failure = None;
    session
        .execute(
            &request,
            &gogosql_abstractions::NullTaskContext,
            cancel,
            &mut |r| {
                if let gogosql_abstractions::StatementResult::Error {
                    statement, error, ..
                } = r
                    && failure.is_none()
                {
                    failure = Some(format!("{}\n=> {error:?}", statement.text));
                }
            },
        )
        .map_err(|e| e.to_string())?;
    failure.map_or(Ok(()), Err)
}

/// One line of the side-by-side DDL view: the source line, the target line (`None` where the
/// other side has a line the diff aligns against nothing) and whether the two are the same.
type DiffLine = (Option<String>, Option<String>, bool);

/// A line diff of two scripts (longest common subsequence on lines compared without case,
/// layout or the given schema qualifiers), aligned for display side by side; a changed line
/// shows on both sides of the same row. Very long scripts fall back to pairing lines in order.
fn line_diff(left: &str, right: &str, schemas: &[&str]) -> Vec<DiffLine> {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();
    let ka: Vec<String> = a.iter().map(|l| normalized(l, schemas)).collect();
    let kb: Vec<String> = b.iter().map(|l| normalized(l, schemas)).collect();
    let (n, m) = (a.len(), b.len());
    let owned = |l: &&str| Some((*l).to_string());
    if n.saturating_mul(m) > 4_000_000 {
        return (0..n.max(m))
            .map(|i| {
                let same = ka.get(i).is_some() && ka.get(i) == kb.get(i);
                (a.get(i).and_then(owned), b.get(i).and_then(owned), same)
            })
            .collect();
    }
    // lcs[i][j]: common lines of a[i..] and b[j..].
    let width = m + 1;
    let mut lcs = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i * width + j] = if ka[i] == kb[j] {
                lcs[(i + 1) * width + j + 1] + 1
            } else {
                lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
            };
        }
    }
    let mut out = Vec::with_capacity(n.max(m));
    let (mut removed, mut added): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    let flush = |out: &mut Vec<DiffLine>, removed: &mut Vec<&str>, added: &mut Vec<&str>| {
        for k in 0..removed.len().max(added.len()) {
            out.push((
                removed.get(k).and_then(owned),
                added.get(k).and_then(owned),
                false,
            ));
        }
        removed.clear();
        added.clear();
    };
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && ka[i] == kb[j] {
            flush(&mut out, &mut removed, &mut added);
            out.push((Some(a[i].to_string()), Some(b[j].to_string()), true));
            i += 1;
            j += 1;
        } else if j == m || (i < n && lcs[(i + 1) * width + j] >= lcs[i * width + j + 1]) {
            removed.push(a[i]);
            i += 1;
        } else {
            added.push(b[j]);
            j += 1;
        }
    }
    flush(&mut out, &mut removed, &mut added);
    out
}

pub(crate) fn definitions(
    session: &Session,
    nodes: &[MetadataNode],
) -> GgsResult<Vec<TableDefinition>> {
    let mut v = Vec::new();
    for n in nodes {
        if let Some(d) = session.table_definition(n)? {
            v.push(d);
        }
    }
    Ok(v)
}

/// The schema or database called `name` on the target (the roots when no name is given).
pub fn find_container(session: &Session, name: &str) -> GgsResult<Option<MetadataNode>> {
    let roots = session.roots()?;
    if name.is_empty() {
        return Ok(roots.into_iter().next());
    }
    let mut queue: Vec<(MetadataNode, usize)> = roots.into_iter().map(|n| (n, 0)).collect();
    while let Some((n, depth)) = queue.pop() {
        if matches!(
            n.kind,
            MetadataNodeKind::Schema | MetadataNodeKind::Database
        ) && n.name.eq_ignore_ascii_case(name)
        {
            return Ok(Some(n));
        }
        if depth < 2
            && n.has_children
            && matches!(
                n.kind,
                MetadataNodeKind::Folder | MetadataNodeKind::Database
            )
        {
            for c in session.children(&n)? {
                queue.push((c, depth + 1));
            }
        }
    }
    Ok(None)
}

fn diff(
    source: &Session,
    target: &Session,
    source_defs: Vec<TableDefinition>,
    target_defs: Vec<TableDefinition>,
    container: &str,
    include_drops: bool,
    options: &CompareOptions,
) -> Vec<Row> {
    diff_with(
        source.dialect(),
        Engine::of(&source.provider().id()),
        target,
        source_defs,
        target_defs,
        container,
        include_drops,
        options,
    )
}

#[allow(clippy::too_many_arguments)]
fn diff_with(
    sd: Arc<dyn gogosql_sql::Dialect>,
    se: Engine,
    target: &Session,
    source_defs: Vec<TableDefinition>,
    target_defs: Vec<TableDefinition>,
    container: &str,
    include_drops: bool,
    options: &CompareOptions,
) -> Vec<Row> {
    let source_defs: Vec<TableDefinition> = source_defs
        .into_iter()
        .filter(|d| !options.excludes(&d.name))
        .collect();
    let target_defs: Vec<TableDefinition> = target_defs
        .into_iter()
        .filter(|d| !options.excludes(&d.name))
        .collect();
    let td = target.dialect();
    let te = Engine::of(&target.provider().id());
    let target_schema = target_defs
        .first()
        .and_then(|d| d.schema_name.clone())
        .or_else(|| (!container.is_empty()).then(|| container.to_string()));
    let mut rows = Vec::new();
    for s in &source_defs {
        let source_ddl = sd
            .ddl()
            .generate_create(sd.as_ref(), s)
            .statements
            .join(";\n");
        let found = target_defs
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&s.name));
        // The source as the target engine would write it, placed in the target schema.
        let mut wanted = s.clone();
        wanted.schema_name = found
            .map(|t| t.schema_name.clone())
            .unwrap_or_else(|| target_schema.clone());
        for c in &mut wanted.columns {
            c.type_name = gogosql_transfer::db_copy::map_type(&c.type_name, se, te);
        }
        match found {
            None => {
                wanted.foreign_keys.clear();
                for c in &mut wanted.columns {
                    c.original_name = None;
                }
                let script = td.ddl().generate_create(td.as_ref(), &wanted).statements;
                rows.push(Row {
                    kind: MetadataNodeKind::Table,
                    name: s.name.clone(),
                    status: Status::OnlySource,
                    source_ddl,
                    target_ddl: String::new(),
                    script,
                    include: true,
                });
            }
            Some(existing) => {
                wanted.name = existing.name.clone();
                for c in &mut wanted.columns {
                    c.original_name = existing
                        .columns
                        .iter()
                        .find(|x| x.name.eq_ignore_ascii_case(&c.name))
                        .map(|x| x.name.clone());
                    if let Some(o) = &c.original_name {
                        c.name = o.clone();
                    }
                }
                options.equalize(&mut wanted, existing);
                let reordered = options.column_order_differs(&wanted, existing);
                let mut original = existing.clone();
                for c in &mut original.columns {
                    c.original_name = Some(c.name.clone());
                }
                let target_ddl = td
                    .ddl()
                    .generate_create(td.as_ref(), existing)
                    .statements
                    .join(";\n");
                let script = td
                    .ddl()
                    .generate_alter(td.as_ref(), &original, &wanted)
                    .statements;
                // A different column order alone has no statement: the target keeps its order,
                // and the row says why it is not identical.
                let status = if script.is_empty() && !reordered {
                    Status::Identical
                } else {
                    Status::Different
                };
                let script = options.script(script);
                rows.push(Row {
                    kind: MetadataNodeKind::Table,
                    name: s.name.clone(),
                    status,
                    source_ddl,
                    target_ddl,
                    include: !script.is_empty(),
                    script,
                });
            }
        }
    }
    for t in &target_defs {
        if source_defs
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(&t.name))
        {
            continue;
        }
        let name = td.qualified_name(t.schema_name.as_deref(), &t.name);
        rows.push(Row {
            kind: MetadataNodeKind::Table,
            name: t.name.clone(),
            status: Status::OnlyTarget,
            source_ddl: String::new(),
            target_ddl: td
                .ddl()
                .generate_create(td.as_ref(), t)
                .statements
                .join(";\n"),
            script: vec![format!("DROP TABLE {name}")],
            include: include_drops,
        });
    }
    rows.sort_by_key(|a| a.name.to_lowercase());
    rows
}

impl Overlay for SchemaCompare {
    fn width(&self) -> f32 {
        980.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        match take_finished(&mut self.loading) {
            Some(Ok(rows)) => self.rows = rows,
            Some(Err(e)) => self.error = Some(e.to_string()),
            None => {}
        }
        let sessions = state.sessions();
        let target = self
            .target
            .and_then(|id| sessions.iter().find(|s| s.id() == id).cloned());
        let source = self
            .source_id
            .and_then(|id| sessions.iter().find(|s| s.id() == id).cloned());
        ui.label(
            RichText::new(t("Admin_CompareSchemas"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        if let Some(dialog) = &self.file_dialog
            && let Some(answer) = dialog.poll()
        {
            self.file_dialog = None;
            if answer.is_some() {
                self.source_file = answer;
            }
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}:", t("Compare_Source"))).color(p.muted));
            let mut from_file = self.source_file.is_some();
            if ui
                .radio_value(&mut from_file, false, t("Compare_SourceConnection"))
                .clicked()
            {
                self.source_file = None;
            }
            ui.add_enabled_ui(!from_file, |ui| {
                let named = egui::ComboBox::from_id_salt("compare_source")
                    .selected_text(
                        source
                            .as_ref()
                            .map(|s| crate::workspace::connection_name(s.descriptor()))
                            .unwrap_or_else(|| t("Compare_ChooseSource")),
                    )
                    .show_ui(ui, |ui| {
                        for s in &sessions {
                            if ui
                                .selectable_label(
                                    Some(s.id()) == self.source_id,
                                    crate::workspace::connection_name(s.descriptor()),
                                )
                                .clicked()
                            {
                                self.source_id = Some(s.id());
                            }
                        }
                    });
                crate::widgets::name_combo(&named.response, &t("Compare_Source"));
                let label = ui.label(t("Compare_SourceSchema"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.source_container)
                        .desired_width(140.0)
                        .hint_text(t("Compare_DefaultSchema")),
                )
                .labelled_by(label.id);
            });
            let file_label = self
                .source_file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| t("Compare_SourceFile"));
            if ui.radio(from_file, file_label).clicked() {
                self.file_dialog = Some(crate::file_dialogs::open_file(
                    ui.ctx(),
                    crate::file_dialogs::DialogPurpose::Other("compare_ddl".into()),
                    t("Compare_SourceFile"),
                    vec![("SQL".into(), vec!["sql".into(), "ddl".into(), "txt".into()])],
                ));
            }
        });
        if self.source_file.is_some() && self.file_skipped > 0 {
            ui.label(
                RichText::new(tf("Compare_FileSkipped", &[&self.file_skipped]))
                    .size(12.0)
                    .color(p.muted),
            );
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(t("Transfer_Target"));
            let named = egui::ComboBox::from_id_salt("compare_target")
                .selected_text(
                    target
                        .as_ref()
                        .map(|s| crate::workspace::connection_name(s.descriptor()))
                        .unwrap_or_else(|| t("Transfer_ChooseTarget")),
                )
                .show_ui(ui, |ui| {
                    for s in &sessions {
                        if ui
                            .selectable_label(
                                Some(s.id()) == self.target,
                                &s.descriptor().display_name,
                            )
                            .clicked()
                        {
                            self.target = Some(s.id());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, &t("Transfer_Target"));
            let label = ui.label(t("Compare_TargetSchema"));
            ui.add(
                egui::TextEdit::singleline(&mut self.target_container)
                    .desired_width(160.0)
                    .hint_text(t("Compare_DefaultSchema")),
            )
            .labelled_by(label.id);
            ui.checkbox(&mut self.include_drops, t("Compare_IncludeDrops"));
            ui.checkbox(&mut self.hide_identical, t("Compare_HideIdentical"));
            if ui
                .add(
                    AccentButton::new(t("Compare_Run"))
                        .icon(icons::REFRESH)
                        .enabled(
                            target.is_some()
                                && (source.is_some() || self.source_file.is_some())
                                && self.loading.is_none(),
                        ),
                )
                .clicked()
                && let Some(target) = target.clone()
            {
                match (self.source_file.clone(), source.clone()) {
                    (Some(path), _) => self.compare_file(state, target, path),
                    (None, Some(source)) => self.compare(state, source, target),
                    (None, None) => {}
                }
            }
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        if self.loading.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Metadata_Loading"));
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("Compare_ObjectTypes")).color(p.muted));
            for (kind, key) in FILTER_KINDS {
                let mut on = self.kinds.contains(&kind);
                if ui.checkbox(&mut on, t(key)).changed() {
                    if on {
                        self.kinds.push(kind);
                    } else {
                        self.kinds.retain(|k| *k != kind);
                    }
                }
            }
        });
        self.options_ui(ui);
        if !self.rows.is_empty() {
            let counts = |s: Status| {
                self.rows
                    .iter()
                    .filter(|r| r.status == s && self.kinds.contains(&r.kind))
                    .count()
            };
            ui.label(
                RichText::new(format!(
                    "{} {} · {} {} · {} {} · {} {}",
                    counts(Status::Identical),
                    t(Status::Identical.key()),
                    counts(Status::Different),
                    t(Status::Different.key()),
                    counts(Status::OnlySource),
                    t(Status::OnlySource.key()),
                    counts(Status::OnlyTarget),
                    t(Status::OnlyTarget.key())
                ))
                .size(12.0)
                .color(p.muted),
            );
            let shown: Vec<bool> = self.rows.iter().map(|r| self.shown(r)).collect();
            egui::ScrollArea::vertical()
                .id_salt("compare_rows")
                .max_height(200.0)
                .show(ui, |ui| {
                    for (i, r) in self.rows.iter_mut().enumerate() {
                        if !shown[i] {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                r.status != Status::Identical,
                                egui::Checkbox::without_text(&mut r.include),
                            );
                            let color = match r.status {
                                Status::Identical => p.muted,
                                Status::Different => p.warning,
                                Status::OnlySource => p.success,
                                Status::OnlyTarget => p.danger,
                            };
                            ui.label(RichText::new(kind_label(r.kind)).color(p.muted).size(12.0));
                            if ui
                                .selectable_label(self.selected == Some(i), &r.name)
                                .clicked()
                            {
                                self.selected = Some(i);
                            }
                            ui.label(RichText::new(t(r.status.key())).color(color).size(12.0));
                        });
                    }
                });
            if let Some(i) = self.selected.filter(|i| shown.get(*i) == Some(&true))
                && let Some(r) = self.rows.get(i)
            {
                if self.diff.as_ref().is_none_or(|(at, _)| *at != i) {
                    let schemas = [self.schemas[0].as_str(), self.schemas[1].as_str()];
                    self.diff = Some((i, line_diff(&r.source_ddl, &r.target_ddl, &schemas)));
                }
                let engine = target
                    .as_ref()
                    .map_or(Engine::Generic, |s| Engine::of(&s.provider().id()));
                let script = render_script(engine, &r.script, false);
                if let Some((_, lines)) = &self.diff {
                    ddl_diff(ui, p, lines);
                }
                ui.label(RichText::new(t("Compare_Script")).size(12.0).color(p.muted));
                egui::ScrollArea::both()
                    .id_salt("compare_pane_script")
                    .max_height(140.0)
                    .show(ui, |ui| {
                        let mut shown: &str = &script;
                        ui.add(
                            egui::TextEdit::multiline(&mut shown)
                                .code_editor()
                                .desired_width(f32::INFINITY),
                        );
                    });
            }
        }
        if let Some(dialog) = &self.save_dialog
            && let Some(answer) = dialog.poll()
        {
            self.save_dialog = None;
            if let Some(path) = answer
                && let Some(target) = &target
            {
                let statements = sync_statements(self.rows.iter().filter(|r| self.shown_kind(r)));
                let engine = Engine::of(&target.provider().id());
                if let Err(e) = std::fs::write(&path, render_script(engine, &statements, true)) {
                    self.error = Some(e.to_string());
                }
            }
        }
        ui.add_space(8.0);
        let statements = sync_statements(self.rows.iter().filter(|r| self.shown_kind(r)));
        let engine = target
            .as_ref()
            .map_or(Engine::Generic, |s| Engine::of(&s.provider().id()));
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let ready = !statements.is_empty() && target.is_some();
                if ui
                    .add(
                        AccentButton::new(tf("Compare_Apply", &[&statements.len()])).enabled(ready),
                    )
                    .clicked()
                    && let Some(target) = &target
                {
                    let shown = render_script(engine, &statements, false);
                    state.send(
                        ApplySql::new(target.clone(), t("Compare_Script"), String::new())
                            .statements(shown, statements.clone())
                            .destructive()
                            .boxed(),
                    );
                }
                if ui
                    .add_enabled(ready, egui::Button::new(t("Query_OpenInEditor")))
                    .clicked()
                    && let Some(target) = &target
                {
                    let sql = render_script(engine, &statements, true);
                    state.send(open_query(target, t("Compare_Script"), sql, false));
                }
                if ui
                    .add_enabled(
                        ready && self.save_dialog.is_none(),
                        egui::Button::new(t("Compare_SaveScript")),
                    )
                    .clicked()
                {
                    self.save_dialog = Some(crate::file_dialogs::save_file(
                        ui.ctx(),
                        crate::file_dialogs::DialogPurpose::Other("compare_script".into()),
                        t("Compare_SaveScript"),
                        "migration.sql".into(),
                        vec![("SQL".into(), vec!["sql".into()])],
                    ));
                }
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

impl SchemaCompare {
    /// The exclusion options; they take effect at the next Compare.
    fn options_ui(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("Compare_Ignore")).color(p.muted));
            let o = &mut self.options;
            ui.checkbox(&mut o.ignore_whitespace, t("Compare_IgnoreWhitespace"));
            ui.checkbox(&mut o.ignore_comments, t("Compare_IgnoreComments"));
            ui.checkbox(&mut o.ignore_case, t("Compare_IgnoreCase"));
            ui.checkbox(&mut o.ignore_column_order, t("Compare_IgnoreColumnOrder"));
            ui.checkbox(&mut o.ignore_collation, t("Compare_IgnoreCollation"));
            ui.checkbox(&mut o.ignore_permissions, t("Compare_IgnorePermissions"));
        });
        ui.horizontal(|ui| {
            let label = ui.label(RichText::new(t("Compare_Exclude")).color(p.muted));
            ui.add(
                egui::TextEdit::singleline(&mut self.options.exclude)
                    .desired_width(320.0)
                    .hint_text("tmp_*, audit_log"),
            )
            .labelled_by(label.id)
            .on_hover_text(t("Compare_ExcludeHint"));
        });
    }

    /// Whether a row's kind is in the type filter (what the script is made of).
    fn shown_kind(&self, row: &Row) -> bool {
        self.kinds.contains(&row.kind)
    }
}

fn kind_label(kind: MetadataNodeKind) -> String {
    FILTER_KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, key)| t(key))
        .unwrap_or_default()
}

/// The source and target DDL side by side: lines only on one side, or changed, in the colour
/// of their side (source lines that go away, target lines that differ).
fn ddl_diff(ui: &mut Ui, p: &Palette, lines: &[DiffLine]) {
    ui.columns(2, |cols| {
        cols[0].label(RichText::new(t("Compare_Source")).size(12.0).color(p.muted));
        cols[1].label(
            RichText::new(t("Transfer_Target"))
                .size(12.0)
                .color(p.muted),
        );
    });
    egui::ScrollArea::both()
        .id_salt("compare_ddl_diff")
        .max_height(240.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let half = (ui.available_width() / 2.0 - 8.0).max(80.0);
            egui::Grid::new("compare_ddl_grid")
                .num_columns(2)
                .min_col_width(half)
                .max_col_width(half)
                .spacing([8.0, 0.0])
                .show(ui, |ui| {
                    for (left, right, same) in lines {
                        for (text, color) in [(left, p.danger), (right, p.success)] {
                            let line = RichText::new(text.as_deref().unwrap_or(""))
                                .monospace()
                                .size(12.0);
                            let line = if *same { line } else { line.color(color) };
                            ui.add(egui::Label::new(line).extend());
                        }
                        ui.end_row();
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_provider_postgresql::PostgreSqlDialect;

    #[test]
    fn exclusion_patterns_match_names_without_case() {
        let o = CompareOptions {
            exclude: "tmp_*, audit_log ;x?y".into(),
            ..Default::default()
        };
        assert!(o.excludes("TMP_orders"));
        assert!(o.excludes("audit_log"));
        assert!(o.excludes("xay"));
        assert!(!o.excludes("orders"));
        assert!(!o.excludes("audit_logs"));
        assert!(!CompareOptions::default().excludes("anything"));
    }

    #[test]
    fn definitions_are_normalized_as_the_options_say() {
        let a = "CREATE VIEW s.v AS\n  SELECT a -- the key\n  FROM t /* all */ ;\nGRANT SELECT ON s.v TO bob;";
        let b = "create view v as select a from t ;";
        let mut o = CompareOptions::default();
        assert_ne!(o.normalize(a, &["s"]), o.normalize(b, &["s"]));
        o.ignore_comments = true;
        o.ignore_permissions = true;
        assert_eq!(o.normalize(a, &["s"]), o.normalize(b, &["s"]));
        o.ignore_case = false;
        assert_ne!(o.normalize(a, &["s"]), o.normalize(b, &["s"]));
        let o = CompareOptions {
            ignore_whitespace: false,
            ..Default::default()
        };
        assert_ne!(o.normalize("select  1", &[]), o.normalize("select 1", &[]));
        // Quoted text keeps what looks like a comment.
        assert_eq!(strip_comments("select '--x' -- y"), "select '--x' ");
        let o = CompareOptions {
            ignore_collation: true,
            ..Default::default()
        };
        assert_eq!(
            o.normalize("name varchar(10) COLLATE \"C\" NOT NULL", &[]),
            o.normalize("name varchar(10) not null", &[])
        );
    }

    #[test]
    fn ignored_differences_write_no_statement() {
        use gogosql_abstractions::ColumnDefinition;
        let table = |columns: Vec<ColumnDefinition>| TableDefinition {
            name: "t".into(),
            columns,
            ..Default::default()
        };
        let existing = table(vec![
            ColumnDefinition::new("a", "varchar(10) COLLATE \"C\""),
            ColumnDefinition::new("b", "INTEGER"),
        ]);
        let mut wanted = table(vec![
            ColumnDefinition::new("b", "integer"),
            ColumnDefinition::new("a", "varchar(10)"),
        ]);
        let mut o = CompareOptions::default();
        o.equalize(&mut wanted, &existing);
        assert_eq!(wanted.columns[0].type_name, "INTEGER", "case is ignored");
        assert_eq!(
            wanted.columns[1].type_name, "varchar(10)",
            "collation counts"
        );
        assert!(!o.column_order_differs(&wanted, &existing));
        o.ignore_collation = true;
        o.ignore_column_order = false;
        o.equalize(&mut wanted, &existing);
        assert_eq!(wanted.columns[1].type_name, "varchar(10) COLLATE \"C\"");
        assert!(o.column_order_differs(&wanted, &existing));
        o.ignore_permissions = true;
        assert_eq!(
            o.script(vec![
                "GRANT SELECT ON t TO x".into(),
                "ALTER TABLE t ADD c int".into()
            ]),
            vec!["ALTER TABLE t ADD c int".to_string()]
        );
    }

    #[test]
    fn scripts_render_per_dialect() {
        let body = "CREATE PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END".to_string();
        let v = vec!["CREATE TABLE t (a int)".to_string(), body.clone()];
        let ms = render_script(Engine::SqlServer, &v, false);
        assert_eq!(ms.matches("\nGO\n").count(), 2);
        let my = render_script(Engine::MySql, &v, true);
        assert!(
            my.starts_with("DELIMITER $$") && my.contains("END$$") && my.ends_with("DELIMITER ;\n")
        );
        assert!(!render_script(Engine::MySql, &v, false).contains("DELIMITER"));
        let ora = vec![
            "CREATE TABLE t (a int)".to_string(),
            "CREATE OR REPLACE PROCEDURE p AS BEGIN NULL; END;".to_string(),
        ];
        let o = render_script(Engine::Oracle, &ora, true);
        assert!(o.contains("CREATE TABLE t (a int);\n") && o.contains("END;\n/\n"));
    }

    #[test]
    fn object_scripts_become_whole_batches() {
        let d = PostgreSqlDialect::instance();
        let pg = "CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql;\nCOMMENT ON FUNCTION f() IS 'x';";
        let b = batches(
            Engine::PostgreSql,
            d.as_ref(),
            MetadataNodeKind::Function,
            pg,
        );
        assert_eq!(b.len(), 2, "{b:?}");
        assert!(b[0].contains("RETURN 1; END $$"));
        let ms = "SET ANSI_NULLS ON\nGO\nCREATE PROCEDURE p AS\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND\ngo\n";
        let b = batches(
            Engine::SqlServer,
            d.as_ref(),
            MetadataNodeKind::Procedure,
            ms,
        );
        assert_eq!(b.len(), 2);
        assert!(b[1].contains("SELECT 1;\n  SELECT 2;"));
        let my = "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END";
        assert_eq!(
            batches(Engine::MySql, d.as_ref(), MetadataNodeKind::Procedure, my).len(),
            1
        );
        let ora = "CREATE OR REPLACE PROCEDURE p AS BEGIN NULL; END;\n/\n";
        assert_eq!(
            batches(Engine::Oracle, d.as_ref(), MetadataNodeKind::Procedure, ora),
            vec!["CREATE OR REPLACE PROCEDURE p AS BEGIN NULL; END;".to_string()]
        );
    }

    #[test]
    fn retarget_rewrites_only_the_schema_qualifier() {
        let d = PostgreSqlDialect::instance();
        let out = retarget(
            "CREATE VIEW \"A\".v AS SELECT q.x FROM a.t q JOIN data.t2 ON 1=1",
            "a",
            "b",
            d.as_ref(),
        );
        assert_eq!(
            out,
            "CREATE VIEW \"b\".v AS SELECT q.x FROM \"b\".t q JOIN data.t2 ON 1=1"
        );
    }

    #[test]
    fn retarget_leaves_an_alias_named_like_the_schema() {
        let d = PostgreSqlDialect::instance();
        let out = retarget(
            "CREATE VIEW a.v AS SELECT a.x, a.y FROM a.t a JOIN a.u ON a.id = u.id WHERE a.x > 0",
            "a",
            "b",
            d.as_ref(),
        );
        assert_eq!(
            out,
            "CREATE VIEW \"b\".v AS SELECT a.x, a.y FROM \"b\".t a JOIN \"b\".u ON a.id = u.id WHERE a.x > 0"
        );
        // Declared with AS, and in a comma-separated FROM list.
        let out = retarget(
            "SELECT a.n FROM x.t AS a, a.w WHERE a.n = 1",
            "a",
            "b",
            d.as_ref(),
        );
        assert_eq!(out, "SELECT a.n FROM x.t AS a, \"b\".w WHERE a.n = 1");
    }

    #[test]
    fn retarget_rewrites_calls_types_and_bodies_but_not_literals() {
        let d = PostgreSqlDialect::instance();
        let out = retarget(
            "CREATE FUNCTION a.f(p a.money_t) RETURNS SETOF a.t LANGUAGE sql AS $$\n\
             SELECT a.g(p::a.money_t), 'a.t' FROM a.t a WHERE a.k = 1 -- a.t\n$$",
            "a",
            "b",
            d.as_ref(),
        );
        assert_eq!(
            out,
            "CREATE FUNCTION \"b\".f(p \"b\".money_t) RETURNS SETOF \"b\".t LANGUAGE sql AS $$\n\
             SELECT a.g(p::\"b\".money_t), 'a.t' FROM \"b\".t a WHERE a.k = 1 -- a.t\n$$"
        );
        // Without the alias, a call is the schema's routine.
        let out = retarget("SELECT a.g(1) FROM a.t q", "a", "b", d.as_ref());
        assert_eq!(out, "SELECT \"b\".g(1) FROM \"b\".t q");
        // Triggers and indexes name their table after ON; a join's ON names columns.
        let out = retarget(
            "CREATE TRIGGER tr AFTER INSERT ON a.t FOR EACH ROW EXECUTE FUNCTION a.f()",
            "a",
            "b",
            d.as_ref(),
        );
        assert_eq!(
            out,
            "CREATE TRIGGER tr AFTER INSERT ON \"b\".t FOR EACH ROW EXECUTE FUNCTION \"b\".f()"
        );
    }

    #[test]
    fn retarget_handles_sql_server_brackets_and_exec() {
        let d = gogosql_provider_sqlserver::SqlServerDialect::instance();
        let out = retarget(
            "CREATE PROCEDURE [a].[p] AS\nBEGIN\n  EXEC a.q;\n  SELECT a.x FROM [a].[t] a;\nEND",
            "a",
            "b",
            d.as_ref(),
        );
        assert_eq!(
            out,
            "CREATE PROCEDURE [b].[p] AS\nBEGIN\n  EXEC [b].q;\n  SELECT a.x FROM [b].[t] a;\nEND"
        );
    }

    fn pg_retarget(sql: &str) -> String {
        retarget(sql, "a", "b", PostgreSqlDialect::instance().as_ref())
    }

    #[test]
    fn retarget_alias_named_like_the_schema_in_a_nested_subquery() {
        assert_eq!(
            pg_retarget(
                "SELECT a.f(t.x) FROM a.t t WHERE EXISTS (SELECT 1 FROM x.u a WHERE a.g(1) > 0)"
            ),
            "SELECT \"b\".f(t.x) FROM \"b\".t t WHERE EXISTS (SELECT 1 FROM x.u a WHERE a.g(1) > 0)"
        );
    }

    #[test]
    fn retarget_correlated_subquery_sees_the_outer_alias() {
        assert_eq!(
            pg_retarget(
                "SELECT * FROM x.t a WHERE EXISTS (SELECT 1 FROM a.u u WHERE u.id = a.id AND a.f(1) = 1)"
            ),
            "SELECT * FROM x.t a WHERE EXISTS (SELECT 1 FROM \"b\".u u WHERE u.id = a.id AND a.f(1) = 1)"
        );
    }

    #[test]
    fn retarget_cte_named_like_the_schema() {
        assert_eq!(
            pg_retarget("WITH a AS (SELECT * FROM a.t) SELECT a.x, a.f(1) FROM a"),
            "WITH a AS (SELECT * FROM \"b\".t) SELECT a.x, a.f(1) FROM a"
        );
        assert_eq!(
            pg_retarget("WITH a (x) AS (SELECT 1) SELECT a.g(x) FROM a"),
            "WITH a (x) AS (SELECT 1) SELECT a.g(x) FROM a"
        );
    }

    #[test]
    fn retarget_oracle_alias_without_as() {
        let d = PostgreSqlDialect::instance();
        assert_eq!(
            retarget(
                "SELECT a.x, a.f(1) FROM a.t a WHERE a.y IN (SELECT a.z FROM a.u)",
                "a",
                "b",
                d.as_ref()
            ),
            "SELECT a.x, a.f(1) FROM \"b\".t a WHERE a.y IN (SELECT a.z FROM \"b\".u)"
        );
    }

    #[test]
    fn retarget_sql_server_update_alias_from() {
        let d = gogosql_provider_sqlserver::SqlServerDialect::instance();
        assert_eq!(
            retarget(
                "UPDATE a SET a.x = a.f(1) FROM a.t a JOIN a.u u ON u.id = a.id",
                "a",
                "b",
                d.as_ref()
            ),
            "UPDATE a SET a.x = a.f(1) FROM [b].t a JOIN [b].u u ON u.id = a.id"
        );
        assert_eq!(
            retarget("UPDATE s SET s.x = a.f(1) FROM a.t s", "a", "b", d.as_ref()),
            "UPDATE s SET s.x = [b].f(1) FROM [b].t s"
        );
    }

    #[test]
    fn retarget_derived_table_alias() {
        assert_eq!(
            pg_retarget("SELECT a.x, a.f(a.y) FROM (SELECT x, y FROM a.t) a"),
            "SELECT a.x, a.f(a.y) FROM (SELECT x, y FROM \"b\".t) a"
        );
    }

    #[test]
    fn retarget_function_call_next_to_alias_column() {
        assert_eq!(
            pg_retarget("SELECT q.x, a.f(q.x), a.g(1) FROM a.t q, LATERAL a.h(q.x) h"),
            "SELECT q.x, \"b\".f(q.x), \"b\".g(1) FROM \"b\".t q, LATERAL \"b\".h(q.x) h"
        );
    }

    #[test]
    fn retarget_quoted_identifiers() {
        assert_eq!(
            pg_retarget("SELECT \"A\".f(1), q.x FROM \"a\".\"t\" q"),
            "SELECT \"b\".f(1), q.x FROM \"b\".\"t\" q"
        );
        assert_eq!(
            pg_retarget("SELECT \"a\".x, \"a\".f(1) FROM s.t \"a\""),
            "SELECT \"a\".x, \"a\".f(1) FROM s.t \"a\""
        );
        let d = gogosql_provider_sqlserver::SqlServerDialect::instance();
        assert_eq!(
            retarget("SELECT [a].[f](1) FROM [a].[t] [x]", "a", "b", d.as_ref()),
            "SELECT [b].[f](1) FROM [b].[t] [x]"
        );
    }

    #[test]
    fn retarget_types_sequences_and_plsql_bodies() {
        let d = PostgreSqlDialect::instance();
        assert_eq!(
            retarget(
                "CREATE PROCEDURE a.p IS v a.t.c%TYPE; BEGIN SELECT a.seq.NEXTVAL INTO v FROM dual; a.q(v); END;",
                "a",
                "b",
                d.as_ref()
            ),
            "CREATE PROCEDURE \"b\".p IS v \"b\".t.c%TYPE; BEGIN SELECT \"b\".seq.NEXTVAL INTO v FROM dual; \"b\".q(v); END;"
        );
    }

    #[test]
    fn input_arguments_ignore_modes_and_out_parameters() {
        assert_eq!(input_arguments("(IN x integer)"), "x integer");
        assert_eq!(
            input_arguments("(x numeric(10,2), OUT lo integer, INOUT y text)"),
            "x numeric(10,2), inout y text"
        );
        assert_eq!(input_arguments("()"), "");
    }

    #[test]
    fn routine_header_stops_at_the_body() {
        let ddl = "CREATE OR REPLACE FUNCTION s.f(x integer)\n RETURNS integer\n LANGUAGE sql\nAS $$ SELECT 1 $$";
        assert_eq!(
            routine_header(ddl),
            "CREATE OR REPLACE FUNCTION s.f(x integer)\n RETURNS integer\n"
        );
    }

    #[test]
    fn line_diff_aligns_changes() {
        let lines = line_diff("a\nb\nc", "a\nB2\nc\nd", &[]);
        let same: Vec<bool> = lines.iter().map(|l| l.2).collect();
        assert_eq!(same, [true, false, true, false]);
        assert_eq!(lines[1].0.as_deref(), Some("b"));
        assert_eq!(lines[1].1.as_deref(), Some("B2"));
        assert_eq!(lines[3].0, None);
    }
}
