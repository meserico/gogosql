//! The non-grid outcomes of a statement: rows affected, a schema change, the engine's messages, and an error card
//! that links back to where the statement is in the editor.

use crate::i18n::{format_elapsed, t, tf, tf_strings};
use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets;
use egui::{Color32, RichText, Ui};
use gogosql_abstractions::{ErrorDetail, StatementInfo};

/// What a card asks of its document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardEvent {
    /// Select this byte range of the editor (the failing statement, or the error position).
    GoTo { start: usize, end: usize },
}

fn card(ui: &mut Ui, accent: Color32, icon: &str, title: &str, add: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui.ctx());
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    widgets::card_frame(p)
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width().min(820.0));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(icon).size(22.0).color(accent));
                                ui.label(RichText::new(title).font(theme::font::title()));
                            });
                            ui.add_space(6.0);
                            add(ui);
                        });
                });
        });
}

fn statement_preview(ui: &mut Ui, statement: &StatementInfo) {
    let p = Palette::of(ui.ctx());
    let text: String = statement.text.chars().take(600).collect();
    egui::Frame::new()
        .fill(p.surface_raised)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .monospace()
                        .size(12.0)
                        .color(p.ink_muted),
                )
                .wrap(),
            );
        });
}

pub fn affected_rows(
    ui: &mut Ui,
    statement: &StatementInfo,
    elapsed: std::time::Duration,
    affected: i64,
) {
    let p = Palette::of(ui.ctx());
    let title = if affected >= 0 {
        tf("Results_AffectedRows", &[&affected])
    } else {
        t("Results_SchemaChanged").to_string()
    };
    card(ui, p.success, icons::SUCCESS, &title, |ui| {
        ui.label(
            RichText::new(tf("Results_Elapsed", &[&format_elapsed(elapsed)]))
                .color(p.ink_muted)
                .size(12.0),
        );
        ui.add_space(6.0);
        statement_preview(ui, statement);
    });
}

pub fn schema_change(ui: &mut Ui, statement: &StatementInfo, elapsed: std::time::Duration) {
    let p = Palette::of(ui.ctx());
    card(
        ui,
        p.success,
        icons::SUCCESS,
        t("Results_SchemaChanged"),
        |ui| {
            ui.label(
                RichText::new(tf("Results_Elapsed", &[&format_elapsed(elapsed)]))
                    .color(p.ink_muted)
                    .size(12.0),
            );
            ui.label(
                RichText::new(t("Results_SchemaChangedHint"))
                    .size(12.0)
                    .color(p.ink_muted),
            );
            ui.add_space(6.0);
            statement_preview(ui, statement);
        },
    );
}

pub fn messages(
    ui: &mut Ui,
    statement: &StatementInfo,
    elapsed: std::time::Duration,
    messages: &[String],
) {
    let p = Palette::of(ui.ctx());
    card(ui, p.accent, icons::MESSAGES, t("Panel_Messages"), |ui| {
        ui.label(
            RichText::new(tf("Results_Elapsed", &[&format_elapsed(elapsed)]))
                .color(p.ink_muted)
                .size(12.0),
        );
        ui.add_space(6.0);
        // Only the visible messages are laid out: a batch can print tens of thousands.
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
        egui::ScrollArea::vertical()
            .id_salt("result_messages")
            .max_height(420.0)
            .auto_shrink([false, true])
            .show_rows(ui, row_height, messages.len(), |ui, range| {
                for m in &messages[range] {
                    ui.add(
                        egui::Label::new(RichText::new(m).monospace().size(12.5))
                            .truncate()
                            .selectable(true),
                    )
                    .on_hover_text(m);
                }
            });
        ui.add_space(6.0);
        statement_preview(ui, statement);
    });
}

/// A result written as text (`/*csv*/`, `/*json*/`…): selectable, with a copy button. The text
/// shown is capped (laid out per frame); Copy takes all of it.
pub fn text_result(
    ui: &mut Ui,
    statement: &StatementInfo,
    result: &super::text_formats::TextResult,
) {
    let p = Palette::of(ui.ctx());
    let ready = match result {
        super::text_formats::TextResult::Ready {
            text,
            shown,
            truncated,
        } => Some((text, *shown, *truncated)),
        super::text_formats::TextResult::Writing(..) => None,
    };
    crate::widgets::toolbar(ui, |ui| {
        // The first line, cut at 200 chars: a minified script can be one line of megabytes.
        let first = statement.text.lines().next().unwrap_or_default();
        let first = &first[..first
            .char_indices()
            .nth(200)
            .map_or(first.len(), |(i, _)| i)];
        ui.label(
            RichText::new(first)
                .monospace()
                .size(12.0)
                .color(p.ink_muted),
        );
        if let Some((_, _, Some(rows))) = ready {
            ui.label(
                RichText::new(tf("Results_TextTruncated", &[&rows]))
                    .size(12.0)
                    .color(p.warning),
            );
        }
        if let Some((text, shown, _)) = ready
            && shown < text.len()
        {
            ui.label(
                RichText::new(tf(
                    "Results_TextCut",
                    &[&super::text_formats::MAX_SHOWN_TEXT],
                ))
                .size(12.0)
                .color(p.warning),
            );
        }
        crate::widgets::toolbar_end(ui, |ui| {
            if let Some((text, _, _)) = ready
                && ui
                    .add(crate::widgets::IconButton::new(
                        icons::COPY,
                        t("Menu_Edit_Copy"),
                    ))
                    .clicked()
            {
                ui.ctx().copy_text(text.clone());
            }
        });
    });
    let Some((text, shown, _)) = ready else {
        ui.add_space(8.0);
        crate::widgets::indeterminate_bar(ui, 160.0, 4.0);
        return;
    };
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut shown: &str = &text[..shown];
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut shown)
                        .code_editor()
                        .desired_width(f32::INFINITY),
                ),
                t("Results_TextTab"),
            );
        });
}

