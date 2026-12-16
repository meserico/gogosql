//! The visual query builder:
//! tables as boxes on a canvas, joined by dragging a column onto a column of another box; the
//! columns ticked in the boxes become the grid of outputs, where each can be renamed,
//! aggregated, sorted and filtered. The SQL is written live by `gogosql_sql::query_writer` in
//! the connection's own dialect, and opened in an editor, run there, or wrapped in a CREATE VIEW.
//!
//! **Builder** pattern (GoF): [`QueryDesign`] is assembled step by step by the user and turned
//! into a [`SelectQuery`] by [`QueryDesign::to_query`]; the query writer is the director that
//! spells it in SQL.

use super::canvas::{self, Canvas};
use super::{Document, DocumentId};
use crate::commands::EditorRequest;
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Margin, Pos2, Rect, RichText, Sense, Stroke, Ui,
    Vec2, pos2, vec2,
};
use gogosql_abstractions::{
    AggregateFunction, BackgroundTaskCategory, BackgroundTaskDescriptor, FilterOperator, JoinKind,
    MetadataNode, MetadataNodeKind, QueryFilter, QueryHaving, QueryJoin, QueryJoinCondition,
    QueryProjection, QuerySort, QuerySource, QueryUnion, QueryValueKind, SelectQuery, SetOperator,
    TableDefinition,
};
use gogosql_data::Session;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// How an output is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    #[default]
    None,
    Ascending,
    Descending,
}

impl SortDirection {
    pub const ALL: [Self; 3] = [Self::None, Self::Ascending, Self::Descending];
    fn label(self) -> String {
        match self {
            Self::None => "—".into(),
            Self::Ascending => t("Enum_QuerySortDirection_Ascending").to_string(),
            Self::Descending => t("Enum_QuerySortDirection_Descending").to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoxColumn {
    pub name: String,
    pub type_name: String,
    pub is_key: bool,
}

/// One table on the canvas.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryTable {
    pub node: MetadataNode,
    pub alias: String,
    pub columns: Vec<BoxColumn>,
    /// False when the definition could not be read: the box still works, as `*`.
    pub has_columns: bool,
    pub position: Pos2,
    /// How far the box's column list is scrolled, in rows (the wheel over a box scrolls it
    /// when it has more than [`MAX_ROWS`] columns).
    pub scroll: f32,
}

impl QueryTable {
    /// The first column row shown.
    pub fn first_row(&self) -> usize {
        self.scroll.max(0.0) as usize
    }

    /// The column rows shown: (index in `columns`, position in the box).
    pub fn shown_columns(&self) -> impl Iterator<Item = (usize, usize, &BoxColumn)> {
        let first = self.first_row();
        self.columns
            .iter()
            .enumerate()
            .skip(first)
            .take(MAX_ROWS)
            .map(move |(i, c)| (i, i - first, c))
    }

    /// Scrolls the column list by `rows` (positive: down), kept within the columns.
    pub fn scroll_by(&mut self, rows: f32) {
        let last = self.columns.len().saturating_sub(MAX_ROWS) as f32;
        self.scroll = (self.scroll + rows).clamp(0.0, last);
    }

    /// The height a join line meets the box at for `column`, in box units from its top: the
    /// row's middle when shown, the header's bottom or the box's bottom when scrolled out.
    fn column_y(&self, column: &str) -> Option<f32> {
        let index = self.columns.iter().position(|c| c.name == column)?;
        let first = self.first_row();
        Some(if index < first {
            HEADER
        } else if index >= first + MAX_ROWS {
            box_rect(self).height()
        } else {
            HEADER + ((index - first) as f32 + 0.5) * ROW
        })
    }

    fn source(&self) -> QuerySource {
        QuerySource {
            name: self.node.name.clone(),
            schema_name: self.node.schema_name.clone(),
            catalog_name: None,
            alias: self.alias.clone(),
        }
    }
}

/// A line drawn between two columns: the left one was dragged onto the right one.
#[derive(Debug, Clone, PartialEq)]
pub struct DesignJoin {
    pub left_alias: String,
    pub left_column: String,
    pub right_alias: String,
    pub right_column: String,
    pub kind: JoinKind,
}

impl DesignJoin {
    fn touches(&self, alias: &str) -> bool {
        self.left_alias == alias || self.right_alias == alias
    }

    /// (near, far): the side on another table, and the side on `joined`.
    fn sides(&self, joined: &str) -> ((&str, &str), (&str, &str)) {
        let left = (self.left_alias.as_str(), self.left_column.as_str());
        let right = (self.right_alias.as_str(), self.right_column.as_str());
        if self.right_alias == joined {
            (left, right)
        } else {
            (right, left)
        }
    }
}

/// One row of the grid: a ticked column and what the query does with it.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub alias: String,
    pub column: String,
    pub output_alias: String,
    pub aggregate: AggregateFunction,
    pub sort: SortDirection,
    pub sort_priority: u32,
    pub shown: bool,
    pub has_filter: bool,
    pub operator: FilterOperator,
    pub value: String,
    pub value_kind: QueryValueKind,
    pub is_or: bool,
}

impl Output {
    pub fn new(alias: &str, column: &str) -> Self {
        Self {
            alias: alias.into(),
            column: column.into(),
            output_alias: String::new(),
            aggregate: AggregateFunction::None,
            sort: SortDirection::None,
            sort_priority: 0,
            shown: true,
            has_filter: false,
            operator: FilterOperator::Equals,
            value: String::new(),
            value_kind: QueryValueKind::Text,
            is_or: false,
        }
    }
}

/// A HAVING condition: an aggregate of a column compared with a value.
#[derive(Debug, Clone, PartialEq)]
pub struct HavingRow {
    pub aggregate: AggregateFunction,
    /// `alias.column`; empty column means `COUNT(*)`.
    pub alias: String,
    pub column: String,
    pub operator: FilterOperator,
    pub value: String,
    pub value_kind: QueryValueKind,
    pub is_or: bool,
}

/// A further SELECT combined with the designed one, kept as SQL the user typed or loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct UnionPart {
    pub operator: SetOperator,
    pub sql: String,
}

/// The whole design.
#[derive(Debug, Clone, Default)]
pub struct QueryDesign {
    pub having: Vec<HavingRow>,
    pub unions: Vec<UnionPart>,
    pub tables: Vec<QueryTable>,
    pub joins: Vec<DesignJoin>,
    pub outputs: Vec<Output>,
    pub is_distinct: bool,
    pub has_row_limit: bool,
    pub row_limit: u32,
    alias_counter: usize,
    /// Bumped by `clear`: the aliases start over, so widget ids are salted with it to keep a
    /// new `t1` from inheriting the drag or hover state of the box that had the name before.
    pub generation: u64,
}

impl QueryDesign {
    pub fn new() -> Self {
        Self {
            has_row_limit: true,
            row_limit: 200,
            ..Default::default()
        }
    }

    pub fn add_table(
        &mut self,
        node: MetadataNode,
        definition: Option<&TableDefinition>,
    ) -> String {
        self.alias_counter += 1;
        let mut alias = format!("t{}", self.alias_counter);
        while self.table(&alias).is_some() {
            self.alias_counter += 1;
            alias = format!("t{}", self.alias_counter);
        }
        self.add_table_as(node, definition, alias)
    }

