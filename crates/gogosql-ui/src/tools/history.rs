//! The Query history tool: every statement that ran, newest first, searchable by text,
//! connection or error, and one click away from a new editor.

use crate::commands::AppCommand;
use crate::i18n::{format_elapsed, t, tf};
use crate::icons;
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use crate::stores::HistoryItem;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{RichText, Ui};

pub const SHOWN: usize = 500;

/// What a list was read for: the history version, the writer's count and the search text.
type LoadKey = (u64, u64, String);

#[derive(Default)]
pub struct HistoryTool {
    search: String,
    items: Vec<HistoryItem>,
    loaded_for: Option<LoadKey>,
    /// When the search text last changed: the file is searched once typing pauses.
    typed_at: Option<std::time::Instant>,
    selected: Option<uuid::Uuid>,
    /// Per item: its first line and its meta line, built when the list is read (or privacy
    /// mode or the language changes), never per frame.
    lines: Vec<(String, String)>,
    /// The privacy mode and the localization version `lines` were built for.
    lines_for: Option<(bool, u64)>,
    /// The search running on a background task, and the key it answers.
    searching: Option<(crate::tasks::Pending<Vec<HistoryItem>>, LoadKey)>,
}

/// The height of one row of the list.
const ROW_HEIGHT: f32 = 40.0;

impl HistoryTool {
    pub fn reload(&mut self) {
        self.loaded_for = None;
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let (version, written) = (state.history_version, state.stores.history_written());
        // Compared in place: the search text is copied only when a search starts.
        let is_key = |k: &LoadKey, search: &str| k.0 == version && k.1 == written && k.2 == search;
        let settled = self
            .typed_at
            .is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(250));
        if !settled {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        if settled
            && !self
                .loaded_for
                .as_ref()
                .is_some_and(|k| is_key(k, &self.search))
            && self
                .searching
                .as_ref()
                .is_none_or(|(_, k)| !is_key(k, &self.search))
        {
            let key = (version, written, self.search.clone());
            self.typed_at = None;
            if let Some((old, _)) = self.searching.take() {
                old.cancel();
            }
            let search = state.stores.history_search();
            let filter = self.search.clone();
            let descriptor =
                gogosql_abstractions::BackgroundTaskDescriptor::new("Task_ReadingFile");
            let pending = state.spawn(descriptor, move |_, _| search.run(&filter, SHOWN));
            self.searching = Some((pending, key));
        }
        if let Some(result) = self.searching.as_ref().and_then(|(p, _)| p.poll()) {
            let key = self.searching.take().map(|(_, k)| k);
            // A failure was reported by the task service; the list is left as it was.
            if let Ok(items) = result {
                self.items = items;
                self.lines_for = None;
            }
            self.loaded_for = key;
        } else if self.searching.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        let lines_for = (
            crate::workspace::privacy(state),
            gogosql_localization::version(),
        );
        if self.lines_for != Some(lines_for) {
            self.lines = self.items.iter().map(|i| row_text(state, i)).collect();
            self.lines_for = Some(lines_for);
        }
        widgets::toolbar(ui, |ui| {
            if widgets::search_field(
                ui,
                &mut self.search,
                t("History_Search"),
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
        let spacing = ui.spacing().item_spacing.y;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT + spacing, self.items.len(), |ui, range| {
                for index in range {
                    let item = &self.items[index];
                    let (first_line, meta) = &self.lines[index];
                    let selected = self.selected == Some(item.id);
                    let response = widgets::list_row(ui, selected, ROW_HEIGHT, first_line, |ui| {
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
                                    RichText::new(first_line.as_str()).monospace().size(12.5),
                                )
                                .truncate(),
                            );
                            ui.label(RichText::new(meta.as_str()).size(11.0).color(p.ink_muted));
                        });
                    });
                    // The tooltip text is cut (and the error redacted, as the meta line's
                    // connection is) only when it shows.
                    let response = response.on_hover_ui(|ui| match &item.error {
                        Some(error) => {
                            let error = crate::workspace::redact_sessions(state, error);
                            ui.label(tooltip_cut(&error));
                        }
                        None => {
                            ui.label(tooltip_cut(&item.sql));
                        }
                    });
                    if response.clicked() {
                        self.selected = Some(item.id);
                    }
                    if response.double_clicked() {
                        open = Some(item.clone());
                    }
                    response.context_menu(|ui| {
                        if ui
                            .button(format!("{}  {}", icons::NEW_QUERY, t("Query_OpenInEditor")))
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
        if let Some(item) = open {
            state.send(AppCommand::OpenHistoryEntry {
                sql: item.sql,
                connection_id: item.connection_id,
                database: item.database,
            });
        }
        if let Some(id) = delete {
            // Written in the background; the list re-reads once the writer has deleted it.
            state.stores.delete_history(id);
        }
    }
}

/// The characters a row's tooltip shows at most.
const TOOLTIP_CHARS: usize = 1200;

/// `text` cut to [`TOOLTIP_CHARS`] characters, on a character boundary.
fn tooltip_cut(text: &str) -> &str {
    let end = text
        .char_indices()
        .nth(TOOLTIP_CHARS)
        .map_or(text.len(), |(i, _)| i);
    &text[..end]
}

/// The first line (up to 160 characters) and the meta line of a history row.
fn row_text(state: &AppState, item: &HistoryItem) -> (String, String) {
    let first_line: String = item
        .sql
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(160)
        .collect();
    let mut meta = format!(
        "{} · {} · {}",
        item.executed_at.format("%Y-%m-%d %H:%M:%S"),
        crate::workspace::private_text(state, &item.connection_name),
        format_elapsed(item.duration)
    );
    if let Some(rows) = item.rows {
        meta.push_str(" · ");
        meta.push_str(&tf("Results_RowCount", &[&rows]));
    }
    (first_line, meta)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tooltips_are_cut_on_a_character_boundary() {
        let long = "é".repeat(super::TOOLTIP_CHARS + 10);
        assert_eq!(
            super::tooltip_cut(&long).chars().count(),
            super::TOOLTIP_CHARS
        );
        assert_eq!(super::tooltip_cut("short"), "short");
    }
}
