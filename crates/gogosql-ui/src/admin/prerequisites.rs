//! The check run before an administration view that depends on server setup (pg_stat_statements,
//! pgAgent, the Oracle alert log, SELECT_CATALOG_ROLE…). When everything is in place the view
//! opens straight away; otherwise the dialog lists what is missing, with a button that runs the
//! statements that fix it (through the confirming [`ApplySql`] dialog) or the exact commands and
//! configuration to copy when a restart or a DBA is needed.

use super::apply_sql::ApplySql;
use super::explorer_menu::open_query;
use crate::i18n::t;
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor};
use gogosql_data::Session;
use gogosql_data::admin::AdminView;
use gogosql_data::prerequisites::{RequirementStatus, ViewPrerequisites, ready};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct PrerequisitesDialog {
    session: Arc<Session>,
    view: AdminView,
    prerequisites: ViewPrerequisites,
    sql: String,
    checking: Option<Pending<Vec<RequirementStatus>>>,
    statuses: Option<Vec<RequirementStatus>>,
    error: Option<String>,
    /// Raised by the fix dialog once its statements ran: the check runs again.
    fixed: Arc<AtomicBool>,
    started: bool,
}

impl PrerequisitesDialog {
    pub fn new(
        session: Arc<Session>,
        view: AdminView,
        prerequisites: ViewPrerequisites,
        sql: String,
    ) -> Self {
        Self {
            session,
            view,
            prerequisites,
            sql,
            checking: None,
            statuses: None,
            error: None,
            fixed: Arc::new(AtomicBool::new(false)),
            started: false,
        }
    }

    fn check(&mut self, state: &AppState) {
        // A check still running is stopped first: only the newest one holds the session.
        if let Some(previous) = self.checking.take() {
            previous.cancel();
        }
        let session = self.session.clone();
        let prerequisites = self.prerequisites.clone();
        let descriptor = BackgroundTaskDescriptor::new("Prereq_Checking")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.error = None;
        self.checking = Some(state.spawn(descriptor, move |_, cancel| {
            session.with_connection_cancellable(cancel, |c| prerequisites.check(c))
        }));
    }

    fn open_view(&self, state: &mut AppState) {
        state.send(open_query(
            &self.session,
            t(self.view.label_key()).to_string(),
            self.sql.clone(),
            true,
        ));
    }
}

impl Overlay for PrerequisitesDialog {
    fn width(&self) -> f32 {
        680.0
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(p) = &self.checking {
            p.cancel();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if !self.started || self.fixed.swap(false, Ordering::SeqCst) {
            self.started = true;
            self.check(state);
        }
        if let Some(done) = take_finished(&mut self.checking) {
            match done {
                Ok(statuses) => {
                    // Everything in place on the first look: the view simply opens.
                    if ready(&statuses) && self.statuses.is_none() {
                        self.open_view(state);
                        return OverlayResult::Close;
                    }
                    self.statuses = Some(statuses);
                }
                Err(e) => self.error = Some(crate::results::file_io::error_text(&e)),
            }
        }
        if self.checking.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }

        ui.label(RichText::new(t(self.view.label_key())).font(crate::theme::font::title()));
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(t("Prereq_Intro")).color(p.ink_muted)).wrap());
        ui.add_space(8.0);

        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(p.danger));
        }
        if self.checking.is_some() {
            widgets::indeterminate_bar(ui, ui.available_width(), 4.0);
        }
        let mut fix: Option<(String, String)> = None;
        if let Some(statuses) = &self.statuses {
            egui::ScrollArea::vertical()
                .max_height(420.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (i, s) in statuses.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let (icon, color) = if s.met {
                                (icons::CHECK, p.success)
                            } else if s.optional {
                                (icons::WARNING, p.warning)
                            } else {
                                (icons::ERROR, p.danger)
                            };
                            ui.label(RichText::new(icon).color(color));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(t(s.label_key)).family(theme::semibold_family()),
                                )
                                .wrap(),
                            );
                            if s.optional && !s.met {
                                widgets::soft_badge(ui, t("Prereq_Optional"), p.warning);
                            }
                        });
                        if s.met {
                            continue;
                        }
                        if !s.run_sql.is_empty() {
                            ui.horizontal(|ui| {
                                ui.add_space(24.0);
                                ui.label(RichText::new(&s.run_sql).monospace().size(12.0));
                                if widgets::button(ui, Some(icons::PLAY), t("Prereq_Fix")).clicked()
                                {
                                    fix = Some((t(s.label_key).to_string(), s.run_sql.clone()));
                                }
                            });
                        }
                        if let Some(manual) = &s.manual {
                            ui.horizontal(|ui| {
                                ui.add_space(24.0);
                                ui.label(
                                    RichText::new(t("Prereq_Manual"))
                                        .size(12.0)
                                        .color(p.ink_muted),
                                );
                                if widgets::button(ui, Some(icons::COPY), t("Menu_Edit_Copy"))
                                    .clicked()
                                {
                                    ui.ctx().copy_text(manual.clone());
                                }
                            });
                            egui::Frame::new()
                                .fill(p.surface_raised)
                                .stroke(egui::Stroke::new(1.0, p.border))
                                .corner_radius(egui::CornerRadius::same(6))
                                .inner_margin(egui::Margin::same(6))
                                .outer_margin(egui::Margin {
                                    left: 24,
                                    ..Default::default()
                                })
                                .show(ui, |ui| {
                                    let mut text = manual.as_str();
                                    crate::widgets::name_field(
                                        ui.add(
                                            egui::TextEdit::multiline(&mut text)
                                                .id_salt(("prereq_manual", i))
                                                .code_editor()
                                                .desired_rows(1)
                                                .desired_width(f32::INFINITY),
                                        ),
                                        t("A11y_Preview"),
                                    );
                                });
                        }
                        ui.add_space(6.0);
                    }
                });
        }
        if let Some((title, sql)) = fix {
            state.send(
                ApplySql::new(self.session.clone(), title, sql)
                    .message(t("Prereq_FixMessage"))
                    .signal(self.fixed.clone())
                    .boxed(),
            );
        }

        ui.add_space(10.0);
        let can_open = self.statuses.as_deref().is_some_and(ready);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let label = if can_open {
                    t("Prereq_OpenView")
                } else {
                    t("Prereq_OpenAnyway")
                };
                if ui.add(AccentButton::new(label).min_width(110.0)).clicked() {
                    self.open_view(state);
                    result = OverlayResult::Close;
                }
                if widgets::button_enabled(
                    ui,
                    self.checking.is_none(),
                    Some(icons::REFRESH),
                    t("Prereq_CheckAgain"),
                )
                .clicked()
                {
                    self.check(state);
                }
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
