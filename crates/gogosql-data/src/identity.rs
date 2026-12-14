//! Result identity from what the engine reported.
//!
//! Nothing here is inferred from the statement text. An editor that guesses which table a SELECT
//! touched, or that identifies a row by matching all of its values, will eventually update rows
//! the user never selected. When the engine does not say, the answer is no.

use crate::driver::{ColumnOrigin, DriverColumn};
use gogosql_abstractions::{ConnectionDescriptor, ResultEditability, ResultIdentity};
use gogosql_sql::Dialect;
use std::collections::HashSet;

pub fn resolve(
    columns: &[DriverColumn],
    describes_source: bool,
    descriptor: &ConnectionDescriptor,
    dialect: &dyn Dialect,
) -> ResultIdentity {
    // The read-only tag is a safety guard, so it wins before anything else is considered.
    if descriptor.is_read_only {
        return ResultIdentity::not_editable(ResultEditability::ReadOnlyConnection);
    }
    // A driver that cannot describe its own result is telling us not to guess.
    if !describes_source {
        return ResultIdentity::not_editable(ResultEditability::UnknownSource);
    }

    let incomplete = incomplete_keys(columns);
    let mut tables: HashSet<String> = HashSet::new();
    let mut keys = Vec::new();
    let mut writable = Vec::new();
    let mut base_names: Vec<Option<String>> = vec![None; columns.len()];
    let mut origins: Vec<Option<gogosql_abstractions::ColumnSource>> = vec![None; columns.len()];
    let mut written_columns: HashSet<&str> = HashSet::new();
    let mut expressions = false;
    let mut catalog_name: Option<String> = None;
    let mut schema_name: Option<String> = None;
    let mut table_name: Option<String> = None;

    for (ordinal, column) in columns.iter().enumerate() {
        let origin = match &column.origin {
            Some(o) if !o.table.is_empty() && !o.column.is_empty() => o,
            _ => {
                // A computed column belongs to no table; it simply cannot be written to, while the
                // rest of the result may still be editable. A column whose table the engine names
                // but whose own name it does not is treated the same way: writing it back would
                // mean guessing which column it was.
                expressions = true;
                continue;
            }
        };

        let table = table_key(origin);
        let is_key = (origin.is_key && !incomplete.contains(&table)) || origin.is_auto_increment;
        base_names[ordinal] = Some(origin.column.clone());
        origins[ordinal] = Some(gogosql_abstractions::ColumnSource {
            catalog: origin.catalog.clone().filter(|c| !c.is_empty()),
            schema: origin.schema.clone().filter(|s| !s.is_empty()),
            table: origin.table.clone(),
            column: origin.column.clone(),
            is_key,
            writable: !origin.is_expression && !origin.is_read_only,
        });

        // The table is named with its catalogue and schema: sales.items joined to archive.items
        // used to count as one table, and an edit meant for one was written, by key, into the other.
        // The names are kept exactly as the engine reported them: on a case-sensitive engine
        // "Orders" and orders are two tables, and an engine reports one table the same way for
        // every column of it.
        tables.insert(table);
        if table_name.is_none() {
            table_name = Some(origin.table.clone());
        }
        if schema_name.is_none() {
            schema_name = origin.schema.clone();
        }
        if catalog_name.is_none() {
            catalog_name = origin.catalog.clone().filter(|c| !c.is_empty());
        }

        if is_key {
            keys.push(ordinal);
            continue;
        }

        // The same table column selected twice is writable once: two cells assigning one column
        // in a single UPDATE is a statement the engine rejects, or worse, one whose outcome
        // depends on which assignment it happens to apply last.
        if !origin.is_expression
            && !origin.is_read_only
            && written_columns.insert(origin.column.as_str())
        {
            writable.push(ordinal);
        }
    }

    if tables.is_empty() {
        return ResultIdentity::not_editable(if expressions {
            ResultEditability::Computed
        } else {
            ResultEditability::UnknownSource
        });
    }
    if tables.len() > 1 {
        // A change to a joined result has no single target, so the editor does not offer one;
        // where each column came from is kept, so the user can pick one table to edit.
        return ResultIdentity {
            origins,
            ..ResultIdentity::not_editable(ResultEditability::MultipleTables)
        };
    }

    let schema_name = schema_name.filter(|s| !s.is_empty());
    if keys.is_empty() {
        // Not editable, but still one table: its foreign keys can be followed all the same.
        return ResultIdentity {
            reason: ResultEditability::NoKey,
            catalog_name,
            schema_name,
            table_name,
            base_column_names: base_names,
            origins,
            ..Default::default()
        };
    }

    let table = table_name.unwrap_or_default();
    ResultIdentity {
        reason: ResultEditability::Editable,
        // The catalogue the engine reported qualifies the name: a result read from
        // `archive.dbo.orders` is written back there, not into `dbo.orders` of the current
        // database.
        qualified_name: Some(dialect.qualified_name_in(
            catalog_name.as_deref(),
            schema_name.as_deref(),
            &table,
        )),
        catalog_name,
        schema_name,
        table_name: Some(table),
        key_ordinals: keys,
        writable_ordinals: writable,
        base_column_names: base_names,
        origins,
    }
}

