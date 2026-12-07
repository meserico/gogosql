//! The Task Center, Notifications and Messages tools: what is running, what happened, and what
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

pub fn task_center(ui: &mut Ui, state: &mut AppState) {
    let p = Palette::of(ui.ctx());
    let active = state.tasks.active();
    let completed = state.tasks.completed();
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
                    // Scheduled tasks and their last runs (parity plan, phase 9).
                    crate::admin::scheduler::task_center_section(ui, state);
                    ui.separator();
                    if active.is_empty() && completed.is_empty() {
                        ui.label(RichText::new(t("TaskCenter_Empty")).color(p.muted));
                        return;
                    }
                    for (title_key, list) in [
                        ("TaskCenter_Active", &active),
                        ("TaskCenter_Completed", &completed),
                    ] {
                        if list.is_empty() {
                            continue;
                        }
                        ui.label(
                            RichText::new(t(title_key))
                                .size(11.5)
                                .family(theme::semibold_family())
                                .color(p.muted),
                        );
                        ui.add_space(2.0);
                        for task in list.iter().rev() {
                            ui.horizontal(|ui| {
                                let (icon, color) = match task.state {
                                    BackgroundTaskState::Pending | BackgroundTaskState::Running => {
                                        (icons::TASKS, p.accent)
                                    }
                                    BackgroundTaskState::Completed => (icons::SUCCESS, p.success),
                                    BackgroundTaskState::Cancelled => (icons::STOP, p.muted),
                                    BackgroundTaskState::Faulted => (icons::ERROR, p.danger),
                                };
                                ui.label(RichText::new(icon).color(color));
                                ui.label(tf_strings(
                                    &task.descriptor.title_key,
                                    &task.descriptor.title_arguments,
                                ));
                                ui.label(
                                    RichText::new(t(task.state.key())).size(11.5).color(p.muted),
                                );
                                if task.state.is_finished() || task.elapsed.as_millis() > 0 {
                                    ui.label(
                                        RichText::new(format_elapsed(task.elapsed))
                                            .size(11.5)
                                            .color(p.muted),
                                    );
                                }
                                if let Some(message) = &task.progress.message_key {
                                    ui.label(
                                        RichText::new(tf_strings(
                                            message,
                                            &task.progress.message_arguments,
                                        ))
                                        .size(11.5)
                                        .color(p.muted),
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
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    for entry in history.iter().rev() {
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
                                        let mut title = RichText::new(title_of(n));
                                        if !entry.is_read {
                                            title = title.family(theme::semibold_family());
                                        }
                                        ui.label(title);
                                        ui.label(
                                            RichText::new(
                                                entry.timestamp.format("%H:%M:%S").to_string(),
                                            )
                                            .size(11.0)
                                            .color(p.muted),
                                        );
                                    });
                                    let message = message_of(n);
                                    if !message.is_empty() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(message)
                                                    .size(12.5)
                                                    .color(p.foreground.gamma_multiply(0.8)),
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
                                                    .color(p.muted),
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

#[derive(Default)]
pub struct MessagesTool {
    errors_only: bool,
    seen: usize,
}

impl MessagesTool {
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
                state.messages.clear();
            }
        });
        if state.messages.is_empty() {
            widgets::placeholder(ui, t("Messages_Empty"));
            return;
        }
        let stick = state.messages.len() != self.seen;
        self.seen = state.messages.len();
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .stick_to_bottom(stick)
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        for m in state
                            .messages
                            .iter()
                            .filter(|m| !self.errors_only || m.is_error)
                        {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(m.timestamp.format("%H:%M:%S").to_string())
                                        .monospace()
                                        .size(11.5)
                                        .color(p.muted),
                                );
                                ui.label(
                                    RichText::new(crate::workspace::private_text(state, &m.source))
                                        .size(12.0)
                                        .color(p.accent),
                                );
                                let color = if m.is_error { p.danger } else { p.foreground };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(crate::workspace::redact_sessions(
                                            state, &m.text,
                                        ))
                                        .monospace()
                                        .size(12.0)
                                        .color(color),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                        }
                    });
            });
    }
}
