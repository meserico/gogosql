//! The Task center, Notifications and Messages tools: what is running, what happened, and what
//! the engines said.

use crate::commands::AppCommand;
use crate::i18n::{format_elapsed, t, tf_strings};
use crate::icons;
use crate::shell::toasts::{message_of, title_of};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, IconButton};
use egui::{Align, Layout, RichText, Ui};
use gogosql_abstractions::{BackgroundTaskState, NotificationSeverity};
use gogosql_core::TaskSnapshot;

/// The Task center's snapshots, taken again only when the task service changed (its version)
/// or a task is running (its elapsed time moves): an idle panel clones nothing per frame.
#[derive(Default)]
pub struct TaskCenterTool {
    version: Option<u64>,
    active: Vec<TaskSnapshot>,
    completed: Vec<TaskSnapshot>,
}

impl TaskCenterTool {
    fn refresh(&mut self, state: &AppState) {
        let version = state.tasks.version();
        if self.version != Some(version) {
            self.version = Some(version);
            self.active = state.tasks.active();
            self.completed = state.tasks.completed();
        } else if !self.active.is_empty() {
            self.active = state.tasks.active();
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        self.refresh(state);
        task_center(ui, state, &self.active, &self.completed);
    }
}

fn task_center(
    ui: &mut Ui,
    state: &mut AppState,
    active: &[TaskSnapshot],
    completed: &[TaskSnapshot],
) {
    let p = Palette::of(ui.ctx());
    if !active.is_empty() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }
    widgets::toolbar(ui, |ui| {
        if ui
            .add_enabled(
                !active.is_empty(),
                egui::Button::new(format!("{}  {}", icons::STOP, t("TaskCenter_CancelAll"))),
            )
            .clicked()
        {
            state.send(AppCommand::CancelAllTasks);
        }
        if ui
            .add_enabled(
                !completed.is_empty(),
                egui::Button::new(format!(
                    "{}  {}",
                    icons::CLEAR,
                    t("TaskCenter_ClearCompleted")
                )),
            )
            .clicked()
        {
            state.tasks.clear_completed();
        }
    });
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    // Scheduled tasks and their last runs.
                    crate::admin::scheduler::task_center_section(ui, state);
                    ui.separator();
                    if active.is_empty() && completed.is_empty() {
                        ui.label(RichText::new(t("TaskCenter_Empty")).color(p.ink_muted));
                        return;
                    }
                    for (title_key, list) in [
                        ("TaskCenter_Active", active),
                        ("TaskCenter_Completed", completed),
                    ] {
                        if list.is_empty() {
                            continue;
                        }
                        ui.label(
                            RichText::new(t(title_key))
                                .size(11.5)
                                .family(theme::semibold_family())
                                .color(p.ink_muted),
                        );
                        ui.add_space(2.0);
                        for task in list.iter().rev() {
                            ui.horizontal(|ui| {
                                let (icon, color) = match task.state {
                                    BackgroundTaskState::Pending | BackgroundTaskState::Running => {
                                        (icons::TASKS, p.accent)
                                    }
                                    BackgroundTaskState::Completed => (icons::SUCCESS, p.success),
                                    BackgroundTaskState::Cancelled => (icons::STOP, p.ink_muted),
                                    BackgroundTaskState::Faulted => (icons::ERROR, p.danger),
                                };
                                ui.label(RichText::new(icon).color(color));
                                ui.label(tf_strings(
                                    &task.descriptor.title_key,
                                    &task.descriptor.title_arguments,
                                ));
                                ui.label(
                                    RichText::new(t(task.state.key()))
                                        .size(11.5)
                                        .color(p.ink_muted),
                                );
                                if task.state.is_finished() || task.elapsed.as_millis() > 0 {
                                    ui.label(
                                        RichText::new(format_elapsed(task.elapsed))
                                            .size(11.5)
                                            .color(p.ink_muted),
                                    );
                                }
                                if let Some(message) = &task.progress.message_key {
                                    ui.label(
                                        RichText::new(tf_strings(
                                            message,
                                            &task.progress.message_arguments,
                                        ))
                                        .size(11.5)
                                        .color(p.ink_muted),
                                    );
                                }
                                if !task.state.is_finished() {
                                    match task.progress.fraction {
                                        Some(f) => {
                                            widgets::progress_bar(ui, 90.0, 4.0, f as f32);
                                        }
                                        None => {
                                            widgets::indeterminate_bar(ui, 90.0, 4.0);
                                        }
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if task.descriptor.is_cancellable
                                            && ui
                                                .add(
                                                    IconButton::new(
                                                        icons::STOP,
                                                        t("TaskCenter_CancelTask"),
                                                    )
                                                    .danger(),
                                                )
                                                .clicked()
                                        {
                                            state.tasks.cancel(task.id);
                                        }
                                    });
                                }
                            });
                            if let Some(failure) = &task.failure {
                                ui.horizontal(|ui| {
                                    ui.add_space(24.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(tf_strings(
                                                &failure.message_key,
                                                &failure.message_arguments,
                                            ))
                                            .size(12.0)
                                            .color(p.danger),
                                        )
                                        .wrap(),
                                    );
                                });
                            }
                            ui.add_space(2.0);
                        }
                        ui.add_space(8.0);
                    }
                });
        });
}

