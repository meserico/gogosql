//! The optional AI assistant: SQL from plain words, errors and
//! plans explained. Off until enabled in the preferences, with the user's own key or a local
//! Ollama. The schema is sent only when the user allowed it; nothing runs unless it is a read and
//! the preference to run reads automatically is on.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::t;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton};
use crate::workspace::ai::{self, Task};
use egui::{RichText, Ui};
use std::sync::mpsc::{Receiver, channel};

#[derive(Default)]
pub struct AssistantTool {
    prompt: String,
    context: Option<String>,
    answer: String,
    sql: Option<String>,
    waiting: Option<Receiver<Result<String, String>>>,
    task: Option<Task>,
}

impl AssistantTool {
    pub fn set_context(&mut self, context: Option<String>) {
        self.context = context.filter(|c| !c.trim().is_empty());
    }

    fn schema_summary(state: &AppState) -> String {
        let Some(session) = state.active_session.and_then(|id| state.find_session(id)) else {
            return String::new();
        };
        let tables = crate::documents::canvas::collect_tables(&session, None).unwrap_or_default();
        let mut out = String::new();
        for n in tables.iter().take(200) {
            out.push_str(&n.qualified_name.clone().unwrap_or(n.name.clone()));
            if let Ok(Some(def)) = session.table_definition(n) {
                let cols: Vec<String> = def
                    .columns
                    .iter()
                    .map(|c| format!("{} {}", c.name, c.type_name))
                    .collect();
                out.push_str(&format!("({})", cols.join(", ")));
            }
            out.push('\n');
        }
        out
    }

    fn ask(&mut self, state: &AppState, task: Task) {
        let settings = state.settings.ext.ai.clone();
        let key = state.stores.app_secret(ai::KEY_SECRET).unwrap_or_default();
        let engine = state
            .active_session
            .and_then(|id| state.find_session(id))
            .map(|s| s.provider().id().to_string())
            .unwrap_or_default();
        let mut user = self.prompt.clone();
        if let Some(c) = &self.context {
            user.push_str("\n\n---\n");
            user.push_str(c);
        }
        if task == Task::WriteSql && settings.send_schema {
            user.push_str("\n\nSchema:\n");
            user.push_str(&Self::schema_summary(state));
        }
        let system = ai::system_prompt(task, &engine);
        let (tx, rx) = channel();
        let ctx = state.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(ai::ask(&settings, &key, &system, &user).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        self.waiting = Some(rx);
        self.task = Some(task);
        self.answer.clear();
        self.sql = None;
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !state.settings.ext.ai.enabled {
            ui.label(RichText::new(t("Assistant_Disabled")).color(p.muted));
            if widgets::button(ui, None, &t("Menu_Tools_Preferences")).clicked() {
                state.send(AppCommand::ShowPreferences);
            }
            return;
        }
        if let Some(rx) = &self.waiting
            && let Ok(outcome) = rx.try_recv()
        {
            self.waiting = None;
            match outcome {
                Ok(text) => {
                    self.sql = ai::extract_sql(&text);
                    self.answer = text;
                    if self.task == Some(Task::WriteSql)
                        && state.settings.ext.ai.auto_run_reads
                        && let Some(sql) = &self.sql
                        && is_read(sql)
                    {
                        let session = state.active_session.and_then(|id| state.find_session(id));
                        state.send(AppCommand::NewQuery(EditorRequest {
                            session,
                            sql: Some(sql.clone()),
                            run: true,
                            ..Default::default()
                        }));
                    }
                }
                Err(e) => self.answer = format!("{}: {e}", t("Assistant_Failed")),
            }
        }
        if let Some(c) = &self.context {
            ui.label(
                RichText::new(t("Assistant_UsingContext"))
                    .size(11.0)
                    .color(p.muted),
            );
            ui.label(
                RichText::new(c.chars().take(120).collect::<String>())
                    .size(11.0)
                    .monospace(),
            );
        }
        crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::multiline(&mut self.prompt)
                    .hint_text(t("Assistant_Placeholder"))
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            ),
            &crate::i18n::t("Assistant_Placeholder"),
        );
        let busy = self.waiting.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(AccentButton::new(t("Assistant_WriteSql")).enabled(!busy))
                .clicked()
            {
                self.ask(state, Task::WriteSql);
            }
            if widgets::button(ui, None, &t("Assistant_Explain")).clicked() && !busy {
                self.ask(state, Task::Explain);
            }
            if widgets::button(ui, None, &t("Assistant_ExplainError")).clicked() && !busy {
                self.ask(state, Task::ExplainError);
            }
        });
        if busy {
            widgets::indeterminate_bar(ui, 120.0, 3.0);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        if !self.answer.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add(egui::Label::new(&self.answer).wrap().selectable(true));
                if let Some(sql) = &self.sql
                    && widgets::button(
                        ui,
                        Some(crate::icons::NEW_QUERY),
                        &t("Assistant_OpenInEditor"),
                    )
                    .clicked()
                {
                    let session = state.active_session.and_then(|id| state.find_session(id));
                    state.send(AppCommand::NewQuery(EditorRequest {
                        session,
                        sql: Some(sql.clone()),
                        ..Default::default()
                    }));
                }
            });
        }
    }
}

/// Only a single statement that only reads may run without the user pressing Run.
fn is_read(sql: &str) -> bool {
    use gogosql_sql::classifier::{classify, is_read_only_safe};
    let statements: Vec<&str> = sql.split(';').filter(|s| !s.trim().is_empty()).collect();
    statements.len() == 1 && is_read_only_safe(statements[0], classify(statements[0], None), None)
}
