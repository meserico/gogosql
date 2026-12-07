//! "Compare data": the rows of a table against those of a
//! table on another connection (or the same), matched by the primary key. Rows only in the
//! source are to insert, rows that differ to update, rows only in the target to delete; the sync
//! script that makes the target equal the source is applied through
//! [`super::apply_sql::ApplySql`].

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
use std::collections::HashMap;
use std::sync::Arc;

/// What a comparison found: the statements of the sync script by kind, the rows that match and
/// up to 200 sample keys (`+` to insert, `~` to update, `-` to delete).
#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) inserts: Vec<String>,
    pub(crate) updates: Vec<String>,
    pub(crate) deletes: Vec<String>,
    pub(crate) same: usize,
    pub(crate) samples: Vec<(char, String)>,
}

/// How rows are matched and compared. The document uses the defaults: the primary key, exact
/// values, every column.
#[derive(Default)]
pub(crate) struct CompareOptions {
    /// Columns that identify a row; empty uses the primary key.
    pub(crate) keys: Vec<String>,
    /// Numbers that differ by at most this much count as equal (the result compare's rule);
    /// zero compares exactly, as text, so no precision is lost to floating point.
    pub(crate) tolerance: f64,
    /// Columns left out of the comparison (and of the UPDATEs).
    pub(crate) ignored: Vec<String>,
}