/// Each notification's title, time and message, localized once per change of the history or
/// the language, not per frame.
type NotificationTexts = std::sync::Arc<(u64, u64, Vec<(String, String, String)>)>;

fn notification_texts(
    ctx: &egui::Context,
    state: &AppState,
    history: &[gogosql_abstractions::NotificationEntry],
) -> NotificationTexts {
    let id = egui::Id::unique("notification_texts");
    let key = (
        state.notifications.version(),
        gogosql_localization::version(),
    );
    if let Some(cached) = ctx.data(|d| d.get_temp::<NotificationTexts>(id))
        && (cached.0, cached.1) == key
        && cached.2.len() == history.len()
    {
        return cached;
    }
    let texts: NotificationTexts = std::sync::Arc::new((
        key.0,
        key.1,
        history
            .iter()
            .map(|e| {
                (
                    title_of(&e.notification),
                    e.timestamp.format("%H:%M:%S").to_string(),
                    message_of(&e.notification),
                )
            })
            .collect(),
    ));
    ctx.data_mut(|d| d.insert_temp(id, texts.clone()));
    texts
}

pub fn notifications(ui: &mut Ui, state: &mut AppState) {
    let p = Palette::of(ui.ctx());
    let history = state.notifications.snapshot();
    widgets::toolbar(ui, |ui| {
        if ui
            .add_enabled(
                state.notifications.unread_count() > 0,
                egui::Button::new(format!(
                    "{}  {}",
                    icons::CHECK,
                    t("NotificationCenter_MarkAllRead")
                )),
            )
            .clicked()
        {
            state.notifications.mark_all_as_read();
        }
        if ui
            .add_enabled(
                !history.is_empty(),
                egui::Button::new(format!(
                    "{}  {}",
                    icons::CLEAR,
                    t("NotificationCenter_Clear")
                )),
            )
            .clicked()
        {
            state.send(AppCommand::ClearNotifications);
        }
    });
    if history.is_empty() {
        widgets::placeholder(ui, t("NotificationCenter_Empty"));
        return;
    }
    let texts = notification_texts(ui.ctx(), state, &history);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    for (entry, (title, time, message)) in history.iter().zip(texts.2.iter()).rev()
                    {
                        let n = &entry.notification;
                        let (icon, color) = match n.severity {
                            NotificationSeverity::Success => (icons::SUCCESS, p.success),
                            NotificationSeverity::Warning => (icons::WARNING, p.warning),
                            NotificationSeverity::Error => (icons::ERROR, p.danger),
                            NotificationSeverity::Information => (icons::INFO, p.accent),
                        };
                        let response = ui
                            .horizontal(|ui| {
                                ui.label(RichText::new(icon).color(color).size(15.0));
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.horizontal(|ui| {
                                        let mut title = RichText::new(title.as_str());
                                        if !entry.is_read {
                                            title = title.family(theme::semibold_family());
                                        }
                                        ui.label(title);
                                        ui.label(
                                            RichText::new(time.as_str())
                                                .size(11.0)
                                                .color(p.ink_muted),
                                        );
                                    });
                                    if !message.is_empty() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(message.as_str())
                                                    .size(12.5)
                                                    .color(p.ink.gamma_multiply(0.8)),
                                            )
                                            .wrap()
                                            .selectable(true),
                                        );
                                    }
                                    if let Some(error) = &n.error
                                        && let Some(technical) = &error.technical_message
                                    {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(technical)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(p.ink_muted),
                                            )
                                            .wrap()
                                            .selectable(true),
                                        );
                                    }
                                });
                            })
                            .response;
                        if !entry.is_read && response.hovered() {
                            state.notifications.mark_as_read(entry.id);
                        }
                        ui.add_space(6.0);
                        widgets::hairline(ui);
                        ui.add_space(6.0);
                    }
                });
        });
}