/// The one rule for every engine: a table's key columns in the result count as its key only
/// when the whole key is there. Part of a composite key does not identify a row: an UPDATE
/// written with it would match every row sharing that part. A driver that knows the key's size
/// reports it in [`ColumnOrigin::key_columns`]; the result must then hold that many distinct
/// key columns of the table (names compared exactly, as the engine reported them).
pub fn incomplete_keys(columns: &[DriverColumn]) -> HashSet<String> {
    let mut needed: std::collections::HashMap<String, (usize, HashSet<&str>)> = Default::default();
    for origin in columns.iter().filter_map(|c| c.origin.as_ref()) {
        if !origin.is_key {
            continue;
        }
        let entry = needed.entry(table_key(origin)).or_default();
        entry.0 = entry.0.max(origin.key_columns.unwrap_or(0));
        entry.1.insert(origin.column.as_str());
    }
    needed
        .into_iter()
        .filter(|(_, (size, present))| present.len() < *size)
        .map(|(table, _)| table)
        .collect()
}

/// A table named with its catalogue and schema, exactly as the engine reported it.
fn table_key(origin: &ColumnOrigin) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        origin.catalog.as_deref().unwrap_or_default(),
        origin.schema.as_deref().unwrap_or_default(),
        origin.table
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TestDialect, descriptor};
    use gogosql_abstractions::ValueKind;

    fn col(name: &str, table: &str, column: &str, key: bool) -> DriverColumn {
        let mut c = DriverColumn::new(name, "TEXT", ValueKind::Text);
        if !table.is_empty() {
            c.origin = Some(ColumnOrigin {
                table: table.into(),
                column: column.into(),
                is_key: key,
                ..Default::default()
            });
        }
        c
    }

    fn resolve_plain(columns: &[DriverColumn]) -> ResultIdentity {
        resolve(columns, true, &descriptor(false), &TestDialect)
    }

    #[test]
    fn a_select_from_one_keyed_table_is_editable() {
        let id = resolve_plain(&[
            col("id", "people", "id", true),
            col("name", "people", "name", false),
        ]);
        assert!(id.is_editable());
        assert_eq!(id.qualified_name.as_deref(), Some("\"people\""));
        assert_eq!(id.key_ordinals, vec![0]);
        assert_eq!(id.writable_ordinals, vec![1]);
    }

    #[test]
    fn a_table_with_no_key_is_not_editable() {
        let id = resolve_plain(&[
            col("a", "no_key", "a", false),
            col("b", "no_key", "b", false),
        ]);
        assert_eq!(id.reason, ResultEditability::NoKey);
        assert_eq!(id.table_name.as_deref(), Some("no_key"));
    }

    #[test]
    fn a_key_left_out_of_the_select_makes_the_result_uneditable() {
        assert_eq!(
            resolve_plain(&[col("name", "people", "name", false)]).reason,
            ResultEditability::NoKey
        );
    }

    #[test]
    fn a_join_is_not_editable() {
        let id = resolve_plain(&[
            col("id", "people", "id", true),
            col("name", "pets", "name", false),
        ]);
        assert_eq!(id.reason, ResultEditability::MultipleTables);
    }

    #[test]
    fn same_named_tables_in_two_schemas_are_two_tables() {
        let mut a = col("id", "items", "id", true);
        a.origin.as_mut().unwrap().schema = Some("sales".into());
        let mut b = col("x", "items", "x", false);
        b.origin.as_mut().unwrap().schema = Some("archive".into());
        assert_eq!(
            resolve_plain(&[a, b]).reason,
            ResultEditability::MultipleTables
        );
    }

    #[test]
    fn tables_differing_only_in_case_are_two_tables() {
        assert_eq!(
            resolve_plain(&[
                col("id", "Orders", "id", true),
                col("note", "Orders", "note", false),
                col("note", "orders", "note", false),
            ])
            .reason,
            ResultEditability::MultipleTables
        );
    }

    #[test]
    fn a_computed_result_is_not_editable() {
        assert_eq!(
            resolve_plain(&[col("total", "", "", false)]).reason,
            ResultEditability::Computed
        );
        assert_eq!(resolve_plain(&[]).reason, ResultEditability::UnknownSource);
    }

    #[test]
    fn a_read_only_connection_is_never_editable() {
        let id = resolve(
            &[col("id", "people", "id", true)],
            true,
            &descriptor(true),
            &TestDialect,
        );
        assert_eq!(id.reason, ResultEditability::ReadOnlyConnection);
    }

    #[test]
    fn a_driver_that_cannot_describe_says_unknown_source() {
        let id = resolve(
            &[col("id", "people", "id", true)],
            false,
            &descriptor(false),
            &TestDialect,
        );
        assert_eq!(id.reason, ResultEditability::UnknownSource);
    }

    #[test]
    fn the_same_column_selected_twice_is_writable_once_and_aliases_keep_base_names() {
        let id = resolve_plain(&[
            col("id", "people", "id", true),
            col("name", "people", "name", false),
            col("again", "people", "name", false),
        ]);
        assert_eq!(id.writable_ordinals, vec![1]);
        assert_eq!(id.base_column_name(2), Some("name"));
    }

    #[test]
    fn a_schema_qualifies_the_table() {
        let mut a = col("id", "t", "id", true);
        a.origin.as_mut().unwrap().schema = Some("main".into());
        let id = resolve_plain(&[a]);
        assert_eq!(id.qualified_name.as_deref(), Some("\"main\".\"t\""));
        assert_eq!(id.schema_name.as_deref(), Some("main"));
    }

    #[test]
    fn a_catalogue_the_engine_reported_qualifies_the_written_table() {
        let mut a = col("id", "orders", "id", true);
        let origin = a.origin.as_mut().unwrap();
        origin.catalog = Some("archive".into());
        origin.schema = Some("dbo".into());
        let id = resolve_plain(&[a]);
        assert!(id.is_editable());
        assert_eq!(
            id.qualified_name.as_deref(),
            Some("\"archive\".\"dbo\".\"orders\"")
        );
        assert_eq!(id.catalog_name.as_deref(), Some("archive"));
        assert_eq!(
            id.origins[0].as_ref().and_then(|o| o.catalog.as_deref()),
            Some("archive")
        );
    }

    fn key_part(column: &str, size: usize) -> DriverColumn {
        let mut c = col(column, "order_lines", column, true);
        c.origin.as_mut().unwrap().key_columns = Some(size);
        c
    }

    #[test]
    fn part_of_a_composite_key_is_no_key() {
        let id = resolve_plain(&[
            key_part("order_id", 2),
            col("qty", "order_lines", "qty", false),
        ]);
        assert_eq!(id.reason, ResultEditability::NoKey);
        assert!(!id.origins[0].as_ref().unwrap().is_key);
    }

    #[test]
    fn the_whole_composite_key_is_a_key() {
        let id = resolve_plain(&[
            key_part("order_id", 2),
            key_part("line_no", 2),
            col("qty", "order_lines", "qty", false),
        ]);
        assert!(id.is_editable());
        assert_eq!(id.key_ordinals, vec![0, 1]);
    }

    #[test]
    fn one_key_column_selected_twice_does_not_complete_the_key() {
        let id = resolve_plain(&[key_part("order_id", 2), key_part("order_id", 2)]);
        assert_eq!(id.reason, ResultEditability::NoKey);
    }
}
