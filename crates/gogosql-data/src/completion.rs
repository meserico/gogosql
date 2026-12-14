//! Session-backed completion.
//!
//! Everything proposed is something the engine really has. The catalogue is read on demand and
//! cached — a database with tens of thousands of objects must not be loaded to type a letter —
//! and a name is proposed only after the catalogue has answered, so a slow server delays the list
//! rather than filling it with guesses.

use crate::session::Session;
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind};
use gogosql_sql::completion::{
    self, CompletionContext, CompletionItem, CompletionItemKind, CompletionSource,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a read of the catalogue is trusted. A table created or a column added after the first
/// proposal used to stay unknown to completion until the connection was reopened.
const CACHE_LIFETIME: Duration = Duration::from_secs(60);

/// What completion read from one session's catalogue; lives in the session. Readers get the
/// cached lists behind an `Arc`, so a keystroke borrows them instead of copying thousands of
/// nodes.
#[derive(Default)]
pub(crate) struct CompletionCache {
    /// Columns per lower-cased `schema.table` (or `table`).
    columns: HashMap<String, (Arc<[CompletionItem]>, Instant)>,
    objects: Option<(Arc<Relations>, Instant)>,
}

/// The relations of one catalogue walk, indexed by lower-cased name.
#[derive(Default)]
struct Relations {
    nodes: Vec<MetadataNode>,
    /// Lower-cased name → indexes into `nodes`, in catalogue order.
    by_name: HashMap<String, Vec<usize>>,
    /// The lower-cased schemas the walk met.
    schemas: HashSet<String>,
    /// The same schemas as the catalogue spells them, in the order met.
    schema_names: Vec<String>,
    /// Whether the walk saw every relation (no budget or depth cut).
    complete: bool,
}

impl Relations {
    fn new(nodes: Vec<MetadataNode>, complete: bool) -> Self {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::with_capacity(nodes.len());
        let mut schemas = HashSet::new();
        let mut schema_names = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            by_name.entry(node.name.to_lowercase()).or_default().push(i);
            if let Some(schema) = &node.schema_name
                && schemas.insert(schema.to_lowercase())
            {
                schema_names.push(schema.clone());
            }
        }
        Self {
            nodes,
            by_name,
            schemas,
            schema_names,
            complete,
        }
    }

    /// The relation called `name` (in `schema`, when given), case-insensitively.
    fn find(&self, schema: Option<&str>, name: &str) -> Option<&MetadataNode> {
        self.by_name
            .get(&name.to_lowercase())?
            .iter()
            .map(|&i| &self.nodes[i])
            .find(|n| {
                schema.is_none_or(|s| {
                    n.schema_name
                        .as_deref()
                        .is_some_and(|ns| ns.eq_ignore_ascii_case(s))
                })
            })
    }
}

/// Whether `text` starts with the already lower-cased `prefix`, ignoring case, without
/// allocating (it runs over every cached name on each keystroke).
fn starts_with_ci(text: &str, prefix: &str) -> bool {
    let mut lowered = text.chars().flat_map(char::to_lowercase);
    prefix.chars().all(|p| lowered.next() == Some(p))
}

/// Keywords, tables, columns and aliases for the text at `caret` (byte offset).
pub fn complete(
    session: &Session,
    text: &str,
    caret: usize,
) -> GgsResult<(CompletionContext, Vec<CompletionItem>)> {
    let caret = caret.min(text.len());
    let context = completion::describe(text, caret);
    let sources = completion::read_sources(text, caret, Some(session.dialect().splitter_options()));
    let prefix = context.prefix.to_lowercase();

    // Only the items matching the prefix are copied out of the cached lists.
    let mut matched = Vec::new();
    match context.qualifier.as_deref() {
        Some(qualifier) if !qualifier.is_empty() => {
            let columns = columns_of(session, qualifier, &sources)?;
            matched.extend(
                columns
                    .iter()
                    .filter(|c| starts_with_ci(&c.text, &prefix))
                    .cloned(),
            );
            // `hr.` names a schema unless the statement made it an alias: its relations.
            if !sources
                .iter()
                .any(|s| s.alias.eq_ignore_ascii_case(qualifier))
            {
                let relations = objects(session)?;
                if relations.schemas.contains(&qualifier.to_lowercase()) {
                    matched.extend(
                        relations
                            .nodes
                            .iter()
                            .filter(|n| {
                                n.schema_name
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(qualifier))
                                    && starts_with_ci(&n.name, &prefix)
                            })
                            .map(relation_item),
                    );
                }
            }
        }
        _ => unqualified(session, &sources, &prefix, &mut matched)?,
    }
    matched.sort_by_cached_key(|item| (rank(item.kind), item.text.to_lowercase()));
    Ok((context, matched))
}

