//! Scripts SQLite objects. SQLite stores the exact statement
//! that created each object, so the CREATE script is the original text rather than a
//! reconstruction that could differ from it.

use crate::catalog::master_type;
use gogosql_abstractions::{GgsResult, MetadataNode, MetadataNodeKind, ScriptKind, Value};
use gogosql_data::information_schema::text as opt_text_at;
use gogosql_data::{DriverConnection, ObjectScripter};
use gogosql_sql::Dialect;

use gogosql_data::scripting::PREVIEW_ROW_LIMIT;

#[derive(Default)]
pub struct SqliteObjectScripter;

fn keyword_for(kind: MetadataNodeKind) -> &'static str {
    match kind {
        MetadataNodeKind::View => "VIEW",
        MetadataNodeKind::Index => "INDEX",
        MetadataNodeKind::Trigger => "TRIGGER",
        _ => "TABLE",
    }
}

impl ObjectScripter for SqliteObjectScripter {
    fn can_script(&self, node: &MetadataNode, kind: ScriptKind) -> bool {
        use MetadataNodeKind as K;
        match kind {
            ScriptKind::Create | ScriptKind::Drop => {
                matches!(node.kind, K::Table | K::View | K::Index | K::Trigger)
            }
            ScriptKind::SelectRows => matches!(node.kind, K::Table | K::View),
        }
    }

    fn script(
        &self,
        conn: &mut dyn DriverConnection,
        dialect: &dyn Dialect,
        node: &MetadataNode,
        kind: ScriptKind,
    ) -> GgsResult<Option<String>> {
        if !self.can_script(node, kind) {
            return Ok(None);
        }
        let quoted = node
            .qualified_name
            .clone()
            .unwrap_or_else(|| dialect.quote_identifier(&node.name));
        Ok(match kind {
            ScriptKind::SelectRows => Some(format!(
                "SELECT *\nFROM {quoted}\nLIMIT {PREVIEW_ROW_LIMIT};"
            )),
            ScriptKind::Drop => Some(format!("DROP {} {quoted};", keyword_for(node.kind))),
            ScriptKind::Create => {
                // Triggers have a namespace of their own: a trigger named like its table used to
                // be scripted as the table's CREATE, or the other way round.
                let (_, rows) = conn.query(
                    "SELECT sql FROM sqlite_master WHERE name = $name AND type = $type",
                    &[
                        ("$name".to_string(), Value::Text(node.name.clone())),
                        (
                            "$type".to_string(),
                            Value::Text(master_type(node.kind).to_string()),
                        ),
                    ],
                )?;
                // Objects created implicitly, such as the index behind a UNIQUE constraint, have
                // no stored statement. Reporting that honestly is better than inventing one.
                rows.first()
                    .and_then(|r| opt_text_at(r, 0))
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("{};", s.trim_end()))
            }
        })
    }
}
