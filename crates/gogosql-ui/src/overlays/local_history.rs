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
    /// `path` as shown, written once.
    path_label: String,
    /// The editor's text, shared with each revision read (never cloned per read).
    current: std::sync::Arc<str>,
    revisions: Vec<Revision>,
    /// The date of every revision, formatted once when the listing arrives.
    dates: Vec<String>,
    selected: Option<usize>,
    /// The selected revision's text: `Some` only after a successful read, so Restore and Copy
    /// can never act on the empty text of a failed one.
    text: Option<String>,
    /// Why the selected revision could not be read.
    failed: Option<String>,
    /// Lines added and removed against the current text, computed once per revision read.
    changes: (usize, usize),
    /// The selected revision, read, decoded, compared and line-indexed on a background task.
    reading: Option<Pending<ReadRevision>>,
    /// The list of revisions, read on a background task when the dialog opens.
    listing: Option<Pending<Vec<Revision>>>,
    /// Why the list of revisions could not be read.
    listing_failed: Option<String>,
    /// Where each line of `text` starts: the pane lays out only the lines in view.
    line_starts: Vec<usize>,
}

impl LocalHistory {
    pub fn new(state: &AppState, document: DocumentId, path: PathBuf, current: String) -> Self {
        let store = state.stores.local_history.clone();
        let file = path.clone();
        let task = BackgroundTaskDescriptor::new("LocalHistory_Title")
            .category(BackgroundTaskCategory::General);
        let listing = state.spawn(task, move |_, _| store.try_revisions(&file));
        Self {
            document,
            path_label: path.display().to_string(),
            path,
            current: std::sync::Arc::from(current),
            revisions: Vec::new(),
            dates: Vec::new(),
            selected: None,
            text: None,
            failed: None,
            changes: (0, 0),
            reading: None,
            listing: Some(listing),
            listing_failed: None,
            line_starts: Vec::new(),
        }
    }

    /// Takes the list of revisions once read, and shows the newest.
    fn poll_listing(&mut self, state: &AppState) {
        if let Some(listed) = take_finished(&mut self.listing) {
            // A folder that cannot be read is said, not passed off as an empty history.
            self.revisions = match listed {
                Ok(revisions) => revisions,
                Err(e) => {
                    self.listing_failed = Some(super::error_message(state, &e, "Error_IoFailure"));
                    Vec::new()
                }
            };
            self.dates = self
                .revisions
                .iter()
                .map(|r| r.when.format("%Y-%m-%d %H:%M:%S").to_string())
                .collect();
            self.select(state, 0);
        }
    }

    fn select(&mut self, state: &AppState, index: usize) {
        if let Some(r) = self.revisions.get(index) {
            self.selected = Some(index);
            self.text = None;
            self.line_starts.clear();
            self.failed = None;
            self.changes = (0, 0);
            let file = r.file.clone();
            let current = self.current.clone();
            let task = BackgroundTaskDescriptor::new("Task_ReadingFile")
                .category(BackgroundTaskCategory::General);
            self.reading = Some(state.spawn(task, move |_, cancel| {
                let bytes = crate::results::file_io::read_limited(
                    &file,
                    crate::results::file_io::MAX_LOAD_BYTES,
                )?;
                cancel.check()?;
                Ok(prepare(bytes, &current))
            }));
        }
    }

    /// Takes the revision once its read has finished.
    fn poll_reading(&mut self, state: &AppState) {
        if let Some(done) = take_finished(&mut self.reading) {
            self.apply_read(state, done);
        }
    }

    /// Keeps the outcome of a revision read: its text, or the error shown in the pane.
    fn apply_read(
        &mut self,
        state: &AppState,
        done: gogosql_abstractions::GgsResult<ReadRevision>,
    ) {
        match done {
            Ok(read) => {
                self.changes = read.changes;
                self.line_starts = read.line_starts;
                self.text = Some(read.text);
            }
            Err(e) => {
                self.text = None;
                self.failed = Some(super::error_message(state, &e, "Error_IoFailure"));
            }
        }
    }