/// The order kinds are listed in.
fn rank(kind: CompletionItemKind) -> u8 {
    match kind {
        CompletionItemKind::Keyword => 0,
        CompletionItemKind::Table => 1,
        CompletionItemKind::Column => 2,
        CompletionItemKind::Alias => 3,
        CompletionItemKind::Schema => 4,
    }
}

fn unqualified(
    session: &Session,
    sources: &[CompletionSource],
    prefix: &str,
    items: &mut Vec<CompletionItem>,
) -> GgsResult<()> {
    // The columns of what the statement already reads from come first: they are what the user is
    // most likely typing, and they are the part a keyword list can never supply.
    for source in sources {
        let columns = columns_of(session, &source.alias, sources)?;
        items.extend(
            columns
                .iter()
                .filter(|c| starts_with_ci(&c.text, prefix))
                .cloned(),
        );
        if starts_with_ci(&source.alias, prefix) {
            items.push(CompletionItem {
                text: source.alias.clone(),
                kind: CompletionItemKind::Alias,
                detail: Some(source.name.clone()),
            });
        }
    }

    let relations = objects(session)?;
    items.extend(
        relations
            .nodes
            .iter()
            .filter(|n| starts_with_ci(&n.name, prefix))
            .map(relation_item),
    );
    items.extend(
        relations
            .schema_names
            .iter()
            .filter(|s| starts_with_ci(s, prefix))
            .map(|s| CompletionItem {
                text: s.clone(),
                kind: CompletionItemKind::Schema,
                detail: None,
            }),
    );

    for keyword in session.dialect().keywords() {
        if starts_with_ci(keyword, prefix) {
            items.push(CompletionItem {
                text: (*keyword).to_string(),
                kind: CompletionItemKind::Keyword,
                detail: None,
            });
        }
    }
    Ok(())
}

/// A table, view or materialized view as a proposal.
fn relation_item(node: &MetadataNode) -> CompletionItem {
    CompletionItem {
        text: node.name.clone(),
        kind: CompletionItemKind::Table,
        detail: node.schema_name.clone(),
    }
}

