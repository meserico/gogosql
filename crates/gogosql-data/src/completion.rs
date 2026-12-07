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
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a read of the catalogue is trusted. A table created or a column added after the first
/// proposal used to stay unknown to completion until the connection was reopened.
const CACHE_LIFETIME: Duration = Duration::from_secs(60);

/// What completion read from one session's catalogue; lives in the session.
#[derive(Default)]
pub(crate) struct CompletionCache {
    /// Columns per lower-cased `schema.table` (or `table`).
    columns: HashMap<String, (Vec<CompletionItem>, Instant)>,
    objects: Option<(Vec<MetadataNode>, Instant)>,
    /// Whether the last walk of the catalogue saw every relation (no budget or depth cut).
    objects_complete: bool,
}

/// Keywords, tables, columns and aliases for the text at `caret` (byte offset).
pub fn complete(
    session: &Session,
    text: &str,
    caret: usize,
) -> GgsResult<(CompletionContext, Vec<CompletionItem>)> {
    let caret = caret.min(text.len());
    let context = completion::describe(text, caret);
    let sources = completion::read_sources(text, caret);

    let items = match context.qualifier.as_deref() {
        Some(qualifier) if !qualifier.is_empty() => columns_of(session, qualifier, &sources)?,
        _ => unqualified(session, &sources)?,
    };

    let prefix = context.prefix.to_lowercase();
    let mut matched: Vec<CompletionItem> = items
        .into_iter()
        .filter(|item| item.text.to_lowercase().starts_with(&prefix))
        .collect();
    matched.sort_by(|a, b| {
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.text.to_lowercase().cmp(&b.text.to_lowercase()))
    });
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

fn unqualified(session: &Session, sources: &[CompletionSource]) -> GgsResult<Vec<CompletionItem>> {
    let mut items = Vec::new();

    // The columns of what the statement already reads from come first: they are what the user is
    // most likely typing, and they are the part a keyword list can never supply.
    for source in sources {
        items.extend(columns_of(session, &source.alias, sources)?);
        items.push(CompletionItem {
            text: source.alias.clone(),
            kind: CompletionItemKind::Alias,
            detail: Some(source.name.clone()),
        });
    }

    for node in objects(session)? {
        items.push(CompletionItem {
            text: node.name.clone(),
            kind: CompletionItemKind::Table,
            detail: node.schema_name,
        });
    }

    for keyword in session.dialect().keywords() {
        items.push(CompletionItem {
            text: (*keyword).to_string(),
            kind: CompletionItemKind::Keyword,
            detail: None,
        });
    }
    Ok(items)
}

fn columns_of(
    session: &Session,
    qualifier: &str,
    sources: &[CompletionSource],
) -> GgsResult<Vec<CompletionItem>> {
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

    let candidates: Vec<MetadataNode> = objects(session)?
        .into_iter()
        .filter(|c| c.name.eq_ignore_ascii_case(name))
        .collect();
    let node = match schema {
        None => candidates.into_iter().next(),
        Some(s) => candidates.into_iter().find(|c| {
            c.schema_name
                .as_deref()
                .is_some_and(|cs| cs.eq_ignore_ascii_case(s))
        }),
    };
    let Some(node) = node else {
        return Ok(Vec::new());
    };

    let columns: Vec<CompletionItem> = session
        .table_definition(&node)?
        .map(|definition| {
            definition
                .columns
                .into_iter()
                .map(|c| CompletionItem {
                    text: c.name,
                    kind: CompletionItemKind::Column,
                    detail: Some(c.type_name),
                })
                .collect()
        })
        .unwrap_or_default();

    session
        .completion_cache
        .lock()
        .columns
        .insert(key, (columns.clone(), Instant::now()));
    Ok(columns)
}

fn objects(session: &Session) -> GgsResult<Vec<MetadataNode>> {
    Ok(objects_walked(session)?.0)
}

/// The relations of the catalogue and whether the walk saw all of them.
fn objects_walked(session: &Session) -> GgsResult<(Vec<MetadataNode>, bool)> {
    {
        let cache = session.completion_cache.lock();
        if let Some((nodes, read_at)) = &cache.objects
            && read_at.elapsed() < CACHE_LIFETIME
        {
            return Ok((nodes.clone(), cache.objects_complete));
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
    let mut cache = session.completion_cache.lock();
    cache.objects = Some((found.clone(), Instant::now()));
    cache.objects_complete = complete;
    Ok((found, complete))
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
    let (relations, complete) = objects_walked(session)?;
    let schemas: std::collections::HashSet<String> = relations
        .iter()
        .filter_map(|n| n.schema_name.as_deref().map(str::to_lowercase))
        .collect();
    let find = |schema: Option<&str>, name: &str| {
        relations.iter().find(|n| {
            n.name.eq_ignore_ascii_case(name)
                && schema.is_none_or(|s| {
                    n.schema_name
                        .as_deref()
                        .is_some_and(|ns| ns.eq_ignore_ascii_case(s))
                })
        })
    };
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
