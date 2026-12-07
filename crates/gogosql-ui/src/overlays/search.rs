//! Search in data: a text looked for in every
//! text-like column of the chosen tables; and search in source: a text looked
//! for in the definitions of views, routines and triggers. Both run on the task service and can be
//! cancelled; results open the table filtered to the matching rows, or the object's definition.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, GgsResult, MetadataNode, MetadataNodeKind,
    ScriptKind,
};
use gogosql_data::Session;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Clone)]
struct Hit {
    node: MetadataNode,
    /// Data: matching rows; source: matching lines.
    count: usize,
    /// Data: the WHERE filter that finds the rows; source: the first matching line.
    detail: String,
}

pub struct SearchOverlay {
    session: Option<Arc<Session>>,
    source: bool,
    text: String,
    schema: String,
    table_filter: String,
    match_case: bool,
    running: Option<Pending<()>>,
    hits: Arc<Mutex<Vec<Hit>>>,
    progress: Arc<Mutex<(usize, usize)>>,
    error: Option<String>,
    focus: bool,
}

impl SearchOverlay {
    pub fn new(session: Option<Arc<Session>>, source: bool) -> Self {
        Self {
            session,
            source,
            text: String::new(),
            schema: String::new(),
            table_filter: String::new(),
            match_case: false,
            running: None,
            hits: Arc::default(),
            progress: Arc::default(),
            error: None,
            focus: true,
        }
    }

    fn start(&mut self, state: &AppState) {
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            return;
        };
        if self.text.trim().is_empty() {
            return;
        }
        self.hits.lock().clear();
        *self.progress.lock() = (0, 0);
        self.error = None;
        let hits = self.hits.clone();
        let progress = self.progress.clone();
        let text = self.text.clone();
        let schema = (!self.schema.trim().is_empty()).then(|| self.schema.trim().to_string());
        let filter = self.table_filter.trim().to_lowercase();
        let match_case = self.match_case;
        let source = self.source;
        let task = BackgroundTaskDescriptor::new(if source {
            "Search_SourceTask"
        } else {
            "Search_DataTask"
        })
        .category(BackgroundTaskCategory::Query)
        .owner(session.id().to_string())
        .args(&[&text]);
        self.running = Some(state.spawn(task, move |ctx, cancel| {
            if source {
                search_source(
                    &session,
                    &text,
                    schema.as_deref(),
                    match_case,
                    &hits,
                    &progress,
                    ctx,
                    cancel,
                )
            } else {
                search_data(
                    &session,
                    &text,
                    schema.as_deref(),
                    &filter,
                    match_case,
                    &hits,
                    &progress,
                    ctx,
                    cancel,
                )
            }
        }));
    }
}

fn text_cast(provider: &str, column: &str) -> String {
    match provider.to_ascii_lowercase().as_str() {
        "mysql" => format!("CAST({column} AS CHAR)"),
        "sqlserver" => format!("CAST({column} AS NVARCHAR(MAX))"),
        "oracle" => format!("TO_CHAR({column})"),
        "duckdb" => format!("CAST({column} AS VARCHAR)"),
        _ => format!("CAST({column} AS TEXT)"),
    }
}

/// The LIKE operand finding `text` anywhere in a value: its wildcards and the escape character
/// escaped with `!` (never a backslash, a string escape on some engines), the literal spelled by
/// the dialect, and the `ESCAPE` clause stated. Lower-cased when the search ignores case.
fn contains_pattern(dialect: &dyn gogosql_sql::Dialect, text: &str, match_case: bool) -> String {
    const ESCAPE: char = '!';
    let wildcards = dialect.like_wildcards();
    let mut raw = String::with_capacity(text.len() + 4);
    raw.push('%');
    for c in text.chars() {
        if c == ESCAPE || wildcards.contains(c) {
            raw.push(ESCAPE);
        }
        raw.push(c);
    }
    raw.push('%');
    if !match_case {
        raw = raw.to_lowercase();
    }
    format!(
        "{} ESCAPE {}",
        dialect.escape_literal(&raw),
        dialect.escape_literal("!")
    )
}

