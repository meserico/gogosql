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

/// The largest whole number a column of type `type_name` holds: TINYINT, SMALLINT and
/// MEDIUMINT (signed or unsigned), INTEGER, and NUMBER / NUMERIC / DECIMAL with a precision and
/// no scale. Generated values and counted keys stay within it.
fn integer_max(type_name: &str) -> i64 {
    let lower = type_name.trim().to_ascii_lowercase();
    let unsigned = lower.contains("unsigned");
    let base = lower
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or("");
    let precision = || -> Option<u32> {
        let args = lower.split_once('(')?.1.split_once(')')?.0;
        let mut parts = args.split(',').map(str::trim);
        let p = parts.next()?.parse::<u32>().ok()?;
        match parts.next() {
            None | Some("0") => Some(p),
            Some(_) => None,
        }
    };
    match base {
        "tinyint" if unsigned => 255,
        "tinyint" => 127,
        "smallint" | "int2" | "smallserial" if unsigned => 65_535,
        "smallint" | "int2" | "smallserial" => 32_767,
        "mediumint" if unsigned => 16_777_215,
        "mediumint" => 8_388_607,
        "int" | "integer" | "int4" | "serial" if unsigned => 4_294_967_295,
        "int" | "integer" | "int4" | "serial" => i64::from(i32::MAX),
        "number" | "numeric" | "decimal" => match precision() {
            Some(p) if p <= 18 => 10i64.pow(p) - 1,
            _ => i64::MAX,
        },
        _ => i64::MAX,
    }
}

/// A token that differs from run to run: text keys and unique text columns carry it with the
/// row number, so they repeat neither within one run nor across runs.
fn run_token(rng: &mut Rng) -> String {
    let mut n = rng.next();
    let mut token = String::with_capacity(6);
    for _ in 0..6 {
        token.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
    }
    token
}

/// `text` made unique with `token` and `row`, within `limit` characters: an e-mail address
/// keeps its domain, anything else ends with the mark.
fn unique_text(text: &str, token: &str, row: usize, limit: usize) -> String {
    let mark = format!("{token}{row:x}");
    let (local, domain) = text.split_once('@').map_or((text, ""), |(l, d)| (l, d));
    let tail = if domain.is_empty() {
        String::new()
    } else {
        format!("@{domain}")
    };
    let room = limit.saturating_sub(mark.chars().count() + tail.chars().count() + 1);
    let head: String = local.chars().take(room).collect();
    let joined = if head.is_empty() {
        format!("{mark}{tail}")
    } else {
        format!("{head}.{mark}{tail}")
    };
    // A column too narrow for the mark keeps its last characters, where the row number is.
    let n = joined.chars().count();
    joined
        .chars()
        .skip(n.saturating_sub(limit.max(1)))
        .collect()
}

