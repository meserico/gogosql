//! User templates with tab stops and macros (code templates and snippets):
//! `${name}` / `${name:default}` become tab stops in order, `${cursor}` is where
//! the caret ends, `$SELECTION$` is the text that was selected, `$DATE$` today's date.

use super::prefs::{self, UserTemplate};
use crate::i18n::t;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use egui::{RichText, Ui};

/// A template written out: the text, its tab stops (char ranges within the text) and where the
/// caret ends.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Expanded {
    pub text: String,
    pub stops: Vec<(usize, usize)>,
    pub cursor: Option<usize>,
}

/// Writes a template out.
pub fn expand(body: &str, selection: &str) -> Expanded {
    let mut out = Expanded::default();
    let mut chars = 0usize;
    let mut seen: Vec<String> = Vec::new();
    let mut rest = body;
    let push = |out: &mut Expanded, chars: &mut usize, s: &str| {
        out.text.push_str(s);
        *chars += s.chars().count();
    };
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("$SELECTION$") {
            push(&mut out, &mut chars, selection);
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix("$DATE$") {
            let today = chrono::Local::now().format("%Y-%m-%d").to_string();
            push(&mut out, &mut chars, &today);
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix("${")
            && let Some(close) = after.find('}')
        {
            let inner = &after[..close];
            rest = &after[close + 1..];
            if inner == "cursor" {
                out.cursor = Some(chars);
                continue;
            }
            let (name, default) = inner.split_once(':').unwrap_or((inner, inner));
            let start = chars;
            push(&mut out, &mut chars, default);
            if !seen.iter().any(|s| s == name) {
                seen.push(name.to_string());
                out.stops.push((start, chars));
            }
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.text.push(ch);
        chars += 1;
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// Parses `Ctrl+Alt+1` into a template's shortcut: the keymap's own reading
/// ([`crate::workspace::keymap::parse`]), with at least one modifier, so typing never expands.
pub fn parse_shortcut(text: &str) -> Option<egui::KeyboardShortcut> {
    crate::workspace::keymap::parse(text).filter(|s| s.modifiers != egui::Modifiers::NONE)
}

/// Snippet → Manage templates…
pub struct TemplatesOverlay {
    templates: Vec<UserTemplate>,
    selected: usize,
    /// The preview of the selected template: the body it was expanded from and the text,
    /// recomputed only when the body changes.
    preview: Option<(String, String)>,
}

impl TemplatesOverlay {
    pub fn new(state: &AppState) -> Self {
        prefs::ensure(state);
        Self {
            templates: prefs::snapshot().templates,
            selected: 0,
            preview: None,
        }
    }
}

impl Overlay for TemplatesOverlay {
    fn width(&self) -> f32 {
        820.0
    }

    fn ui(&mut self, ui: &mut Ui, _state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        ui.label(
            RichText::new(t("Templates_Title"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        widgets::hint(ui, t("Templates_Hint"));
        ui.add_space(8.0);
        let mut remove = None;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(220.0);
                egui::ScrollArea::vertical()
                    .id_salt("templates_list")
                    .max_height(340.0)
                    .show(ui, |ui| {
                        for (i, template) in self.templates.iter().enumerate() {
                            // Name and trigger drawn side by side: nothing is formatted per row.
                            if widgets::list_row(
                                ui,
                                i == self.selected,
                                26.0,
                                &template.name,
                                |ui| {
                                    ui.label(template.name.as_str());
                                    if !template.trigger.is_empty() {
                                        ui.label(
                                            RichText::new(template.trigger.as_str()).color(p.muted),
                                        );
                                    }
                                },
                            )
                            .clicked()
                            {
                                self.selected = i;
                            }
                        }
                    });
                ui.horizontal(|ui| {
                    if ui
                        .add(IconButton::new(crate::icons::PLUS, t("Templates_Add")))
                        .clicked()
                    {
                        self.templates.push(UserTemplate {
                            name: t("Templates_NewName").to_string(),
                            body: "${cursor}".into(),
                            ..Default::default()
                        });
                        self.selected = self.templates.len() - 1;
                    }
                    if ui
                        .add(
                            IconButton::new(crate::icons::DELETE, t("Templates_Remove"))
                                .enabled(!self.templates.is_empty()),
                        )
                        .clicked()
                    {
                        remove = Some(self.selected);
                    }
                });
            });
            ui.separator();
            ui.vertical(|ui| {
                if let Some(template) = self.templates.get_mut(self.selected) {
                    egui::Grid::new("template_fields")
                        .num_columns(2)
                        .spacing([8.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(t("Templates_Name"));
                            crate::widgets::name_field(
                                ui.text_edit_singleline(&mut template.name),
                                t("Templates_Name"),
                            );
                            ui.end_row();
                            ui.label(t("Templates_Trigger"));
                            crate::widgets::name_field(
                                ui.text_edit_singleline(&mut template.trigger),
                                t("Templates_Trigger"),
                            );
                            ui.end_row();
                            ui.label(t("Templates_Shortcut"));
                            crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::singleline(&mut template.shortcut)
                                        .hint_text("Ctrl+Alt+1"),
                                ),
                                t("Templates_Shortcut"),
                            );
                            ui.end_row();
                        });
                    if !template.shortcut.trim().is_empty()
                        && parse_shortcut(&template.shortcut).is_none()
                    {
                        widgets::field_error(ui, t("Templates_BadShortcut"));
                    }
                    ui.add_space(6.0);
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(&mut template.body)
                                .code_editor()
                                .desired_rows(12)
                                .desired_width(f32::INFINITY),
                        ),
                        t("A11y_SqlText"),
                    );
                    if self
                        .preview
                        .as_ref()
                        .is_none_or(|(body, _)| *body != template.body)
                    {
                        let text = expand(&template.body, t("Templates_SelectionPlaceholder")).text;
                        self.preview = Some((template.body.clone(), text));
                    }
                    let preview = self.preview.as_ref().map_or("", |(_, text)| text.as_str());
                    ui.label(
                        RichText::new(t("Templates_Preview"))
                            .color(p.muted)
                            .size(12.0),
                    );
                    let mut shown: &str = preview;
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(&mut shown)
                                .code_editor()
                                .desired_rows(4)
                                .desired_width(f32::INFINITY),
                        ),
                        t("A11y_Preview"),
                    );
                } else {
                    widgets::placeholder(ui, t("Templates_None"));
                }
            });
        });
        if let Some(i) = remove
            && i < self.templates.len()
        {
            self.templates.remove(i);
            self.selected = self.selected.min(self.templates.len().saturating_sub(1));
        }
        ui.add_space(12.0);
        let mut result = OverlayResult::Keep;
        // A shortcut that cannot be read would be saved and never fire: Save waits for it.
        let valid = self
            .templates
            .iter()
            .all(|tpl| tpl.shortcut.trim().is_empty() || parse_shortcut(&tpl.shortcut).is_some());
        ui.horizontal(|ui| {
            if ui
                .add(AccentButton::new(t("Common_Save")).enabled(valid))
                .on_disabled_hover_text(t("Templates_BadShortcut"))
                .clicked()
            {
                let chosen = self.templates.clone();
                prefs::update(|p| p.templates = chosen);
                result = OverlayResult::Close;
            }
            if ui.button(t("Common_Cancel")).clicked() {
                result = OverlayResult::Close;
            }
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_stops_cursor_and_selection() {
        let e = expand(
            "SELECT ${cols:*} FROM ${table} WHERE ${cursor}$SELECTION$",
            "x",
        );
        assert_eq!(e.text, "SELECT * FROM table WHERE x");
        assert_eq!(e.stops, vec![(7, 8), (14, 19)]);
        assert_eq!(e.cursor, Some(26));
    }

    #[test]
    fn parses_shortcuts() {
        assert!(parse_shortcut("Ctrl+Alt+1").is_some());
        assert!(parse_shortcut("1").is_none());
    }
}
