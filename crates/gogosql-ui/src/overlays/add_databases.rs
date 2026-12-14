//! "Add database…": picks further databases of the server for the connection's explorer tree
//! (engines that list several databases under one connection: SQL Server). The list is read in
//! the background ([`gogosql_data::Session::addable_databases`]: online, open to the login, not
//! listed yet), narrowed by a search box, and any number of them can be ticked. Accepting saves
//! them with the connection; nothing changes on the server.

use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor};
use gogosql_data::Session;
use std::sync::Arc;

/// The height of the list of databases.
const LIST_HEIGHT: f32 = 280.0;

pub struct AddDatabases {
    session: Arc<Session>,
    loading: Option<Pending<Option<Vec<String>>>>,
    /// The databases offered, each with whether it is ticked.
    choices: Vec<(String, bool)>,
    error: Option<String>,
    filter: String,
    /// `filter` lower-cased, kept with the text it was made from.
    filter_lower: (String, String),
    focus: bool,
}

impl AddDatabases {
    /// The dialog for the connection of `session` (the connection's own session).
    pub fn new(session: Arc<Session>) -> Self {
        Self {
            session,
            loading: None,
            choices: Vec::new(),
            error: None,
            filter: String::new(),
            filter_lower: Default::default(),
            focus: true,
        }
    }

    /// The command opening the dialog.
    pub fn command(session: &Arc<Session>) -> AppCommand {
        AppCommand::ShowOverlay(Box::new(Self::new(session.clone())))
    }

    fn start(&mut self, state: &AppState) {
        let worker = self.session.clone();
        let task = BackgroundTaskDescriptor::new("Explorer_ReadingDatabases")
            .category(BackgroundTaskCategory::Metadata)
            .owner(self.session.id().to_string());
        self.loading = Some(state.spawn(task, move |_, cancel| worker.addable_databases(cancel)));
    }

    fn poll(&mut self, state: &AppState) {
        let Some(outcome) = self.loading.as_ref().and_then(Pending::poll) else {
            return;
        };
        self.loading = None;
        match outcome {
            Ok(names) => {
                self.choices = names
                    .unwrap_or_default()
                    .into_iter()
                    .map(|n| (n, false))
                    .collect()
            }
            Err(error) if error.is_cancelled() => {}
            Err(error) => {
                self.error = Some(super::error_message(
                    state,
                    &error,
                    "Error_MetadataLoadFailed",
                ))
            }
        }
    }

    fn chosen(&self) -> Vec<String> {
        self.choices
            .iter()
            .filter(|(_, ticked)| *ticked)
            .map(|(name, _)| name.clone())
            .collect()
    }
}

impl Overlay for AddDatabases {
    fn width(&self) -> f32 {
        440.0
    }

    fn ui(&mut self, ui: &mut egui::Ui, state: &mut AppState) -> OverlayResult {
        if self.loading.is_none() && self.choices.is_empty() && self.error.is_none() {
            self.start(state);
        }
        self.poll(state);
        let p = Palette::of(ui.ctx());
        ui.label(egui::RichText::new(t("Explorer_AddDatabaseTitle")).font(theme::font::title()));
        ui.add_space(4.0);
        ui.label(egui::RichText::new(t("Explorer_AddDatabaseHint")).color(p.ink_muted));
        ui.add_space(10.0);
        let search = widgets::search_field(
            ui,
            &mut self.filter,
            t("Explorer_AddDatabaseSearch"),
            ui.available_width(),
        );
        if std::mem::take(&mut self.focus) {
            search.request_focus();
        }
        if self.filter_lower.0 != self.filter {
            self.filter_lower = (self.filter.clone(), self.filter.trim().to_lowercase());
        }
        ui.add_space(8.0);
        egui::ScrollArea::vertical()
            .max_height(LIST_HEIGHT)
            .min_scrolled_height(LIST_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if self.loading.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new(t("Metadata_Loading")).color(p.ink_muted));
                    });
                    return;
                }
                if let Some(error) = &self.error {
                    ui.label(egui::RichText::new(error).color(p.danger));
                    return;
                }
                if self.choices.is_empty() {
                    ui.label(
                        egui::RichText::new(t("Explorer_NoDatabasesToAdd")).color(p.ink_muted),
                    );
                    return;
                }
                let filter = self.filter_lower.1.as_str();
                let mut shown = 0;
                for (name, ticked) in &mut self.choices {
                    if !filter.is_empty() && !name.to_lowercase().contains(filter) {
                        continue;
                    }
                    shown += 1;
                    widgets::checkbox(ui, ticked, name.as_str());
                }
                if shown == 0 {
                    ui.label(
                        egui::RichText::new(t("Explorer_NoDatabaseMatches")).color(p.ink_muted),
                    );
                }
            });
        ui.add_space(14.0);
        let ticked = self.choices.iter().filter(|(_, t)| *t).count();
        let mut result = OverlayResult::Keep;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let label = tf("Explorer_AddDatabasesCount", &[&ticked]);
                if ui
                    .add_enabled(ticked > 0, AccentButton::new(label))
                    .clicked()
                {
                    state.send(AppCommand::AddExplorerDatabases {
                        connection: self.session.descriptor().id,
                        databases: self.chosen(),
                    });
                    result = OverlayResult::Close;
                }
                if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(pending) = self.loading.take() {
            pending.cancel();
        }
        true
    }
}
