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

pub struct MultiQuery {
    chosen: BTreeSet<uuid::Uuid>,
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
            running: None,
            merged: None,
            waiting: Vec::new(),
        }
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
                let sql = self.sql.clone();
                let descriptor = BackgroundTaskDescriptor::new("Admin_MultiQuery")
                    .category(BackgroundTaskCategory::Query);
                self.running = Some(state.spawn(descriptor, move |_, cancel| {
                    let handles: Vec<_> = chosen
                        .into_iter()
                        .map(|s| {
                            let sql = sql.clone();
                            // Every server's command is interrupted by Cancel, Close, Escape
                            // or the dialog closing (`Overlay::cancel`).
                            let cancel = cancel.clone();
                            std::thread::spawn(move || {
                                let name = s.descriptor().display_name.clone();
                                // A read-only connection still runs a SELECT; anything else is
                                // refused there by the classifier rather than run blind.
                                let dialect = s.dialect();
                                let statements = dialect.split(&sql);
                                if s.descriptor().is_read_only
                                    && statements.iter().any(|st| {
                                        st.kind != gogosql_abstractions::StatementKind::Query
                                    })
                                {
                                    return (name, Err(t("Admin_ReadOnlyBlocked").to_string()));
                                }
                                let options = gogosql_data::CommandOptions {
                                    max_rows: MAX_ROWS_PER_SERVER,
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
                    let mut m = Merged::default();
                    for h in handles {
                        let Ok((name, outcome)) = h.join() else {
                            continue;
                        };
                        match outcome {
                            Ok((cols, rows, truncated)) => {
                                if truncated {
                                    m.truncated.push(name.clone());
                                }
                                if m.columns.is_empty() {
                                    m.columns = std::iter::once(t("Admin_Server").to_string())
                                        .chain(cols)
                                        .collect();
                                }
                                for r in rows {
                                    let mut line = vec![name.clone()];
                                    line.extend(r.iter().map(|v| {
                                        v.to_invariant_string().unwrap_or_else(|| "NULL".into())
                                    }));
                                    m.rows.push(line);
                                }
                            }
                            Err(e) => m.errors.push((name, e.to_string())),
                        }
                    }
                    if cancel.is_cancelled() {
                        return Err(gogosql_abstractions::GgsError::Cancelled);
                    }
                    Ok(m)
                }));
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
                let mut text = m.columns.join("\t");
                for r in &m.rows {
                    text.push('\n');
                    text.push_str(&r.join("\t"));
                }
                ui.ctx().copy_text(text);
            }
        });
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
                        for v in r {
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
}
