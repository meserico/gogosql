//! "Compare data": the rows of a table against those of a
//! table on another connection (or the same), matched by the primary key. Rows only in the
//! source are to insert, rows that differ to update, rows only in the target to delete; the sync
//! script that makes the target equal the source is applied through
//! [`super::apply_sql::ApplySql`].

mod script;
mod sorted_rows;

use super::apply_sql::ApplySql;
use super::explorer_menu::open_query;
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, GgsError, GgsResult,
    MetadataNode, TableDefinition, Value,
};
use gogosql_data::Session;
use gogosql_data::driver::CommandOptions;
use gogosql_sql::Dialect;
use script::ScriptPart;
use sorted_rows::{KeyPart, Keyed, RunBuilder, SortLimits, SortedRows};
use std::cmp::Ordering;
use std::sync::Arc;

/// What a comparison found: the statements of the sync script by kind (spooled to temporary
/// files, see [`ScriptPart`]), the rows that match and up to 200 sample keys (`+` to insert,
/// `~` to update, `-` to delete).
pub struct Outcome {
    pub(crate) inserts: ScriptPart,
    pub(crate) updates: ScriptPart,
    pub(crate) deletes: ScriptPart,
    pub same: usize,
    pub(crate) samples: Vec<(char, String)>,
}

/// How rows are matched and compared. The document uses the defaults: the primary key, exact
/// values, every column.
#[derive(Default)]
pub struct CompareOptions {
    /// Columns that identify a row; empty uses the primary key.
    pub keys: Vec<String>,
    /// Numbers that differ by at most this much count as equal (the result compare's rule);
    /// zero compares exactly, as text, so no precision is lost to floating point.
    pub tolerance: f64,
    /// Columns left out of the comparison (and of the UPDATEs).
    pub ignored: Vec<String>,
}

/// Compares the rows of `def` on the source with `target_table` on the target and writes the
/// script that makes the target equal the source.
///
/// A streaming sorted merge: each side is read with `ORDER BY` the key and passed through an
/// external sort ([`sorted_rows`]) that settles the engines' disagreements on NULL placement and
/// collation with one order of its own, then two cursors advance together and each step emits
/// an INSERT, UPDATE or DELETE to the spooled script. Memory is one sort chunk per side and
/// the script's preview, whatever the size of the tables; time is linear when the engines'
/// order matches, `n log n` otherwise.
pub fn compare_rows(
    source: &Session,
    def: &TableDefinition,
    target: &Session,
    target_table: &str,
    options: &CompareOptions,
    cancel: &CancellationToken,
) -> GgsResult<Outcome> {
    compare_rows_with(
        source,
        def,
        target,
        target_table,
        options,
        SortLimits::default(),
        cancel,
    )
}

