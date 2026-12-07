//! Bookmarks: database objects and lines of `.sql` files kept for quick return.

use crate::i18n::t;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use egui_phosphor::regular as ph;
use gogosql_persistence::{Bookmark, BookmarkKind};

#[derive(Default)]
pub struct BookmarksTool {
    filter: String,
}

impl BookmarksTool {
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text(t("Bookmarks_Filter"))
                    .desired_width(f32::INFINITY),
            ),
            &crate::i18n::t("Bookmarks_Filter"),
        );
        ui.add_space(4.0);
        let filter = self.filter.to_lowercase();
        let all: Vec<Bookmark> = state
            .stores
            .bookmarks
            .load()
            .into_iter()
            .filter(|b| filter.is_empty() || b.label.to_lowercase().contains(&filter))
            .collect();
        if all.is_empty() {
            ui.label(RichText::new(t("Bookmarks_Empty")).color(p.muted));
            return;
        }
        let mut remove = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for b in &all {
                let icon = match b.kind {
                    BookmarkKind::Object => ph::TABLE,
                    BookmarkKind::ScriptLine => ph::FILE_SQL,
                };
                let label = crate::workspace::private_text(state, &b.label);
                let r = widgets::list_row(ui, false, 34.0, &label, |ui| {
                    ui.label(RichText::new(icon).color(p.accent));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(label.as_str());
                        if !b.connection_name.is_empty() {
                            ui.label(
                                RichText::new(crate::workspace::private_text(
                                    state,
                                    &b.connection_name,
                                ))
                                .size(11.0)
                                .color(p.muted),
                            );
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(IconButton::new(ph::X, t("Bookmarks_Remove")))
                            .clicked()
                        {
                            remove = Some(b.id);
                        }
                    });
                });
                if r.double_clicked() || r.clicked() && remove.is_none() {
                    state.send(wb(W::OpenBookmark(b.clone())));
                }
            }
        });
        if let Some(id) = remove {
            // Written on the stores' background writer, like every bookmark change.
            let store = state.stores.bookmarks.clone();
            let reporter = state.reporter.clone();
            state.stores.write_file("bookmarks", move || {
                if let Err(error) = store.remove(id) {
                    reporter.report(
                        &error,
                        "Error_IoFailure",
                        gogosql_abstractions::CorrelationId::new(),
                    );
                }
                Ok(())
            });
        }
    }
}