/// The columns of a relation, read from its properties (`Detail_Columns`: name, then type),
/// which every engine describes for tables, views and materialized views alike; the table
/// designer's definition exists for tables only, so views used to offer no column at all.
fn relation_columns(session: &Session, node: &MetadataNode) -> GgsResult<Vec<CompletionItem>> {
    Ok(session
        .detail(node)?
        .and_then(|d| {
            d.tables
                .into_iter()
                .find(|t| t.title_key == "Detail_Columns")
        })
        .map(|table| {
            table
                .rows
                .into_iter()
                .filter_map(|row| {
                    let mut cells = row.into_iter();
                    let text = cells.next().filter(|n| !n.is_empty())?;
                    Some(CompletionItem {
                        text,
                        kind: CompletionItemKind::Column,
                        detail: cells.next().filter(|t| !t.is_empty()),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

fn columns_of(
    session: &Session,
    qualifier: &str,
    sources: &[CompletionSource],
) -> GgsResult<Arc<[CompletionItem]>> {
    // The qualifier is an alias when the statement declared one, and otherwise a table name:
    // resolving it the other way round would offer the columns of a table the user is not in.
    let source = sources
        .iter()
        .find(|s| s.alias.eq_ignore_ascii_case(qualifier));
    let name = source.map_or(qualifier, |s| s.name.as_str());
    let schema = source.and_then(|s| s.schema_name.as_deref());

    // Keyed by schema as well: with hr.users and sales.users, "u." after FROM hr.users u proposed
    // whichever users table the catalogue listed first.
    let key = match schema {
        Some(s) => format!("{s}.{name}"),
        None => name.to_string(),
    }
    .to_lowercase();

    if let Some((items, read_at)) = session.completion_cache.lock().columns.get(&key)
        && read_at.elapsed() < CACHE_LIFETIME
    {
        return Ok(items.clone());
    }

    let relations = objects(session)?;
    let Some(node) = relations.find(schema, name) else {
        return Ok(Arc::from(Vec::new()));
    };

    let columns: Arc<[CompletionItem]> = relation_columns(session, node)?.into();

    session
        .completion_cache
        .lock()
        .columns
        .insert(key, (columns.clone(), Instant::now()));
    Ok(columns)
}

/// The relations of the catalogue (read at most once per [`CACHE_LIFETIME`]).
fn objects(session: &Session) -> GgsResult<Arc<Relations>> {
    {
        let cache = session.completion_cache.lock();
        if let Some((relations, read_at)) = &cache.objects
            && read_at.elapsed() < CACHE_LIFETIME
        {
            return Ok(relations.clone());
        }
    }

    let mut found = Vec::new();
    let mut budget = WalkBudget {
        listings: MAX_LISTINGS,
        cut: false,
    };
    for root in session.roots()? {
        collect(session, &root, &mut found, 0, &mut budget)?;
    }
    let complete = !budget.cut && found.len() < MAX_OBJECTS;
    let relations = Arc::new(Relations::new(found, complete));
    session.completion_cache.lock().objects = Some((relations.clone(), Instant::now()));
    Ok(relations)
}

/// What kind of name the catalogue does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownKind {
    Table,
    Column,
}

/// A name in the text the catalogue does not know, as a byte range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownName {
    pub start: usize,
    pub end: usize,
    pub kind: UnknownKind,
    pub name: String,
    /// For a column, the table it was looked for in.
    pub table: Option<String>,
}

/// The tables and qualified columns of `text` that the session's catalogue does not have.
///
/// Conservative by design: tables are checked only when the catalogue walk was complete, and
/// only against schemas the catalogue knows; columns only when their qualifier resolves to a
/// known table whose columns could be read. CTEs, objects the script creates, temporary tables,
/// table variables, derived tables, calls and the engines' dictionaries are never flagged.
pub fn unknown_names(session: &Session, text: &str) -> GgsResult<Vec<UnknownName>> {
    use gogosql_sql::references::{declared_names, statement_references};
    let dialect = session.dialect();
    let options = dialect.splitter_options().clone();
    let declared: Vec<String> = declared_names(text, Some(&options))
        .into_iter()
        .map(|n| n.to_lowercase())
        .collect();
    let relations = objects(session)?;
    let complete = relations.complete;
    let schemas = &relations.schemas;
    let find = |schema: Option<&str>, name: &str| relations.find(schema, name);
    let mut out = Vec::new();
    for statement in dialect.split(text) {
        let Some(body) =
            text.get(statement.start_offset..statement.start_offset + statement.length)
        else {
            continue;
        };
        let refs = statement_references(body, statement.start_offset, Some(&options));
        for table in &refs.tables {
            if declared.contains(&table.name.to_lowercase()) {
                continue;
            }
            let known_schema = table
                .schema
                .as_deref()
                .is_none_or(|s| schemas.contains(&s.to_lowercase()));
            if complete && known_schema && find(table.schema.as_deref(), &table.name).is_none() {
                out.push(UnknownName {
                    start: table.start,
                    end: table.end,
                    kind: UnknownKind::Table,
                    name: table.name.clone(),
                    table: None,
                });
            }
        }
        for column in &refs.columns {
            if column.column == "*" {
                continue;
            }
            let Some(table) = refs.resolve(&column.qualifier) else {
                continue;
            };
            if declared.contains(&table.name.to_lowercase())
                || find(table.schema.as_deref(), &table.name).is_none()
            {
                continue;
            }
            let qualifier = match &table.schema {
                Some(s) => format!("{s}.{}", table.name),
                None => table.name.clone(),
            };
            let sources = [CompletionSource {
                name: table.name.clone(),
                schema_name: table.schema.clone(),
                alias: qualifier.clone(),
            }];
            let columns = columns_of(session, &qualifier, &sources)?;
            if !columns.is_empty()
                && !columns
                    .iter()
                    .any(|c| c.text.eq_ignore_ascii_case(&column.column))
            {
                out.push(UnknownName {
                    start: column.start,
                    end: column.end,
                    kind: UnknownKind::Column,
                    name: column.column.clone(),
                    table: Some(table.name.clone()),
                });
            }
        }
    }
    Ok(out)
}

/// The most catalogue listings (one round trip each) a single walk makes, and the most objects it
/// keeps: on a server with many databases and schemas the first completion must answer in a
/// bounded time, offering what was found rather than walking everything.
const MAX_LISTINGS: usize = 64;
const MAX_OBJECTS: usize = 20_000;

struct WalkBudget {
    listings: usize,
    /// A container was left unread (budget, depth or object cap).
    cut: bool,
}

fn collect(
    session: &Session,
    node: &MetadataNode,
    found: &mut Vec<MetadataNode>,
    depth: usize,
    budget: &mut WalkBudget,
) -> GgsResult<()> {
    if node.is_relation() {
        if found.len() < MAX_OBJECTS {
            found.push(node.clone());
        }
        return Ok(());
    }
    let container = matches!(
        node.kind,
        MetadataNodeKind::Folder | MetadataNodeKind::Database | MetadataNodeKind::Schema
    );
    if !container {
        return Ok(());
    }
    if depth >= 3 || budget.listings == 0 || found.len() >= MAX_OBJECTS {
        budget.cut = true;
        return Ok(());
    }
    budget.listings -= 1;
    for child in session.children(node)? {
        collect(session, &child, found, depth + 1, budget)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeProvider, descriptor};
    use gogosql_abstractions::CancellationToken;

    #[test]
    fn the_relation_index_finds_names_ignoring_case_and_by_schema() {
        let node = |schema: &str, name: &str| {
            let mut n =
                MetadataNode::new(format!("{schema}.{name}"), name, MetadataNodeKind::Table);
            n.schema_name = Some(schema.into());
            n
        };
        let r = Relations::new(vec![node("hr", "Users"), node("Sales", "users")], true);
        assert_eq!(
            r.find(None, "USERS").unwrap().schema_name.as_deref(),
            Some("hr")
        );
        assert_eq!(
            r.find(Some("sales"), "users")
                .unwrap()
                .schema_name
                .as_deref(),
            Some("Sales")
        );
        assert!(r.find(Some("x"), "users").is_none());
        assert!(r.schemas.contains("sales"));
        assert!(starts_with_ci("Users", "us") && starts_with_ci("x", ""));
        assert!(!starts_with_ci("U", "us"));
    }

    fn open() -> Session {
        let s = Session::new(FakeProvider::new(), descriptor(false));
        s.open(&CancellationToken::none()).unwrap();
        s
    }

    fn complete_at(session: &Session, marked: &str) -> Vec<CompletionItem> {
        let caret = marked.find('|').unwrap();
        let text = marked.replacen('|', "", 1);
        complete(session, &text, caret).unwrap().1
    }

    #[test]
    fn tables_are_offered() {
        let s = open();
        let items = complete_at(&s, "SELECT * FROM pe|");
        assert!(
            items
                .iter()
                .any(|i| i.text == "people" && i.kind == CompletionItemKind::Table)
        );
    }

    #[test]
    fn a_qualified_name_offers_that_tables_columns() {
        let s = open();
        let mut cols: Vec<String> = complete_at(&s, "SELECT people.| FROM people")
            .into_iter()
            .filter(|i| i.kind == CompletionItemKind::Column)
            .map(|i| i.text)
            .collect();
        cols.sort();
        assert_eq!(cols, vec!["city", "id", "name"]);
    }

    #[test]
    fn each_side_of_a_join_keeps_its_own_columns() {
        let s = open();
        let left = complete_at(
            &s,
            "SELECT a.| FROM people a JOIN pets b ON a.id = b.owner_id",
        );
        let right = complete_at(
            &s,
            "SELECT b.| FROM people a JOIN pets b ON a.id = b.owner_id",
        );
        assert!(left.iter().any(|i| i.text == "city"));
        assert!(!left.iter().any(|i| i.text == "nickname"));
        assert!(right.iter().any(|i| i.text == "nickname"));
    }

    #[test]
    fn a_view_offers_its_columns() {
        let s = open();
        let cols: Vec<String> = complete_at(&s, "SELECT v.| FROM pet_names v")
            .into_iter()
            .filter(|i| i.kind == CompletionItemKind::Column)
            .map(|i| i.text)
            .collect();
        assert_eq!(cols, vec!["nickname"]);
    }

    #[test]
    fn schemas_are_offered_and_a_schema_qualifier_lists_its_relations() {
        let s = open();
        assert!(
            complete_at(&s, "SELECT * FROM ma|")
                .iter()
                .any(|i| i.text == "main" && i.kind == CompletionItemKind::Schema)
        );
        let tables: Vec<String> = complete_at(&s, "SELECT * FROM main.pe|")
            .into_iter()
            .filter(|i| i.kind == CompletionItemKind::Table)
            .map(|i| i.text)
            .collect();
        assert_eq!(tables, vec!["people", "pet_names", "pets"]);
        // An alias called like the schema wins.
        assert!(
            complete_at(&s, "SELECT main.| FROM people main")
                .iter()
                .all(|i| i.kind == CompletionItemKind::Column)
        );
    }

    #[test]
    fn a_qualifier_that_names_nothing_offers_nothing() {
        let s = open();
        assert!(complete_at(&s, "SELECT nowhere.| FROM people").is_empty());
    }

    #[test]
    fn keywords_and_aliases_are_offered() {
        let s = open();
        assert!(
            complete_at(&s, "SELECT * FROM people WHE|")
                .iter()
                .any(|i| i.text == "WHERE")
        );
        assert!(
            complete_at(&s, "SELECT | FROM people AS p")
                .iter()
                .any(|i| i.text == "p" && i.kind == CompletionItemKind::Alias)
        );
    }

    #[test]
    fn the_catalogue_is_read_once_while_cached() {
        let provider = FakeProvider::new();
        let s = Session::new(provider.clone(), descriptor(false));
        s.open(&CancellationToken::none()).unwrap();
        complete_at(&s, "SELECT * FROM pe|");
        let loads = provider
            .catalog
            .loads
            .load(std::sync::atomic::Ordering::SeqCst);
        complete_at(&s, "SELECT * FROM pe|");
        assert_eq!(
            provider
                .catalog
                .loads
                .load(std::sync::atomic::Ordering::SeqCst),
            loads
        );
    }

    #[test]
    fn unknown_tables_and_columns_are_found() {
        let s = open();
        let text = "SELECT p.name, p.nope, x.y FROM people p JOIN missing m ON 1 = 1;\n\
                    WITH c AS (SELECT 1) SELECT * FROM c;\n\
                    SELECT * FROM main.pets, other.t, #tmp";
        let found = unknown_names(&s, text).unwrap();
        let names: Vec<(UnknownKind, &str)> =
            found.iter().map(|u| (u.kind, u.name.as_str())).collect();
        assert_eq!(
            names,
            vec![
                (UnknownKind::Table, "missing"),
                (UnknownKind::Column, "nope")
            ]
        );
        let column = &found[1];
        assert_eq!(&text[column.start..column.end], "nope");
        assert_eq!(column.table.as_deref(), Some("people"));
    }
}