/// The localized message of an error, with its remediation hints.
pub fn error_text(error: &ErrorDetail) -> String {
    tf_strings(&error.message_key, &error.message_arguments)
}

/// The error as one line for a view that shows it inline: its code, the localized message with
/// its arguments, and the technical detail when it adds something.
pub fn coded_error_text(error: &ErrorDetail) -> String {
    let message = error_text(error);
    let code = error.code.as_deref().unwrap_or("GGS-GEN-0003");
    match error
        .technical_message
        .as_deref()
        .filter(|m| !m.is_empty() && *m != message)
    {
        Some(technical) => format!("{code}: {message} ({technical})"),
        None => format!("{code}: {message}"),
    }
}

pub fn error(ui: &mut Ui, statement: &StatementInfo, error: &ErrorDetail) -> Option<CardEvent> {
    let p = Palette::of(ui.ctx());
    let mut event = None;
    card(ui, p.danger, icons::ERROR, t("Results_Failed"), |ui| {
        let message = error_text(error);
        let differs = |technical: &&str| *technical != message;
        let technical = error
            .technical_message
            .as_deref()
            .filter(|m| !m.is_empty())
            .filter(differs);
        ui.add(
            egui::Label::new(RichText::new(&message).color(p.ink))
                .wrap()
                .selectable(true),
        );
        if let Some(technical) = technical {
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(technical)
                        .monospace()
                        .size(12.0)
                        .color(p.ink_muted),
                )
                .wrap()
                .selectable(true),
            );
        }
        let codes: Vec<String> = [
            error.code.clone(),
            error.engine_error_code.clone(),
            error.sql_state.clone().map(|s| format!("SQLSTATE {s}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !codes.is_empty() {
            ui.label(
                RichText::new(codes.join(" · "))
                    .size(11.5)
                    .color(p.ink_muted),
            );
        }
        for key in &error.remediation_keys {
            ui.label(
                RichText::new(format!("{}  {}", icons::INFO, t(key)))
                    .size(12.5)
                    .color(p.accent),
            );
        }
        ui.add_space(8.0);
        statement_preview(ui, statement);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let line = statement.start_line;
            if widgets::button(
                ui,
                Some(icons::LINK),
                &tf("Results_GoToStatement", &[&line]),
            )
            .clicked()
            {
                event = Some(go_to(statement, error.statement_offset));
            }
            if widgets::button(ui, Some(icons::COPY), t("Common_CopyDiagnostics")).clicked() {
                let mut text = error_text(error);
                if let Some(technical) = &error.technical_message {
                    text.push_str(&format!("\n{technical}"));
                }
                text.push_str(&format!("\n{}\n{}", error.correlation_id.0, statement.text));
                ui.ctx().copy_text(text);
            }
        });
    });
    event
}

/// Where "Go to statement" leads. The data layer already made the engine's position absolute in
/// the buffer (a byte offset, like the statement's own): it is used as is, kept inside the
/// statement, and shown as a caret; without one the whole statement is selected.
pub fn go_to(statement: &StatementInfo, offset: Option<usize>) -> CardEvent {
    go_to_bytes(statement.start_offset, statement.length, offset)
}

/// [`go_to`] for a statement known by its place in the buffer only.
pub fn go_to_bytes(start: usize, length: usize, offset: Option<usize>) -> CardEvent {
    let end = start + length;
    match offset {
        Some(offset) => {
            let at = offset.clamp(start, end);
            CardEvent::GoTo { start: at, end: at }
        }
        None => CardEvent::GoTo { start, end },
    }
}

#[cfg(test)]
mod go_to_tests {
    use super::*;

    #[test]
    fn the_engine_position_is_already_absolute() {
        let statement = StatementInfo {
            index: 1,
            text: "SELEC 1".into(),
            start_offset: 10,
            length: 7,
            start_line: 2,
            kind: Default::default(),
        };
        assert_eq!(
            go_to(&statement, Some(14)),
            CardEvent::GoTo { start: 14, end: 14 }
        );
        assert_eq!(
            go_to(&statement, Some(400)),
            CardEvent::GoTo { start: 17, end: 17 }
        );
        assert_eq!(
            go_to(&statement, None),
            CardEvent::GoTo { start: 10, end: 17 }
        );
    }
}