    /// Restore and Copy act only on a revision that was read successfully.
    fn readable(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

/// A revision as the pane shows it, prepared off the UI thread.
#[derive(Debug, PartialEq)]
struct ReadRevision {
    text: String,
    /// Lines added and removed against the current text.
    changes: (usize, usize),
    line_starts: Vec<usize>,
}

/// Decodes a revision's bytes (lossily when they are not UTF-8), compares it with `current`
/// and indexes its lines: the work of a read, done on the background task.
fn prepare(bytes: Vec<u8>, current: &str) -> ReadRevision {
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    ReadRevision {
        changes: line_changes(&text, current),
        line_starts: line_starts(&text),
        text,
    }
}

/// The byte offset where each line of `text` starts.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .filter(|&i| i < text.len() || i == 0)
        .collect()
}

/// Line `index` of `text`, without its line break.
fn line_at<'a>(text: &'a str, starts: &[usize], index: usize) -> &'a str {
    let start = starts[index];
    let end = starts.get(index + 1).map_or(text.len(), |&e| e);
    text[start..end].trim_end_matches(['\n', '\r'])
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
        self.poll_reading(state);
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
            RichText::new(self.path_label.as_str())
                .size(11.5)
                .color(p.muted),
        );
        ui.add_space(8.0);
        if self.listing.is_some() {
            widgets::placeholder(ui, t("Metadata_Loading"));
        } else if let Some(error) = &self.listing_failed {
            widgets::field_error(ui, error.as_str());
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
                        for (index, when) in self.dates.iter().enumerate() {
                            let selected = self.selected == Some(index);
                            if widgets::list_row(ui, selected, 26.0, when, |ui| {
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
                if let Some(error) = &self.failed {
                    widgets::field_error(ui, error.as_str());
                } else if self.text.is_some() {
                    let (added, removed) = self.changes;
                    ui.label(
                        RichText::new(tf("LocalHistory_Changes", &[&added, &removed]))
                            .size(11.5)
                            .color(p.muted),
                    );
                }
                // Only the lines in view are laid out: a revision can be megabytes long.
                let text = self.text.as_deref().unwrap_or("");
                let starts = &self.line_starts;
                let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                let pane = egui::Frame::new()
                    .fill(p.surface_alt)
                    .inner_margin(6.0)
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::both()
                            .id_salt("revision_text")
                            .max_height(360.0)
                            .auto_shrink([false, true])
                            .show_rows(ui, row_height, starts.len(), |ui, rows| {
                                for i in rows {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(line_at(text, starts, i)).monospace(),
                                        )
                                        .extend(),
                                    );
                                }
                            });
                    });
                crate::workspace::keyboard::named(pane.response, t("LocalHistory_Title"));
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
                            .enabled(self.readable().is_some()),
                    )
                    .clicked()
                    && let Some(text) = self.readable()
                {
                    // The text being replaced is kept too, so a restore can be undone from here;
                    // written off the UI thread, and a failure is reported by the task service.
                    let store = state.stores.local_history.clone();
                    let path = self.path.clone();
                    let current = self.current.clone();
                    let task = BackgroundTaskDescriptor::new("LocalHistory_Restore")
                        .category(BackgroundTaskCategory::General)
                        .not_cancellable();
                    state
                        .spawn(task, move |_, _| store.add(&path, &current))
                        .detach();
                    state.send(wb(W::ReplaceEditorText(self.document, text.to_owned())));
                    result = OverlayResult::Close;
                }
                if widgets::button_enabled(
                    ui,
                    self.readable().is_some(),
                    Some(crate::icons::COPY),
                    t("LocalHistory_Copy"),
                )
                .clicked()
                    && let Some(text) = self.readable()
                {
                    ui.ctx().copy_text(text.to_owned());
                }
                if widgets::button(ui, None, t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_found_by_their_starts() {
        let text = "a\r\nbb\n\nccc";
        let starts = line_starts(text);
        let lines: Vec<&str> = (0..starts.len())
            .map(|i| line_at(text, &starts, i))
            .collect();
        assert_eq!(lines, ["a", "bb", "", "ccc"]);
        assert_eq!(line_starts("x\n").len(), 1);
        assert_eq!(line_starts("").len(), 1);
    }

    #[test]
    fn a_read_is_decoded_compared_and_indexed_in_one_step() {
        let read = prepare(b"a\nb\nc".to_vec(), "a\nc\nd\ne");
        assert_eq!(read.text, "a\nb\nc");
        assert_eq!(read.changes, (2, 1));
        assert_eq!(read.line_starts, vec![0, 2, 4]);
        // Bytes that are not UTF-8 are shown, not refused.
        let lossy = prepare(vec![b'x', 0xff, b'\n', b'y'], "");
        assert_eq!(lossy.line_starts.len(), 2);
        assert!(lossy.text.starts_with('x'));
    }
}