/// Compares the rows of `def` on the source with `target_table` on the target and writes the
/// script that makes the target equal the source. One read of each side, matched in a hash map
/// by key: memory is the two row sets, time linear in their size.
pub(crate) fn compare_rows(
    source: &Session,
    def: &TableDefinition,
    target: &Session,
    target_table: &str,
    options: &CompareOptions,
    cancel: &CancellationToken,
) -> GgsResult<Outcome> {
    let position = |name: &str| {
        def.columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| GgsError::other(format!("Column {name} is not in {}", def.name)))
    };
    let key: Vec<usize> = if options.keys.is_empty() {
        def.columns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_primary_key)
            .map(|(i, _)| i)
            .collect()
    } else {
        options
            .keys
            .iter()
            .map(|k| position(k))
            .collect::<GgsResult<_>>()?
    };
    if key.is_empty() {
        return Err(GgsError::other(t("Compare_NeedsKey")));
    }
    let ignored: Vec<usize> = options
        .ignored
        .iter()
        .map(|k| position(k))
        .collect::<GgsResult<_>>()?;
    let sd = source.dialect();
    let td = target.dialect();
    let names: Vec<&str> = def.columns.iter().map(|c| c.name.as_str()).collect();
    let source_sql = format!(
        "SELECT {} FROM {}",
        names
            .iter()
            .map(|n| sd.quote_identifier(n))
            .collect::<Vec<_>>()
            .join(", "),
        sd.qualified_name(def.schema_name.as_deref(), &def.name)
    );
    let target_cols: Vec<String> = names.iter().map(|n| td.quote_identifier(n)).collect();
    let target_sql = format!("SELECT {} FROM {target_table}", target_cols.join(", "));
    let (_, source_rows) = source.with_connection(|c| c.query(&source_sql, &[]))?;
    if cancel.is_cancelled() {
        return Err(GgsError::Cancelled);
    }
    let (_, target_rows) = target.with_connection(|c| c.query(&target_sql, &[]))?;
    let key_of = |r: &[Value]| -> String {
        key.iter()
            .map(|i| {
                r.get(*i)
                    .and_then(|v| v.to_invariant_string())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("\u{1f}")
    };
    let differs = |a: &Value, b: Option<&Value>| {
        if options.tolerance > 0.0 {
            !crate::results::compare::equal(a, b.unwrap_or(&Value::Null), options.tolerance)
        } else {
            a.to_invariant_string() != b.and_then(|v| v.to_invariant_string())
        }
    };
    let target_map: HashMap<String, &Vec<Value>> =
        target_rows.iter().map(|r| (key_of(r), r)).collect();
    let where_of = |r: &[Value]| -> String {
        key.iter()
            .map(|i| format!("{} = {}", target_cols[*i], td.format_literal(&r[*i])))
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    let mut out = Outcome::default();
    let mut seen = std::collections::HashSet::new();
    for r in &source_rows {
        let k = key_of(r);
        match target_map.get(&k) {
            None => {
                out.inserts.push(format!(
                    "INSERT INTO {target_table} ({}) VALUES ({})",
                    target_cols.join(", "),
                    r.iter()
                        .map(|v| td.format_literal(v))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                if out.samples.len() < 200 {
                    out.samples.push(('+', k.replace('\u{1f}', ", ")));
                }
            }
            Some(tr) => {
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
                        where_of(r)
                    ));
                    if out.samples.len() < 200 {
                        out.samples.push(('~', k.replace('\u{1f}', ", ")));
                    }
                }
            }
        }
        seen.insert(k);
    }
    for r in &target_rows {
        let k = key_of(r);
        if !seen.contains(&k) {
            out.deletes
                .push(format!("DELETE FROM {target_table} WHERE {}", where_of(r)));
            if out.samples.len() < 200 {
                out.samples.push(('-', k.replace('\u{1f}', ", ")));
            }
        }
    }
    Ok(out)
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
    outcome: Option<Outcome>,
    error: Option<String>,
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
            error: None,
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
        self.loading = Some(state.spawn(descriptor, move |_, cancel| {
            let def = source
                .table_definition(&node)?
                .ok_or_else(|| GgsError::other("The table definition could not be read."))?;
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

    fn script(&self) -> Vec<String> {
        let Some(o) = &self.outcome else {
            return Vec::new();
        };
        let mut v = Vec::new();
        if self.do_delete {
            v.extend(o.deletes.iter().cloned());
        }
        if self.do_update {
            v.extend(o.updates.iter().cloned());
        }
        if self.do_insert {
            v.extend(o.inserts.iter().cloned());
        }
        v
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
            Some(Ok(o)) => self.outcome = Some(o),
            Some(Err(e)) => self.error = Some(e.to_string()),
            None => {}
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
                self.source.descriptor().display_name,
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
            ui.label(t("Compare_TargetTable"));
            ui.add(egui::TextEdit::singleline(&mut self.target_table).desired_width(220.0));
            if ui
                .add(
                    AccentButton::new(t("Compare_Run"))
                        .icon(icons::REFRESH)
                        .enabled(target.is_some() && self.loading.is_none()),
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
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        if let Some(o) = &self.outcome {
            ui.add_space(6.0);
            ui.label(tf(
                "Compare_DataSummary",
                &[
                    &o.same,
                    &o.inserts.len(),
                    &o.updates.len(),
                    &o.deletes.len(),
                ],
            ));
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.do_insert,
                    tf("Compare_DoInsert", &[&o.inserts.len()]),
                );
                ui.checkbox(
                    &mut self.do_update,
                    tf("Compare_DoUpdate", &[&o.updates.len()]),
                );
                ui.checkbox(
                    &mut self.do_delete,
                    tf("Compare_DoDelete", &[&o.deletes.len()]),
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
        let script = self.script();
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let sql = if script.is_empty() {
                    String::new()
                } else {
                    script.join(";\n") + ";"
                };
                if ui
                    .add(
                        AccentButton::new(tf("Compare_Apply", &[&script.len()]))
                            .enabled(!script.is_empty()),
                    )
                    .clicked()
                    && let Some(target) = &target
                {
                    state.send(
                        ApplySql::new(target.clone(), t("Admin_CompareData"), sql.clone())
                            .destructive()
                            .boxed(),
                    );
                }
                if ui
                    .add_enabled(
                        !script.is_empty(),
                        egui::Button::new(t("Query_OpenInEditor")),
                    )
                    .clicked()
                    && let Some(target) = &target
                {
                    state.send(open_query(target, t("Admin_CompareData"), sql, false));
                }
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