/// One drawn line of the Messages tool: a message's first line carries its time and source,
/// the lines after it only their text.
struct MessageRow {
    /// The message the line belongs to ([`crate::state::MessageEntry::seq`]).
    seq: u64,
    time: String,
    source: String,
    text: String,
    is_error: bool,
}

/// The lines of one message the Messages tool draws at most; the rest is counted in one line
/// (Copy all still copies the whole text), so one huge message cannot grow the list unbounded.
const MESSAGE_LINES: usize = 2000;

/// The height of a line of the Messages tool (fixed, so only the lines in view are laid out).
const MESSAGE_ROW: f32 = 18.0;

/// What forces the Messages tool to format every line again: the privacy mode, the open
/// sessions (their names are redacted), the filter, or a clear. A new message only appends.
type RowsKey = (bool, u64, bool, u64);

#[derive(Default)]
pub struct MessagesTool {
    errors_only: bool,
    /// The messages revision last shown: a newer one scrolls to the bottom.
    seen: u64,
    /// The lines as drawn: new messages are formatted and appended once, the lines of messages
    /// that left the capped log are dropped from the front.
    rows: std::collections::VecDeque<MessageRow>,
    rows_key: Option<RowsKey>,
    /// The `seq` after the last message formatted.
    next_seq: u64,
    /// The messages revision last formatted.
    rows_rev: u64,
}

impl MessagesTool {
    fn refresh(&mut self, state: &AppState) {
        let key = (
            crate::workspace::privacy(state),
            state.sessions_version,
            self.errors_only,
            state.messages_cleared,
        );
        if self.rows_key == Some(key) && self.rows_rev == state.messages_rev {
            return;
        }
        if self.rows_key != Some(key) {
            self.rows_key = Some(key);
            self.rows.clear();
            self.next_seq = 0;
        }
        self.rows_rev = state.messages_rev;
        // Lines of messages that left the capped log go first.
        let oldest = state.messages.front().map_or(u64::MAX, |m| m.seq);
        while self.rows.front().is_some_and(|r| r.seq < oldest) {
            self.rows.pop_front();
        }
        // Only the messages after the last one formatted (the log is in `seq` order).
        let start = state.messages.partition_point(|m| m.seq < self.next_seq);
        for m in state
            .messages
            .range(start..)
            .filter(|m| !self.errors_only || m.is_error)
        {
            let text = crate::workspace::redact_sessions(state, &m.text);
            let mut lines = text.lines();
            self.rows.push_back(MessageRow {
                seq: m.seq,
                time: m.timestamp.format("%H:%M:%S").to_string(),
                source: crate::workspace::private_text(state, &m.source),
                text: lines.next().unwrap_or_default().to_string(),
                is_error: m.is_error,
            });
            for line in lines.by_ref().take(MESSAGE_LINES - 1) {
                self.rows.push_back(MessageRow {
                    seq: m.seq,
                    time: String::new(),
                    source: String::new(),
                    text: line.to_string(),
                    is_error: m.is_error,
                });
            }
            let more = lines.count();
            if more > 0 {
                self.rows.push_back(MessageRow {
                    seq: m.seq,
                    time: String::new(),
                    source: String::new(),
                    text: crate::i18n::tf("Messages_MoreLines", &[&more]),
                    is_error: m.is_error,
                });
            }
        }
        if let Some(last) = state.messages.back() {
            self.next_seq = last.seq + 1;
        }
    }