fn compare_rows_with(
    source: &Session,
    def: &TableDefinition,
    target: &Session,
    target_table: &str,
    options: &CompareOptions,
    limits: SortLimits,
    cancel: &CancellationToken,
) -> GgsResult<Outcome> {
    let position = |name: &str| {
        def.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                GgsError::detailed(
                    gogosql_abstractions::ErrorDetail::new("Compare_ColumnMissing")
                        .code("GGS-ADM-0102")
                        .arg(name)
                        .arg(&def.name),
                )
            })
    };
    let key: Vec<usize> = if options.keys.is_empty() {
        let mut pk: Vec<(Option<u32>, usize)> = def
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_primary_key)
            .map(|(i, c)| (c.key_ordinal, i))
            .collect();
        pk.sort();
        pk.into_iter().map(|(_, i)| i).collect()
    } else {
        options
            .keys
            .iter()
            .map(|k| position(k))
            .collect::<GgsResult<_>>()?
    };
    if key.is_empty() {
        return Err(GgsError::detailed(
            gogosql_abstractions::ErrorDetail::new("Compare_NeedsKey").code("GGS-ADM-0105"),
        ));
    }
    let ignored: Vec<usize> = options
        .ignored
        .iter()
        .map(|k| position(k))
        .collect::<GgsResult<_>>()?;
    let sd = source.dialect();
    let td = target.dialect();
    let names: Vec<&str> = def.columns.iter().map(|c| c.name.as_str()).collect();
    let source_cols: Vec<String> = names.iter().map(|n| sd.quote_identifier(n)).collect();
    let target_cols: Vec<String> = names.iter().map(|n| td.quote_identifier(n)).collect();
    let source_from = sd.qualified_name(def.schema_name.as_deref(), &def.name);
    // The target as typed, split on its dots and each part quoted once, as the import does.
    let target_table =
        &crate::overlays::import_wizard::qualify_target(|p| td.quote_identifier(p), target_table);
    let target_rows = sorted_side(target, &target_cols, target_table, &key, limits, cancel)?;
    let source_rows = sorted_side(source, &source_cols, &source_from, &key, limits, cancel)?;

    let differs = |a: &Value, b: Option<&Value>| {
        if options.tolerance > 0.0 {
            !crate::results::compare::equal(a, b.unwrap_or(&Value::Null), options.tolerance)
        } else {
            // The keys' rule: one number spelled two ways is no change.
            !sorted_rows::same_value(a, b.unwrap_or(&Value::Null))
        }
    };
    let where_of = |r: &[Value]| key_condition(td.as_ref(), &target_cols, &key, r);
    let all_cols = target_cols.join(", ");
    let mut out = Outcome::new()?;
    let mut emit = |step: Step| -> GgsResult<()> {
        match step {
            Step::Insert((k, r)) => {
                out.inserts.push(format!(
                    "INSERT INTO {target_table} ({all_cols}) VALUES ({})",
                    r.iter()
                        .map(|v| td.format_literal(v))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))?;
                out.sample('+', &k);
            }
            Step::Delete((k, r)) => {
                out.deletes
                    .push(format!("DELETE FROM {target_table} WHERE {}", where_of(&r)))?;
                out.sample('-', &k);
            }
            Step::Match((k, r), (_, tr)) => {
                let changed: Vec<usize> = (0..r.len())
                    .filter(|i| !key.contains(i) && !ignored.contains(i))
                    .filter(|i| differs(&r[*i], tr.get(*i)))
                    .collect();
                if changed.is_empty() {
                    out.same += 1;
                } else {
                    out.updates.push(format!(
                        "UPDATE {target_table} SET {} WHERE {}",
                        changed
                            .iter()
                            .map(|i| format!("{} = {}", target_cols[*i], td.format_literal(&r[*i])))
                            .collect::<Vec<_>>()
                            .join(", "),
                        where_of(&tr)
                    ))?;
                    out.sample('~', &k);
                }
            }
        }
        Ok(())
    };
    merge(source_rows, target_rows, cancel, &mut emit)?;
    out.finish()?;
    Ok(out)
}

/// Rows read from each side per batch.
const BATCH: usize = 2000;

/// One step of the merge.
enum Step {
    Insert(Keyed),
    Delete(Keyed),
    Match(Keyed, Keyed),
}

/// Advances the two sorted cursors together: the smaller key is only on its side, equal keys
/// are a pair (duplicated keys pair off in order, the rest inserted or deleted).
fn merge(
    mut source: SortedRows,
    mut target: SortedRows,
    cancel: &CancellationToken,
    emit: &mut dyn FnMut(Step) -> GgsResult<()>,
) -> GgsResult<()> {
    let mut a = source.next().transpose()?;
    let mut b = target.next().transpose()?;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps.is_multiple_of(4096) && cancel.is_cancelled() {
            return Err(GgsError::Cancelled);
        }
        let order = match (&a, &b) {
            (None, None) => return Ok(()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(x), Some(y)) => x.0.cmp(&y.0),
        };
        match order {
            Ordering::Less => {
                emit(Step::Insert(a.take().expect("source row")))?;
                a = source.next().transpose()?;
            }
            Ordering::Greater => {
                emit(Step::Delete(b.take().expect("target row")))?;
                b = target.next().transpose()?;
            }
            Ordering::Equal => {
                emit(Step::Match(
                    a.take().expect("source row"),
                    b.take().expect("target row"),
                ))?;
                a = source.next().transpose()?;
                b = target.next().transpose()?;
            }
        }
    }
}