/// A value for `column` in row `row`. With `unique` set (a key, or a column of a unique index or
/// constraint) a counted column ([`is_counted`]) counts on from `key_base` (the largest value
/// the table already holds, see [`ordinal`]), so generated rows never collide with each other
/// or with existing ones, and a text value carries the run token (see [`unique_text`]).
fn value_for(
    column: &ColumnDefinition,
    row: usize,
    key_base: i64,
    unique: Option<&str>,
    rng: &mut Rng,
) -> Value {
    let name = column.name.to_lowercase();
    let family = family_of(&column.type_name);
    let limit = match family {
        TypeFamily::Text(Some(n)) => n as usize,
        _ => 200,
    };
    let fit = |s: String| -> Value {
        Value::Text(match unique {
            Some(token) => unique_text(&s, token, row, limit),
            None => s.chars().take(limit.max(1)).collect(),
        })
    };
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
        _ if unique.is_some() && counted_family(family) => {
            // Within the range: `generate` refuses a count the range cannot hold.
            let n = key_base
                .saturating_add(row as i64 + 1)
                .min(counted_max(column));
            counted_value(family, n)
        }
        TypeFamily::SmallInt | TypeFamily::Int | TypeFamily::BigInt => {
            let max = integer_max(&column.type_name);
            {
                let spread = if family == TypeFamily::SmallInt {
                    1000
                } else {
                    100_000
                };
                Value::Int(rng.below(spread.min(max.max(0) as u64 + 1)) as i64)
            }
        }
        TypeFamily::Decimal(p, s) if s >= p => {
            // NUMERIC(p, s) with no integer digit holds only fractions below 10^(p - s).
            Value::Decimal(format!(
                "0.{:0width$}",
                rng.below(10u64.pow(p.clamp(1, 6))),
                width = s as usize
            ))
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

/// Whether the values of `c` must not repeat: a key, or a column of a unique index or
/// constraint.
fn is_unique(def: &TableDefinition, c: &ColumnDefinition) -> bool {
    c.is_primary_key
        || def
            .indexes
            .iter()
            .filter(|i| i.is_unique)
            .any(|i| i.columns.iter().any(|ic| ic.name == c.name))
        || def.constraints.iter().any(|k| {
            k.kind == gogosql_abstractions::TableConstraintKind::Unique
                && k.columns.contains(&c.name)
        })
}

/// The types whose unique values are counted on from the column's largest one.
fn counted_family(family: TypeFamily) -> bool {
    matches!(
        family,
        TypeFamily::SmallInt
            | TypeFamily::Int
            | TypeFamily::BigInt
            | TypeFamily::Decimal(..)
            | TypeFamily::Double
            | TypeFamily::Date
            | TypeFamily::Timestamp
            | TypeFamily::TimestampTz
    )
}

/// Whether generated values of `c` count up (a unique number or date the database does not
/// fill itself).
fn is_counted(def: &TableDefinition, c: &ColumnDefinition) -> bool {
    !filled_by_database(c) && counted_family(family_of(&c.type_name)) && is_unique(def, c)
}

/// The first day counted dates start from.
fn epoch() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or_default()
}

/// The largest ordinal a counted column can hold: the integer range, the integer digits of a
/// decimal (or its fraction digits when it has none), the days up to the year 9999.
fn counted_max(c: &ColumnDefinition) -> i64 {
    match family_of(&c.type_name) {
        TypeFamily::Decimal(p, s) => {
            let digits = if s >= p { p } else { p - s };
            10i64.saturating_pow(digits.min(18)) - 1
        }
        TypeFamily::Double => 1 << 53,
        TypeFamily::Date | TypeFamily::Timestamp | TypeFamily::TimestampTz => {
            let last = chrono::NaiveDate::from_ymd_opt(9999, 12, 31).unwrap_or_default();
            (last - epoch()).num_days()
        }
        _ => integer_max(&c.type_name),
    }
}

/// The value of ordinal `n` of a counted column.
fn counted_value(family: TypeFamily, n: i64) -> Value {
    match family {
        TypeFamily::Decimal(p, s) if s >= p => {
            Value::Decimal(format!("0.{n:0width$}", width = s as usize))
        }
        TypeFamily::Decimal(..) => Value::Decimal(n.to_string()),
        TypeFamily::Double => Value::Float(n as f64),
        TypeFamily::Date => Value::Date(epoch() + chrono::Duration::days(n)),
        TypeFamily::Timestamp | TypeFamily::TimestampTz => Value::DateTime(
            (epoch() + chrono::Duration::days(n))
                .and_hms_opt(0, 0, 0)
                .unwrap_or_default(),
        ),
        _ => Value::Int(n),
    }
}

/// The ordinal of a column's largest value as text (see [`counted_value`]): the integer part
/// of a number, the digits of a fraction-only decimal, the day of a date.
fn ordinal(family: TypeFamily, text: &str) -> Option<i64> {
    let text = text.trim();
    match family {
        TypeFamily::Date | TypeFamily::Timestamp | TypeFamily::TimestampTz => {
            let day = chrono::NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()?;
            Some((day - epoch()).num_days())
        }
        TypeFamily::Decimal(p, s) if s >= p => {
            let fraction = text.split_once('.')?.1;
            let digits: String = fraction.chars().take(s as usize).collect();
            format!("{digits:0<width$}", width = s as usize)
                .parse()
                .ok()
        }
        _ => text.split('.').next()?.parse::<i64>().ok(),
    }
}

/// The largest value of each counted column (as its ordinal; 0 for an empty table), read
/// with one `SELECT MAX(..)` per column.
fn key_bases(
    session: &Session,
    def: &TableDefinition,
    cancel: &CancellationToken,
) -> GgsResult<Vec<(String, i64)>> {
    let d = session.dialect();
    let table = d.qualified_name(def.schema_name.as_deref(), &def.name);
    let mut out = Vec::new();
    for c in def.columns.iter().filter(|c| is_counted(def, c)) {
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
            .and_then(|v| ordinal(family_of(&c.type_name), &v))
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

/// The INSERT statements for `count` rows, as one script (each statement ends with `;` on its
/// own line), written straight into one string. Each foreign key in `parents` fills all of its
/// columns from one tuple its referenced table holds. A counted key whose type cannot hold
/// `count` more values past its largest one is refused.
fn generate(
    dialect: &dyn Dialect,
    def: &TableDefinition,
    count: usize,
    parents: &[ParentKeys],
    key_bases: &[(String, i64)],
) -> GgsResult<String> {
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
    for (c, base) in cols.iter().zip(&bases) {
        let max = counted_max(c);
        if is_counted(def, c) && base.saturating_add(count as i64) > max {
            return Err(GgsError::detailed(
                gogosql_abstractions::ErrorDetail::new("Admin_FakeKeyRangeFull")
                    .arg(&c.name)
                    .arg(max)
                    .code("GGS-ADM-0103"),
            ));
        }
    }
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
    let token = run_token(&mut rng);
    // Keys and columns of a unique index or constraint must not repeat.
    let unique: Vec<Option<&str>> = cols
        .iter()
        .map(|c| is_unique(def, c).then_some(token.as_str()))
        .collect();
    let mut picked = vec![0usize; parents.len()];
    let head = format!("INSERT INTO {table} ({list}) VALUES (");
    let mut script = String::with_capacity(count * (head.len() + 16 * cols.len() + 4));
    let mut statement = String::with_capacity(head.len() + 16 * cols.len() + 4);
    for row in 0..count {
        for (k, p) in parents.iter().enumerate() {
            if !p.tuples.is_empty() {
                picked[k] = rng.below(p.tuples.len() as u64) as usize;
            }
        }
        statement.clear();
        statement.push_str(&head);
        for (n, (((c, source), base), unique)) in cols
            .iter()
            .zip(&sources)
            .zip(&bases)
            .zip(&unique)
            .enumerate()
        {
            if n > 0 {
                statement.push_str(", ");
            }
            match source {
                Some((k, i)) => {
                    statement.push_str(&d.format_literal(&parents[*k].tuples[picked[*k]][*i]))
                }
                None if c.is_nullable && unique.is_none() && rng.below(20) == 0 => {
                    statement.push_str("NULL")
                }
                None => statement
                    .push_str(&d.format_literal(&value_for(c, row, *base, *unique, &mut rng))),
            }
        }
        statement.push(')');
        script.push_str(&d.finish_literal_statement(
            std::mem::take(&mut statement),
            gogosql_sql::StatementEnd::Script(";"),
        ));
        script.push('\n');
    }
    Ok(script)
}

pub struct FakeData {
    session: Arc<Session>,
    node: MetadataNode,
    count: usize,
    loading: Option<Pending<String>>,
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
            Some(Ok(script)) => {
                state.send(
                    ApplySql::new(
                        self.session.clone(),
                        tf("Admin_FakeDataTitle", &[&self.node.name]),
                        script,
                    )
                    // Generated rows loaded in bulk: an import for the safety rules.
                    .operation(crate::workspace::safety::Operation::IMPORT)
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
                t("Admin_FakeRows"),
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
                        generate(s.dialect().as_ref(), &def, count, &parents, &bases)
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
        let script = generate(dialect.as_ref(), &def, 200, &parents, &[]).unwrap();
        for sql in script.lines() {
            assert!(
                sql.ends_with("VALUES (10, 1);") || sql.ends_with("VALUES (20, 2);"),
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
        let script = generate(dialect.as_ref(), &def, 3, &[], &[("id".into(), 41)]).unwrap();
        let rows: Vec<&str> = script.lines().collect();
        assert!(
            rows[0].ends_with("(id) VALUES (42);") || rows[0].contains("VALUES (42)"),
            "{}",
            rows[0]
        );
        assert!(rows[2].contains("VALUES (44)"), "{}", rows[2]);
        assert!(
            !rows[0].contains("\"n\""),
            "a key with a default is left to the database"
        );
    }

    #[test]
    fn values_stay_within_the_column_range() {
        assert_eq!(integer_max("TINYINT"), 127);
        assert_eq!(integer_max("tinyint unsigned"), 255);
        assert_eq!(integer_max("smallint"), 32_767);
        assert_eq!(integer_max("NUMBER(2)"), 99);
        assert_eq!(integer_max("numeric(3,0)"), 999);
        assert_eq!(integer_max("bigint"), i64::MAX);
        let mut rng = Rng::new();
        for type_name in ["tinyint", "NUMBER(2)", "number(1)"] {
            let column = ColumnDefinition::new("status", type_name);
            let max = integer_max(type_name);
            for row in 0..2000 {
                let Value::Int(v) = value_for(&column, row, 0, None, &mut rng) else {
                    panic!("{type_name} gives an integer");
                };
                assert!((0..=max).contains(&v), "{type_name}: {v}");
            }
        }
    }

    #[test]
    fn small_integer_keys_count_on_and_refuse_a_full_range() {
        let dialect = gogosql_providers::all()[0].dialect();
        let mut id = ColumnDefinition::new("id", "tinyint");
        id.is_primary_key = true;
        let def = TableDefinition {
            name: "t".into(),
            columns: vec![id],
            ..TableDefinition::default()
        };
        assert!(is_counted(&def, &def.columns[0]));
        let script = generate(dialect.as_ref(), &def, 7, &[], &[("id".into(), 120)]).unwrap();
        let keys: Vec<&str> = script.lines().collect();
        assert!(keys[0].contains("VALUES (121)"), "{}", keys[0]);
        assert!(keys[6].contains("VALUES (127)"), "{}", keys[6]);
        // One more row would not fit in a TINYINT.
        assert!(generate(dialect.as_ref(), &def, 8, &[], &[("id".into(), 120)]).is_err());
    }

    #[test]
    fn text_keys_and_unique_columns_never_repeat() {
        let dialect = gogosql_providers::all()[0].dialect();
        let mut code = ColumnDefinition::new("code", "varchar(8)");
        code.is_primary_key = true;
        let email = ColumnDefinition::new("email", "varchar(60)");
        let def = TableDefinition {
            name: "t".into(),
            columns: vec![code, email],
            constraints: vec![gogosql_abstractions::TableConstraintDefinition {
                kind: gogosql_abstractions::TableConstraintKind::Unique,
                columns: vec!["email".into()],
                ..Default::default()
            }],
            ..TableDefinition::default()
        };
        let a = generate(dialect.as_ref(), &def, 300, &[], &[]).unwrap();
        let b = generate(dialect.as_ref(), &def, 300, &[], &[]).unwrap();
        let mut seen = std::collections::HashSet::new();
        for line in a.lines().chain(b.lines()) {
            let values = line.split("VALUES (").nth(1).unwrap();
            let mut parts = values.split(", ");
            assert!(seen.insert(parts.next().unwrap().to_string()), "{line}");
            let mail = parts.next().unwrap();
            assert!(mail.contains("@example.com"), "{mail}");
            assert!(seen.insert(mail.to_string()), "{line}");
        }
        assert!(unique_text("abcdefgh", "zzzzzz", 3, 4).chars().count() <= 4);
    }

    #[test]
    fn fraction_only_decimals_stay_below_one() {
        let mut rng = Rng::new();
        for type_name in ["numeric(2,2)", "numeric(2,3)"] {
            let column = ColumnDefinition::new("ratio", type_name);
            for row in 0..500 {
                let Value::Decimal(text) = value_for(&column, row, 0, None, &mut rng) else {
                    panic!("{type_name} gives a decimal");
                };
                let v: f64 = text.parse().unwrap();
                let limit = if type_name.ends_with("3)") { 0.1 } else { 1.0 };
                assert!((0.0..limit).contains(&v), "{type_name}: {text}");
            }
        }
    }

    #[test]
    fn unique_numbers_and_dates_count_on_from_the_largest() {
        let dialect = gogosql_providers::all()[0].dialect();
        let def = TableDefinition {
            name: "t".into(),
            columns: vec![
                ColumnDefinition::new("n", "integer"),
                ColumnDefinition::new("d", "date"),
                ColumnDefinition::new("r", "numeric(2,2)"),
            ],
            constraints: ["n", "d", "r"]
                .iter()
                .map(|c| gogosql_abstractions::TableConstraintDefinition {
                    kind: gogosql_abstractions::TableConstraintKind::Unique,
                    columns: vec![(*c).into()],
                    ..Default::default()
                })
                .collect(),
            ..TableDefinition::default()
        };
        assert!(def.columns.iter().all(|c| is_counted(&def, c)));
        let date = family_of("date");
        let base = ordinal(date, "2020-01-01").unwrap();
        let bases = [("n".into(), 500), ("d".into(), base), ("r".into(), 10)];
        let script = generate(dialect.as_ref(), &def, 50, &[], &bases).unwrap();
        let mut seen = std::collections::HashSet::new();
        for line in script.lines() {
            let values = line
                .split("VALUES (")
                .nth(1)
                .unwrap()
                .trim_end_matches(");");
            assert!(seen.insert(values.to_string()), "{line}");
        }
        let first = script.lines().next().unwrap();
        assert!(first.contains("501"), "{first}");
        assert!(first.contains("2020-01-02"), "{first}");
        assert!(first.contains("0.11"), "{first}");
        // 89 more fractions do not fit in NUMERIC(2,2) past 0.10.
        assert!(generate(dialect.as_ref(), &def, 90, &[], &bases).is_err());
        assert_eq!(ordinal(family_of("numeric(2,2)"), "0.5"), Some(50));
    }
}
