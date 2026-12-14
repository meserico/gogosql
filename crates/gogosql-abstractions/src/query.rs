//! A SELECT described as data: the query builder edits this, one writer per dialect turns it
//! into text, so quoting rules live in exactly one place.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum JoinKind {
    #[default]
    Inner,
    Left,
    Right,
    Full,
    /// Spelled out rather than implied: an unconnected table multiplies the result.
    Cross,
    /// A pseudo-join: keeps the rows that have a match, written as `WHERE EXISTS (...)`.
    Exists,
    /// A pseudo-join: keeps the rows that have no match, written as `WHERE NOT EXISTS (...)`.
    NotExists,
}

impl JoinKind {
    pub const OFFERED: [Self; 6] = [
        Self::Inner,
        Self::Left,
        Self::Right,
        Self::Full,
        Self::Exists,
        Self::NotExists,
    ];
    /// Whether the join only filters the rows (EXISTS / NOT EXISTS) and adds no columns.
    pub fn is_semi(self) -> bool {
        matches!(self, Self::Exists | Self::NotExists)
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Inner => "Enum_JoinKind_Inner",
            Self::Left => "Enum_JoinKind_Left",
            Self::Right => "Enum_JoinKind_Right",
            Self::Full => "Enum_JoinKind_Full",
            Self::Cross => "Enum_JoinKind_Cross",
            Self::Exists => "Enum_JoinKind_Exists",
            Self::NotExists => "Enum_JoinKind_NotExists",
        }
    }
    /// The same join seen from the other side.
    pub fn mirrored(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FilterOperator {
    #[default]
    Equals,
    NotEquals,
    LessThan,
    LessOrEqual,
    GreaterThan,
    GreaterOrEqual,
    Contains,
    StartsWith,
    EndsWith,
    IsNull,
    IsNotNull,
    In,
}

impl FilterOperator {
    pub const ALL: [Self; 12] = [
        Self::Equals,
        Self::NotEquals,
        Self::LessThan,
        Self::LessOrEqual,
        Self::GreaterThan,
        Self::GreaterOrEqual,
        Self::Contains,
        Self::StartsWith,
        Self::EndsWith,
        Self::IsNull,
        Self::IsNotNull,
        Self::In,
    ];
    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Equals => "Enum_FilterOperator_Equals",
            Self::NotEquals => "Enum_FilterOperator_NotEquals",
            Self::LessThan => "Enum_FilterOperator_LessThan",
            Self::LessOrEqual => "Enum_FilterOperator_LessOrEqual",
            Self::GreaterThan => "Enum_FilterOperator_GreaterThan",
            Self::GreaterOrEqual => "Enum_FilterOperator_GreaterOrEqual",
            Self::Contains => "Enum_FilterOperator_Contains",
            Self::StartsWith => "Enum_FilterOperator_StartsWith",
            Self::EndsWith => "Enum_FilterOperator_EndsWith",
            Self::IsNull => "Enum_FilterOperator_IsNull",
            Self::IsNotNull => "Enum_FilterOperator_IsNotNull",
            Self::In => "Enum_FilterOperator_In",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QueryValueKind {
    /// Escaped by the dialect.
    #[default]
    Text,
    /// Written as typed once it reads as a number; otherwise it becomes text, never raw SQL.
    Number,
    /// SQL the user explicitly marked as their own.
    Expression,
}

impl QueryValueKind {
    pub const ALL: [Self; 3] = [Self::Text, Self::Number, Self::Expression];
    pub fn key(self) -> &'static str {
        match self {
            Self::Text => "Enum_QueryValueKind_Text",
            Self::Number => "Enum_QueryValueKind_Number",
            Self::Expression => "Enum_QueryValueKind_Expression",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AggregateFunction {
    #[default]
    None,
    Count,
    CountDistinct,
    Sum,
    Average,
    Minimum,
    Maximum,
}

impl AggregateFunction {
    pub const ALL: [Self; 7] = [
        Self::None,
        Self::Count,
        Self::CountDistinct,
        Self::Sum,
        Self::Average,
        Self::Minimum,
        Self::Maximum,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::None => "Enum_AggregateFunction_None",
            Self::Count => "Enum_AggregateFunction_Count",
            Self::CountDistinct => "Enum_AggregateFunction_CountDistinct",
            Self::Sum => "Enum_AggregateFunction_Sum",
            Self::Average => "Enum_AggregateFunction_Average",
            Self::Minimum => "Enum_AggregateFunction_Minimum",
            Self::Maximum => "Enum_AggregateFunction_Maximum",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuerySource {
    pub name: String,
    pub schema_name: Option<String>,
    /// The database of a three-part name (`db.dbo.t`), kept so the query reads the same table.
    pub catalog_name: Option<String>,
    pub alias: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryJoinCondition {
    pub left_alias: String,
    pub left_column: String,
    pub right_column: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryJoin {
    pub kind: JoinKind,
    pub source: QuerySource,
    pub left_alias: String,
    pub left_column: String,
    pub right_column: String,
    /// More column pairs the join also has to match.
    pub more_conditions: Vec<QueryJoinCondition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryProjection {
    pub alias: String,
    pub column: String,
    pub aggregate: AggregateFunction,
    pub output_alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryFilter {
    pub alias: String,
    pub column: String,
    pub operator: FilterOperator,
    pub value: Option<String>,
    pub value_kind: QueryValueKind,
    /// Joined to the previous condition with OR instead of AND.
    pub is_or: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuerySort {
    pub alias: String,
    pub column: String,
    pub descending: bool,
}

/// A condition on an aggregate, written in HAVING.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryHaving {
    pub aggregate: AggregateFunction,
    /// The column the aggregate reads; `alias`/`column` may be empty for `COUNT(*)`.
    pub filter: QueryFilter,
}

/// How a further SELECT is combined with the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SetOperator {
    #[default]
    Union,
    UnionAll,
    Intersect,
    Except,
}

impl SetOperator {
    pub const ALL: [Self; 4] = [Self::Union, Self::UnionAll, Self::Intersect, Self::Except];
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Union => "UNION",
            Self::UnionAll => "UNION ALL",
            Self::Intersect => "INTERSECT",
            Self::Except => "EXCEPT",
        }
    }
}

/// A SELECT appended to another with UNION / INTERSECT / EXCEPT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryUnion {
    pub operator: SetOperator,
    pub query: SelectQuery,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectQuery {
    pub from: Option<QuerySource>,
    pub joins: Vec<QueryJoin>,
    /// Empty means every column.
    pub projections: Vec<QueryProjection>,
    pub filters: Vec<QueryFilter>,
    pub sorts: Vec<QuerySort>,
    pub is_distinct: bool,
    pub row_limit: Option<u32>,
    /// Conditions on aggregates (HAVING).
    pub having: Vec<QueryHaving>,
    /// Further SELECTs combined with this one; the sorts and the row limit apply to the whole.
    pub unions: Vec<QueryUnion>,
}

/// Where an engine expects a row limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowLimitPlacement {
    /// `LIMIT n`: SQLite, PostgreSQL, MySQL, DuckDB.
    TrailingLimit,
    /// `FETCH FIRST n ROWS ONLY`: Oracle.
    TrailingFetchFirst,
    /// `TOP (n)`: SQL Server.
    LeadingTop,
    /// `SELECT * FROM (<query>) WHERE ROWNUM <= n`: Oracle before 12c, which has no FETCH FIRST.
    /// The query is wrapped whole, so its ORDER BY is applied before the rows are counted.
    WrappingRownum,
}

impl RowLimitPlacement {
    /// The syntax, as shown to the user (Server properties).
    pub fn syntax(self) -> &'static str {
        match self {
            RowLimitPlacement::TrailingLimit => "LIMIT n",
            RowLimitPlacement::TrailingFetchFirst => "FETCH FIRST n ROWS ONLY",
            RowLimitPlacement::LeadingTop => "TOP (n)",
            RowLimitPlacement::WrappingRownum => "WHERE ROWNUM <= n",
        }
    }

    /// Whether the placement has an OFFSET form to read one page of a table with.
    pub fn can_page(self) -> bool {
        self != RowLimitPlacement::WrappingRownum
    }

    /// Oracle's row limit for a server of this version (`11.2.0.4.0`, or `11.02.0040` as an
    /// ODBC driver reports it): FETCH FIRST from 12c, ROWNUM before. A version that does not
    /// parse is taken as a current server. The one rule for the native provider and ODBC.
    pub fn for_oracle_version(version: &str) -> Self {
        let major = version
            .trim()
            .split('.')
            .next()
            .and_then(|m| m.trim().parse::<u32>().ok());
        match major {
            Some(major) if major < 12 => RowLimitPlacement::WrappingRownum,
            _ => RowLimitPlacement::TrailingFetchFirst,
        }
    }
}
