//! Local history of a `.sql` file: the revisions kept when it was saved and while it
//! was edited, each shown beside the current text, and restorable into the editor (the restore
//! itself is undoable and leaves the file untouched until saved).

use super::{Overlay, OverlayResult};
use crate::documents::DocumentId;
use crate::i18n::{t, tf};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor};
use gogosql_persistence::Revision;
use std::path::PathBuf;

pub struct LocalHistory {
    document: DocumentId,
    path: PathBuf,
    current: String,
    revisions: Vec<Revision>,
    selected: Option<usize>,
    text: String,
    /// Lines added and removed against the current text, computed once per revision read.
    changes: (usize, usize),
    /// The selected revision, read on a background task.
    reading: Option<Pending<Vec<u8>>>,
    /// The list of revisions, read on a background task when the dialog opens.
    listing: Option<Pending<Vec<Revision>>>,
}

impl LocalHistory {
    pub fn new(state: &AppState, document: DocumentId, path: PathBuf, current: String) -> Self {
        let store = state.stores.local_history.clone();
        let file = path.clone();
        let task = BackgroundTaskDescriptor::new("LocalHistory_Title")
            .category(BackgroundTaskCategory::General);
        let listing = state.spawn(task, move |_, _| Ok(store.revisions(&file)));
        Self {
            document,
            path,
            current,
            revisions: Vec::new(),
            selected: None,
            text: String::new(),
            changes: (0, 0),
            reading: None,
            listing: Some(listing),
        }
    }

    /// Takes the list of revisions once read, and shows the newest.
    fn poll_listing(&mut self, state: &AppState) {
        if let Some(listed) = take_finished(&mut self.listing) {
            self.revisions = listed.unwrap_or_default();
            self.select(state, 0);
        }
    }

    fn select(&mut self, state: &AppState, index: usize) {
        if let Some(r) = self.revisions.get(index) {
            self.selected = Some(index);
            self.text.clear();
            self.changes = (0, 0);
            self.reading = Some(crate::results::file_io::spawn_read(
                state,
                r.file.clone(),
                crate::results::file_io::MAX_LOAD_BYTES,
            ));
        }
    }

    /// Takes the revision once its read has finished.
    fn poll_reading(&mut self) {
        if let Some(done) = take_finished(&mut self.reading) {
            // A failed read is reported by the task service; the pane stays empty.
            self.text = done
                .map(|bytes| match String::from_utf8(bytes) {
                    Ok(text) => text,
                    Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
                })
                .unwrap_or_default();
            self.changes = line_changes(&self.text, &self.current);
        }
    }
}

/// Lines only in `a` and only in `b` (a cheap summary of how far a revision is from the text).
fn line_changes(a: &str, b: &str) -> (usize, usize) {
    use std::collections::HashMap;
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for l in a.lines() {
        *counts.entry(l).or_default() += 1;
    }
    for l in b.lines() {
        *counts.entry(l).or_default() -= 1;
    }
    let removed = counts
        .values()
        .filter(|v| **v > 0)
        .map(|v| *v as usize)
        .sum();
    let added = counts
        .values()
        .filter(|v| **v < 0)
        .map(|v| (-*v) as usize)
        .sum();
    (added, removed)
}

impl Overlay for LocalHistory {
    fn width(&self) -> f32 {
        760.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        self.poll_listing(state);
        self.poll_reading();
        if self.listing.is_some() || self.reading.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        ui.label(
            RichText::new(t("LocalHistory_Title"))
                .size(20.0)
                .family(theme::semibold_family()),
        );
        ui.label(
            RichText::new(self.path.display().to_string())
                .size(11.5)
                .color(p.muted),
        );
        ui.add_space(8.0);
        if self.listing.is_some() {
            widgets::placeholder(ui, t("Metadata_Loading"));
        } else if self.revisions.is_empty() {
            ui.label(RichText::new(t("LocalHistory_Empty")).color(p.muted));
        }
        let mut chosen = None;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(220.0);
                egui::ScrollArea::vertical()
                    .id_salt("revisions")
                    .max_height(380.0)
                    .show(ui, |ui| {
                        for (index, r) in self.revisions.iter().enumerate() {
                            let selected = self.selected == Some(index);
                            let when = r.when.format("%Y-%m-%d %H:%M:%S").to_string();
                            if widgets::list_row(ui, selected, 26.0, &when, |ui| {
                                ui.label(when.as_str());
                            })
                            .clicked()
                            {
                                chosen = Some(index);
                            }
                        }
                    });
            });
            ui.vertical(|ui| {
                if self.selected.is_some() && self.reading.is_none() {
                    let (added, removed) = self.changes;
                    ui.label(
                        RichText::new(tf("LocalHistory_Changes", &[&added, &removed]))
                            .size(11.5)
                            .color(p.muted),
                    );
                }
                egui::ScrollArea::both()
                    .id_salt("revision_text")
                    .max_height(360.0)
                    .show(ui, |ui| {
                        crate::workspace::keyboard::named(
                            ui.add(
                                egui::TextEdit::multiline(&mut self.text.as_str())
                                    .code_editor()
                                    .desired_width(f32::INFINITY),
                            ),
                            &crate::i18n::t("LocalHistory_Title"),
                        );
                    });
            });
        });
        if let Some(index) = chosen {
            self.select(state, index);
        }
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), super::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(
                        AccentButton::new(t("LocalHistory_Restore"))
                            .enabled(self.selected.is_some() && self.reading.is_none()),
                    )
                    .clicked()
                {
                    // The text being replaced is kept too, so a restore can be undone from here;
                    // written off the UI thread, and a failure is reported by the task service.
                    let store = state.stores.local_history.clone();
                    let path = self.path.clone();
                    let current = self.current.clone();
                    let task = BackgroundTaskDescriptor::new("LocalHistory_Restore")
                        .category(BackgroundTaskCategory::General)
                        .not_cancellable();
                    let _kept = state.spawn(task, move |_, _| store.add(&path, &current));
                    state.send(wb(W::ReplaceEditorText(self.document, self.text.clone())));
                    result = OverlayResult::Close;
                }
                if widgets::button(ui, Some(crate::icons::COPY), &t("LocalHistory_Copy")).clicked()
                {
                    ui.ctx().copy_text(self.text.clone());
                }
                if widgets::button(ui, None, &t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
