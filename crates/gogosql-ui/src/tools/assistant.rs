//! The optional AI assistant: SQL from plain words, errors and
//! plans explained. Off until enabled in the preferences, with the user's own key or a local
//! Ollama. The schema is sent only when the user allowed it; nothing runs unless it is a read and
//! the preference to run reads automatically is on.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, AccentButton};
use crate::workspace::ai::{self, Task};
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, GgsResult};
use gogosql_data::Session;
use std::sync::Arc;

/// A question's outcome: the answer, and why it was asked without the schema when it was.
struct Reply {
    text: String,
    note: Option<String>,
}

#[derive(Default)]
pub struct AssistantTool {
    prompt: String,
    context: Option<String>,
    /// The first 120 characters of the context, as shown (cut once, not every frame).
    context_preview: String,
    answer: String,
    sql: Option<String>,
    /// The question in flight, on the task service (shown in the Task center, cancellable).
    waiting: Option<Pending<Reply>>,
    /// Why the answer came without the schema (its read failed), shown above it.
    note: Option<String>,
    task: Option<Task>,
    /// The session the question was asked on: its answer runs or opens there only, never on
    /// whichever connection is active when it arrives.
    asked_on: Option<uuid::Uuid>,
}

impl AssistantTool {
    pub fn set_context(&mut self, context: Option<String>) {
        self.context = context.filter(|c| !c.trim().is_empty());
        self.context_preview = self
            .context
            .as_deref()
            .map(|c| c.chars().take(120).collect())
            .unwrap_or_default();
    }

    /// The tables of the session and their columns, at most 200, read on the task's thread.
    fn schema_summary(
        session: &Session,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> GgsResult<String> {
        use std::fmt::Write;
        let tables = crate::documents::canvas::collect_tables(session, None, cancel)?;
        let mut out = String::new();
        for n in tables.iter().take(200) {
            cancel.check()?;
            out.push_str(n.qualified_name.as_deref().unwrap_or(&n.name));
            if let Ok(Some(def)) = session.table_definition(n) {
                out.push('(');
                for (i, c) in def.columns.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{} {}", c.name, c.type_name);
                }
                out.push(')');
            }
            out.push('\n');
        }
        Ok(out)
    }

    /// Adds the schema read to the question. A read that failed leaves the question without
    /// it and returns the note the answer is headed by; only a cancellation stops the question.
    fn add_schema(user: &mut String, read: GgsResult<String>) -> GgsResult<Option<String>> {
        match read {
            Ok(summary) => {
                user.push_str("\n\nSchema:\n");
                user.push_str(&summary);
                Ok(None)
            }
            Err(e) if e.is_cancelled() => Err(e),
            Err(e) => Ok(Some(tf(
                "Assistant_NoSchema",
                &[&crate::results::file_io::error_text(&e)],
            ))),
        }
    }

