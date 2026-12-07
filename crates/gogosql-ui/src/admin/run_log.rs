//! The log of a run (a script applied, a backup, a transfer): bounded, so a dump with "continue
//! after errors" or a chatty tool never grows it without end, and drawn row by row, so only the
//! lines in view are laid out each frame.

use crate::i18n::tf;
use crate::theme::Palette;
use egui::{RichText, Ui};
use parking_lot::Mutex;
use std::collections::VecDeque;

/// Lines kept from the start of the run.
const HEAD: usize = 500;
/// Lines kept from the end of the run.
const TAIL: usize = 2000;

/// One line of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub ok: bool,
    pub text: String,
}

/// The first [`HEAD`] and the last [`TAIL`] lines of a run, with the count of those in between.
#[derive(Default, Clone, Debug)]
pub struct RunLog {
    head: Vec<LogLine>,
    tail: VecDeque<LogLine>,
    omitted: usize,
}

impl RunLog {
    /// Adds `text`, one log line per line of it.
    pub fn push(&mut self, ok: bool, text: &str) {
        for line in text.split('\n') {
            self.push_line(LogLine {
                ok,
                text: line.trim_end_matches('\r').to_string(),
            });
        }
    }

    fn push_line(&mut self, line: LogLine) {
        if self.head.len() < HEAD {
            self.head.push(line);
            return;
        }
        if self.tail.len() == TAIL {
            self.tail.pop_front();
            self.omitted += 1;
        }
        self.tail.push_back(line);
    }

    /// Adds a progress line, replacing the last line when it starts with `prefix` (a running
    /// count rewritten in place).
    pub fn push_progress(&mut self, prefix: &str, text: String) {
        let last = self.tail.back_mut().or_else(|| self.head.last_mut());
        match last {
            Some(l) if l.text.starts_with(prefix) => l.text = text,
            _ => self.push_line(LogLine { ok: true, text }),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.head.is_empty()
    }

    /// Rows drawn: the lines kept, and one that says how many were left out.
    pub fn rows(&self) -> usize {
        self.head.len() + self.tail.len() + usize::from(self.omitted > 0)
    }

    /// Row `i` as drawn; the row between head and tail counts the lines left out.
    pub fn row(&self, i: usize) -> Option<LogLine> {
        if let Some(l) = self.head.get(i) {
            return Some(l.clone());
        }
        let mut i = i - self.head.len();
        if self.omitted > 0 {
            if i == 0 {
                return Some(LogLine {
                    ok: true,
                    text: tf("Admin_LogOmitted", &[&self.omitted]),
                });
            }
            i -= 1;
        }
        self.tail.get(i).cloned()
    }

    /// Every line kept, joined (for a report).
    pub fn text(&self) -> String {
        (0..self.rows())
            .filter_map(|i| self.row(i))
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Draws the log in a scroll area that lays out only the rows in view.
    pub fn show(&self, ui: &mut Ui, id_salt: &str, max_height: f32) {
        show_rows(ui, id_salt, max_height, self.rows(), |range| {
            range.filter_map(|i| self.row(i)).collect()
        });
    }

    /// Draws a log shared with the thread that writes it: only the rows in view are copied,
    /// under a short lock, so the writers are never held for a whole frame.
    pub fn show_shared(log: &Mutex<RunLog>, ui: &mut Ui, id_salt: &str, max_height: f32) {
        let rows = log.lock().rows();
        if rows == 0 {
            return;
        }
        show_rows(ui, id_salt, max_height, rows, |range| {
            let log = log.lock();
            range.filter_map(|i| log.row(i)).collect()
        });
    }
}

fn show_rows(
    ui: &mut Ui,
    id_salt: &str,
    max_height: f32,
    rows: usize,
    lines: impl FnOnce(std::ops::Range<usize>) -> Vec<LogLine>,
) {
    let p = Palette::of(ui.ctx());
    let font = egui::FontId::monospace(12.0);
    let height = ui.fonts_mut(|f| f.row_height(&font));
    egui::ScrollArea::both()
        .id_salt(id_salt)
        .max_height(max_height)
        .stick_to_bottom(true)
        .auto_shrink([false, true])
        .show_rows(ui, height, rows, |ui, range| {
            for line in lines(range) {
                ui.add(
                    egui::Label::new(
                        RichText::new(line.text)
                            .font(font.clone())
                            .color(if line.ok { p.foreground } else { p.danger }),
                    )
                    .extend(),
                );
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_head_and_the_tail() {
        let mut log = RunLog::default();
        for i in 0..(HEAD + TAIL + 10) {
            log.push(true, &i.to_string());
        }
        assert_eq!(log.rows(), HEAD + TAIL + 1);
        assert_eq!(log.row(0).map(|l| l.text), Some("0".into()));
        assert_eq!(
            log.row(HEAD + TAIL).map(|l| l.text),
            Some((HEAD + TAIL + 9).to_string())
        );
        assert_eq!(log.omitted, 10);
    }

    #[test]
    fn multi_line_text_becomes_rows_and_progress_replaces() {
        let mut log = RunLog::default();
        log.push(false, "a\nb");
        assert_eq!(log.rows(), 2);
        assert!(!log.row(1).expect("row").ok);
        log.push_progress("t: ", "t: 1".into());
        log.push_progress("t: ", "t: 2".into());
        assert_eq!(log.rows(), 3);
        assert_eq!(log.text(), "a\nb\nt: 2");
    }
}
