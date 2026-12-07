//! Fake data generator: N rows of plausible values for a table — names, e-mail
//! addresses, cities, phone numbers, dates, numbers and text sized to the column — with foreign
//! keys drawn from the values the referenced tables really hold, so the rows insert cleanly.
//! The INSERTs are previewed and applied through [`super::apply_sql::ApplySql`].

use super::apply_sql::ApplySql;
use crate::i18n::{t, tf};
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme;
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, ColumnDefinition,
    ForeignKeyDefinition, GgsError, GgsResult, MetadataNode, TableDefinition, Value,
};
use gogosql_data::Session;
use gogosql_data::driver::{CommandOptions, DriverResult};
use gogosql_sql::Dialect;
use gogosql_transfer::db_copy::{TypeFamily, family_of};
use std::sync::Arc;

const FIRST: &[&str] = &[
    "Alice", "Marco", "Sofia", "Lukas", "Emma", "Pierre", "Lucía", "Noah", "Giulia", "Hannah",
    "Mateo", "Chloé", "Leon", "Olivia", "Luca", "Mia", "Hugo", "Ana", "Felix", "Zoe",
];
const LAST: &[&str] = &[
    "Rossi",
    "Müller",
    "Martin",
    "García",
    "Smith",
    "Bianchi",
    "Schmidt",
    "Dubois",
    "López",
    "Johnson",
    "Romano",
    "Weber",
    "Bernard",
    "Fernández",
    "Brown",
    "Colombo",
    "Wagner",
    "Petit",
];
const CITIES: &[&str] = &[
    "Milano",
    "Berlin",
    "Paris",
    "Madrid",
    "London",
    "Roma",
    "München",
    "Lyon",
    "Sevilla",
    "Dublin",
    "Torino",
    "Hamburg",
    "Bordeaux",
    "Valencia",
    "Edinburgh",
];
const WORDS: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
];

/// xorshift64*: enough randomness for sample data, no dependency.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self(seed | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

/// A value for `column` in row `row`; an integer key counts on from `key_base` (the largest key
/// the table already holds), so generated rows never collide with existing ones.
fn value_for(column: &ColumnDefinition, row: usize, key_base: i64, rng: &mut Rng) -> Value {
    let name = column.name.to_lowercase();
    let family = family_of(&column.type_name);
    let limit = match family {
        TypeFamily::Text(Some(n)) => n as usize,
        _ => 200,
    };
    let fit = |s: String| -> Value { Value::Text(s.chars().take(limit.max(1)).collect()) };
    match family {
        TypeFamily::Text(_) | TypeFamily::Json => {
            if family == TypeFamily::Json {
                return Value::Text(format!("{{\"n\": {}}}", rng.below(1000)));
            }
            let first = *rng.pick(FIRST);
            let last = *rng.pick(LAST);
            if name.contains("mail") {
                fit(format!(
                    "{}.{}{}@example.com",
                    first.to_lowercase(),
                    last.to_lowercase(),
                    row
                ))
            } else if name.contains("first") {
                fit(first.into())
            } else if name.contains("last") || name.contains("surname") || name.contains("cognome")
            {
                fit(last.into())
            } else if name.contains("name") || name.contains("nome") {
                fit(format!("{first} {last}"))
            } else if name.contains("city") || name.contains("citt") || name.contains("town") {
                fit((*rng.pick(CITIES)).into())
            } else if name.contains("phone") || name.contains("tel") {
                fit(format!(
                    "+39 3{:02} {:07}",
                    rng.below(100),
                    rng.below(10_000_000)
                ))
            } else if name.contains("code") || name.contains("codice") || name.contains("sku") {
                fit(format!("C{:06}", row + 1))
            } else {
                let n = 2 + rng.below(6) as usize;
                let words: Vec<&str> = (0..n).map(|_| *rng.pick(WORDS)).collect();
                fit(words.join(" "))
            }
        }
        TypeFamily::SmallInt => Value::Int(rng.below(1000) as i64),
        TypeFamily::Int | TypeFamily::BigInt => {
            if column.is_primary_key {
                Value::Int(key_base.saturating_add(row as i64 + 1))
            } else {
                Value::Int(rng.below(100_000) as i64)
            }
        }
        TypeFamily::Decimal(p, s) => {
            let int_digits = p.saturating_sub(s).clamp(1, 6);
            let max = 10u64.pow(int_digits);
            Value::Decimal(if s > 0 {
                format!(
                    "{}.{:0width$}",
                    rng.below(max),
                    rng.below(10u64.pow(s.min(6))),
                    width = s.min(6) as usize
                )
            } else {
                rng.below(max).to_string()
            })
        }
        TypeFamily::Double => Value::Float((rng.below(1_000_000) as f64) / 100.0),
        TypeFamily::Bool => Value::Bool(rng.below(2) == 1),
        TypeFamily::Date => {
            let d = chrono::NaiveDate::from_ymd_opt(2015, 1, 1).unwrap_or_default()
                + chrono::Duration::days(rng.below(3650) as i64);
            Value::Date(d)
        }
        TypeFamily::Time => Value::Time(
            chrono::NaiveTime::from_num_seconds_from_midnight_opt(rng.below(86_400) as u32, 0)
                .unwrap_or_default(),
        ),
        TypeFamily::Timestamp | TypeFamily::TimestampTz => {
            let base = chrono::NaiveDate::from_ymd_opt(2015, 1, 1)
                .unwrap_or_default()
                .and_hms_opt(0, 0, 0)
                .unwrap_or_default();
            Value::DateTime(base + chrono::Duration::seconds(rng.below(315_360_000) as i64))
        }
        TypeFamily::Uuid => Value::Uuid(uuid::Uuid::new_v4()),
        TypeFamily::Binary => Value::Bytes((0..8).map(|_| rng.below(256) as u8).collect()),
    }
}