    /// Adds a box under a given alias (a design read back from SQL keeps the statement's own).
    pub fn add_table_as(
        &mut self,
        node: MetadataNode,
        definition: Option<&TableDefinition>,
        alias: String,
    ) -> String {
        let columns: Vec<BoxColumn> = definition
            .map(|d| {
                d.columns
                    .iter()
                    .map(|c| BoxColumn {
                        name: c.name.clone(),
                        type_name: c.type_name.clone(),
                        is_key: c.is_primary_key,
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The boxes are laid out in a row as they arrive; the user drags them wherever they want.
        let position = canvas::grid_position(self.tables.len(), 4, vec2(236.0, 260.0));
        self.tables.push(QueryTable {
            node,
            alias: alias.clone(),
            has_columns: !columns.is_empty(),
            columns,
            position,
            scroll: 0.0,
        });
        alias
    }

    pub fn table(&self, alias: &str) -> Option<&QueryTable> {
        self.tables.iter().find(|t| t.alias == alias)
    }

    /// Joins two columns of different boxes, once.
    pub fn add_join(&mut self, left: (&str, &str), right: (&str, &str)) -> bool {
        // A table joined to itself through the same box is a cross join written the long way.
        if left.0 == right.0 {
            return false;
        }
        let same = |j: &DesignJoin, a: (&str, &str), b: (&str, &str)| {
            j.left_alias == a.0
                && j.left_column == a.1
                && j.right_alias == b.0
                && j.right_column == b.1
        };
        if self
            .joins
            .iter()
            .any(|j| same(j, left, right) || same(j, right, left))
        {
            return false;
        }
        self.joins.push(DesignJoin {
            left_alias: left.0.into(),
            left_column: left.1.into(),
            right_alias: right.0.into(),
            right_column: right.1.into(),
            kind: JoinKind::Inner,
        });
        true
    }

    /// Everything referring to the box goes with it: a join or an output naming an alias the
    /// statement no longer declares would make the SQL unwritable.
    pub fn remove_table(&mut self, alias: &str) {
        self.joins.retain(|j| !j.touches(alias));
        self.outputs.retain(|o| o.alias != alias);
        // A HAVING over one of the box's columns goes too (COUNT(*), on no column, stays).
        self.having
            .retain(|h| h.column.is_empty() || h.alias != alias);
        self.tables.retain(|t| t.alias != alias);
    }

    pub fn clear(&mut self) {
        self.tables.clear();
        self.joins.clear();
        self.outputs.clear();
        self.having.clear();
        self.unions.clear();
        self.alias_counter = 0;
        self.generation += 1;
    }

    pub fn is_selected(&self, alias: &str, column: &str) -> bool {
        self.outputs
            .iter()
            .any(|o| o.alias == alias && o.column == column)
    }

    /// Ticking a column in its box adds it to the grid; unticking takes it away, so the box
    /// and the grid can never disagree about what the query returns.
    pub fn toggle_column(&mut self, alias: &str, column: &str) {
        if let Some(index) = self
            .outputs
            .iter()
            .position(|o| o.alias == alias && o.column == column)
        {
            self.outputs.remove(index);
        } else {
            self.outputs.push(Output::new(alias, column));
        }
    }

    pub fn move_output(&mut self, index: usize, up: bool) {
        let target = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(target) = target.filter(|t| *t < self.outputs.len()) {
            self.outputs.swap(index, target);
        }
    }

    /// A sort just switched on goes after the sorts already there.
    pub fn set_sort(&mut self, index: usize, sort: SortDirection) {
        let next = self
            .outputs
            .iter()
            .map(|o| o.sort_priority)
            .max()
            .unwrap_or(0)
            + 1;
        if let Some(output) = self.outputs.get_mut(index) {
            if output.sort == SortDirection::None && sort != SortDirection::None {
                output.sort_priority = next;
            }
            output.sort = sort;
        }
    }

    /// The query a view saved from the design stores: the preview's row limit is left out (it
    /// would cap the view for good), and so are the sorts, since a view has no order and SQL
    /// Server refuses an ORDER BY in one.
    pub fn view_query(&self, dialect: &dyn gogosql_sql::Dialect) -> SelectQuery {
        let mut query = self.to_query(dialect);
        query.row_limit = None;
        query.sorts.clear();
        query
    }

    /// The CREATE VIEW for the design, in `dialect`, in the schema of its first table; `None`
    /// while the design cannot be written.
    pub fn create_view(&self, dialect: &dyn gogosql_sql::Dialect, name: &str) -> Option<String> {
        let body = gogosql_sql::query_writer::try_write(dialect, &self.view_query(dialect)).ok()?;
        let schema = self.tables.first().and_then(|t| t.node.schema_name.clone());
        Some(dialect.write_create_view(schema.as_deref(), name, &body))
    }

    /// The design as a query; the SQL of its union parts is read with `dialect`'s rules.
    pub fn to_query(&self, dialect: &dyn gogosql_sql::Dialect) -> SelectQuery {
        let Some(first) = self.tables.first() else {
            return SelectQuery::default();
        };
        let mut joins = Vec::new();
        let mut placed: Vec<&str> = vec![first.alias.as_str()];
        for table in self.tables.iter().skip(1) {
            let alias = table.alias.as_str();
            // Every line between this table and one already placed is part of the join: the second
            // column of a composite key, or a table joined to two earlier ones.
            let connecting: Vec<&DesignJoin> = self
                .joins
                .iter()
                .filter(|j| {
                    j.touches(alias)
                        && placed
                            .iter()
                            .any(|earlier| *earlier != alias && j.touches(earlier))
                })
                .collect();
            match connecting.split_first() {
                None => {
                    // Nothing connects this table yet: saying so in the statement is honest;
                    // leaving it out would quietly drop a table the user put on the canvas.
                    joins.push(QueryJoin {
                        kind: JoinKind::Cross,
                        source: table.source(),
                        left_alias: String::new(),
                        left_column: String::new(),
                        right_column: String::new(),
                        more_conditions: Vec::new(),
                    });
                }
                Some((first_join, more)) => {
                    let (near, far) = first_join.sides(alias);
                    // When the line was drawn the other way round, its outer side is mirrored to keep
                    // meaning the same rows: "every customer" must not turn into "every order".
                    let kind = if first_join.right_alias == alias {
                        first_join.kind
                    } else {
                        first_join.kind.mirrored()
                    };
                    joins.push(QueryJoin {
                        kind,
                        source: table.source(),
                        left_alias: near.0.into(),
                        left_column: near.1.into(),
                        right_column: far.1.into(),
                        more_conditions: more
                            .iter()
                            .map(|j| {
                                let (n, f) = j.sides(alias);
                                QueryJoinCondition {
                                    left_alias: n.0.into(),
                                    left_column: n.1.into(),
                                    right_column: f.1.into(),
                                }
                            })
                            .collect(),
                    });
                }
            }
            placed.push(alias);
        }
        let mut sorted: Vec<&Output> = self
            .outputs
            .iter()
            .filter(|o| o.sort != SortDirection::None)
            .collect();
        sorted.sort_by_key(|o| o.sort_priority);
        SelectQuery {
            from: Some(first.source()),
            joins,
            projections: self
                .outputs
                .iter()
                .filter(|o| o.shown)
                .map(|o| QueryProjection {
                    alias: o.alias.clone(),
                    column: o.column.clone(),
                    aggregate: o.aggregate,
                    output_alias: (!o.output_alias.trim().is_empty())
                        .then(|| o.output_alias.trim().to_string()),
                })
                .collect(),
            filters: self
                .outputs
                .iter()
                .filter(|o| o.has_filter)
                .map(|o| QueryFilter {
                    alias: o.alias.clone(),
                    column: o.column.clone(),
                    operator: o.operator,
                    value: o.operator.needs_value().then(|| o.value.clone()),
                    value_kind: o.value_kind,
                    is_or: o.is_or,
                })
                .collect(),
            sorts: sorted
                .iter()
                .map(|o| QuerySort {
                    alias: o.alias.clone(),
                    column: o.column.clone(),
                    descending: o.sort == SortDirection::Descending,
                })
                .collect(),
            is_distinct: self.is_distinct,
            row_limit: (self.has_row_limit && self.row_limit > 0).then_some(self.row_limit),
            having: self
                .having
                .iter()
                .map(|h| QueryHaving {
                    aggregate: h.aggregate,
                    filter: QueryFilter {
                        alias: h.alias.clone(),
                        column: h.column.clone(),
                        operator: h.operator,
                        value: h.operator.needs_value().then(|| h.value.clone()),
                        value_kind: h.value_kind,
                        is_or: h.is_or,
                    },
                })
                .collect(),
            unions: self
                .unions
                .iter()
                .filter_map(|u| {
                    let read = gogosql_sql::query_reader::read(&u.sql, dialect)?;
                    read.query.from.is_some().then_some(QueryUnion {
                        operator: u.operator,
                        query: read.query,
                    })
                })
                .collect(),
        }
    }

    /// Rebuilds the design from a query read back from SQL. `tables` gives, per alias, the
    /// object and its definition as they were found in the catalogue.
    pub fn load_query(
        &mut self,
        query: &SelectQuery,
        tables: Vec<(String, MetadataNode, Option<TableDefinition>)>,
        dialect: &dyn gogosql_sql::Dialect,
    ) {
        self.clear();
        for (alias, node, definition) in tables {
            self.add_table_as(node, definition.as_ref(), alias);
        }
        for join in &query.joins {
            if join.kind == JoinKind::Cross {
                continue;
            }
            let right = join.source.alias.clone();
            let mut pairs = vec![(
                join.left_alias.clone(),
                join.left_column.clone(),
                join.right_column.clone(),
            )];
            pairs.extend(join.more_conditions.iter().map(|c| {
                (
                    c.left_alias.clone(),
                    c.left_column.clone(),
                    c.right_column.clone(),
                )
            }));
            for (left_alias, left_column, right_column) in pairs {
                self.joins.push(DesignJoin {
                    left_alias,
                    left_column,
                    right_alias: right.clone(),
                    right_column,
                    kind: join.kind,
                });
            }
        }
        for projection in &query.projections {
            let mut output = Output::new(&projection.alias, &projection.column);
            output.aggregate = projection.aggregate;
            output.output_alias = projection.output_alias.clone().unwrap_or_default();
            self.outputs.push(output);
        }
        for filter in &query.filters {
            let index =
                match self.outputs.iter().position(|o| {
                    o.alias == filter.alias && o.column == filter.column && !o.has_filter
                }) {
                    Some(index) => index,
                    None => {
                        let mut output = Output::new(&filter.alias, &filter.column);
                        output.shown = false;
                        self.outputs.push(output);
                        self.outputs.len() - 1
                    }
                };
            let output = &mut self.outputs[index];
            output.has_filter = true;
            output.operator = filter.operator;
            output.value = filter.value.clone().unwrap_or_default();
            output.value_kind = filter.value_kind;
            output.is_or = filter.is_or;
        }
        for (priority, sort) in query.sorts.iter().enumerate() {
            let index = match self.outputs.iter().position(|o| {
                o.alias == sort.alias && o.column == sort.column && o.sort == SortDirection::None
            }) {
                Some(index) => index,
                None => {
                    let mut output = Output::new(&sort.alias, &sort.column);
                    output.shown = false;
                    self.outputs.push(output);
                    self.outputs.len() - 1
                }
            };
            let output = &mut self.outputs[index];
            output.sort = if sort.descending {
                SortDirection::Descending
            } else {
                SortDirection::Ascending
            };
            output.sort_priority = priority as u32 + 1;
        }
        self.having = query
            .having
            .iter()
            .map(|h| HavingRow {
                aggregate: h.aggregate,
                alias: h.filter.alias.clone(),
                column: h.filter.column.clone(),
                operator: h.filter.operator,
                value: h.filter.value.clone().unwrap_or_default(),
                value_kind: h.filter.value_kind,
                is_or: h.filter.is_or,
            })
            .collect();
        self.unions = query
            .unions
            .iter()
            .map(|u| {
                let sql = gogosql_sql::query_writer::write(dialect, &u.query);
                let sql = sql
                    .trim_end()
                    .trim_end_matches(dialect.statement_terminator().trim())
                    .trim_end()
                    .to_string();
                UnionPart {
                    operator: u.operator,
                    sql,
                }
            })
            .collect();
        self.is_distinct = query.is_distinct;
        self.has_row_limit = query.row_limit.is_some();
        if let Some(limit) = query.row_limit {
            self.row_limit = limit;
        }
    }

    /// What the user should know about the query, in their language.
    pub fn warnings(&self, query: &SelectQuery, dialect: &dyn gogosql_sql::Dialect) -> Vec<String> {
        let mut warnings = Vec::new();
        if query.joins.iter().any(|j| j.kind == JoinKind::Cross) {
            warnings.push(t("Query_Warning_CrossJoin").to_string());
        }
        let semi: HashSet<&str> = query
            .joins
            .iter()
            .filter(|j| j.kind.is_semi())
            .map(|j| j.source.alias.as_str())
            .collect();
        if query
            .projections
            .iter()
            .any(|p| semi.contains(p.alias.as_str()))
            || query
                .filters
                .iter()
                .any(|f| semi.contains(f.alias.as_str()))
            || query.sorts.iter().any(|s| semi.contains(s.alias.as_str()))
        {
            warnings.push(t("Query_Warning_SemiJoinColumns").to_string());
        }
        for part in &self.unions {
            match gogosql_sql::query_reader::read(&part.sql, dialect) {
                Some(read) if read.query.from.is_some() && read.unsupported.is_empty() => {
                    let columns = read.query.projections.len();
                    if columns != query.projections.len() {
                        warnings.push(t("Query_Warning_UnionColumns").to_string());
                    }
                }
                _ => warnings.push(t("Query_Warning_UnionUnreadable").to_string()),
            }
        }
        if !self.tables.is_empty() && self.outputs.is_empty() {
            warnings.push(t("Query_Warning_NoColumns").to_string());
        }
        if query
            .projections
            .iter()
            .any(|p| p.aggregate != AggregateFunction::None)
        {
            // A grouped query can only order by what it groups by. Filters are written as WHERE,
            // which applies before the grouping, so any filter is valid.
            let grouped: Vec<(&str, &str)> = query
                .projections
                .iter()
                .filter(|p| p.aggregate == AggregateFunction::None)
                .map(|p| (p.alias.as_str(), p.column.as_str()))
                .collect();
            for sort in &query.sorts {
                if !grouped.contains(&(sort.alias.as_str(), sort.column.as_str())) {
                    warnings.push(tf(
                        "Query_Warning_GroupedSort",
                        &[&format!("{}.{}", sort.alias, sort.column)],
                    ));
                }
            }
        }
        for table in self.tables.iter().filter(|t| !t.has_columns) {
            warnings.push(tf("Query_Warning_NoColumnList", &[&table.node.name]));
        }
        if !self.sort_priorities_valid() {
            warnings.push(t("Query_Warning_SortPriority").to_string());
        }
        warnings
    }

    /// Every sorted output has its own priority, 1 or more: two equal ones would leave the
    /// order of the ORDER BY to chance.
    pub fn sort_priorities_valid(&self) -> bool {
        let mut seen = HashSet::new();
        self.outputs
            .iter()
            .filter(|o| o.sort != SortDirection::None)
            .all(|o| o.sort_priority >= 1 && seen.insert(o.sort_priority))
    }
}

const BOX_WIDTH: f32 = 210.0;
const HEADER: f32 = 28.0;
const ROW: f32 = 20.0;
const MAX_ROWS: usize = 14;

fn box_rect(table: &QueryTable) -> Rect {
    let rows = table.columns.len().clamp(1, MAX_ROWS);
    Rect::from_min_size(
        table.position,
        vec2(BOX_WIDTH, HEADER + rows as f32 * ROW + 6.0),
    )
}

/// The tables of a statement read back from SQL, with their definitions when they could be read.
type LoadedTables = Vec<(String, MetadataNode, Option<TableDefinition>)>;

/// The aggregates a HAVING condition can use (every one but "none").
fn having_aggregates() -> &'static [AggregateFunction] {
    static LIST: std::sync::LazyLock<Vec<AggregateFunction>> = std::sync::LazyLock::new(|| {
        AggregateFunction::ALL
            .into_iter()
            .filter(|a| *a != AggregateFunction::None)
            .collect()
    });
    &LIST
}

/// The operators a HAVING condition can use: comparisons only.
fn having_operators() -> &'static [FilterOperator] {
    static LIST: std::sync::LazyLock<Vec<FilterOperator>> = std::sync::LazyLock::new(|| {
        FilterOperator::ALL
            .into_iter()
            .filter(|o| {
                !matches!(
                    o,
                    FilterOperator::Contains
                        | FilterOperator::StartsWith
                        | FilterOperator::EndsWith
                        | FilterOperator::IsNull
                        | FilterOperator::IsNotNull
                        | FilterOperator::In
                )
            })
            .collect()
    });
    &LIST
}

/// The catalogue object a statement's source names: first the one with that name under the
/// engine's identifier `rules` (exact where quoted names are), then, since the reader keeps an
/// unquoted word as written, one matching whatever the case. A name the catalogue does not
/// list becomes a table node of its own.
fn catalogue_node(
    available: &[MetadataNode],
    rules: gogosql_sql::identifiers::IdentifierRules,
    source: &QuerySource,
) -> MetadataNode {
    let matching = |same: &dyn Fn(&str, &str) -> bool| {
        available.iter().find(|n| {
            same(&n.name, &source.name)
                && source
                    .schema_name
                    .as_deref()
                    .is_none_or(|s| n.schema_name.as_deref().is_some_and(|ns| same(ns, s)))
        })
    };
    matching(&|a, b| rules.same(a, b))
        .or_else(|| matching(&|a, b| a.eq_ignore_ascii_case(b)))
        .cloned()
        .unwrap_or_else(|| {
            let mut node = MetadataNode::new(
                source.name.clone(),
                source.name.clone(),
                MetadataNodeKind::Table,
            );
            node.schema_name = source.schema_name.clone();
            node
        })
}

/// Below this width the SQL goes under the diagram instead of beside it.
const SQL_BELOW: f32 = 1100.0;

/// The builder document.
pub struct QueryBuilderDocument {
    id: DocumentId,
    session: Arc<Session>,
    design: QueryDesign,
    catalogue: Option<Pending<(Vec<MetadataNode>, usize)>>,
    /// Containers of the catalogue the login could not list (their tables are missing).
    catalogue_skipped: usize,
    available: Vec<MetadataNode>,
    /// The lower-cased names of `available`, parallel to it.
    available_lower: Vec<String>,
    /// The indexes of `available` matching `filter`, and the filter they were read for.
    visible: Vec<usize>,
    visible_for: Option<String>,
    filter: String,
    /// The HAVING column choices (`("", "")` is `*`), rebuilt when the design changes.
    having_columns: Vec<(String, String)>,
    adding: Vec<Pending<(MetadataNode, Option<TableDefinition>)>>,
    canvas: Canvas,
    /// The column being dragged towards another box, to join on.
    dragging: Option<(String, String)>,
    /// The box being moved.
    moving: Option<String>,
    sql: String,
    /// The SQL last kept (opened in an editor, or read back from SQL): the design holds
    /// unsaved work while `sql` differs from it.
    kept_sql: String,
    /// The table the builder was opened on is still being read: it is where the design starts,
    /// not an edit.
    opening: bool,
    warnings: Vec<String>,
    /// The name being typed for "Save as view", while its dialog is up.
    view_name: Option<String>,
    /// Set when the view-name dialog opens: its field takes the focus once, so Tab can still
    /// reach the buttons.
    view_name_focus: bool,
    /// The SQL being typed in the "Load SQL" dialog, while it is up.
    load_sql: Option<String>,
    /// A statement read back from SQL, waiting for its tables' definitions.
    loading: Option<(gogosql_sql::query_reader::ReadQuery, Pending<LoadedTables>)>,
    /// The parts of the last loaded statement the builder could not express.
    load_notes: Vec<String>,
}

impl QueryBuilderDocument {
    pub fn new(
        state: &AppState,
        id: DocumentId,
        session: Arc<Session>,
        node: Option<MetadataNode>,
    ) -> Self {
        let worker = session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        let catalogue = Some(state.spawn(descriptor, move |_, cancel| {
            canvas::collect_tables_counted(&worker, None, cancel)
        }));
        let mut document = Self {
            id,
            session,
            design: QueryDesign::new(),
            catalogue,
            catalogue_skipped: 0,
            available: Vec::new(),
            available_lower: Vec::new(),
            visible: Vec::new(),
            visible_for: None,
            filter: String::new(),
            having_columns: Vec::new(),
            adding: Vec::new(),
            canvas: Canvas::default(),
            dragging: None,
            moving: None,
            sql: String::new(),
            kept_sql: String::new(),
            opening: node.is_some(),
            warnings: Vec::new(),
            view_name: None,
            view_name_focus: false,
            load_sql: None,
            loading: None,
            load_notes: Vec::new(),
        };
        if let Some(node) = node {
            document.add(state, node);
        }
        document.refresh();
        document
    }

    /// A builder opened on a design already made (the documentation screenshots use it).
    pub fn with_design(
        state: &AppState,
        id: DocumentId,
        session: Arc<Session>,
        design: QueryDesign,
    ) -> Self {
        let mut document = Self::new(state, id, session, None);
        document.design = design;
        document.refresh();
        document
    }

    fn add(&mut self, state: &AppState, node: MetadataNode) {
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        // A box with no column list is still usable, and the warnings say so.
        self.adding.push(state.spawn(descriptor, move |_, cancel| {
            cancel.check()?;
            let definition = session.table_definition(&node).ok().flatten();
            Ok((node, definition))
        }));
    }

    /// Reads `sql` and starts loading the definitions of the tables it names.
    fn start_load(&mut self, state: &AppState, sql: &str) {
        let Some(read) = gogosql_sql::query_reader::read(sql, self.session.dialect().as_ref())
        else {
            self.load_notes = vec![t("Query_Load_NotSelect").to_string()];
            return;
        };
        let mut sources = Vec::new();
        if let Some(from) = &read.query.from {
            sources.push(from.clone());
        }
        sources.extend(read.query.joins.iter().map(|j| j.source.clone()));
        let rules = self.session.dialect().identifier_rules();
        let found: Vec<(String, MetadataNode)> = sources
            .into_iter()
            .map(|source| {
                let node = catalogue_node(&self.available, rules, &source);
                (source.alias, node)
            })
            .collect();
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        let pending = state.spawn(descriptor, move |_, cancel| {
            let mut out = Vec::with_capacity(found.len());
            for (alias, node) in found {
                cancel.check()?;
                let definition = session.table_definition(&node).ok().flatten();
                out.push((alias, node, definition));
            }
            Ok(out)
        });
        // A statement loaded again replaces the one still waiting for its tables; dropping
        // that one's `Pending` cancels it.
        self.loading = Some((read, pending));
    }

    /// "Clear": an empty design, and the boxes still being read dropped (their `Pending`
    /// cancels on drop) so none lands on the cleared canvas.
    fn clear(&mut self) {
        self.adding.clear();
        self.design.clear();
        self.load_notes.clear();
    }

    /// The "Load SQL" dialog.
    fn load_sql_dialog(&mut self, ui: &mut Ui, state: &AppState) {
        let Some(text) = &mut self.load_sql else {
            return;
        };
        let mut done: Option<bool> = None;
        let modal = egui::Modal::new(Id::unique(("qb_load_sql", self.id))).show(ui.ctx(), |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(t("Query_LoadSql")).family(theme::semibold_family()));
            ui.label(
                RichText::new(t("Query_LoadSql_Hint"))
                    .size(12.0)
                    .color(Palette::of(ui.ctx()).ink_muted),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(text)
                                .code_editor()
                                .desired_rows(12)
                                .desired_width(f32::INFINITY),
                        ),
                        t("Query_LoadSql"),
                    );
                });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if widgets::button_enabled(ui, !text.trim().is_empty(), None, t("Common_Ok"))
                    .clicked()
                {
                    done = Some(true);
                }
                if ui.button(t("Common_Cancel")).clicked() {
                    done = Some(false);
                }
            });
        });
        if modal.should_close() {
            done = done.or(Some(false));
        }
        match done {
            Some(true) => {
                let sql = self.load_sql.take().unwrap_or_default();
                self.start_load(state, &sql);
            }
            Some(false) => self.load_sql = None,
            None => {}
        }
    }

    /// HAVING conditions and UNION parts.
    fn having_and_unions(&mut self, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Query_Having")).family(theme::semibold_family()));
            if ui
                .add(IconButton::new(icons::PLUS, t("Query_AddHaving")).color(p.ink_muted))
                .clicked()
            {
                let (alias, column) = self
                    .design
                    .outputs
                    .iter()
                    .find(|o| o.aggregate != AggregateFunction::None)
                    .map(|o| (o.alias.clone(), o.column.clone()))
                    .unwrap_or_default();
                self.design.having.push(HavingRow {
                    aggregate: AggregateFunction::Count,
                    alias,
                    column,
                    operator: FilterOperator::GreaterThan,
                    value: "0".into(),
                    value_kind: QueryValueKind::Number,
                    is_or: false,
                });
                changed = true;
            }
        });
        let columns = &self.having_columns;
        let aggregates = having_aggregates();
        let operators = having_operators();
        let mut removed = None;
        for (index, row) in self.design.having.iter_mut().enumerate() {
            ui.horizontal_wrapped(|ui| {
                if index > 0 {
                    let mut or = row.is_or;
                    changed |= widgets::combo(
                        ui,
                        ("qb_hv_or", index),
                        t("A11y_AndOr"),
                        &mut or,
                        &[false, true],
                        52.0,
                        |o| {
                            if *o { "OR".into() } else { "AND".into() }
                        },
                    );
                    row.is_or = or;
                }
                // On "*" only Count means anything: the other aggregates need a column.
                let star = row.column.is_empty();
                changed |= widgets::combo(
                    ui,
                    ("qb_hv_agg", index),
                    t("A11y_Aggregate"),
                    &mut row.aggregate,
                    if star {
                        &[AggregateFunction::Count]
                    } else {
                        aggregates
                    },
                    90.0,
                    |a| t(a.key()).to_string(),
                );
                let mut selected = (row.alias.clone(), row.column.clone());
                if widgets::combo(
                    ui,
                    ("qb_hv_col", index),
                    t("Detail_Column"),
                    &mut selected,
                    columns,
                    120.0,
                    |(a, c)| {
                        if c.is_empty() {
                            "*".into()
                        } else {
                            format!("{a}.{c}")
                        }
                    },
                ) {
                    row.alias = selected.0;
                    row.column = selected.1;
                    if row.column.is_empty() {
                        row.aggregate = AggregateFunction::Count;
                    }
                    changed = true;
                }
                changed |= widgets::combo(
                    ui,
                    ("qb_hv_op", index),
                    t("A11y_Operator"),
                    &mut row.operator,
                    operators,
                    80.0,
                    |o| t(o.key()).to_string(),
                );
                changed |= widgets::name_field(
                    ui.add(egui::TextEdit::singleline(&mut row.value).desired_width(70.0)),
                    t("Query_Grid_Value"),
                )
                .changed();
                changed |= widgets::combo(
                    ui,
                    ("qb_hv_kind", index),
                    t("A11y_ValueKind"),
                    &mut row.value_kind,
                    &QueryValueKind::ALL,
                    80.0,
                    |k| t(k.key()).to_string(),
                );
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Query_RemoveRow")).color(p.ink_muted))
                    .clicked()
                {
                    removed = Some(index);
                }
            });
        }
        if let Some(index) = removed {
            self.design.having.remove(index);
            changed = true;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Query_Unions")).family(theme::semibold_family()));
            if ui
                .add(IconButton::new(icons::PLUS, t("Query_AddUnion")).color(p.ink_muted))
                .clicked()
            {
                self.design.unions.push(UnionPart {
                    operator: SetOperator::Union,
                    sql: "SELECT ".into(),
                });
                changed = true;
            }
        });
        let mut removed = None;
        for (index, part) in self.design.unions.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                changed |= widgets::combo(
                    ui,
                    ("qb_union_op", index),
                    t("A11y_SetOperator"),
                    &mut part.operator,
                    &SetOperator::ALL,
                    110.0,
                    |o| o.keyword().to_string(),
                );
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Query_RemoveRow")).color(p.ink_muted))
                    .clicked()
                {
                    removed = Some(index);
                }
            });
            changed |= widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut part.sql)
                        .code_editor()
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                ),
                t("Query_Unions"),
            )
            .changed();
        }
        if let Some(index) = removed {
            self.design.unions.remove(index);
            changed = true;
        }
        changed
    }

    fn refresh(&mut self) {
        let dialect = self.session.dialect();
        let query = self.design.to_query(dialect.as_ref());
        // A dangling reference means the design is mid-edit; the warnings say what is missing.
        self.sql =
            gogosql_sql::query_writer::try_write(dialect.as_ref(), &query).unwrap_or_default();
        self.warnings = self.design.warnings(&query, dialect.as_ref());
        self.having_columns.clear();
        self.having_columns.push((String::new(), String::new()));
        for table in &self.design.tables {
            for column in &table.columns {
                self.having_columns
                    .push((table.alias.clone(), column.name.clone()));
            }
        }
    }

    /// Opens the generated SQL in a new SQL editor, which then holds it: the design counts as
    /// saved.
    fn keep_in_editor(&mut self, state: &mut AppState) {
        self.send_sql(state, self.sql.clone(), false);
        self.kept_sql = self.sql.clone();
    }

    fn send_sql(&self, state: &mut AppState, sql: String, run: bool) {
        state.send(
            EditorRequest {
                session: Some(self.session.clone()),
                sql: Some(sql),
                title: Some(t("Query_Title").to_string()),
                run,
                path: None,
            }
            .into_command(),
        );
    }

    /// Asks the view's name before writing the CREATE VIEW.
    fn view_name_dialog(&mut self, ui: &mut Ui, state: &mut AppState) {
        let Some(name) = &mut self.view_name else {
            return;
        };
        let mut done: Option<bool> = None;
        let modal = egui::Modal::new(Id::unique(("qb_view_name", self.id))).show(ui.ctx(), |ui| {
            ui.set_width(320.0);
            ui.label(RichText::new(t("Query_SaveAsView")).family(theme::semibold_family()));
            ui.add_space(6.0);
            let label = ui.label(t("Query_ViewName"));
            let r = ui
                .add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY))
                .labelled_by(label.id);
            if std::mem::take(&mut self.view_name_focus) {
                r.request_focus();
            }
            let valid = !name.trim().is_empty();
            if !valid {
                ui.label(
                    RichText::new(t("Validation_ViewNameRequired"))
                        .size(12.0)
                        .color(Palette::of(ui.ctx()).ink_muted),
                );
            }
            if valid && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                done = Some(true);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if widgets::button_enabled(ui, valid, None, t("Common_Ok")).clicked() {
                    done = Some(true);
                }
                if ui.button(t("Common_Cancel")).clicked() {
                    done = Some(false);
                }
            });
        });
        if modal.should_close() {
            done = done.or(Some(false));
        }
        match done {
            Some(true) => {
                let name = self.view_name.take().unwrap_or_default();
                let dialect = self.session.dialect();
                if let Some(statement) = self.design.create_view(dialect.as_ref(), name.trim()) {
                    self.send_sql(state, statement, false);
                }
            }
            Some(false) => self.view_name = None,
            None => {}
        }
    }

    fn tables_panel(&mut self, ui: &mut Ui, state: &AppState) {
        let p = Palette::of(ui.ctx());
        ui.label(RichText::new(t("Query_Tables")).family(theme::semibold_family()));
        widgets::search_field(
            ui,
            &mut self.filter,
            t("Query_TableFilter"),
            ui.available_width(),
        );
        ui.add_space(4.0);
        if self.catalogue.is_some() {
            widgets::indeterminate_bar(ui, ui.available_width(), 3.0);
        }
        if self.visible_for.as_deref() != Some(self.filter.as_str()) {
            let needle = self.filter.trim().to_lowercase();
            self.visible = (0..self.available.len())
                .filter(|&i| needle.is_empty() || self.available_lower[i].contains(&needle))
                .collect();
            self.visible_for = Some(self.filter.clone());
        }
        let mut chosen = None;
        let row_height = 24.0 + ui.spacing().item_spacing.y;
        egui::ScrollArea::vertical()
            .id_salt(("qb_tables", self.id))
            .auto_shrink([false, false])
            .show_rows(ui, row_height, self.visible.len(), |ui, range| {
                for node in self.visible[range].iter().map(|&i| &self.available[i]) {
                    let icon = if node.kind == gogosql_abstractions::MetadataNodeKind::Table {
                        icons::TABLE
                    } else {
                        icons::VIEW
                    };
                    let response = widgets::list_row(ui, false, 24.0, &node.name, |ui| {
                        ui.label(RichText::new(icon).color(p.ink_muted));
                        ui.label(&node.name);
                        if let Some(schema) = &node.schema_name {
                            ui.label(RichText::new(schema).size(11.0).color(p.ink_muted));
                        }
                    })
                    .on_hover_text(t("Query_AddTable"));
                    // The second click of a double-click is also a click: it must not add the table twice.
                    if response.clicked() && !response.double_clicked() {
                        chosen = Some(node.clone());
                    }
                }
            });
        if let Some(node) = chosen {
            self.add(state, node);
        }
    }

    fn diagram(&mut self, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        let (rect, background) =
            ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, p.surface_raised);
        // A dotted grid says "this is a canvas you can move".
        let origin = rect.min;
        let spacing = 24.0 * self.canvas.zoom;
        if spacing > 6.0 {
            let start = self.canvas.offset.x.rem_euclid(spacing);
            let start_y = self.canvas.offset.y.rem_euclid(spacing);
            let mut x = rect.left() + start;
            while x < rect.right() {
                let mut y = rect.top() + start_y;
                while y < rect.bottom() {
                    painter.circle_filled(pos2(x, y), 0.8, p.border);
                    y += spacing;
                }
                x += spacing;
            }
        }
        if self.design.tables.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                t("Query_Empty"),
                FontId::proportional(14.0),
                p.ink_muted,
            );
        } else {
            painter.text(
                rect.left_bottom() + vec2(10.0, -10.0),
                Align2::LEFT_BOTTOM,
                t("Query_JoinHint"),
                FontId::proportional(12.0),
                p.ink_muted,
            );
        }
        let zoom = self.canvas.zoom;
        // Borrowed: one rectangle per visible column, no name copied per frame.
        let mut column_rects: Vec<(&str, &str, Rect)> = Vec::new();
        let mut box_rects: Vec<(&str, Rect)> = Vec::new();
        // The wheel over a box with more columns than it shows scrolls its list, not the canvas.
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        let mut box_scrolled = None;
        for table in &self.design.tables {
            let screen = self.canvas.rect_to_screen(origin, box_rect(table));
            box_rects.push((&table.alias, screen));
            if wheel != 0.0 && table.columns.len() > MAX_ROWS && ui.rect_contains_pointer(screen) {
                box_scrolled = Some((table.alias.clone(), -wheel / (ROW * zoom)));
            }
            for (_, i, column) in table.shown_columns() {
                let top = screen.top() + (HEADER + i as f32 * ROW) * zoom;
                column_rects.push((
                    &table.alias,
                    &column.name,
                    Rect::from_min_max(
                        pos2(screen.left(), top),
                        pos2(screen.right(), top + ROW * zoom),
                    ),
                ));
            }
        }
        // Lines first, under the boxes.
        for join in &self.design.joins {
            // A column scrolled out of its box is reached at the box's edge.
            let find = |a: &str, c: &str| {
                let table = self.design.table(a)?;
                let screen = box_rects.iter().find(|(x, _)| *x == a)?.1;
                Some((screen, screen.top() + table.column_y(c)? * zoom))
            };
            if let (Some((lb, ly)), Some((rb, ry))) = (
                find(&join.left_alias, &join.left_column),
                find(&join.right_alias, &join.right_column),
            ) {
                let middle = canvas::link(&painter, lb, rb, ly, ry, Stroke::new(1.6, p.accent));
                painter.text(
                    middle,
                    Align2::CENTER_CENTER,
                    t(join.kind.key()),
                    FontId::proportional(10.0 * zoom.max(0.8)),
                    p.ink_muted,
                );
            }
        }
        let mut toggled = None;
        let mut removed = None;
        let generation = self.design.generation;
        // The outputs as a set, once per frame, instead of a scan per column.
        let selected_columns: std::collections::HashSet<(&str, &str)> = self
            .design
            .outputs
            .iter()
            .map(|o| (o.alias.as_str(), o.column.as_str()))
            .collect();
        for table in &self.design.tables {
            let screen = self.canvas.rect_to_screen(origin, box_rect(table));
            painter.rect(
                screen,
                CornerRadius::same(6),
                p.surface,
                Stroke::new(1.0, p.border),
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
                p.accent_soft,
            );
            painter.text(
                header.left_center() + vec2(8.0 * zoom, 0.0),
                Align2::LEFT_CENTER,
                format!("{}  {}", table.node.name, table.alias),
                FontId::proportional(13.0 * zoom),
                p.ink,
            );
            let close = Rect::from_center_size(
                header.right_center() - vec2(12.0 * zoom, 0.0),
                Vec2::splat(16.0 * zoom),
            );
            let close_response = ui.interact(
                close,
                Id::unique(("qb_close", self.id, generation, &table.alias)),
                Sense::click(),
            );
            painter.text(
                close.center(),
                Align2::CENTER_CENTER,
                icons::CLOSE,
                FontId::proportional(12.0 * zoom),
                if close_response.hovered() {
                    p.danger
                } else {
                    p.ink_muted
                },
            );
            close_response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, t("Query_RemoveTable"))
            });
            if close_response
                .on_hover_text(t("Query_RemoveTable"))
                .clicked()
            {
                removed = Some(table.alias.clone());
            }
            let header_response = ui.interact(
                header.with_max_x(close.left()),
                Id::unique(("qb_header", self.id, generation, &table.alias)),
                Sense::drag(),
            );
            if header_response.drag_started() {
                self.moving = Some(table.alias.clone());
            }
            if !table.has_columns {
                painter.text(
                    screen.center() + vec2(0.0, HEADER * zoom / 2.0),
                    Align2::CENTER_CENTER,
                    "*",
                    FontId::monospace(14.0 * zoom),
                    p.ink_muted,
                );
            }
            if table.columns.len() > MAX_ROWS {
                // Where the list is: a thin bar on the right edge.
                let body = Rect::from_min_max(
                    pos2(screen.right() - 3.0 * zoom, screen.top() + HEADER * zoom),
                    pos2(screen.right() - 1.0, screen.bottom() - 3.0 * zoom),
                );
                let total = table.columns.len() as f32;
                let top = body.top() + body.height() * table.first_row() as f32 / total;
                let height = body.height() * MAX_ROWS as f32 / total;
                painter.rect_filled(
                    Rect::from_min_size(pos2(body.left(), top), vec2(body.width(), height)),
                    CornerRadius::same(1),
                    p.border_strong,
                );
            }
            for (_, i, column) in table.shown_columns() {
                let top = screen.top() + (HEADER + i as f32 * ROW) * zoom;
                let row = Rect::from_min_max(
                    pos2(screen.left() + 1.0, top),
                    pos2(screen.right() - 1.0, top + ROW * zoom),
                );
                let response = ui.interact(
                    row,
                    Id::unique(("qb_col", self.id, generation, &table.alias, &column.name)),
                    Sense::click_and_drag(),
                );
                if response.hovered() {
                    painter.rect_filled(row, 0.0, p.surface_hover);
                }
                let selected =
                    selected_columns.contains(&(table.alias.as_str(), column.name.as_str()));
                // A screen reader hears each column row as the check box it is drawn as.
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::CheckBox,
                        true,
                        selected,
                        format!("{}.{}", table.alias, column.name),
                    )
                });
                let check = Rect::from_center_size(
                    row.left_center() + vec2(12.0 * zoom, 0.0),
                    Vec2::splat(11.0 * zoom),
                );
                painter.rect(
                    check,
                    CornerRadius::same(2),
                    if selected {
                        p.accent
                    } else {
                        Color32::TRANSPARENT
                    },
                    Stroke::new(1.0, if selected { p.accent } else { p.border_strong }),
                    egui::StrokeKind::Inside,
                );
                if selected {
                    painter.text(
                        check.center(),
                        Align2::CENTER_CENTER,
                        icons::CHECK,
                        FontId::proportional(9.0 * zoom),
                        p.on_accent,
                    );
                }
                let name = if column.is_key {
                    format!("{}  {}", icons::KEY, column.name)
                } else {
                    column.name.clone()
                };
                crate::widgets::paint_name_and_annotation(
                    &painter,
                    check.right() + 6.0 * zoom,
                    row.right() - 6.0 * zoom,
                    row.center().y,
                    &name,
                    FontId::proportional(12.0 * zoom),
                    p.ink,
                    &column.type_name,
                    FontId::monospace(10.0 * zoom),
                    p.ink_muted,
                );
                if response.clicked() {
                    toggled = Some((table.alias.clone(), column.name.clone()));
                }
                if response.drag_started() {
                    self.dragging = Some((table.alias.clone(), column.name.clone()));
                }
            }
        }
        // A column being dragged draws a line to the pointer; dropped on another column, it joins.
        if let Some((alias, column)) = self.dragging.clone() {
            let pointer = ui.input(|i| i.pointer.interact_pos());
            if let (Some(pointer), Some((_, _, from))) = (
                pointer,
                column_rects
                    .iter()
                    .find(|(a, c, _)| *a == alias && *c == column),
            ) {
                painter.line_segment([from.right_center(), pointer], Stroke::new(1.5, p.accent));
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                let target = pointer.and_then(|pointer| {
                    column_rects
                        .iter()
                        .find(|(a, _, r)| r.contains(pointer) && *a != alias)
                        .map(|(a, c, _)| (a.to_string(), c.to_string()))
                });
                if let Some((a, c)) = target {
                    changed |= self.design.add_join((&alias, &column), (&a, &c));
                }
                self.dragging = None;
            }
            ui.ctx().request_repaint();
        }
        // The box being moved follows the pointer.
        if let Some(alias) = &self.moving {
            let delta = ui.input(|i| i.pointer.delta()) / zoom;
            if let Some(table) = self.design.tables.iter_mut().find(|t| &t.alias == alias) {
                table.position += delta;
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.moving = None;
            }
        }
        if let Some((alias, rows)) = box_scrolled {
            if let Some(table) = self.design.tables.iter_mut().find(|t| t.alias == alias) {
                table.scroll_by(rows);
            }
        } else if self.moving.is_none() && self.dragging.is_none() {
            self.canvas.interact(ui, origin, &background);
        }
        if let Some((alias, column)) = toggled {
            self.design.toggle_column(&alias, &column);
            changed = true;
        }
        if let Some(alias) = removed {
            self.design.remove_table(&alias);
            changed = true;
        }
        changed
    }

    /// The query as SQL, in at most `share` of the height left.
    fn sql_text(&self, ui: &mut Ui, share: f32) {
        ui.label(RichText::new(t("Query_Sql")).family(theme::semibold_family()));
        egui::ScrollArea::vertical()
            .id_salt(("qb_sql_scroll", self.id))
            .max_height(ui.available_height() * share)
            .show(ui, |ui| {
                // Read-only, borrowed rather than copied each frame; egui keeps the laid-out
                // text while it does not change.
                let mut sql: &str = &self.sql;
                widgets::name_field(
                    ui.add(
                        egui::TextEdit::multiline(&mut sql)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .interactive(true),
                    ),
                    t("Query_Sql"),
                );
            });
    }

    /// What goes with the SQL: joins, HAVING, combined queries and warnings.
    fn sql_details(&mut self, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        changed |= self.joins_list(ui);
        ui.add_space(6.0);
        changed |= self.having_and_unions(ui);
        if !self.load_notes.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "{}  {}",
                    icons::WARNING,
                    t("Query_Load_Unsupported")
                ))
                .color(p.warning)
                .size(12.0),
            );
            for note in &self.load_notes {
                ui.add(egui::Label::new(RichText::new(note).monospace().size(11.0)).wrap());
            }
        }
        if self.catalogue_skipped > 0 {
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "{}  {}",
                        icons::WARNING,
                        tf("Query_CatalogueSkipped", &[&self.catalogue_skipped])
                    ))
                    .color(p.warning)
                    .size(12.0),
                )
                .wrap(),
            );
        }
        for warning in &self.warnings {
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  {warning}", icons::WARNING))
                        .color(p.warning)
                        .size(12.0),
                )
                .wrap(),
            );
        }
        changed
    }

    fn grid(&mut self, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        let mut moved = None;
        let mut removed = None;
        let mut sorts = Vec::new();
        egui::ScrollArea::both()
            .id_salt(("qb_grid", self.id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new(("qb_outputs", self.id))
                    .num_columns(11)
                    .striped(true)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        for key in [
                            "Query_Grid_Column",
                            "Query_Grid_Alias",
                            "Query_Grid_Show",
                            "Query_Grid_Aggregate",
                            "Query_Grid_Sort",
                            "Query_Grid_Order",
                            "Query_Grid_Operator",
                            "Query_Grid_Value",
                            "Query_Grid_ValueKind",
                            "Query_Grid_Or",
                        ] {
                            ui.label(RichText::new(t(key)).size(12.0).color(p.ink_muted));
                        }
                        ui.label("");
                        ui.end_row();
                        let count = self.design.outputs.len();
                        for (index, output) in self.design.outputs.iter_mut().enumerate() {
                            ui.label(
                                RichText::new(format!("{}.{}", output.alias, output.column))
                                    .monospace(),
                            );
                            changed |= widgets::name_field(
                                ui.add_sized(
                                    [90.0, 24.0],
                                    egui::TextEdit::singleline(&mut output.output_alias),
                                ),
                                t("Query_Grid_Alias"),
                            )
                            .changed();
                            changed |=
                                widgets::name_checkbox(ui, &mut output.shown, t("Query_Grid_Show"))
                                    .changed();
                            changed |= widgets::combo(
                                ui,
                                ("qb_agg", index),
                                t("A11y_Aggregate"),
                                &mut output.aggregate,
                                &AggregateFunction::ALL,
                                120.0,
                                |a| t(a.key()).to_string(),
                            );
                            let mut sort = output.sort;
                            if widgets::combo(
                                ui,
                                ("qb_sort", index),
                                t("A11y_SortOrder"),
                                &mut sort,
                                &SortDirection::ALL,
                                110.0,
                                |s| s.label(),
                            ) {
                                sorts.push((index, sort));
                            }
                            ui.add_enabled_ui(output.sort != SortDirection::None, |ui| {
                                changed |= widgets::name_field(
                                    ui.add(
                                        egui::DragValue::new(&mut output.sort_priority)
                                            .range(1..=99),
                                    ),
                                    t("Query_Grid_Order"),
                                )
                                .changed();
                            });
                            ui.horizontal(|ui| {
                                changed |= widgets::name_checkbox(
                                    ui,
                                    &mut output.has_filter,
                                    t("Query_Grid_Operator"),
                                )
                                .changed();
                                // Choosing a comparison is how a user says they want to filter.
                                if widgets::combo(
                                    ui,
                                    ("qb_op", index),
                                    t("A11y_Operator"),
                                    &mut output.operator,
                                    &FilterOperator::ALL,
                                    120.0,
                                    |o| t(o.key()).to_string(),
                                ) {
                                    output.has_filter = true;
                                    changed = true;
                                }
                            });
                            let needs_value = output.operator.needs_value();
                            let r = ui
                                .add_enabled_ui(needs_value, |ui| {
                                    widgets::name_field(
                                        ui.add_sized(
                                            [110.0, 24.0],
                                            egui::TextEdit::singleline(&mut output.value),
                                        ),
                                        t("Query_Grid_Value"),
                                    )
                                })
                                .inner;
                            if r.changed() {
                                if !output.value.is_empty() {
                                    output.has_filter = true;
                                }
                                changed = true;
                            }
                            changed |= widgets::combo(
                                ui,
                                ("qb_kind", index),
                                t("A11y_ValueKind"),
                                &mut output.value_kind,
                                &QueryValueKind::ALL,
                                110.0,
                                |k| t(k.key()).to_string(),
                            );
                            changed |=
                                widgets::name_checkbox(ui, &mut output.is_or, t("Query_Grid_Or"))
                                    .changed();
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        IconButton::new(icons::ARROW_UP, t("Query_MoveUp"))
                                            .enabled(index > 0),
                                    )
                                    .clicked()
                                {
                                    moved = Some((index, true));
                                }
                                if ui
                                    .add(
                                        IconButton::new(icons::ARROW_DOWN, t("Query_MoveDown"))
                                            .enabled(index + 1 < count),
                                    )
                                    .clicked()
                                {
                                    moved = Some((index, false));
                                }
                                if ui
                                    .add(IconButton::new(icons::DELETE, t("Query_Remove")).danger())
                                    .clicked()
                                {
                                    removed = Some(index);
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
        for (index, sort) in sorts {
            self.design.set_sort(index, sort);
            changed = true;
        }
        if let Some((index, up)) = moved {
            self.design.move_output(index, up);
            changed = true;
        }
        if let Some(index) = removed {
            self.design.outputs.remove(index);
            changed = true;
        }
        changed
    }

    fn joins_list(&mut self, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        let mut removed = None;
        if self.design.joins.is_empty() {
            return false;
        }
        ui.label(RichText::new(t("Query_Joins")).family(theme::semibold_family()));
        for (index, join) in self.design.joins.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}.{}", join.left_alias, join.left_column))
                        .monospace()
                        .size(12.0),
                );
                changed |= widgets::combo(
                    ui,
                    ("qb_join", index),
                    t("A11y_JoinKind"),
                    &mut join.kind,
                    &JoinKind::OFFERED,
                    110.0,
                    |k| t(k.key()).to_string(),
                );
                ui.label(
                    RichText::new(format!("{}.{}", join.right_alias, join.right_column))
                        .monospace()
                        .size(12.0),
                );
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Query_RemoveJoin")).color(p.ink_muted))
                    .clicked()
                {
                    removed = Some(index);
                }
            });
        }
        if let Some(index) = removed {
            self.design.joins.remove(index);
            changed = true;
        }
        changed
    }
}