    /// The lines as drawn (for tests).
    #[cfg(test)]
    fn texts(&self) -> Vec<&str> {
        self.rows.iter().map(|r| r.text.as_str()).collect()
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        widgets::toolbar(ui, |ui| {
            ui.checkbox(&mut self.errors_only, t("Messages_ErrorsOnly"));
            if ui
                .add_enabled(
                    !state.messages.is_empty(),
                    egui::Button::new(format!("{}  {}", icons::COPY, t("Messages_CopyAll"))),
                )
                .clicked()
            {
                let text: Vec<String> = state
                    .messages
                    .iter()
                    .map(|m| {
                        format!(
                            "{} [{}] {}",
                            m.timestamp.format("%H:%M:%S"),
                            crate::workspace::private_text(state, &m.source),
                            crate::workspace::redact_sessions(state, &m.text)
                        )
                    })
                    .collect();
                ui.ctx().copy_text(text.join("\n"));
            }
            if ui
                .add_enabled(
                    !state.messages.is_empty(),
                    egui::Button::new(format!("{}  {}", icons::CLEAR, t("Messages_Clear"))),
                )
                .clicked()
            {
                state.clear_messages();
            }
        });
        if state.messages.is_empty() {
            widgets::placeholder(ui, t("Messages_Empty"));
            return;
        }
        self.refresh(state);
        let stick = state.messages_rev != self.seen;
        self.seen = state.messages_rev;
        let rows = &self.rows;
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .stick_to_bottom(stick)
            .show_rows(ui, MESSAGE_ROW, rows.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in rows.range(range) {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), MESSAGE_ROW),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add_space(10.0);
                            // Continuation lines line up under the first line's text.
                            ui.add_sized(
                                [58.0, MESSAGE_ROW],
                                egui::Label::new(
                                    RichText::new(row.time.as_str())
                                        .monospace()
                                        .size(11.5)
                                        .color(p.ink_muted),
                                ),
                            );
                            if !row.source.is_empty() {
                                ui.label(
                                    RichText::new(row.source.as_str())
                                        .size(12.0)
                                        .color(p.accent),
                                );
                            }
                            let color = if row.is_error { p.danger } else { p.ink };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(row.text.as_str())
                                        .monospace()
                                        .size(12.0)
                                        .color(color),
                                )
                                .extend()
                                .selectable(true),
                            );
                        },
                    );
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::MessagesTool;
    use crate::state::{AppState, MESSAGES_CAP};

    fn state(dir: &std::path::Path) -> AppState {
        let paths = gogosql_core::AppPaths::with_user_data_dir(dir);
        let stores = crate::stores::Stores::open(&paths, gogosql_providers::registry());
        AppState::new(egui::Context::default(), paths, stores)
    }

    #[test]
    fn new_messages_are_appended_and_old_ones_leave_with_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let mut tool = MessagesTool::default();
        state.add_message("s", "one\ntwo", false);
        tool.refresh(&state);
        assert_eq!(tool.texts(), ["one", "two"]);
        state.add_message("s", "three", true);
        tool.refresh(&state);
        assert_eq!(tool.texts(), ["one", "two", "three"]);
        for i in 0..MESSAGES_CAP {
            state.add_message("s", format!("m{i}"), false);
        }
        assert_eq!(state.messages.len(), MESSAGES_CAP);
        tool.refresh(&state);
        assert_eq!(tool.texts().len(), MESSAGES_CAP);
        assert_eq!(tool.texts()[0], "m0");
        state.clear_messages();
        state.add_message("s", "fresh", false);
        tool.refresh(&state);
        assert_eq!(tool.texts(), ["fresh"]);
        tool.errors_only = true;
        tool.refresh(&state);
        assert!(tool.texts().is_empty());
        // One message of many lines is drawn up to the cap, the rest counted.
        tool.errors_only = false;
        state.clear_messages();
        let huge = (0..super::MESSAGE_LINES + 500)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        state.add_message("s", huge, false);
        tool.refresh(&state);
        assert_eq!(tool.texts().len(), super::MESSAGE_LINES + 1);
    }
}