    /// Starts a question. The schema read, the keychain read and the HTTP call all run in one
    /// background task, so the window never waits on the catalogue, the keychain or the network.
    fn ask(&mut self, state: &AppState, task: Task) {
        let settings = state.settings.ext.ai.clone();
        let secrets = state.stores.app_secrets();
        let session: Option<Arc<Session>> =
            state.active_session.and_then(|id| state.find_session(id));
        self.asked_on = session.as_ref().map(|s| s.id());
        let engine = session
            .as_ref()
            .map(|s| s.provider().id().to_string())
            .unwrap_or_default();
        let mut user = self.prompt.clone();
        if let Some(c) = &self.context {
            user.push_str("\n\n---\n");
            user.push_str(c);
        }
        let schema = (task == Task::WriteSql && settings.send_schema)
            .then_some(session)
            .flatten();
        let system = ai::system_prompt(task, &engine);
        let descriptor = BackgroundTaskDescriptor::new("Assistant_Asking")
            .category(BackgroundTaskCategory::General);
        self.waiting = Some(state.spawn(descriptor, move |_, cancel| {
            // A schema that cannot be read leaves the question without it, as if it were not
            // sent, and says so; only a cancellation stops the question.
            let note = match schema {
                Some(session) => {
                    Self::add_schema(&mut user, Self::schema_summary(&session, cancel))?
                }
                None => None,
            };
            cancel.check()?;
            let key = secrets.read(ai::KEY_SECRET)?.unwrap_or_default();
            let answer = ai::ask(&settings, &key, &system, &user)?;
            // A question cancelled while the server answered is dropped, not shown.
            cancel.check()?;
            Ok(Reply { text: answer, note })
        }));
        self.task = Some(task);
        self.answer.clear();
        self.note = None;
        self.sql = None;
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !state.settings.ext.ai.enabled {
            ui.label(RichText::new(t("Assistant_Disabled")).color(p.ink_muted));
            if widgets::button(ui, None, t("Menu_Tools_Preferences")).clicked() {
                state.send(AppCommand::ShowPreferences);
            }
            return;
        }
        if let Some(outcome) = self.waiting.as_ref().and_then(Pending::poll) {
            self.waiting = None;
            match outcome {
                Ok(Reply { text, note }) => {
                    self.note = note;
                    self.sql = ai::extract_sql(&text);
                    self.answer = text;
                    if self.task == Some(Task::WriteSql)
                        && state.settings.ext.ai.auto_run_reads
                        && let Some(sql) = &self.sql
                        && let Some(found) = self.asked_on.and_then(|id| state.find_session(id))
                        && is_read(&found, sql)
                    {
                        let session = Some(found);
                        state.send(AppCommand::NewQuery(EditorRequest {
                            session,
                            sql: Some(sql.clone()),
                            run: true,
                            ..Default::default()
                        }));
                    }
                }
                Err(e) if e.is_cancelled() => {}
                // The task service reported it too; the panel keeps the coded message in view.
                Err(e) => {
                    self.answer = format!(
                        "{}: {}",
                        t("Assistant_Failed"),
                        crate::results::file_io::error_text(&e)
                    )
                }
            }
        }
        if self.context.is_some() {
            ui.label(
                RichText::new(t("Assistant_UsingContext"))
                    .size(11.0)
                    .color(p.ink_muted),
            );
            ui.label(
                RichText::new(self.context_preview.as_str())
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
            crate::i18n::t("Assistant_Placeholder"),
        );
        let busy = self.waiting.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(AccentButton::new(t("Assistant_WriteSql")).enabled(!busy))
                .clicked()
            {
                self.ask(state, Task::WriteSql);
            }
            if widgets::button_enabled(ui, !busy, None, t("Assistant_Explain")).clicked() {
                self.ask(state, Task::Explain);
            }
            if widgets::button_enabled(ui, !busy, None, t("Assistant_ExplainError")).clicked() {
                self.ask(state, Task::ExplainError);
            }
        });
        if busy {
            ui.horizontal(|ui| {
                widgets::indeterminate_bar(ui, 120.0, 3.0);
                if widgets::button(ui, None, t("Common_Cancel")).clicked()
                    && let Some(pending) = self.waiting.take()
                {
                    pending.cancel();
                }
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        if !self.answer.is_empty() {
            ui.separator();
            if let Some(note) = &self.note {
                ui.label(RichText::new(note).size(12.0).color(p.warning));
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add(egui::Label::new(&self.answer).wrap().selectable(true));
                if let Some(sql) = &self.sql
                    && widgets::button(
                        ui,
                        Some(crate::icons::NEW_QUERY),
                        t("Assistant_OpenInEditor"),
                    )
                    .clicked()
                {
                    // On the session it was asked on; without a connection if that one closed.
                    let session = self.asked_on.and_then(|id| state.find_session(id));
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

/// Only a single statement that only reads may run without the user pressing Run: split and
/// checked with the session's own dialect, by the rule read-only connections use.
fn is_read(session: &gogosql_data::Session, sql: &str) -> bool {
    let dialect = session.dialect();
    let engine = gogosql_sql::mcp_guard::McpEngine::from_provider(dialect.provider_id().as_str());
    let statements = dialect.split(sql);
    statements.len() == 1
        && gogosql_sql::classifier::is_read_only_safe(
            &statements[0].text,
            engine,
            dialect.splitter_options(),
        )
}

#[cfg(test)]
mod schema_tests {
    use super::AssistantTool;
    use gogosql_abstractions::GgsError;

    #[test]
    fn a_failed_schema_read_asks_without_it_and_a_cancellation_stops() {
        let mut user = "orders by month".to_string();
        let note = AssistantTool::add_schema(&mut user, Ok("t(a)".into())).unwrap();
        assert!(note.is_none());
        assert!(user.ends_with("Schema:\nt(a)"), "{user}");

        let mut user = "orders by month".to_string();
        let note = AssistantTool::add_schema(&mut user, Err(GgsError::connection_lost("denied")))
            .expect("the question is still sent");
        assert_eq!(user, "orders by month", "no schema in the question");
        let expected = crate::i18n::tf(
            "Assistant_NoSchema",
            &[&crate::results::file_io::error_text(
                &GgsError::connection_lost("denied"),
            )],
        );
        assert_eq!(note.as_deref(), Some(expected.as_str()));

        let mut user = "orders by month".to_string();
        let stopped = AssistantTool::add_schema(&mut user, Err(GgsError::Cancelled));
        assert!(stopped.is_err_and(|e| e.is_cancelled()));
    }
}