impl Document for QueryBuilderDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::QueryBuilder {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
        })
    }

    fn title(&self) -> String {
        t("Query_Title").to_string()
    }

    fn hash_title(&self, _h: &mut dyn std::hash::Hasher) {
        // A fixed localized caption: only the language changes it.
    }

    fn icon(&self) -> &'static str {
        icons::BUILDER
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn has_unsaved_work(&self) -> bool {
        self.sql != self.kept_sql
    }

    /// The builder has no file of its own: its query is kept in a new SQL editor tab.
    fn save_work(&mut self, state: &mut AppState) -> bool {
        self.keep_in_editor(state);
        true
    }

    fn relocalize(&mut self) {
        // The warnings are sentences in the user's language, written when the query changes.
        self.refresh();
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.catalogue.take() {
            p.cancel();
        }
        for p in self.adding.drain(..) {
            p.cancel();
        }
        if let Some((_, p)) = self.loading.take() {
            p.cancel();
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let mut changed = false;
        if let Some(result) = take_finished(&mut self.catalogue) {
            match result {
                Ok((found, skipped)) => {
                    self.catalogue_skipped = skipped;
                    self.available_lower = found.iter().map(|n| n.name.to_lowercase()).collect();
                    self.available = found;
                    self.visible_for = None;
                }
                Err(error) if !error.is_cancelled() => {
                    state.report(&error, "Query_CatalogueFailed");
                }
                Err(_) => {}
            }
        }
        let mut index = 0;
        while index < self.adding.len() {
            if let Some(result) = self.adding[index].poll() {
                self.adding.remove(index);
                if let Ok((node, definition)) = result {
                    self.design.add_table(node, definition.as_ref());
                    changed = true;
                }
            } else {
                index += 1;
            }
        }
        if self.opening && self.adding.is_empty() {
            self.opening = false;
            self.refresh();
            self.kept_sql = self.sql.clone();
        }
        if let Some((_, pending)) = &mut self.loading
            && let Some(result) = pending.poll()
        {
            let (read, _) = self.loading.take().expect("just polled");
            match result {
                Ok(tables) => {
                    let dialect = self.session.dialect();
                    self.design
                        .load_query(&read.query, tables, dialect.as_ref());
                    self.load_notes = read.unsupported;
                    // What was read back is not new work.
                    self.refresh();
                    self.kept_sql = self.sql.clone();
                }
                Err(error) if !error.is_cancelled() => {
                    state.report(&error, "Query_CatalogueFailed");
                }
                Err(_) => {}
            }
        }
        if self.catalogue.is_some() || !self.adding.is_empty() || self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let mut action = None;
        widgets::toolbar(ui, |ui| {
            changed |= ui
                .checkbox(&mut self.design.is_distinct, t("Query_Distinct"))
                .changed();
            changed |= ui
                .checkbox(&mut self.design.has_row_limit, t("Query_RowLimit"))
                .changed();
            ui.add_enabled_ui(self.design.has_row_limit, |ui| {
                changed |= widgets::name_field(
                    ui.add(egui::DragValue::new(&mut self.design.row_limit).range(1..=1_000_000)),
                    t("Query_RowLimit"),
                )
                .changed();
            });
            widgets::toolbar_separator(ui);
            if widgets::button(ui, Some(icons::CLEAR), t("Query_Clear")).clicked() {
                self.clear();
                changed = true;
            }
            if widgets::button(ui, Some(icons::OPEN), t("Query_LoadSql")).clicked() {
                self.load_sql = Some(self.sql.clone());
            }
            widgets::toolbar_end(ui, |ui| {
                let has_sql = !self.sql.is_empty();
                if ui
                    .add(AccentButton::new(t("Query_Run")).run().enabled(has_sql))
                    .clicked()
                {
                    action = Some(0);
                }
                if widgets::button_enabled(
                    ui,
                    has_sql,
                    Some(icons::NEW_QUERY),
                    t("Query_OpenInEditor"),
                )
                .clicked()
                {
                    action = Some(1);
                }
                if widgets::button_enabled(ui, has_sql, Some(icons::VIEW), t("Query_SaveAsView"))
                    .clicked()
                {
                    action = Some(2);
                }
            });
        });

        let width = ui.available_width();
        egui::Panel::left(Id::unique(("qb_left", self.id)))
            .resizable(true)
            .default_size((width * 0.24).clamp(160.0, 220.0))
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| self.tables_panel(ui, state));
        // The SQL stands beside the diagram, or under it when there is no room for both.
        let narrow = width < SQL_BELOW;
        let sql_panel = if narrow {
            egui::Panel::bottom(Id::unique(("qb_sql_below", self.id)))
                .default_size(ui.available_height() * 0.3)
        } else {
            egui::Panel::right(Id::unique(("qb_sql", self.id))).default_size(320.0)
        };
        sql_panel
            .resizable(true)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| {
                if narrow {
                    ui.columns(2, |sides| {
                        self.sql_text(&mut sides[0], 1.0);
                        egui::ScrollArea::both()
                            .id_salt(("qb_details", self.id))
                            .auto_shrink([false, false])
                            .show(&mut sides[1], |ui| changed |= self.sql_details(ui));
                    });
                } else {
                    self.sql_text(ui, 0.6);
                    ui.add_space(6.0);
                    changed |= self.sql_details(ui);
                }
            });
        let available = ui.available_height();
        egui::Panel::bottom(Id::unique(("qb_grid_panel", self.id)))
            .resizable(true)
            .default_size(available * 0.38)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| {
                ui.label(RichText::new(t("Query_Grid")).family(theme::semibold_family()));
                changed |= self.grid(ui);
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            changed |= self.diagram(ui);
        });

        if changed {
            self.refresh();
        }
        match action {
            Some(0) => self.send_sql(state, self.sql.clone(), true),
            Some(1) => self.keep_in_editor(state),
            Some(2) => {
                self.view_name = Some(String::new());
                self.view_name_focus = true;
            }
            _ => {}
        }
        self.view_name_dialog(ui, state);
        self.load_sql_dialog(ui, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{ColumnDefinition, MetadataNodeKind};

    fn test_dialect() -> Arc<dyn gogosql_sql::Dialect> {
        gogosql_providers::all()[0].dialect()
    }

    fn node(name: &str) -> MetadataNode {
        MetadataNode::new(name, name, MetadataNodeKind::Table)
    }

    fn builder(state: &AppState) -> QueryBuilderDocument {
        let registry = gogosql_providers::registry();
        let id = gogosql_abstractions::ProviderId::new("postgresql");
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "q".into(),
            provider_id: id.clone(),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let session = Arc::new(Session::new(
            registry.get_required(&id).expect("provider"),
            descriptor,
        ));
        QueryBuilderDocument::new(state, 1, session, None)
    }

    #[test]
    fn loading_sql_again_cancels_the_first_load_and_clear_cancels_pending_boxes() {
        use crate::documents::test_support::{raised, state, until_cancelled};
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let mut doc = builder(&state);
        let (first, work) = until_cancelled::<LoadedTables>();
        let read =
            gogosql_sql::query_reader::read("SELECT a FROM t", doc.session.dialect().as_ref())
                .expect("readable");
        doc.loading = Some((read, state.spawn(BackgroundTaskDescriptor::new("t"), work)));
        doc.start_load(&state, "SELECT b FROM u");
        assert!(raised(&first), "the first load is cancelled");

        let (adding, work) = until_cancelled();
        doc.adding
            .push(state.spawn(BackgroundTaskDescriptor::new("t"), work));
        doc.clear();
        assert!(doc.adding.is_empty());
        assert!(raised(&adding), "a box still being read is cancelled");
    }

    #[test]
    fn a_loaded_source_matches_the_catalogue_under_the_engine_rule() {
        let available = vec![node("Orders"), node("orders")];
        let source = QuerySource {
            name: "orders".into(),
            schema_name: None,
            catalog_name: None,
            alias: "o".into(),
        };
        let exact = gogosql_sql::identifiers::IdentifierRules::EXACT;
        let found = catalogue_node(&available, exact, &source);
        assert_eq!(
            found.id, "orders",
            "the exact name, not the first case-insensitive one"
        );
        let unquoted = QuerySource {
            name: "ORDERS".into(),
            ..source
        };
        assert_eq!(
            catalogue_node(&[node("orders")], exact, &unquoted).id,
            "orders",
            "an unquoted word still finds its table"
        );
    }

    #[test]
    fn a_wide_table_scrolls_so_column_twenty_can_be_ticked_and_joined() {
        let mut design = QueryDesign::new();
        let definition = TableDefinition {
            name: "orders".into(),
            columns: (1..=30)
                .map(|i| ColumnDefinition::new(format!("c{i}"), "integer"))
                .collect(),
            ..Default::default()
        };
        let alias = design.add_table(node("orders"), Some(&definition));
        let table = design.table(&alias).expect("added");
        assert!(table.shown_columns().all(|(i, _, _)| i < MAX_ROWS));
        // Out of view below: a join line meets the box's bottom edge.
        assert_eq!(table.column_y("c20"), Some(box_rect(table).height()));
        let table = design.tables.first_mut().expect("added");
        table.scroll_by(100.0);
        assert_eq!(table.first_row(), 30 - MAX_ROWS);
        let shown: Vec<&str> = table
            .shown_columns()
            .map(|(_, _, c)| c.name.as_str())
            .collect();
        assert!(shown.contains(&"c20"), "{shown:?}");
        assert!(table.column_y("c20").expect("shown") < box_rect(table).height());
        table.scroll_by(-100.0);
        assert_eq!(table.first_row(), 0);
        design.toggle_column(&alias, "c20");
        assert!(design.outputs.iter().any(|o| o.column == "c20"));
    }

    fn definition(name: &str, columns: &[&str]) -> TableDefinition {
        TableDefinition {
            name: name.into(),
            columns: columns
                .iter()
                .map(|c| ColumnDefinition::new(*c, "int"))
                .collect(),
            ..Default::default()
        }
    }

    fn two_tables() -> QueryDesign {
        let mut design = QueryDesign::new();
        design.add_table(
            node("customers"),
            Some(&definition("customers", &["id", "name"])),
        );
        design.add_table(
            node("orders"),
            Some(&definition("orders", &["id", "customer_id"])),
        );
        design
    }

    #[test]
    fn an_unjoined_table_is_a_cross_join_and_warned() {
        let mut design = two_tables();
        design.toggle_column("t1", "name");
        let query = design.to_query(test_dialect().as_ref());
        assert_eq!(query.joins[0].kind, JoinKind::Cross);
        assert!(
            design
                .warnings(&query, test_dialect().as_ref())
                .iter()
                .any(|w| *w == t("Query_Warning_CrossJoin"))
        );
    }

    #[test]
    fn a_line_drawn_backwards_is_mirrored() {
        let mut design = two_tables();
        // Dragged from orders (placed second) onto customers (placed first).
        assert!(design.add_join(("t2", "customer_id"), ("t1", "id")));
        assert!(
            !design.add_join(("t1", "id"), ("t2", "customer_id")),
            "the same join twice"
        );
        design.joins[0].kind = JoinKind::Left;
        let query = design.to_query(test_dialect().as_ref());
        assert_eq!(query.joins[0].kind, JoinKind::Right);
        assert_eq!(query.joins[0].left_alias, "t1");
        assert_eq!(query.joins[0].left_column, "id");
        assert_eq!(query.joins[0].right_column, "customer_id");
    }

    #[test]
    fn every_line_between_two_tables_is_a_condition() {
        let mut design = two_tables();
        design.add_join(("t1", "id"), ("t2", "customer_id"));
        design.add_join(("t1", "name"), ("t2", "id"));
        let query = design.to_query(test_dialect().as_ref());
        assert_eq!(query.joins[0].more_conditions.len(), 1);
    }

    #[test]
    fn removing_a_table_removes_what_names_it() {
        let mut design = two_tables();
        design.add_join(("t1", "id"), ("t2", "customer_id"));
        design.toggle_column("t2", "id");
        design.having.push(HavingRow {
            aggregate: AggregateFunction::Sum,
            alias: "t2".into(),
            column: "id".into(),
            operator: FilterOperator::GreaterThan,
            value: "1".into(),
            value_kind: QueryValueKind::Number,
            is_or: false,
        });
        design.remove_table("t2");
        assert!(design.joins.is_empty() && design.outputs.is_empty());
        assert!(
            design.having.is_empty(),
            "a HAVING over a removed box goes too"
        );
    }

    #[test]
    fn sorts_follow_the_order_they_were_switched_on_and_grouping_is_checked() {
        let mut design = two_tables();
        design.add_join(("t1", "id"), ("t2", "customer_id"));
        design.toggle_column("t1", "name");
        design.toggle_column("t2", "id");
        design.set_sort(1, SortDirection::Descending);
        design.set_sort(0, SortDirection::Ascending);
        let query = design.to_query(test_dialect().as_ref());
        assert_eq!(query.sorts[0].column, "id");
        assert!(query.sorts[0].descending);
        design.outputs[0].aggregate = AggregateFunction::Count;
        let query = design.to_query(test_dialect().as_ref());
        assert_eq!(
            design.warnings(&query, test_dialect().as_ref()).len(),
            1,
            "{:?}",
            design.warnings(&query, test_dialect().as_ref())
        );
        assert!(design.sort_priorities_valid());
        design.outputs[0].sort_priority = design.outputs[1].sort_priority;
        assert!(!design.sort_priorities_valid());
        design.outputs[0].sort_priority = 0;
        assert!(!design.sort_priorities_valid());
    }

    #[test]
    fn clearing_starts_a_new_generation() {
        let mut design = two_tables();
        let before = design.generation;
        design.clear();
        assert_ne!(design.generation, before);
        assert_eq!(design.add_table(node("a"), None), "t1");
    }

    #[test]
    fn the_sql_is_written_in_the_dialect() {
        let mut design = two_tables();
        design.add_join(("t1", "id"), ("t2", "customer_id"));
        design.toggle_column("t1", "name");
        let dialect = gogosql_providers::all()[0].dialect();
        let sql = gogosql_sql::query_writer::write(
            dialect.as_ref(),
            &design.to_query(test_dialect().as_ref()),
        );
        assert!(sql.contains("JOIN") && sql.contains("LIMIT 200"), "{sql}");
    }

    #[test]
    fn a_view_keeps_neither_the_preview_limit_nor_the_sorts() {
        let mut design = two_tables();
        design.add_join(("t1", "id"), ("t2", "customer_id"));
        design.toggle_column("t1", "name");
        design.set_sort(0, SortDirection::Ascending);
        assert!(design.has_row_limit);
        for provider in gogosql_providers::all() {
            let dialect = provider.dialect();
            let sql = design.create_view(dialect.as_ref(), "v").expect("written");
            let upper = sql.to_uppercase();
            assert!(upper.contains("JOIN"), "{sql}");
            for banned in ["LIMIT", "TOP", "FETCH FIRST", "ORDER BY", "200"] {
                assert!(!upper.contains(banned), "{banned} in {sql}");
            }
        }
    }
}