/// Reads one side in key order. The query asks the engine to order by the key (which makes the
/// local sort a single pass); a key the engine cannot order by (a large-object column) is read
/// unordered instead and sorted entirely here.
fn sorted_side(
    session: &Session,
    columns: &[String],
    from: &str,
    key: &[usize],
    limits: SortLimits,
    cancel: &CancellationToken,
) -> GgsResult<SortedRows> {
    let base = format!("SELECT {} FROM {from}", columns.join(", "));
    let ordered = format!(
        "{base} ORDER BY {}",
        key.iter()
            .map(|i| columns[*i].as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    match read_side(session, &ordered, key, limits, cancel) {
        Ok(rows) => Ok(rows),
        Err(e) if e.is_cancelled() || e.is_connection_lost() => Err(e),
        Err(_) => read_side(session, &base, key, limits, cancel),
    }
}

fn read_side(
    session: &Session,
    sql: &str,
    key: &[usize],
    limits: SortLimits,
    cancel: &CancellationToken,
) -> GgsResult<SortedRows> {
    let mut runs = RunBuilder::new(key.to_vec(), limits);
    session.with_connection(|c| {
        c.stream_rows(
            sql,
            &[],
            &CommandOptions::default(),
            BATCH,
            cancel,
            &mut |_, rows| {
                for r in rows {
                    runs.push(r)?;
                }
                Ok(())
            },
        )
    })?;
    Ok(runs.finish()?)
}

/// The WHERE condition finding a row by its key: `IS NULL` for a NULL key value, which `=`
/// never matches.
fn key_condition(dialect: &dyn Dialect, columns: &[String], key: &[usize], r: &[Value]) -> String {
    key.iter()
        .map(|i| match &r[*i] {
            Value::Null => format!("{} IS NULL", columns[*i]),
            v => format!("{} = {}", columns[*i], dialect.format_literal(v)),
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

impl Outcome {
    fn new() -> GgsResult<Self> {
        Ok(Self {
            inserts: ScriptPart::new()?,
            updates: ScriptPart::new()?,
            deletes: ScriptPart::new()?,
            same: 0,
            samples: Vec::new(),
        })
    }

    fn finish(&mut self) -> GgsResult<()> {
        self.inserts.finish()?;
        self.updates.finish()?;
        self.deletes.finish()?;
        Ok(())
    }

    /// Keeps up to 200 sample keys for the list, NULL spelled out.
    fn sample(&mut self, mark: char, key: &[KeyPart]) {
        if self.samples.len() < 200 {
            let text = key.iter().map(KeyPart::text).collect::<Vec<_>>().join(", ");
            self.samples.push((mark, text));
        }
    }

    /// The kinds chosen, in script order: deletes, then updates, then inserts.
    fn parts(&self, insert: bool, update: bool, delete: bool) -> impl Iterator<Item = &ScriptPart> {
        [
            (delete, &self.deletes),
            (update, &self.updates),
            (insert, &self.inserts),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, p)| p)
    }

    /// The sync script for the kinds chosen, read back from the spool; refused when it is
    /// larger than an editor can hold ([`Outcome::spooled`] streams any size).
    pub fn script(&self, insert: bool, update: bool, delete: bool) -> GgsResult<String> {
        let size = self.size(insert, update, delete);
        let limit = crate::script_files::MAX_SCRIPT_BYTES;
        if size > limit {
            return Err(GgsError::detailed(
                gogosql_abstractions::ErrorDetail::new("Compare_ScriptTooLarge")
                    .code("GGS-ADM-0106")
                    .arg(size.div_ceil(1024 * 1024))
                    .arg(limit / (1024 * 1024)),
            ));
        }
        let mut text = String::with_capacity(size as usize);
        for p in self.parts(insert, update, delete) {
            p.read_into(&mut text)?;
        }
        Ok(text)
    }

    fn size(&self, insert: bool, update: bool, delete: bool) -> u64 {
        self.parts(insert, update, delete).map(|p| p.bytes).sum()
    }

    /// The script to apply: whole text when an editor could hold it, otherwise copied to a
    /// temporary file the apply dialog streams from, so no size is refused.
    pub(crate) fn for_apply(
        &self,
        insert: bool,
        update: bool,
        delete: bool,
    ) -> GgsResult<ForApply> {
        let size = self.size(insert, update, delete);
        if size <= crate::script_files::MAX_SCRIPT_BYTES {
            return self.script(insert, update, delete).map(ForApply::Whole);
        }
        let mut file = tempfile::NamedTempFile::new()?;
        for p in self.parts(insert, update, delete) {
            p.copy_into(file.as_file_mut())?;
        }
        std::io::Write::flush(file.as_file_mut())?;
        Ok(ForApply::Spooled {
            path: Arc::new(file.into_temp_path()),
            size,
            preview: self.preview_text(insert, update, delete, super::script_stream::PREVIEW_BYTES),
        })
    }

    /// The start of the script for the kinds chosen, at most `max` bytes, cut only between
    /// whole statements (taken from [`Outcome::preview`], a true prefix of the script); a first
    /// statement longer than `max` alone shows its own start.
    fn preview_text(&self, insert: bool, update: bool, delete: bool, max: usize) -> String {
        let mut text = String::new();
        for statement in self.preview(insert, update, delete) {
            let len = statement.len() + script::END.len();
            if text.len() + len > max {
                if text.is_empty() {
                    text.push_str(super::script_stream::preview_of(statement, max));
                }
                break;
            }
            text.push_str(statement);
            text.push_str(script::END);
        }
        text
    }

    /// The first statements of the script for the kinds chosen, from the in-memory preview: a
    /// true prefix of the script, so it stops at the first kind whose preview is cut short.
    pub(crate) fn preview(&self, insert: bool, update: bool, delete: bool) -> Vec<&str> {
        let mut out = Vec::new();
        for p in self.parts(insert, update, delete) {
            out.extend(p.preview.iter().map(String::as_str));
            if p.preview.len() < p.count {
                break;
            }
        }
        out
    }

    /// What every sync script does for the safety rules, read from the kinds of the statements
    /// the comparison writes (only INSERT, UPDATE and DELETE), never from the script's size.
    pub(crate) fn operation() -> crate::workspace::safety::Operation {
        crate::workspace::safety::Operation::of_kinds([
            gogosql_abstractions::StatementKind::DataModification,
        ])
    }

    pub fn statement_count(&self, insert: bool, update: bool, delete: bool) -> usize {
        self.parts(insert, update, delete).map(|p| p.count).sum()
    }
}

pub struct DataCompare {
    source: Arc<Session>,
    node: MetadataNode,
    target: Option<uuid::Uuid>,
    target_table: String,
    do_insert: bool,
    do_update: bool,
    do_delete: bool,
    loading: Option<Pending<Outcome>>,
    outcome: Option<Arc<Outcome>>,
    /// The script being read back from the spool for a button, off the UI thread.
    reading: Option<(ScriptUse, Arc<Session>, Pending<ForApply>)>,
    error: Option<String>,
    /// The target (connection and table) the running comparison reads.
    comparing: Option<(uuid::Uuid, String)>,
    /// The target the outcome was compared against: Apply and Open in editor use it, never
    /// what the Target box shows now, and are disabled once that differs.
    compared: Option<(uuid::Uuid, String)>,
}

/// A sync script ready for the apply dialog.
pub(crate) enum ForApply {
    Whole(String),
    Spooled {
        path: Arc<tempfile::TempPath>,
        size: u64,
        preview: String,
    },
}

/// What a script read back from the spool is for.
#[derive(Clone, Copy)]
enum ScriptUse {
    Apply,
    OpenInEditor,
}

impl DataCompare {
    pub fn new(source: Arc<Session>, node: MetadataNode) -> Self {
        let target_table = node
            .qualified_name
            .clone()
            .unwrap_or_else(|| node.name.clone());
        Self {
            target: Some(source.id()),
            source,
            node,
            target_table,
            do_insert: true,
            do_update: true,
            do_delete: false,
            loading: None,
            outcome: None,
            reading: None,
            error: None,
            comparing: None,
            compared: None,
        }
    }

    fn run(&mut self, state: &AppState, target: Arc<Session>) {
        let source = self.source.clone();
        let node = self.node.clone();
        let target_table = self.target_table.trim().to_string();
        let descriptor = BackgroundTaskDescriptor::new("Admin_CompareData")
            .category(BackgroundTaskCategory::Query)
            .owner(source.id().to_string());
        self.outcome = None;
        self.error = None;
        self.compared = None;
        self.comparing = Some((target.id(), target_table.clone()));
        // A script still being read for the previous outcome must not open for this one.
        self.reading = None;
        self.loading = Some(state.spawn(descriptor, move |_, cancel| {
            let def = source.table_definition(&node)?.ok_or_else(|| {
                GgsError::detailed(
                    gogosql_abstractions::ErrorDetail::new("Admin_NoTableDefinition")
                        .code("GGS-ADM-0101"),
                )
            })?;
            compare_rows(
                &source,
                &def,
                &target,
                &target_table,
                &CompareOptions::default(),
                cancel,
            )
        }));
    }
}

impl Overlay for DataCompare {
    fn width(&self) -> f32 {
        720.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        match take_finished(&mut self.loading) {
            Some(Ok(o)) => {
                self.outcome = Some(Arc::new(o));
                self.compared = self.comparing.take();
            }
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
        if let Some(done) = self.reading.as_ref().and_then(|(_, _, p)| p.poll())
            && let Some((purpose, target, _)) = self.reading.take()
        {
            match done {
                Ok(script) => state.send(match (purpose, script) {
                    (ScriptUse::OpenInEditor, ForApply::Whole(sql)) => {
                        open_query(&target, t("Admin_CompareData").to_string(), sql, false)
                    }
                    (_, script) => {
                        let dialog = match script {
                            ForApply::Whole(sql) => {
                                ApplySql::new(target, t("Admin_CompareData"), sql)
                            }
                            ForApply::Spooled {
                                path,
                                size,
                                preview,
                            } => ApplySql::streamed(
                                target,
                                t("Admin_CompareData"),
                                super::script_stream::ScriptSource::Spool(path),
                                size,
                                preview,
                            ),
                        };
                        // Whatever its size, the script holds only the INSERT, UPDATE and
                        // DELETE statements the comparison wrote: the rules judge it by them.
                        dialog.destructive().operation(Outcome::operation()).boxed()
                    }
                }),
                Err(e) => self.error = Some(crate::results::file_io::error_text(&e)),
            }
        }
        let sessions = state.sessions();
        let target = self
            .target
            .and_then(|id| sessions.iter().find(|s| s.id() == id).cloned());
        ui.label(
            RichText::new(t("Admin_CompareData"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.label(
            RichText::new(format!(
                "{}: {} / {}",
                t("Compare_Source"),
                crate::workspace::connection_name(self.source.descriptor()),
                self.node.name
            ))
            .color(p.muted),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(t("Transfer_Target"));
            let named = egui::ComboBox::from_id_salt("datacmp_target")
                .selected_text(
                    target
                        .as_ref()
                        .map(|s| crate::workspace::connection_name(s.descriptor()))
                        .unwrap_or_default(),
                )
                .show_ui(ui, |ui| {
                    for s in sessions.iter() {
                        if ui
                            .selectable_label(
                                Some(s.id()) == self.target,
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                        {
                            self.target = Some(s.id());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Transfer_Target"));
            let label = ui.label(t("Compare_TargetTable"));
            ui.add(egui::TextEdit::singleline(&mut self.target_table).desired_width(220.0))
                .labelled_by(label.id);
            if ui
                .add(
                    AccentButton::new(t("Compare_Run"))
                        .icon(icons::REFRESH)
                        .enabled(
                            target.is_some() && self.loading.is_none() && self.reading.is_none(),
                        ),
                )
                .clicked()
                && let Some(target) = target.clone()
            {
                self.run(state, target);
            }
        });
        if self.loading.is_some() {
            ui.spinner();
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
        }
        // From here on the target is the one compared, never what the box shows now.
        let stale = self.compared.as_ref().is_some_and(|(id, table)| {
            Some(*id) != self.target || table != self.target_table.trim()
        });
        let target = self
            .compared
            .as_ref()
            .filter(|_| !stale)
            .and_then(|(id, _)| sessions.iter().find(|s| s.id() == *id).cloned());
        if stale && self.outcome.is_some() {
            ui.label(RichText::new(t("Compare_TargetChanged")).color(p.warning));
        }
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        if let Some(o) = &self.outcome {
            ui.add_space(6.0);
            ui.label(tf(
                "Compare_DataSummary",
                &[
                    &o.same,
                    &o.inserts.count,
                    &o.updates.count,
                    &o.deletes.count,
                ],
            ));
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.do_insert,
                    tf("Compare_DoInsert", &[&o.inserts.count]),
                );
                ui.checkbox(
                    &mut self.do_update,
                    tf("Compare_DoUpdate", &[&o.updates.count]),
                );
                ui.checkbox(
                    &mut self.do_delete,
                    tf("Compare_DoDelete", &[&o.deletes.count]),
                );
            });
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    for (mark, key) in &o.samples {
                        let color = match mark {
                            '+' => p.success,
                            '-' => p.danger,
                            _ => p.warning,
                        };
                        ui.label(
                            RichText::new(format!("{mark} {key}"))
                                .monospace()
                                .color(color),
                        );
                    }
                });
        }
        ui.add_space(8.0);
        let (ins, upd, del) = (self.do_insert, self.do_update, self.do_delete);
        let count = self
            .outcome
            .as_ref()
            .map_or(0, |o| o.statement_count(ins, upd, del));
        let busy = self.reading.is_some();
        let mut wanted = None;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(
                        AccentButton::new(tf("Compare_Apply", &[&count]))
                            .enabled(count > 0 && !busy && target.is_some()),
                    )
                    .clicked()
                {
                    wanted = Some(ScriptUse::Apply);
                }
                if ui
                    .add_enabled(
                        count > 0 && !busy && target.is_some(),
                        egui::Button::new(t("Query_OpenInEditor")),
                    )
                    .clicked()
                {
                    wanted = Some(ScriptUse::OpenInEditor);
                }
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        // The script is read back from the spool only when a button asks for it, on a
        // background task, never per frame.
        if let (Some(purpose), Some(target), Some(outcome)) = (wanted, target, &self.outcome) {
            let outcome = outcome.clone();
            let descriptor = BackgroundTaskDescriptor::new("Admin_CompareData")
                .category(BackgroundTaskCategory::Query)
                .owner(self.source.id().to_string());
            self.error = None;
            let pending = state.spawn(descriptor, move |_, _| match purpose {
                ScriptUse::Apply => outcome.for_apply(ins, upd, del),
                ScriptUse::OpenInEditor => outcome.script(ins, upd, del).map(ForApply::Whole),
            });
            self.reading = Some((purpose, target, pending));
        }
        if busy {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::ColumnDefinition;

    #[test]
    fn a_null_key_is_its_own_value_and_found_with_is_null() {
        let row = [Value::Null, Value::Text(String::new())];
        assert_ne!(
            sorted_rows::key_of(&[0], &row),
            sorted_rows::key_of(&[1], &row)
        );
        let dialect = gogosql_providers::all()[0].dialect();
        let cols = ["a".to_string(), "b".to_string()];
        assert_eq!(
            key_condition(dialect.as_ref(), &cols, &[0, 1], &row),
            "a IS NULL AND b = ''"
        );
    }

    use super::super::test_support::sqlite as open;

    fn raw(s: &Session, sql: &str) {
        s.with_connection(|c| c.execute(sql, &[]))
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// `t(k, v)` with `k` as the key (no declared type, so SQLite keeps whatever type it gets).
    fn def() -> TableDefinition {
        let mut k = ColumnDefinition::new("k", "");
        k.is_primary_key = true;
        TableDefinition {
            name: "t".into(),
            columns: vec![k, ColumnDefinition::new("v", "TEXT")],
            ..Default::default()
        }
    }

    fn pair(dir: &std::path::Path) -> (Arc<Session>, Arc<Session>) {
        let (a, b) = (open(dir, "a"), open(dir, "b"));
        for s in [&a, &b] {
            raw(s, "CREATE TABLE t (k, v TEXT)");
        }
        (a, b)
    }

    fn compare(a: &Session, b: &Session, limits: SortLimits) -> Outcome {
        compare_rows_with(
            a,
            &def(),
            b,
            "t",
            &CompareOptions::default(),
            limits,
            &CancellationToken::none(),
        )
        .unwrap()
    }

    #[test]
    fn null_and_mixed_type_keys_are_matched_whatever_the_engine_order() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = pair(dir.path());
        // SQLite orders integers before text and NULL first: the same rows, keyed by an
        // integer on one side and its text on the other, still match.
        raw(
            &a,
            "INSERT INTO t VALUES (NULL, 'n'), (1, 'one'), (2, 'two'), ('x', 'ex'), (10, 'ten')",
        );
        raw(
            &b,
            "INSERT INTO t VALUES (NULL, 'N'), ('1', 'one'), ('x', 'ex'), ('10', 'ten'), ('y', 'why')",
        );
        let o = compare(&a, &b, SortLimits::default());
        assert_eq!(o.same, 3);
        assert_eq!(o.inserts.count, 1);
        assert_eq!(o.updates.count, 1);
        assert_eq!(o.deletes.count, 1);
        let script = o.script(true, true, true).unwrap();
        assert!(script.contains("WHERE \"k\" IS NULL"), "{script}");
        assert!(
            script.contains("DELETE FROM \"t\" WHERE \"k\" = 'y'"),
            "{script}"
        );
        assert!(script.contains("VALUES (2, 'two')"), "{script}");
        // The rules judge every sync script as the data change its statements are.
        let kinds = crate::workspace::safety::Operation::of_kinds(
            b.dialect().split(&script).iter().map(|s| s.kind),
        );
        assert_eq!(kinds, Outcome::operation());
        assert!(!Outcome::operation().structure && Outcome::operation().data);
        // Applied, the script makes the target equal the source.
        raw(&b, &script);
        let again = compare(&a, &b, SortLimits::default());
        assert_eq!(again.statement_count(true, true, true), 0);
        assert_eq!(again.same, 5);
    }

    #[test]
    fn a_large_comparison_streams_through_many_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = pair(dir.path());
        let n = 30_000;
        let fill = |s: &Session, sql: &str| {
            raw(
                s,
                &format!(
                    "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < {n}) {sql}"
                ),
            );
        };
        fill(&a, "INSERT INTO t SELECT i, 'v' || i FROM c");
        // The target: every third row changed, ids past 25 000 missing, 2 000 extra rows.
        fill(
            &b,
            "INSERT INTO t SELECT i, CASE WHEN i % 3 = 0 THEN 'w' ELSE 'v' || i END FROM c WHERE i <= 25000",
        );
        raw(
            &b,
            &format!(
                "INSERT INTO t SELECT {n} + i, 'x' FROM (WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 2000) SELECT i FROM c)"
            ),
        );
        // Tiny chunks and fan-in force many runs and several merge passes; numeric keys
        // ordered by the engine sort the same here, so the runs also chain.
        let limits = SortLimits {
            chunk_rows: 700,
            chunk_bytes: usize::MAX,
            fan_in: 4,
        };
        let o = compare(&a, &b, limits);
        assert_eq!(o.inserts.count, 5000);
        assert_eq!(o.updates.count, 25000 / 3);
        assert_eq!(o.deletes.count, 2000);
        assert_eq!(o.same, 25000 - 25000 / 3);
        assert_eq!(o.inserts.preview.len(), script::PREVIEW);
        // The preview is a prefix of the script: deletes come first.
        let preview = o.preview(true, true, true);
        assert_eq!(preview.len(), script::PREVIEW);
        assert!(preview[0].starts_with("DELETE"));
        let text = o.script(true, true, true).unwrap();
        assert_eq!(
            text.matches(";\n").count(),
            o.statement_count(true, true, true)
        );
        assert!(text.starts_with(preview[0]));
    }

    #[test]
    fn the_apply_preview_stops_between_statements() {
        let mut o = Outcome::new().unwrap();
        // Multi-byte text, so a byte cut would land inside a character.
        o.deletes
            .push("DELETE FROM t WHERE k = 'àèì'".into())
            .unwrap();
        o.deletes
            .push("DELETE FROM t WHERE k = 'òù'".into())
            .unwrap();
        o.inserts.push("INSERT INTO t VALUES ('é')".into()).unwrap();
        o.finish().unwrap();
        let first = "DELETE FROM t WHERE k = 'àèì';\n";
        // Room for one and a half statements: only the whole first one, never the inserts.
        let text = o.preview_text(true, true, true, first.len() + 10);
        assert_eq!(text, first);
        let all = o.preview_text(true, true, true, 1 << 20);
        assert_eq!(all, o.script(true, true, true).unwrap());
    }

    #[test]
    fn a_script_larger_than_the_editor_is_refused_but_applied_from_a_file() {
        let mut o = Outcome::new().unwrap();
        let big = "x".repeat(1024 * 1024);
        for _ in 0..=(crate::script_files::MAX_SCRIPT_BYTES / (1024 * 1024)) {
            o.inserts
                .push(format!("INSERT INTO t VALUES ('{big}')"))
                .unwrap();
        }
        o.finish().unwrap();
        assert!(o.script(false, true, true).unwrap().is_empty());
        let e = o.script(true, false, false).unwrap_err();
        let gogosql_abstractions::GgsError::Detailed(detail) = &e else {
            panic!("a coded error: {e}");
        };
        assert_eq!(detail.code.as_deref(), Some("GGS-ADM-0106"));
        let limit = (crate::script_files::MAX_SCRIPT_BYTES / (1024 * 1024)).to_string();
        assert!(detail.message_arguments.contains(&limit), "{detail:?}");
        // Apply streams it from a temporary file instead of refusing it.
        let Ok(ForApply::Spooled {
            path,
            size,
            preview,
        }) = o.for_apply(true, false, false)
        else {
            panic!("a large script is spooled for Apply");
        };
        assert_eq!(std::fs::metadata(&**path).unwrap().len(), size);
        assert!(preview.starts_with("INSERT INTO t VALUES ('x"));
        assert!(preview.len() <= super::super::script_stream::PREVIEW_BYTES);
        let kept = path.to_path_buf();
        drop(path);
        assert!(!kept.exists(), "the spool goes with its last holder");
    }
}
