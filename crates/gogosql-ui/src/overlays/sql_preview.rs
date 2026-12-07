//! A read-only view of generated SQL (the grid's "Preview SQL"): copy it, or open it in an editor
//! to run or keep it.

use super::{Overlay, OverlayResult};
use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_data::Session;
use std::sync::Arc;

pub struct SqlPreview {
    title: String,
    sql: String,
    session: Option<Arc<Session>>,
}

impl SqlPreview {
    pub fn new(title: String, sql: String, session: Option<Arc<Session>>) -> Self {
        Self {
            title,
            sql,
            session,
        }
    }
}

impl Overlay for SqlPreview {
    fn width(&self) -> f32 {
        680.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        ui.label(
            RichText::new(&self.title)
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        // A &str buffer is read-only to egui: selectable and copyable, never edited, never cloned.
        let mut shown: &str = &self.sql;
        egui::Frame::new()
            .fill(p.surface_alt)
            .stroke(egui::Stroke::new(1.0, p.border))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .max_height(420.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        crate::widgets::name_field(
                            ui.add(
                                egui::TextEdit::multiline(&mut shown)
                                    .code_editor()
                                    .desired_width(f32::INFINITY)
                                    .frame(egui::Frame::NONE),
                            ),
                            &self.title,
                        );
                    });
            });
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            if widgets::button(ui, Some(icons::COPY), &t("Menu_Edit_Copy")).clicked() {
                ui.ctx().copy_text(self.sql.clone());
            }
            if widgets::button(ui, Some(icons::NEW_QUERY), &t("Query_OpenInEditor")).clicked() {
                state.send(AppCommand::NewQuery(EditorRequest {
                    session: self.session.clone(),
                    sql: Some(self.sql.clone()),
                    ..Default::default()
                }));
                result = OverlayResult::Close;
            }
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if ui
                        .add(AccentButton::new(t("Common_Close")).min_width(90.0))
                        .clicked()
                    {
                        result = OverlayResult::Close;
                    }
                },
            );
        });
        result
    }
}
