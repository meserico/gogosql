//! Query on several servers: one statement run on a group of open
//! connections at once, each on its own thread; the rows come back as one table with a first
//! column naming the server, and a server that failed contributes a row with its error.
//! Started from a connection folder, it preselects the folder's connections, connecting those
//! that are not open yet.

use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor};
use gogosql_data::Session;
use std::collections::BTreeSet;
use std::sync::Arc;

/// The most rows read from each server: the driver stops there, so a `SELECT *` on a large
/// table never fills memory.
const MAX_ROWS_PER_SERVER: usize = 2000;

#[derive(Default, Clone)]
struct Merged {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    errors: Vec<(String, String)>,
    /// The servers that had more rows than [`MAX_ROWS_PER_SERVER`].
    truncated: Vec<String>,
    /// The servers whose columns differ from the header's.
    mismatched: Vec<String>,
}

/// One server's answer: its name, then its columns, rows and truncation, or its error.
type ServerOutcome = (String, Result<FirstRows, String>);

/// The answers as one table. The header is the first answering server's; a server with
/// other columns is named in `mismatched`, and each of its rows is padded or cut to the
/// header's width so every row has as many cells as the table has columns.
fn merge(outcomes: impl Iterator<Item = ServerOutcome>) -> Merged {
    let mut m = Merged::default();
    let mut header: Option<Vec<String>> = None;
    for (name, outcome) in outcomes {
        match outcome {
            Ok((cols, rows, truncated)) => {
                if truncated {
                    m.truncated.push(name.clone());
                }
                match &header {
                    None => {
                        m.columns = std::iter::once(t("Admin_Server").to_string())
                            .chain(cols.iter().cloned())
                            .collect();
                        header = Some(cols);
                    }
                    Some(first) if *first != cols => m.mismatched.push(name.clone()),
                    Some(_) => {}
                }
                let width = m.columns.len();
                for r in rows {
                    let mut line = Vec::with_capacity(width);
                    line.push(name.clone());
                    line.extend(
                        r.iter()
                            .take(width - 1)
                            .map(|v| v.to_invariant_string().unwrap_or_else(|| "NULL".into())),
                    );
                    line.resize(width, String::new());
                    m.rows.push(line);
                }
            }
            Err(e) => m.errors.push((name, e)),
        }
    }
    m
}

/// The first result set of a command's results: columns, rows and whether it was cut.
type FirstRows = (Vec<String>, Vec<Vec<gogosql_abstractions::Value>>, bool);

fn first_rows(results: Vec<gogosql_data::DriverResult>) -> FirstRows {
    results
        .into_iter()
        .find_map(|r| match r {
            gogosql_data::DriverResult::Rows {
                columns,
                rows,
                truncated,
                ..
            } => Some((
                columns.into_iter().map(|c| c.name).collect(),
                rows,
                truncated,
            )),
            _ => None,
        })
        .unwrap_or_default()
}

/// What each connection's safety rules say about the statement ([`safety::gate`], the one gate
/// of every operation), worked out when Run is pressed.
#[derive(Debug, Default, Clone, PartialEq)]
struct Verdicts {
    /// The statement and the connections it was judged for.
    key: u64,
    /// Connections whose rules refuse it: their name and the reason.
    refused: Vec<(uuid::Uuid, String, String)>,
    /// Connections whose rules ask first (writes on Production, an UPDATE or DELETE without
    /// WHERE): their names.
    confirm: Vec<String>,
}