/// The most parent keys read for one foreign key: enough variety, bounded memory.
const PARENT_KEYS: usize = 5000;

/// The key tuples a foreign key may point at: one `SELECT DISTINCT` over all of its referenced
/// columns, so a composite key always gets a pair (or triple) the parent table really holds.
/// The read stops after [`PARENT_KEYS`] rows on the driver side.
fn parent_tuples(
    session: &Session,
    fk: &ForeignKeyDefinition,
    cancel: &CancellationToken,
) -> GgsResult<ParentKeys> {
    let d = session.dialect();
    let columns = fk
        .referenced_columns
        .iter()
        .map(|c| d.quote_identifier(c))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT DISTINCT {columns} FROM {}",
        d.qualified_name(fk.referenced_schema.as_deref(), &fk.referenced_table)
    );
    let options = CommandOptions {
        max_rows: PARENT_KEYS,
        ..CommandOptions::default()
    };
    let results = session.with_connection_cancellable(cancel, |c| {
        c.run(&sql, &[], &options, cancel).map(|(r, _)| r)
    })?;
    let tuples = results
        .into_iter()
        .find_map(|r| match r {
            DriverResult::Rows { rows, .. } => Some(rows),
            _ => None,
        })
        .unwrap_or_default()
        .into_iter()
        .take(PARENT_KEYS)
        .filter(|r| r.len() == fk.columns.len())
        .collect();
    Ok(ParentKeys {
        columns: fk.columns.clone(),
        tuples,
    })
}

/// Whether the database fills the column itself (an identity, a computed value, or a key with
/// a default such as a sequence): it is left out of the INSERT.
fn filled_by_database(c: &ColumnDefinition) -> bool {
    c.identity.is_some()
        || c.computed_expression.is_some()
        || (c.is_primary_key && c.default_expression.is_some())
}

/// Whether generated values of `c` count up as keys.
fn is_counted_key(c: &ColumnDefinition) -> bool {
    c.is_primary_key
        && !filled_by_database(c)
        && matches!(
            family_of(&c.type_name),
            TypeFamily::Int | TypeFamily::BigInt
        )
}

