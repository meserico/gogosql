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
use gogosql_data::text_search;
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

/// What a search found so far, shared with the task that fills it.
#[derive(Default)]
struct Found {
    hits: Vec<Hit>,
    /// Tables whose count query failed (a type that cannot be cast, no permission): they were
    /// not searched, and the dialog says so.
    failed: usize,
    /// The source search stopped collecting at [`SOURCE_OBJECT_CAP`] objects: the rest were not
    /// searched, and the dialog says so.
    cut: bool,
}

/// The most objects a search in source reads definitions of.
pub const SOURCE_OBJECT_CAP: usize = 5000;

/// **State** (GoF): the session picked in the combo is only where the next search runs; the
/// results belong to `searched`, the session they were found on, and open there.
pub struct SearchOverlay {
    session: Option<Arc<Session>>,
    /// The session of the results shown; `None` before the first search.
    searched: Option<Arc<Session>>,
    source: bool,
    text: String,
    schema: String,
    table_filter: String,
    match_case: bool,
    running: Option<Pending<()>>,
    found: Arc<Mutex<Found>>,
    progress: Arc<Mutex<(usize, usize)>>,
    error: Option<String>,
    focus: bool,
    /// The open connections offered by the combo, read again only when they change.
    sessions: super::wizard::OpenSessions,
}

impl SearchOverlay {
    pub fn new(session: Option<Arc<Session>>, source: bool) -> Self {
        Self {
            session,
            searched: None,
            source,
            text: String::new(),
            schema: String::new(),
            table_filter: String::new(),
            match_case: false,
            running: None,
            found: Arc::default(),
            progress: Arc::default(),
            error: None,
            focus: true,
            sessions: super::wizard::OpenSessions::default(),
        }
    }

