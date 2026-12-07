//! The record view: one row turned on its side, a column per
//! line, editable where the grid is, with previous/next to walk the rows.

use super::copy::full_text;
use super::grid::ResultGrid;
use crate::i18n::{t, tf};
use crate::icons;
use crate::theme::Palette;
use crate::widgets::IconButton;
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::Value;

impl ResultGrid {
    pub fn record_view(&mut self, ui: &mut Ui, editable: bool) {
        let p = Palette::of(ui.ctx());
        if self.view.is_empty() {
            crate::widgets::placeholder(ui, t("Results_Empty"));
            return;
        }
        let count = self.view.len();
        self.tools.record_row = self.tools.record_row.min(count - 1);
        crate::widgets::toolbar(ui, |ui| {
            if ui
                .add(
                    IconButton::new(icons::FIRST_PAGE, t("DataEditor_FirstPage"))
                        .enabled(self.tools.record_row > 0),
                )
                .clicked()
            {
                self.tools.record_row = 0;
            }
            if ui
                .add(
                    IconButton::new(icons::CARET_LEFT, t("DataEditor_PreviousPage"))
                        .enabled(self.tools.record_row > 0),
                )
                .clicked()
            {
                self.tools.record_row -= 1;
            }
            ui.label(tf(
                "Record_Position",
                &[&(self.tools.record_row + 1), &count],
            ));
            if ui
                .add(
                    IconButton::new(icons::CARET_RIGHT, t("DataEditor_NextPage"))
                        .enabled(self.tools.record_row + 1 < count),
                )
                .clicked()
            {
                self.tools.record_row += 1;
            }
            if ui
                .add(
                    IconButton::new(icons::LAST_PAGE, t("DataEditor_LastPage"))
                        .enabled(self.tools.record_row + 1 < count),
                )
                .clicked()
            {
                self.tools.record_row = count - 1;
            }
        });
        // Arrow keys walk the rows while no text field has the keyboard.
        if ui.rect_contains_pointer(ui.max_rect()) && ui.memory(|m| m.focused().is_none()) {
            if ui.input(|i| i.key_pressed(egui::Key::ArrowDown))
                && self.tools.record_row + 1 < count
            {
                self.tools.record_row += 1;
            }
            if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) && self.tools.record_row > 0 {
                self.tools.record_row -= 1;
            }
        }
        let row = self.view[self.tools.record_row];
        let columns = &self.result.columns;
        let mut commit: Option<(usize, String)> = None;
        let visible = self.visible_columns();
        egui::ScrollArea::vertical()
            .id_salt(self.id.with("record"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                TableBuilder::new(ui)
                    .id_salt(self.id.with(("recordtable", row)))
                    .striped(true)
                    .column(Column::initial(200.0).resizable(true).clip(true))
                    .column(Column::remainder())
                    .body(|mut body| {
                        for c in visible {
                            let column = &columns[c];
                            let writable = editable
                                && self.result.identity.writable_ordinals.contains(&c)
                                && !self.deleted.contains(&row);
                            let value = self.value(row, c);
                            let changed =
                                self.changes.get(&row).is_some_and(|m| m.contains_key(&c));
                            body.row(24.0, |mut r| {
                                r.col(|ui| {
                                    let key = self.result.identity.key_ordinals.contains(&c);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}{}",
                                            if key {
                                                format!("{} ", icons::KEY)
                                            } else {
                                                String::new()
                                            },
                                            column.name
                                        ))
                                        .family(crate::theme::semibold_family()),
                                    )
                                    .on_hover_text(&column.engine_type_name);
                                });
                                r.col(|ui| {
                                    if changed {
                                        ui.painter().rect_filled(ui.max_rect(), 0.0, p.pending_row);
                                    }
                                    let shown = self.cell_text(row, c);
                                    if writable {
                                        let id = self.id.with(("rec", row, c));
                                        let mut text = ui.data_mut(|d| {
                                            d.get_temp::<String>(id).unwrap_or_else(|| {
                                                full_text(value).unwrap_or_default()
                                            })
                                        });
                                        let r = crate::widgets::name_field(
                                            ui.add(
                                                egui::TextEdit::singleline(&mut text)
                                                    .id(id.with("edit"))
                                                    .hint_text(if value.is_null() {
                                                        "NULL"
                                                    } else {
                                                        ""
                                                    })
                                                    .desired_width(f32::INFINITY),
                                            ),
                                            &column.name,
                                        );
                                        if r.changed() {
                                            ui.data_mut(|d| d.insert_temp(id, text.clone()));
                                        }
                                        // The grid's rule: Escape cancels, anything else commits.
                                        match super::grid::edit_end(ui, &r) {
                                            Some(super::grid::EditEnd::Commit) => {
                                                ui.data_mut(|d| d.remove::<String>(id));
                                                commit = Some((c, text));
                                            }
                                            Some(super::grid::EditEnd::Cancel) => {
                                                ui.data_mut(|d| d.remove::<String>(id));
                                            }
                                            None => {}
                                        }
                                    } else {
                                        let (text, color) = match (value, shown) {
                                            (_, Some(s)) => (s, p.foreground),
                                            (Value::Null, None) => {
                                                (t("Results_NullValue"), p.null_text)
                                            }
                                            (v, None) => {
                                                (full_text(v).unwrap_or_default(), p.foreground)
                                            }
                                        };
                                        ui.add(
                                            egui::Label::new(RichText::new(text).color(color))
                                                .selectable(true)
                                                .truncate(),
                                        );
                                    }
                                });
                            });
                        }
                    });
            });
        if let Some((c, text)) = commit {
            self.commit_edit(row, c, &text);
        }
    }
}