/// The largest value of each counted key column (0 for an empty table), read with one
/// `SELECT MAX(..)` per column.
fn key_bases(
    session: &Session,
    def: &TableDefinition,
    cancel: &CancellationToken,
) -> GgsResult<Vec<(String, i64)>> {
    let d = session.dialect();
    let table = d.qualified_name(def.schema_name.as_deref(), &def.name);
    let mut out = Vec::new();
    for c in def.columns.iter().filter(|c| is_counted_key(c)) {
        let sql = format!("SELECT MAX({}) FROM {table}", d.quote_identifier(&c.name));
        let results = session.with_connection_cancellable(cancel, |conn| {
            conn.run(&sql, &[], &CommandOptions::default(), cancel)
                .map(|(r, _)| r)
        })?;
        let max = results
            .into_iter()
            .find_map(|r| match r {
                DriverResult::Rows { rows, .. } => rows.into_iter().next(),
                _ => None,
            })
            .and_then(|row| row.into_iter().next())
            .and_then(|v| v.to_invariant_string())
            .and_then(|v| {
                v.trim()
                    .split('.')
                    .next()
                    .and_then(|n| n.parse::<i64>().ok())
            })
            .unwrap_or(0);
        out.push((c.name.clone(), max));
    }
    Ok(out)
}

/// The rows of a parent table one foreign key can reference.
struct ParentKeys {
    /// The child columns, in the order of each tuple.
    columns: Vec<String>,
    tuples: Vec<Vec<Value>>,
}

