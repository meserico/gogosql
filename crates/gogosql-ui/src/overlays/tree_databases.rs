//! "Databases in the tree…": chooses which databases of the server the connection's explorer
//! tree lists (engines that list several databases under one connection). Every database the
//! login can open is offered ([`gogosql_data::Session::server_databases`], read in the
//! background), the ones listed now ticked: ticking adds one, unticking hides it again. The
//! connection's own database is always listed. **Show all databases** lists every one without
//! choosing. Accepting saves the choice with the connection; nothing changes on the server.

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

pub struct TreeDatabases {
    session: Arc<Session>,
    loading: Option<Pending<Option<Vec<String>>>>,
    /// The databases offered (the connection's own left out), each with whether it is ticked.
    choices: Vec<(String, bool)>,
    loaded: bool,
    show_all: bool,
    error: Option<String>,
    filter: String,
    /// `filter` lower-cased, kept with the text it was made from.
    filter_lower: (String, String),
    focus: bool,
}

impl TreeDatabases {
    /// The dialog for the connection of `session` (the connection's own session).
    pub fn new(session: Arc<Session>) -> Self {
        let show_all = session.shows_all_databases();
        Self {
            session,
            loading: None,
            choices: Vec::new(),
            loaded: false,
            show_all,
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
        self.loading = Some(state.spawn(task, move |_, cancel| worker.server_databases(cancel)));
    }

    fn poll(&mut self, state: &AppState) {
        let Some(outcome) = self.loading.as_ref().and_then(Pending::poll) else {
            return;
        };
        self.loading = None;
        self.loaded = true;
        match outcome {
            Ok(names) => {
                let own = self.session.default_database().unwrap_or_default();
                let listed = self.session.explorer_databases();
                self.choices = names
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|n| !n.eq_ignore_ascii_case(own))
                    .map(|n| {
                        let ticked = listed.iter().any(|l| l.eq_ignore_ascii_case(&n));
                        (n, ticked)
                    })
                    .collect();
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

    /// The databases to list: those listed before that are still ticked, in their order, then
    /// the newly ticked ones. A listed database the server no longer offers (gone, or no longer
    /// open to the login) stays, so its node can show why.
    fn chosen(&self) -> Vec<String> {
        let offered = |name: &str| {
            self.choices
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
        };
        let mut list: Vec<String> = self
            .session
            .explorer_databases()
            .into_iter()
            .filter(|name| offered(name).is_none_or(|(_, ticked)| *ticked))
            .collect();
        for (name, ticked) in &self.choices {
            if *ticked && !list.iter().any(|l| l.eq_ignore_ascii_case(name)) {
                list.push(name.clone());
            }
        }
        list
    }
}

impl Overlay for TreeDatabases {
    fn width(&self) -> f32 {
        440.0
    }

    fn ui(&mut self, ui: &mut egui::Ui, state: &mut AppState) -> OverlayResult {
        if self.loading.is_none() && !self.loaded {
            self.start(state);
        }
        self.poll(state);
        let p = Palette::of(ui.ctx());
        ui.label(egui::RichText::new(t("Explorer_TreeDatabasesTitle")).font(theme::font::title()));
        ui.add_space(4.0);
        ui.label(egui::RichText::new(t("Explorer_TreeDatabasesHint")).color(p.ink_muted));
        ui.add_space(10.0);
        widgets::checkbox(ui, &mut self.show_all, t("Explorer_ShowAllDatabases"))
            .on_hover_text(t("Explorer_ShowAllDatabasesHint"));
        ui.add_space(6.0);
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
        let show_all = self.show_all;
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
                let filter = self.filter_lower.1.as_str();
                let matches =
                    |name: &str| filter.is_empty() || name.to_lowercase().contains(filter);
                let mut shown = 0;
                // The connection's own database: always listed, never unticked.
                if let Some(own) = self.session.default_database()
                    && matches(own)
                {
                    shown += 1;
                    ui.add_enabled_ui(false, |ui| {
                        widgets::checkbox(
                            ui,
                            &mut true,
                            tf("Explorer_ConnectionDatabase", &[&own]),
                        );
                    });
                }
                // With "Show all databases" every one is listed: the ticks wait, unchanged,
                // for when it is turned off.
                ui.add_enabled_ui(!show_all, |ui| {
                    for (name, ticked) in &mut self.choices {
                        if !matches(name) {
                            continue;
                        }
                        shown += 1;
                        let mut value = *ticked || show_all;
                        if widgets::checkbox(ui, &mut value, name.as_str()).changed() {
                            *ticked = value;
                        }
                    }
                });
                if shown == 0 {
                    ui.label(
                        egui::RichText::new(t("Explorer_NoDatabaseMatches")).color(p.ink_muted),
                    );
                }
            });
        ui.add_space(14.0);
        let mut result = OverlayResult::Keep;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                // Until the list is read, the ticks are not known: the listed databases are
                // kept as they are, and only "Show all databases" changes.
                if ui.add(AccentButton::new(t("Common_Ok"))).clicked() {
                    state.send(AppCommand::SetExplorerDatabases {
                        connection: self.session.descriptor().id,
                        databases: if self.loaded && self.error.is_none() {
                            self.chosen()
                        } else {
                            self.session.explorer_databases()
                        },
                        show_all: self.show_all,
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