/// The key of a run: the text and the connections ticked.
fn run_key(sql: &str, chosen: &[Arc<Session>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    sql.hash(&mut h);
    for s in chosen {
        s.id().hash(&mut h);
    }
    h.finish()
}

/// Judges `sql` on every chosen connection by its own dialect and rules: what the statements do
/// (several of them are a script), whether a rule refuses it, and whether it must be confirmed.
fn judge(state: &AppState, sql: &str, chosen: &[Arc<Session>]) -> Verdicts {
    use crate::workspace::safety::{self, Operation};
    let mut v = Verdicts {
        key: run_key(sql, chosen),
        ..Verdicts::default()
    };
    for s in chosen {
        let dialect = s.dialect();
        let statements = dialect.split(sql);
        let mut op = Operation::of_kinds(statements.iter().map(|st| st.kind));
        op.scripts = statements.len() > 1;
        let gate = safety::gate(state, s.descriptor(), op);
        let name = crate::workspace::connection_name(s.descriptor());
        if let Some(reason) = gate.refusal_text(s.descriptor()) {
            v.refused.push((s.id(), name, reason));
            continue;
        }
        let unbounded = state.settings.ext.warn_unbounded_writes
            && statements
                .iter()
                .any(|st| safety::is_unbounded_write(&st.text, dialect.splitter_options()));
        if gate.confirm || unbounded {
            v.confirm.push(name);
        }
    }
    v
}

pub struct MultiQuery {
    chosen: BTreeSet<uuid::Uuid>,
    /// The verdicts of the last Run pressed, and whether its confirmation was ticked.
    verdicts: Option<Verdicts>,
    acknowledged: bool,
    sql: String,
    running: Option<Pending<Merged>>,
    merged: Option<Merged>,
    /// Saved connections to tick as soon as their session is open (a folder's connections).
    waiting: Vec<uuid::Uuid>,
}

impl MultiQuery {
    pub fn new(initial: Option<Arc<Session>>) -> Self {
        Self {
            chosen: initial.iter().map(|s| s.id()).collect(),
            sql: "SELECT 1".into(),
            verdicts: None,
            acknowledged: false,
            running: None,
            merged: None,
            waiting: Vec::new(),
        }
    }

    /// The statement to run, in place of the default `SELECT 1`.
    pub fn with_sql(mut self, sql: impl Into<String>) -> Self {
        self.sql = sql.into();
        self
    }

    /// The query on the saved connections of a folder: the open ones are ticked, the others are
    /// connected (one [`AppCommand::Connect`] each) and ticked once open.
    pub fn for_folder(
        state: &AppState,
        connections: &[gogosql_abstractions::ConnectionDescriptor],
    ) -> (Self, Vec<crate::commands::AppCommand>) {
        let mut me = Self::new(None);
        let sessions = state.sessions();
        let mut connect = Vec::new();
        for d in connections {
            match sessions.iter().find(|s| s.descriptor().id == d.id) {
                Some(s) => {
                    me.chosen.insert(s.id());
                }
                None => {
                    me.waiting.push(d.id);
                    connect.push(crate::commands::AppCommand::Connect(d.clone()));
                }
            }
        }
        (me, connect)
    }

    /// Ticks the sessions of the connections being waited for, once they are open.
    fn adopt(&mut self, sessions: &[Arc<Session>]) {
        if self.waiting.is_empty() {
            return;
        }
        self.waiting.retain(
            |id| match sessions.iter().find(|s| s.descriptor().id == *id) {
                Some(s) => {
                    self.chosen.insert(s.id());
                    false
                }
                None => true,
            },
        );
    }
}

impl Overlay for MultiQuery {
    fn width(&self) -> f32 {
        880.0
    }

    /// Escape, or the dialog closing any other way, interrupts every server's command.
    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(running) = &self.running {
            running.cancel();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if let Some(Ok(m)) = take_finished(&mut self.running) {
            self.merged = Some(m);
        }
        let sessions = state.sessions();
        self.adopt(&sessions);
        if !self.waiting.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        ui.label(
            RichText::new(t("Admin_MultiQuery"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for s in sessions.iter() {
                let mut on = self.chosen.contains(&s.id());
                if ui
                    .checkbox(&mut on, crate::workspace::connection_name(s.descriptor()))
                    .changed()
                {
                    if on {
                        self.chosen.insert(s.id());
                    } else {
                        self.chosen.remove(&s.id());
                    }
                }
            }
        });
        if !self.waiting.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(tf("Admin_MultiConnecting", &[&self.waiting.len()]))
                        .color(p.muted),
                );
            });
        }
        crate::widgets::name_field(
            ui.add(
                egui::TextEdit::multiline(&mut self.sql)
                    .code_editor()
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            ),
            t("A11y_SqlText"),
        );
        ui.horizontal(|ui| {
            let chosen: Vec<Arc<Session>> = sessions
                .iter()
                .filter(|s| self.chosen.contains(&s.id()))
                .cloned()
                .collect();
            if ui
                .add(
                    AccentButton::new(tf("Admin_MultiRun", &[&chosen.len()]))
                        .icon(icons::PLAY)
                        .enabled(!chosen.is_empty() && self.running.is_none()),
                )
                .clicked()
            {
                let verdicts = judge(state, &self.sql, &chosen);
                // A confirmation is given for one statement on one set of connections.
                if self.verdicts.as_ref().is_none_or(|v| v.key != verdicts.key) {
                    self.acknowledged = false;
                }
                let ask = !verdicts.confirm.is_empty() && !self.acknowledged;
                self.verdicts = Some(verdicts.clone());
                if !ask {
                    self.start(state, chosen, verdicts);
                }
            }
            if let Some(running) = &self.running {
                ui.spinner();
                if ui.button(t("Common_Cancel")).clicked() {
                    running.cancel();
                }
            }
            if let Some(m) = &self.merged
                && ui
                    .button(format!("{}  {}", icons::COPY, t("Menu_Edit_Copy")))
                    .clicked()
            {
                ui.ctx().copy_text(tsv(m));
            }
        });
        if let Some(v) = &self.verdicts
            && !v.confirm.is_empty()
            && self.running.is_none()
        {
            ui.checkbox(
                &mut self.acknowledged,
                tf("Admin_MultiConfirm", &[&v.confirm.join(", ")]),
            );
        }
        if let Some(m) = &self.merged {
            for (server, e) in &m.errors {
                ui.label(RichText::new(format!("{server}: {e}")).color(p.danger));
            }
            if !m.truncated.is_empty() {
                ui.label(
                    RichText::new(tf(
                        "Admin_MultiTruncated",
                        &[&MAX_ROWS_PER_SERVER, &m.truncated.join(", ")],
                    ))
                    .size(12.0)
                    .color(p.warning),
                );
            }
            if !m.mismatched.is_empty() {
                ui.label(
                    RichText::new(tf("Admin_MultiShapeDiffers", &[&m.mismatched.join(", ")]))
                        .size(12.0)
                        .color(p.warning),
                );
            }
            rows_table(ui, m);
        }
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui.button(t("Common_Close")).clicked() {
                    if let Some(running) = &self.running {
                        running.cancel();
                    }
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

impl MultiQuery {
    /// Runs the statement on every chosen connection its rules let it run on (each on its own
    /// thread, with the statement timeout of the preferences); a refused one contributes an
    /// error row with the reason.
    fn start(&mut self, state: &AppState, chosen: Vec<Arc<Session>>, verdicts: Verdicts) {
        let sql = self.sql.clone();
        let timeout = crate::workspace::safety::timeout_seconds(state);
        let descriptor = BackgroundTaskDescriptor::new("Admin_MultiQuery")
            .category(BackgroundTaskCategory::Query);
        self.running = Some(state.spawn(descriptor, move |_, cancel| {
            let refused: Vec<ServerOutcome> = verdicts
                .refused
                .iter()
                .map(|(_, name, reason)| (name.clone(), Err(reason.clone())))
                .collect();
            let handles: Vec<_> = chosen
                .into_iter()
                .filter(|s| !verdicts.refused.iter().any(|(id, ..)| *id == s.id()))
                .map(|s| {
                    let sql = sql.clone();
                    // Every server's command is interrupted by Cancel, Close, Escape or the
                    // dialog closing (`Overlay::cancel`).
                    let cancel = cancel.clone();
                    std::thread::spawn(move || {
                        let name = crate::workspace::connection_name(s.descriptor());
                        // A read-only connection still runs a SELECT; anything else is refused
                        // there by the classifier rather than run blind.
                        let dialect = s.dialect();
                        let statements = dialect.split(&sql);
                        if s.descriptor().is_read_only
                            && let Some(st) = statements
                                .iter()
                                .find(|st| st.kind != gogosql_abstractions::StatementKind::Query)
                        {
                            let refusal = gogosql_abstractions::GgsError::detailed(
                                gogosql_data::session::read_only_refusal(st),
                            );
                            return (name, Err(crate::results::file_io::error_text(&refusal)));
                        }
                        let options = gogosql_data::CommandOptions {
                            max_rows: MAX_ROWS_PER_SERVER,
                            timeout_seconds: timeout,
                            ..Default::default()
                        };
                        (
                            name,
                            s.with_connection_cancellable(&cancel, |c| {
                                c.run(&sql, &[], &options, &cancel).map(|(r, _)| r)
                            })
                            .map(first_rows)
                            .map_err(|e| crate::results::file_io::error_text(&e)),
                        )
                    })
                })
                .collect();
            let m = merge(
                refused
                    .into_iter()
                    .chain(handles.into_iter().filter_map(|h| h.join().ok())),
            );
            if cancel.is_cancelled() {
                return Err(gogosql_abstractions::GgsError::Cancelled);
            }
            Ok(m)
        }));
        self.acknowledged = false;
    }
}

/// The merged table as tab-separated text, by the results grid's rule
/// ([`crate::results::copy::tsv_field`]): a cell's tabs and line breaks never split it.
fn tsv(m: &Merged) -> String {
    let line = |row: &Vec<String>| {
        row.iter()
            .map(|v| crate::results::copy::tsv_field(v))
            .collect::<Vec<_>>()
            .join("\t")
    };
    std::iter::once(&m.columns)
        .chain(&m.rows)
        .map(line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The merged rows in a table that lays out only the rows in view.
fn rows_table(ui: &mut Ui, m: &Merged) {
    use egui_extras::{Column, TableBuilder};
    let height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    ui.push_id("multi_grid", |ui| {
        TableBuilder::new(ui)
            .striped(true)
            .max_scroll_height(320.0)
            .columns(Column::auto().resizable(true).clip(true), m.columns.len())
            .header(height, |mut header| {
                for c in &m.columns {
                    header.col(|ui| {
                        ui.label(RichText::new(c).strong());
                    });
                }
            })
            .body(|body| {
                body.rows(height, m.rows.len(), |mut row| {
                    if let Some(r) = m.rows.get(row.index()) {
                        // `merge` gives every row the header's width.
                        for v in r.iter().take(m.columns.len()) {
                            row.col(|ui| {
                                ui.label(v);
                            });
                        }
                    }
                });
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_connections_are_ticked_once_open() {
        let mut q = MultiQuery::new(None);
        let id = uuid::Uuid::new_v4();
        q.waiting.push(id);
        q.adopt(&[]);
        assert_eq!(q.waiting, vec![id]);
        assert!(q.chosen.is_empty());
    }

    #[test]
    fn rows_of_another_shape_fit_the_header() {
        use gogosql_abstractions::Value;
        let m = merge(
            [
                (
                    "a".to_string(),
                    Ok((vec!["x".into()], vec![vec![Value::Int(1)]], false)),
                ),
                (
                    "b".to_string(),
                    Ok((
                        vec!["x".into(), "y".into()],
                        vec![vec![Value::Int(2), Value::Int(3)]],
                        false,
                    )),
                ),
                (
                    "c".to_string(),
                    Ok((vec!["z".into(), "w".into(), "v".into()], vec![], false)),
                ),
                ("d".to_string(), Err("boom".to_string())),
            ]
            .into_iter(),
        );
        assert_eq!(m.columns.len(), 2);
        assert!(m.rows.iter().all(|r| r.len() == 2));
        assert_eq!(m.mismatched, ["b", "c"]);
        assert_eq!(m.errors.len(), 1);
    }

    #[test]
    fn copied_cells_never_split_rows_or_columns() {
        let m = Merged {
            columns: vec!["a".into(), "b".into()],
            rows: vec![vec!["x\ty".into(), "line\nbreak \"q\"".into()]],
            ..Merged::default()
        };
        assert_eq!(tsv(&m), "a\tb\nx y\tline break \"q\"");
    }
}