fn is_binary(type_name: &str) -> bool {
    let t = type_name.to_ascii_lowercase();
    [
        "blob",
        "binary",
        "bytea",
        "image",
        "raw",
        "geometry",
        "geography",
        "hierarchyid",
        "xml",
        "json",
    ]
    .iter()
    .any(|b| t.contains(b))
        || t == "bit"
}

#[allow(clippy::too_many_arguments)]
fn search_data(
    session: &Session,
    text: &str,
    schema: Option<&str>,
    filter: &str,
    match_case: bool,
    hits: &Mutex<Vec<Hit>>,
    progress: &Mutex<(usize, usize)>,
    ctx: &dyn gogosql_abstractions::TaskContext,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<()> {
    let dialect = session.dialect();
    let provider = session.provider().id().to_string();
    let tables: Vec<MetadataNode> = crate::documents::canvas::collect_tables(session, schema)?
        .into_iter()
        .filter(|n| n.kind == MetadataNodeKind::Table)
        .filter(|n| filter.is_empty() || n.name.to_lowercase().contains(filter))
        .collect();
    let total = tables.len();
    let pattern = contains_pattern(dialect.as_ref(), text, match_case);
    for (index, node) in tables.into_iter().enumerate() {
        cancel.check()?;
        *progress.lock() = (index, total);
        ctx.report_fraction(index as f64 / total.max(1) as f64, None, &[]);
        let Ok(Some(definition)) = session.table_definition(&node) else {
            continue;
        };
        let conditions: Vec<String> = definition
            .columns
            .iter()
            .filter(|c| !is_binary(&c.type_name))
            .map(|c| {
                let cast = text_cast(&provider, &dialect.quote_identifier(&c.name));
                if match_case {
                    format!("{cast} LIKE {pattern}")
                } else {
                    format!("LOWER({cast}) LIKE {pattern}")
                }
            })
            .collect();
        if conditions.is_empty() {
            continue;
        }
        let filter_sql = conditions.join(" OR ");
        let table = node
            .qualified_name
            .clone()
            .unwrap_or_else(|| dialect.qualified_name(node.schema_name.as_deref(), &node.name));
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE {filter_sql}");
        let count = session
            .with_connection_cancellable(cancel, |conn| conn.query_strings(&sql, &[]))
            .ok()
            .and_then(|rows| rows.first().and_then(|v| v.trim().parse::<usize>().ok()))
            .unwrap_or(0);
        if count > 0 {
            hits.lock().push(Hit {
                node,
                count,
                detail: filter_sql,
            });
        }
    }
    *progress.lock() = (total, total);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn search_source(
    session: &Session,
    text: &str,
    schema: Option<&str>,
    match_case: bool,
    hits: &Mutex<Vec<Hit>>,
    progress: &Mutex<(usize, usize)>,
    ctx: &dyn gogosql_abstractions::TaskContext,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<()> {
    // Views, routines and triggers, found by walking containers and tables (triggers hang
    // under their table on some engines), bounded so a huge catalogue stays quick.
    fn walk(
        session: &Session,
        node: &MetadataNode,
        found: &mut Vec<MetadataNode>,
        depth: usize,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> GgsResult<()> {
        cancel.check()?;
        if found.len() > 5000 {
            return Ok(());
        }
        match node.kind {
            MetadataNodeKind::View
            | MetadataNodeKind::MaterializedView
            | MetadataNodeKind::Procedure
            | MetadataNodeKind::Function
            | MetadataNodeKind::Trigger => {
                found.push(node.clone());
                if node.has_children && depth < 5 {
                    for child in session.children(node).unwrap_or_default() {
                        if child.kind == MetadataNodeKind::Trigger
                            || child.kind == MetadataNodeKind::Folder
                        {
                            walk(session, &child, found, depth + 1, cancel)?;
                        }
                    }
                }
                Ok(())
            }
            MetadataNodeKind::Folder
            | MetadataNodeKind::Database
            | MetadataNodeKind::Schema
            | MetadataNodeKind::Table
                if depth < 5 && node.has_children =>
            {
                for child in session.children(node).unwrap_or_default() {
                    if matches!(
                        child.kind,
                        MetadataNodeKind::Column
                            | MetadataNodeKind::Index
                            | MetadataNodeKind::Constraint
                    ) {
                        continue;
                    }
                    walk(session, &child, found, depth + 1, cancel)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    let mut objects = Vec::new();
    for root in session.roots()? {
        walk(session, &root, &mut objects, 0, cancel)?;
    }
    if let Some(schema) = schema {
        objects.retain(|n| {
            n.schema_name
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case(schema))
        });
    }
    let needle = if match_case {
        text.to_string()
    } else {
        text.to_lowercase()
    };
    let total = objects.len();
    for (index, node) in objects.into_iter().enumerate() {
        cancel.check()?;
        *progress.lock() = (index, total);
        ctx.report_fraction(index as f64 / total.max(1) as f64, None, &[]);
        let Ok(Some(source)) = session.script(&node, ScriptKind::Create) else {
            continue;
        };
        let mut count = 0;
        let mut first = String::new();
        for line in source.lines() {
            let hay = if match_case {
                line.to_string()
            } else {
                line.to_lowercase()
            };
            if hay.contains(&needle) {
                count += 1;
                if first.is_empty() {
                    first = line.trim().chars().take(140).collect();
                }
            }
        }
        if count > 0 {
            hits.lock().push(Hit {
                node,
                count,
                detail: first,
            });
        }
    }
    *progress.lock() = (total, total);
    Ok(())
}

impl Overlay for SearchOverlay {
    fn width(&self) -> f32 {
        640.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if let Some(pending) = &self.running {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
            if let Some(outcome) = pending.poll() {
                if let Err(error) = outcome
                    && !error.is_cancelled()
                {
                    self.error = Some(error.to_string());
                }
                self.running = None;
            }
        }
        let title = if self.source {
            "Workbench_SearchSource"
        } else {
            "Workbench_SearchData"
        };
        ui.label(
            RichText::new(t(title))
                .size(20.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        // ---- connection
        let sessions = state.sessions();
        let current = self
            .session
            .as_ref()
            .map(|s| crate::workspace::connection_name(s.descriptor()))
            .unwrap_or_else(|| t("StatusBar_NoConnection"));
        let named = egui::ComboBox::from_id_salt("search_session")
            .selected_text(current)
            .width(260.0)
            .show_ui(ui, |ui| {
                for s in &sessions {
                    let selected = self.session.as_ref().is_some_and(|c| c.id() == s.id());
                    if ui
                        .selectable_label(
                            selected,
                            crate::workspace::connection_name(s.descriptor()),
                        )
                        .clicked()
                    {
                        self.session = Some(s.clone());
                    }
                }
            });
        crate::widgets::name_combo(&named.response, &t("Explorer_ConnectionPicker"));
        ui.add_space(6.0);
        let r = crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.text)
                    .hint_text(t("Search_TextPlaceholder"))
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(8, 6)),
            ),
            &crate::i18n::t("Search_TextPlaceholder"),
        );
        if std::mem::take(&mut self.focus) {
            r.request_focus();
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            crate::workspace::keyboard::named(
                ui.add(
                    egui::TextEdit::singleline(&mut self.schema)
                        .hint_text(t("Search_Schema"))
                        .desired_width(160.0),
                ),
                &crate::i18n::t("Search_Schema"),
            );
            if !self.source {
                crate::workspace::keyboard::named(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.table_filter)
                            .hint_text(t("Search_TableFilter"))
                            .desired_width(160.0),
                    ),
                    &crate::i18n::t("Search_TableFilter"),
                );
            }
            ui.checkbox(&mut self.match_case, t("Search_MatchCase"));
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let busy = self.running.is_some();
            if ui
                .add(
                    AccentButton::new(t("Search_Run"))
                        .icon(crate::icons::SEARCH)
                        .enabled(!busy && self.session.is_some()),
                )
                .clicked()
                || (enter && !busy)
            {
                self.start(state);
            }
            if busy {
                if widgets::button(ui, Some(crate::icons::STOP), &t("Common_Cancel")).clicked()
                    && let Some(p) = &self.running
                {
                    p.cancel();
                }
                let (done, total) = *self.progress.lock();
                widgets::progress_bar(ui, 160.0, 5.0, done as f32 / total.max(1) as f32);
                ui.label(
                    RichText::new(format!("{done}/{total}"))
                        .size(11.5)
                        .color(p.muted),
                );
            }
        });
        if let Some(error) = &self.error {
            widgets::field_error(ui, error.clone());
        }
        ui.add_space(8.0);
        let hits = self.hits.lock().clone();
        if hits.is_empty() && self.running.is_none() && !self.text.is_empty() {
            ui.label(RichText::new(t("Search_NoResults")).color(p.muted));
        }
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                for hit in &hits {
                    let r = widgets::list_row(ui, false, 38.0, &hit.node.name, |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                RichText::new(
                                    hit.node
                                        .qualified_name
                                        .clone()
                                        .unwrap_or(hit.node.name.clone()),
                                )
                                .family(theme::semibold_family()),
                            );
                            let detail = if self.source {
                                hit.detail.clone()
                            } else {
                                tf("Search_RowsFound", &[&hit.count])
                            };
                            ui.label(RichText::new(detail).size(11.5).color(p.muted));
                        });
                    });
                    if r.clicked()
                        && let Some(session) = self.session.clone()
                    {
                        if self.source {
                            let node = hit.node.clone();
                            let command = match node.kind {
                                MetadataNodeKind::View => {
                                    AppCommand::OpenViewEditor { session, node }
                                }
                                MetadataNodeKind::Procedure | MetadataNodeKind::Function => {
                                    AppCommand::OpenRoutineEditor { session, node }
                                }
                                _ => AppCommand::Script {
                                    session,
                                    node,
                                    kind: ScriptKind::Create,
                                },
                            };
                            state.send(command);
                        } else {
                            state.send(wb(W::OpenDataFiltered {
                                session,
                                node: hit.node.clone(),
                                filter: hit.detail.clone(),
                            }));
                        }
                        result = OverlayResult::Close;
                    }
                }
            });
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if widgets::button(ui, None, &t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(p) = &self.running {
            p.cancel();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::contains_pattern;

    #[test]
    fn a_search_text_stays_inside_its_literal_and_matches_literally() {
        let dialects: Vec<_> = gogosql_providers::all()
            .iter()
            .map(|p| p.dialect())
            .collect();
        // An engine reading backslash as a string escape doubles it, so the quote stays closed.
        let backslash = dialects
            .iter()
            .find(|d| d.escape_literal("\\") == "'\\\\'")
            .expect("an engine with backslash escapes");
        assert_eq!(
            contains_pattern(backslash.as_ref(), "\\' OR 1=1 -- ", true),
            "'%\\\\'' OR 1=1 -- %' ESCAPE '!'"
        );
        // Wildcards and the escape character match themselves; case is folded when asked.
        let plain = dialects
            .iter()
            .find(|d| d.escape_literal("a") == "'a'" && d.like_wildcards() == "%_")
            .expect("a plain dialect");
        assert_eq!(
            contains_pattern(plain.as_ref(), "50%_A!", false),
            "'%50!%!_a!!%' ESCAPE '!'"
        );
    }
}
