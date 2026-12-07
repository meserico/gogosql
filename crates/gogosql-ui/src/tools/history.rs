//! The Query History tool: every statement that ran, newest first, searchable by text,
//! connection or error, and one click away from a new editor.

use crate::commands::AppCommand;
use crate::i18n::{format_elapsed, t, tf};
use crate::icons;
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use crate::stores::HistoryItem;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{Align, Layout, RichText, Ui};

pub const SHOWN: usize = 500;

#[derive(Default)]
pub struct HistoryTool {
    search: String,
    items: Vec<HistoryItem>,
    loaded_for: Option<(u64, u64, String)>,
    /// When the search text last changed: the file is searched once typing pauses.
    typed_at: Option<std::time::Instant>,
    selected: Option<uuid::Uuid>,
}

impl HistoryTool {
    pub fn reload(&mut self) {
        self.loaded_for = None;
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let key = (
            state.history_version,
            state.stores.history_written(),
            self.search.clone(),
        );
        let settled = self
            .typed_at
            .is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(250));
        if !settled {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if settled && self.loaded_for.as_ref() != Some(&key) {
            self.typed_at = None;
            self.items = state.stores.search_history(&self.search, SHOWN);
            self.loaded_for = Some(key);
        }
        widgets::toolbar(ui, |ui| {
            if widgets::search_field(
                ui,
                &mut self.search,
                &t("History_Search"),
                (ui.available_width() - 70.0).max(120.0),
            )
            .changed()
            {
                self.typed_at = Some(std::time::Instant::now());
            }
            if ui
                .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                .clicked()
            {
                self.reload();
            }
            if ui
                .add(
                    IconButton::new(icons::CLEAR, t("History_Clear"))
                        .enabled(!self.items.is_empty()),
                )
                .clicked()
            {
                state.send(AppCommand::ShowConfirmation(Box::new(Confirmation::new(
                    t("History_ClearTitle"),
                    t("History_ClearMessage"),
                    t("History_Clear"),
                    vec![AppCommand::ClearHistory],
                ))));
            }
        });
        if self.items.is_empty() {
            widgets::placeholder(ui, t("History_Empty"));
            return;
        }
        let mut open: Option<HistoryItem> = None;
        let mut delete: Option<uuid::Uuid> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        for item in &self.items {
                            let selected = self.selected == Some(item.id);
                            let first_line: String = item
                                .sql
                                .lines()
                                .map(str::trim)
                                .find(|l| !l.is_empty())
                                .unwrap_or("")
                                .chars()
                                .take(160)
                                .collect();
                            let response = widgets::list_row(ui, selected, 40.0, |ui| {
                                let (icon, color) = if item.succeeded {
                                    (icons::SUCCESS, p.success)
                                } else {
                                    (icons::ERROR, p.danger)
                                };
                                ui.label(RichText::new(icon).color(color));
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&first_line).monospace().size(12.5),
                                        )
                                        .truncate(),
                                    );
                                    let mut meta = format!(
                                        "{} · {} · {}",
                                        item.executed_at.format("%Y-%m-%d %H:%M:%S"),
                                        crate::workspace::private_text(
                                            state,
                                            &item.connection_name
                                        ),
                                        format_elapsed(item.duration)
                                    );
                                    if let Some(rows) = item.rows {
                                        meta.push_str(&format!(
                                            " · {}",
                                            tf("Results_RowCount", &[&rows])
                                        ));
                                    }
                                    ui.label(RichText::new(meta).size(11.0).color(p.muted));
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |_ui| {});
                            });
                            let response = response.on_hover_text(
                                item.error
                                    .clone()
                                    .unwrap_or_else(|| item.sql.chars().take(1200).collect()),
                            );
                            if response.clicked() {
                                self.selected = Some(item.id);
                            }
                            if response.double_clicked() {
                                open = Some(item.clone());
                            }
                            response.context_menu(|ui| {
                                if ui
                                    .button(format!(
                                        "{}  {}",
                                        icons::NEW_QUERY,
                                        t("Query_OpenInEditor")
                                    ))
                                    .clicked()
                                {
                                    open = Some(item.clone());
                                    ui.close();
                                }
                                if ui
                                    .button(format!("{}  {}", icons::COPY, t("Menu_Edit_Copy")))
                                    .clicked()
                                {
                                    ui.ctx().copy_text(item.sql.clone());
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .button(format!("{}  {}", icons::DELETE, t("History_Delete")))
                                    .clicked()
                                {
                                    delete = Some(item.id);
                                    ui.close();
                                }
                            });
                        }
                    });
            });
        if let Some(item) = open {
            state.send(AppCommand::OpenHistoryEntry {
                sql: item.sql,
                connection_id: item.connection_id,
            });
        }
        if let Some(id) = delete {
            if let Err(error) = state.stores.delete_history(id) {
                state.report(&error, "Error_IoFailure");
            }
            self.reload();
        }
    }
}