/// The INSERT statements for `count` rows. Each foreign key in `parents` fills all of its
/// columns from one tuple its referenced table holds.
fn generate(
    dialect: &dyn Dialect,
    def: &TableDefinition,
    count: usize,
    parents: &[ParentKeys],
    key_bases: &[(String, i64)],
) -> Vec<String> {
    let d = dialect;
    let mut rng = Rng::new();
    let cols: Vec<&ColumnDefinition> = def
        .columns
        .iter()
        .filter(|c| !filled_by_database(c))
        .collect();
    let bases: Vec<i64> = cols
        .iter()
        .map(|c| {
            key_bases
                .iter()
                .find(|(n, _)| *n == c.name)
                .map_or(0, |(_, b)| *b)
        })
        .collect();
    let table = d.qualified_name(def.schema_name.as_deref(), &def.name);
    let list = cols
        .iter()
        .map(|c| d.quote_identifier(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    // Per column: which foreign key (index into `parents`) and which place in its tuple.
    let sources: Vec<Option<(usize, usize)>> = cols
        .iter()
        .map(|c| {
            parents.iter().enumerate().find_map(|(k, p)| {
                (!p.tuples.is_empty())
                    .then(|| p.columns.iter().position(|n| *n == c.name).map(|i| (k, i)))
                    .flatten()
            })
        })
        .collect();
    let mut picked = vec![0usize; parents.len()];
    (0..count)
        .map(|row| {
            for (k, p) in parents.iter().enumerate() {
                if !p.tuples.is_empty() {
                    picked[k] = rng.below(p.tuples.len() as u64) as usize;
                }
            }
            let values = cols
                .iter()
                .zip(&sources)
                .zip(&bases)
                .map(|((c, source), base)| match source {
                    Some((k, i)) => d.format_literal(&parents[*k].tuples[picked[*k]][*i]),
                    None if c.is_nullable && rng.below(20) == 0 => "NULL".to_string(),
                    None => d.format_literal(&value_for(c, row, *base, &mut rng)),
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {table} ({list}) VALUES ({values})")
        })
        .collect()
}

pub struct FakeData {
    session: Arc<Session>,
    node: MetadataNode,
    count: usize,
    loading: Option<Pending<Vec<String>>>,
    error: Option<String>,
}

impl FakeData {
    pub fn new(session: Arc<Session>, node: MetadataNode) -> Self {
        Self {
            session,
            node,
            count: 100,
            loading: None,
            error: None,
        }
    }
}

impl Overlay for FakeData {
    fn width(&self) -> f32 {
        440.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let mut result = OverlayResult::Keep;
        match take_finished(&mut self.loading) {
            Some(Ok(statements)) => {
                state.send(
                    ApplySql::new(
                        self.session.clone(),
                        tf("Admin_FakeDataTitle", &[&self.node.name]),
                        statements.join(";\n") + ";",
                    )
                    .boxed(),
                );
                return OverlayResult::Close;
            }
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
        ui.label(
            RichText::new(t("Admin_FakeData"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(t("Admin_FakeRows"));
            crate::widgets::name_field(
                ui.add(egui::DragValue::new(&mut self.count).range(1..=100_000)),
                &t("Admin_FakeRows"),
            );
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(crate::theme::Palette::of(ui.ctx()).danger));
        }
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(t("Admin_Preview")).enabled(self.loading.is_none()))
                    .clicked()
                {
                    let s = self.session.clone();
                    let n = self.node.clone();
                    let count = self.count;
                    let descriptor = BackgroundTaskDescriptor::new("Admin_FakeData")
                        .category(BackgroundTaskCategory::Metadata)
                        .owner(s.id().to_string());
                    self.loading = Some(state.spawn(descriptor, move |_, cancel| {
                        let def = s.table_definition(&n)?.ok_or_else(|| {
                            GgsError::detailed(
                                gogosql_abstractions::ErrorDetail::new("Admin_NoTableDefinition")
                                    .code("GGS-ADM-0101"),
                            )
                        })?;
                        let parents = def
                            .foreign_keys
                            .iter()
                            .map(|fk| parent_tuples(&s, fk, cancel))
                            .collect::<GgsResult<Vec<_>>>()?;
                        let bases = key_bases(&s, &def, cancel)?;
                        if cancel.is_cancelled() {
                            return Err(GgsError::Cancelled);
                        }
                        Ok(generate(
                            s.dialect().as_ref(),
                            &def,
                            count,
                            &parents,
                            &bases,
                        ))
                    }));
                }
                if ui.button(t("Common_Cancel")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        if self.loading.is_some() {
            ui.spinner();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_composite_foreign_key_takes_whole_parent_tuples() {
        let dialect = gogosql_providers::all()[0].dialect();
        let def = TableDefinition {
            name: "child".into(),
            columns: vec![
                ColumnDefinition::new("b", "integer"),
                ColumnDefinition::new("a", "integer"),
            ],
            ..TableDefinition::default()
        };
        let parents = [ParentKeys {
            columns: vec!["a".into(), "b".into()],
            tuples: vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(20)],
            ],
        }];
        for sql in generate(dialect.as_ref(), &def, 200, &parents, &[]) {
            assert!(
                sql.ends_with("VALUES (10, 1)") || sql.ends_with("VALUES (20, 2)"),
                "{sql}"
            );
        }
    }

    #[test]
    fn integer_keys_count_on_from_the_largest_existing_key() {
        let dialect = gogosql_providers::all()[0].dialect();
        let mut id = ColumnDefinition::new("id", "integer");
        id.is_primary_key = true;
        let mut serial = ColumnDefinition::new("n", "integer");
        serial.is_primary_key = true;
        serial.default_expression = Some("nextval('s')".into());
        let def = TableDefinition {
            name: "t".into(),
            columns: vec![id, serial],
            ..TableDefinition::default()
        };
        let rows = generate(dialect.as_ref(), &def, 3, &[], &[("id".into(), 41)]);
        assert!(
            rows[0].ends_with("(id) VALUES (42)") || rows[0].contains("VALUES (42)"),
            "{}",
            rows[0]
        );
        assert!(rows[2].contains("VALUES (44)"), "{}", rows[2]);
        assert!(
            !rows[0].contains("\"n\""),
            "a key with a default is left to the database"
        );
    }
}
