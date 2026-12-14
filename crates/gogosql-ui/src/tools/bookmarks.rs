//! Bookmarks: database objects and lines of `.sql` files kept for quick return.

use crate::i18n::t;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use egui_phosphor::regular as ph;
use gogosql_abstractions::BackgroundTaskDescriptor;
use gogosql_persistence::{Bookmark, BookmarkKind};

#[derive(Default)]
pub struct BookmarksTool {
    filter: String,
    /// The first read of the file, on a background task.
    loading: Option<Pending<()>>,
    /// The rows shown, for what they were computed from.
    view: Option<View>,
}

/// The filtered rows, rebuilt only when the bookmarks, the filter or privacy mode change.
struct View {
    revision: u64,
    filter: String,
    privacy: bool,
    rows: Vec<Row>,
}

struct Row {
    bookmark: Bookmark,
    /// The label and connection name as shown (masked in privacy mode).
    label: String,
    connection: String,
}

impl BookmarksTool {
    /// The rows for the current state, recomputed only on change.
    fn rows(&mut self, state: &AppState) -> &[Row] {
        let store = &state.stores.bookmarks;
        let revision = store.revision();
        let privacy = crate::workspace::privacy(state);
        let current = self.view.as_ref().is_some_and(|v| {
            v.revision == revision && v.privacy == privacy && v.filter == self.filter
        });
        if !current {
            let filter = self.filter.to_lowercase();
            let rows = store
                .load()
                .into_iter()
                .filter(|b| filter.is_empty() || b.label.to_lowercase().contains(&filter))
                .map(|b| {
                    let (label, connection) = crate::workspace::bookmark_names(state, &b);
                    Row {
                        label,
                        connection,
                        bookmark: b,
                    }
                })
                .collect();
            self.view = Some(View {
                revision,
                filter: self.filter.clone(),
                privacy,
                rows,
            });
        }
        self.view.as_ref().map_or(&[], |v| v.rows.as_slice())
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text(t("Bookmarks_Filter"))
                    .desired_width(f32::INFINITY),
            ),
            crate::i18n::t("Bookmarks_Filter"),
        );
        ui.add_space(4.0);
        // The file is read once, off the interface thread.
        if !state.stores.bookmarks.is_loaded() {
            if self.loading.as_ref().is_none_or(Pending::is_finished) {
                let store = state.stores.bookmarks.clone();
                let task = BackgroundTaskDescriptor::new("Bookmarks_Loading").not_cancellable();
                self.loading = Some(state.spawn(task, move |_, _| {
                    store.load();
                    Ok(())
                }));
            }
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(t("Bookmarks_Loading")).color(p.ink_muted));
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        self.loading = None;
        let all = self.rows(state);
        if all.is_empty() {
            ui.label(RichText::new(t("Bookmarks_Empty")).color(p.ink_muted));
            return;
        }
        let mut remove = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for row in all {
                let b = &row.bookmark;
                let icon = match b.kind {
                    BookmarkKind::Object => ph::TABLE,
                    BookmarkKind::ScriptLine => ph::FILE_SQL,
                };
                let label = row.label.as_str();
                let r = widgets::list_row(ui, false, 34.0, label, |ui| {
                    ui.label(RichText::new(icon).color(p.accent));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(label);
                        if !row.connection.is_empty() {
                            ui.label(
                                RichText::new(row.connection.as_str())
                                    .size(11.0)
                                    .color(p.ink_muted),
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
                // One click opens it; the second click of a double click must not open it
                // again (an object bookmark would open a second data editor).
                if r.clicked() && !r.double_clicked() && remove.is_none() {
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
