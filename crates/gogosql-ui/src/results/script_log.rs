//! What a script did, a line per outcome: rows affected, schema changes, the engine's messages and
//! the errors. One tab holds it all, however many statements ran; only the grids have their own.

use super::cards::{self, CardEvent};
use crate::i18n::{format_elapsed, t, tf};
use crate::icons;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{RichText, Ui};
use gogosql_abstractions::StatementResult;
use std::time::Duration;

/// How much of a statement a line keeps: a script of thousands never holds its text twice.
const HEAD_CHARS: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Done,
    Message,
    Error,
}

struct Line {
    tone: Tone,
    /// The statement: its line and bytes in the editor, its `-- title:` or first words.
    line: usize,
    at: (usize, Option<usize>, usize),
    head: String,
    text: String,
    elapsed: Duration,
}

#[derive(Default)]
pub struct ScriptLog {
    lines: Vec<Line>,
    errors: usize,
}

impl ScriptLog {
    pub fn failed(&self) -> bool {
        self.errors > 0
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The lines as text, for Copy (and the tests).
    pub fn text(&self) -> String {
        let mut out = String::new();
        for l in &self.lines {
            let line = tf("Admin_AtLine", &[&l.line]);
            out.push_str(&format!("{line}\t{}\t{}\n", l.text, l.head));
        }
        out
    }

    pub fn push(&mut self, result: &StatementResult, title: Option<String>) {
        let statement = result.statement();
        let mut at = (statement.start_offset, None, statement.length);
        let (tone, texts) = match result {
            StatementResult::ResultSet(_) => return,
            StatementResult::AffectedRows { affected_rows, .. } if *affected_rows >= 0 => (
                Tone::Done,
                vec![tf("Results_AffectedRows", &[affected_rows])],
            ),
            StatementResult::AffectedRows { .. } | StatementResult::SchemaChange { .. } => {
                (Tone::Done, vec![t("Results_SchemaChanged").to_string()])
            }
            StatementResult::Messages { messages, .. } => (Tone::Message, messages.clone()),
            StatementResult::Error { error, .. } => {
                self.errors += 1;
                at.1 = error.statement_offset;
                (Tone::Error, vec![cards::coded_error_text(error)])
            }
        };
        let head = title.unwrap_or_else(|| {
            let words = statement.text.split_whitespace();
            let mut head = String::new();
            for word in words {
                if head.len() + word.len() > HEAD_CHARS {
                    head.push('…');
                    break;
                }
                if !head.is_empty() {
                    head.push(' ');
                }
                head.push_str(word);
            }
            head
        });
        self.lines.extend(texts.into_iter().map(|text| Line {
            tone,
            line: statement.start_line,
            at,
            head: head.clone(),
            text,
            elapsed: result.elapsed(),
        }));
    }

    pub fn show(&self, ui: &mut Ui) -> Option<CardEvent> {
        let p = Palette::of(ui.ctx());
        let mut event = None;
        widgets::toolbar(ui, |ui| {
            ui.label(RichText::new(t("Results_ScriptTab")).color(p.ink_muted));
            widgets::toolbar_end(ui, |ui| {
                if ui
                    .add(IconButton::new(icons::COPY, t("Menu_Edit_Copy")))
                    .clicked()
                {
                    ui.ctx().copy_text(self.text());
                }
            });
        });
        // Only the lines in view are laid out: a script can have tens of thousands.
        let height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        egui::ScrollArea::vertical()
            .id_salt("script_log")
            .auto_shrink([false, false])
            .show_rows(ui, height, self.lines.len(), |ui, range| {
                for l in &self.lines[range] {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        let (icon, colour) = match l.tone {
                            Tone::Done => (icons::SUCCESS, p.success),
                            Tone::Message => (icons::MESSAGES, p.ink_muted),
                            Tone::Error => (icons::ERROR, p.danger),
                        };
                        ui.label(RichText::new(icon).color(colour));
                        if ui
                            .link(tf("Admin_AtLine", &[&l.line]))
                            .on_hover_text(tf("Results_GoToStatement", &[&l.line]))
                            .clicked()
                        {
                            event = Some(cards::go_to_bytes(l.at.0, l.at.2, l.at.1));
                        }
                        let ink = if l.tone == Tone::Error {
                            p.danger
                        } else {
                            p.ink
                        };
                        let text = l.text.lines().next().unwrap_or_default();
                        ui.add(egui::Label::new(RichText::new(text).color(ink)).selectable(true))
                            .on_hover_text(&l.text);
                        ui.add(
                            egui::Label::new(
                                RichText::new(&l.head)
                                    .monospace()
                                    .size(12.0)
                                    .color(p.ink_muted),
                            )
                            .truncate(),
                        )
                        .on_hover_text(tf("Results_Elapsed", &[&format_elapsed(l.elapsed)]));
                    });
                }
            });
        event
    }
}