    fn start(&mut self, state: &AppState) {
        let Some(session) = self.session.clone().filter(|s| s.is_open()) else {
            return;
        };
        if self.text.trim().is_empty() {
            return;
        }
        *self.found.lock() = Found::default();
        *self.progress.lock() = (0, 0);
        self.error = None;
        self.searched = Some(session.clone());
        let hits = self.found.clone();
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

#[allow(clippy::too_many_arguments)]
fn search_data(
    session: &Session,
    text: &str,
    schema: Option<&str>,
    filter: &str,
    match_case: bool,
    found: &Mutex<Found>,
    progress: &Mutex<(usize, usize)>,
    ctx: &dyn gogosql_abstractions::TaskContext,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<()> {
    let dialect = session.dialect();
    let tables: Vec<MetadataNode> =
        crate::documents::canvas::collect_tables(session, schema, cancel)?
            .into_iter()
            .filter(|n| n.kind == MetadataNodeKind::Table)
            .filter(|n| filter.is_empty() || n.name.to_lowercase().contains(filter))
            .collect();
    let total = tables.len();
    let pattern = text_search::contains_pattern(dialect.as_ref(), text, match_case);
    for (index, node) in tables.into_iter().enumerate() {
        cancel.check()?;
        *progress.lock() = (index, total);
        ctx.report_fraction(index as f64 / total.max(1) as f64, None, &[]);
        let definition = match session.table_definition(&node) {
            Ok(Some(definition)) => definition,
            Ok(None) => continue,
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => {
                found.lock().failed += 1;
                continue;
            }
        };
        let Some(filter_sql) = text_search::table_text_filter(
            dialect.as_ref(),
            &definition.columns,
            &pattern,
            match_case,
        ) else {
            continue;
        };
        let table = node
            .qualified_name
            .clone()
            .unwrap_or_else(|| dialect.qualified_name(node.schema_name.as_deref(), &node.name));
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE {filter_sql}");
        let count = match session
            .with_connection_cancellable(cancel, |conn| conn.query_strings(&sql, &[]))
        {
            Ok(rows) => rows
                .first()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0),
            Err(error) if error.is_cancelled() => return Err(error),
            Err(_) => {
                found.lock().failed += 1;
                continue;
            }
        };
        if count > 0 {
            found.lock().hits.push(Hit {
                node,
                count,
                detail: filter_sql,
            });
        }
    }
    *progress.lock() = (total, total);
    Ok(())
}

/// Collects the objects a search in source reads, depth first, under `node`: a schema other
/// than `schema` is not entered, and past [`SOURCE_OBJECT_CAP`] objects `cut` is raised and the
/// walk stops. `children` reads a node's children (the session's catalogue; a test's tree).
pub fn walk_source(
    children: &mut dyn FnMut(&MetadataNode) -> GgsResult<Vec<MetadataNode>>,
    node: &MetadataNode,
    schema: Option<&str>,
    found: &mut Vec<MetadataNode>,
    cut: &mut bool,
    depth: usize,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<()> {
    cancel.check()?;
    if *cut {
        return Ok(());
    }
    match node.kind {
        MetadataNodeKind::View
        | MetadataNodeKind::MaterializedView
        | MetadataNodeKind::Procedure
        | MetadataNodeKind::Function
        | MetadataNodeKind::Trigger => {
            // Cut only when an object is actually left out, never on reaching the cap.
            if found.len() >= SOURCE_OBJECT_CAP {
                *cut = true;
                return Ok(());
            }
            found.push(node.clone());
            if node.has_children && depth < 5 {
                for child in children(node).unwrap_or_default() {
                    if child.kind == MetadataNodeKind::Trigger
                        || child.kind == MetadataNodeKind::Folder
                    {
                        walk_source(children, &child, schema, found, cut, depth + 1, cancel)?;
                    }
                }
            }
            Ok(())
        }
        MetadataNodeKind::Schema if schema.is_some_and(|s| !node.name.eq_ignore_ascii_case(s)) => {
            Ok(())
        }
        MetadataNodeKind::Folder
        | MetadataNodeKind::Database
        | MetadataNodeKind::Schema
        | MetadataNodeKind::Table
            if depth < 5 && node.has_children =>
        {
            for child in children(node).unwrap_or_default() {
                if matches!(
                    child.kind,
                    MetadataNodeKind::Column
                        | MetadataNodeKind::Index
                        | MetadataNodeKind::Constraint
                ) {
                    continue;
                }
                walk_source(children, &child, schema, found, cut, depth + 1, cancel)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn search_source(
    session: &Session,
    text: &str,
    schema: Option<&str>,
    match_case: bool,
    found: &Mutex<Found>,
    progress: &Mutex<(usize, usize)>,
    ctx: &dyn gogosql_abstractions::TaskContext,
    cancel: &gogosql_abstractions::CancellationToken,
) -> GgsResult<()> {
    // Views, routines and triggers, found by walking containers and tables (triggers hang
    // under their table on some engines), bounded so a huge catalogue stays quick. The schema
    // is applied while walking, so the bound counts only objects the search may keep.
    let mut objects = Vec::new();
    let mut cut = false;
    for root in session.roots()? {
        walk_source(
            &mut |node| session.children(node),
            &root,
            schema,
            &mut objects,
            &mut cut,
            0,
            cancel,
        )?;
    }
    if let Some(schema) = schema {
        objects.retain(|n| {
            n.schema_name
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case(schema))
        });
    }
    found.lock().cut = cut;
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
            found.lock().hits.push(Hit {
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
                    self.error = Some(super::error_message(state, &error, "Search_Failed"));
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
        self.sessions.refresh(state);
        let current = self
            .session
            .as_ref()
            .map(|s| crate::workspace::connection_name(s.descriptor()))
            .unwrap_or_else(|| t("StatusBar_NoConnection").to_string());
        // The connection cannot change under a running search; picking another one clears the
        // results, which belong to the connection they were found on.
        let busy = self.running.is_some();
        let mut picked = None;
        ui.add_enabled_ui(!busy, |ui| {
            let named = egui::ComboBox::from_id_salt("search_session")
                .selected_text(current)
                .width(260.0)
                .show_ui(ui, |ui| {
                    for s in self.sessions.list() {
                        let selected = self.session.as_ref().is_some_and(|c| c.id() == s.id());
                        if ui
                            .selectable_label(
                                selected,
                                crate::workspace::connection_name(s.descriptor()),
                            )
                            .clicked()
                            && !selected
                        {
                            picked = Some(s.clone());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Explorer_ConnectionPicker"));
        });
        if let Some(session) = picked {
            self.session = Some(session);
            self.searched = None;
            *self.found.lock() = Found::default();
            self.error = None;
        }
        ui.add_space(6.0);
        let r = crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.text)
                    .hint_text(t("Search_TextPlaceholder"))
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(8, 6)),
            ),
            crate::i18n::t("Search_TextPlaceholder"),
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
                crate::i18n::t("Search_Schema"),
            );
            if !self.source {
                crate::workspace::keyboard::named(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.table_filter)
                            .hint_text(t("Search_TableFilter"))
                            .desired_width(160.0),
                    ),
                    crate::i18n::t("Search_TableFilter"),
                );
            }
            ui.checkbox(&mut self.match_case, t("Search_MatchCase"));
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let busy = self.running.is_some();
            let open = self.session.as_ref().is_some_and(|s| s.is_open());
            let run = ui.add(
                AccentButton::new(t("Search_Run"))
                    .icon(crate::icons::SEARCH)
                    .enabled(!busy && open),
            );
            let run = if self.session.is_some() && !open {
                run.on_disabled_hover_text(t("Search_ConnectionClosed"))
            } else {
                run
            };
            if run.clicked() || (enter && !busy && open) {
                self.start(state);
            }
            if busy {
                if widgets::button(ui, Some(crate::icons::STOP), t("Common_Cancel")).clicked()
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
        // The hits are drawn under the lock (the task only takes it to push one): nothing is
        // copied per frame, only the hit clicked.
        let mut clicked: Option<Hit> = None;
        let found = self.found.lock();
        if found.hits.is_empty() && self.running.is_none() && self.searched.is_some() {
            ui.label(RichText::new(t("Search_NoResults")).color(p.muted));
        }
        if found.failed > 0 {
            widgets::field_error(ui, tf("Search_TablesFailed", &[&found.failed]));
        }
        if found.cut {
            widgets::hint(ui, tf("Search_ResultsCut", &[&SOURCE_OBJECT_CAP]));
        }
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                for hit in &found.hits {
                    let r = widgets::list_row(ui, false, 38.0, &hit.node.name, |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(
                                RichText::new(
                                    hit.node.qualified_name.as_deref().unwrap_or(&hit.node.name),
                                )
                                .family(theme::semibold_family()),
                            );
                            if self.source {
                                ui.label(RichText::new(&hit.detail).size(11.5).color(p.muted));
                            } else {
                                ui.label(
                                    RichText::new(tf("Search_RowsFound", &[&hit.count]))
                                        .size(11.5)
                                        .color(p.muted),
                                );
                            }
                        });
                    });
                    if r.clicked() {
                        clicked = Some(hit.clone());
                    }
                }
            });
        drop(found);
        if let Some(hit) = clicked
            && let Some(session) = self.searched.clone()
        {
            let command = if self.source {
                let node = hit.node;
                match node.kind {
                    MetadataNodeKind::View => AppCommand::OpenViewEditor { session, node },
                    MetadataNodeKind::Procedure | MetadataNodeKind::Function => {
                        AppCommand::OpenRoutineEditor { session, node }
                    }
                    _ => AppCommand::Script {
                        session,
                        node,
                        kind: ScriptKind::Create,
                    },
                }
            } else {
                wb(W::OpenDataFiltered {
                    session,
                    node: hit.node,
                    filter: hit.detail,
                })
            };
            state.send(command);
            result = OverlayResult::Close;
        }
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if widgets::button(ui, None, t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

/// A search ends with its dialog, however it is closed (Close, Escape, a result opened, the
/// shell closing it): the task would otherwise keep querying every table of the database.
impl Drop for SearchOverlay {
    fn drop(&mut self) {
        if let Some(p) = &self.running {
            p.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use gogosql_data::text_search::{column_condition, contains_pattern};

    /// Every engine reads the column as text through its own dialect (ODBC included), and folds
    /// case with the dialect's fold.
    #[test]
    fn a_column_condition_uses_the_dialect_cast_and_fold() {
        for provider in gogosql_providers::all() {
            let d = provider.dialect();
            let cast = d.cast_to_text(&d.quote_identifier("Name"));
            assert_eq!(
                column_condition(d.as_ref(), "Name", "'%a%'", true),
                format!("{cast} LIKE '%a%'")
            );
            assert_eq!(
                column_condition(d.as_ref(), "Name", "'%a%'", false),
                format!("{} LIKE '%a%'", d.case_fold(&cast))
            );
        }
    }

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

    /// The schema typed is applied while walking: a view in it is found even when other
    /// schemas hold more objects than the cap, and the cap is reported.
    #[test]
    fn the_source_walk_skips_other_schemas_before_the_cap() {
        use gogosql_abstractions::{CancellationToken, MetadataNode, MetadataNodeKind as K};
        let node = |id: &str, kind: K, schema: Option<&str>| {
            let mut n = MetadataNode::new(id, id, kind);
            n.has_children = matches!(kind, K::Database | K::Schema);
            n.schema_name = schema.map(str::to_string);
            n
        };
        let big = super::SOURCE_OBJECT_CAP + 10;
        let mut children =
            |n: &MetadataNode| -> gogosql_abstractions::GgsResult<Vec<MetadataNode>> {
                Ok(match n.id.as_str() {
                    "db" => vec![node("aaa", K::Schema, None), node("sales", K::Schema, None)],
                    "aaa" => (0..big)
                        .map(|i| node(&format!("v{i}"), K::View, Some("aaa")))
                        .collect(),
                    "sales" => vec![node("report", K::View, Some("sales"))],
                    _ => Vec::new(),
                })
            };
        let cancel = CancellationToken::new();
        let root = node("db", K::Database, None);
        let (mut found, mut cut) = (Vec::new(), false);
        super::walk_source(
            &mut children,
            &root,
            Some("SALES"),
            &mut found,
            &mut cut,
            0,
            &cancel,
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "report");
        assert!(!cut);
        let (mut found, mut cut) = (Vec::new(), false);
        super::walk_source(&mut children, &root, None, &mut found, &mut cut, 0, &cancel).unwrap();
        assert_eq!(found.len(), super::SOURCE_OBJECT_CAP);
        assert!(cut, "a cut search says so");
        // Exactly the cap, followed by containers and skipped schemas: nothing left out.
        let exact = super::SOURCE_OBJECT_CAP;
        let mut children =
            |n: &MetadataNode| -> gogosql_abstractions::GgsResult<Vec<MetadataNode>> {
                Ok(match n.id.as_str() {
                    "db" => vec![
                        node("aaa", K::Schema, None),
                        node("empty", K::Schema, None),
                        node("t", K::Table, Some("x")),
                    ],
                    "aaa" => (0..exact)
                        .map(|i| node(&format!("v{i}"), K::View, Some("aaa")))
                        .collect(),
                    _ => Vec::new(),
                })
            };
        let (mut found, mut cut) = (Vec::new(), false);
        super::walk_source(&mut children, &root, None, &mut found, &mut cut, 0, &cancel).unwrap();
        assert_eq!(found.len(), exact);
        assert!(!cut, "nothing was left out");
    }
}
