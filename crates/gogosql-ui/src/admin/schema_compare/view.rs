//! The "Compare schemas…" dialog as drawn: a header, the Source and Target cards side by side
//! (stacked when the dialog is narrow) with a swap button between them, the Options accordion,
//! the Compare action with the reason it cannot run yet, the results and the footer. The
//! comparison itself (what is read, diffed and scripted) lives in the parent module; this file
//! only lays it out and turns clicks into calls on it.
//!
//! Everything measured or written from data is cached in [`ViewCache`] and rebuilt only when what
//! it was built from changes, so a frame allocates nothing beyond what egui itself needs.

use super::*;
use crate::accordion::Accordion;
use crate::overlays::FOOTER_HEIGHT;
use crate::widgets::{self, IconButton};
use egui::{Align, Layout, Vec2};

/// Below this width the Source and Target cards stack instead of standing side by side.
const STACK_BELOW: f32 = 640.0;
/// The space between the dialog's blocks.
const GAP: f32 = 12.0;
/// Height of a card's rows (label and control).
const ROW_HEIGHT: f32 = 30.0;
/// Width of the lane between the two cards that holds the swap button.
const SWAP_LANE: f32 = 40.0;
/// Width of the Browse… button beside the script path.
const BROWSE_WIDTH: f32 = 88.0;
/// The narrowest column of the option grids.
const OPTION_COLUMN: f32 = 170.0;

/// What the view keeps between frames: widths measured from the localized labels (so both
/// cards' label columns and the list's kind column line up in every language), the tallest
/// card (so the two cards stay the same height), and text built from data.
#[derive(Default)]
pub(super) struct ViewCache {
    /// `(label column, kind column)`, measured on the first frame.
    columns: Option<(f32, f32)>,
    /// The natural height of the taller card on the last frame.
    card_height: f32,
    /// The Options header's summary, rebuilt when an option changes.
    options_badge: Option<String>,
    /// The Apply button's caption with the statement count it was written for.
    apply_label: Option<(usize, String)>,
}

/// The width `text` takes in the proportional font at `size`.
fn text_width(ui: &Ui, text: &str, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_string(),
            egui::FontId::proportional(size),
            egui::Color32::PLACEHOLDER,
        )
        .size()
        .x
}

/// A quiet heading inside a card or the options.
fn subheading(ui: &mut Ui, text: &str) {
    let p = Palette::of(ui.ctx());
    ui.label(
        RichText::new(text)
            .size(12.0)
            .color(p.muted)
            .family(theme::semibold_family()),
    );
}

/// Lays `add` out from the right edge of a row `height` tall. A right-to-left layout given the
/// row's whole remaining height would centre in it and stretch the row.
fn at_right<R>(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), height),
        Layout::right_to_left(Align::Center),
        add,
    )
    .inner
}

/// A card's title row: the title on the left, `extra` on the right.
fn card_title(ui: &mut Ui, title: &str, extra: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(ROW_HEIGHT);
        widgets::section_header(ui, title);
        at_right(ui, ROW_HEIGHT, extra);
    });
    ui.add_space(6.0);
}

/// One row of a card: the label in a column `label_width` wide, then the control, which gets
/// the rest of the row's width.
fn field_row<R>(
    ui: &mut Ui,
    label_width: f32,
    label: &str,
    add: impl FnOnce(&mut Ui, f32) -> R,
) -> R {
    let p = Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        ui.set_min_height(ROW_HEIGHT);
        ui.allocate_ui_with_layout(
            Vec2::new(label_width, ROW_HEIGHT),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(label_width);
                ui.label(RichText::new(label).color(p.muted));
            },
        );
        let width = ui.available_width();
        add(ui, width)
    })
    .inner
}

/// A drop-down of the open connections; `name` is its accessible name.
fn connection_combo(
    ui: &mut Ui,
    id: &str,
    name: &str,
    sessions: &[Arc<Session>],
    chosen: &mut Option<uuid::Uuid>,
    width: f32,
    placeholder: &str,
) {
    let current = chosen.and_then(|id| sessions.iter().find(|s| s.id() == id));
    let combo = egui::ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(current.map_or_else(
            || placeholder.to_string(),
            |s| crate::workspace::connection_name(s.descriptor()),
        ))
        .show_ui(ui, |ui| {
            for s in sessions {
                let name = crate::workspace::connection_name(s.descriptor());
                if ui.selectable_label(Some(s.id()) == *chosen, name).clicked() {
                    *chosen = Some(s.id());
                }
            }
        });
    widgets::name_combo(&combo.response, name);
}

/// A schema (or database) name field filling `width`; empty means the connection's default.
fn schema_field(ui: &mut Ui, text: &mut String, width: f32, name: &str) {
    widgets::name_field(
        ui.add(
            egui::TextEdit::singleline(text)
                .desired_width(width)
                .hint_text(t("Compare_DefaultSchema")),
        ),
        name,
    );
}

/// A card `width` wide and at least `min_height` tall; returns the height its content needs.
fn card(ui: &mut Ui, width: f32, min_height: f32, add: impl FnOnce(&mut Ui)) -> f32 {
    let p = Palette::of(ui.ctx());
    let frame = widgets::card_frame(p);
    let chrome = frame.total_margin().sum();
    let mut natural = 0.0;
    ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Min), |ui| {
        frame.show(ui, |ui| {
            ui.set_width(width - chrome.x);
            // Set before the content: set after it, the height would count from its end.
            ui.set_min_height((min_height - chrome.y).max(0.0));
            natural = ui.scope(add).response.rect.height();
        });
    });
    natural + chrome.y
}

impl SchemaCompare {
    /// The Source card: connection or script, then what it reads.
    fn source_card(
        &mut self,
        ui: &mut Ui,
        sessions: &[Arc<Session>],
        width: f32,
        min_height: f32,
    ) -> f32 {
        let label_width = self.view.columns.map_or(120.0, |c| c.0);
        card(ui, width, min_height, |ui| {
            let mut kind = self.source_kind;
            card_title(ui, t("Compare_Source"), |ui| {
                // Drawn right to left: the segmented control is one widget, its order kept.
                widgets::segmented(
                    ui,
                    &mut kind,
                    &[
                        (SourceKind::Connection, t("Compare_FromConnection")),
                        (SourceKind::Script, t("Compare_FromScript")),
                    ],
                );
            });
            if kind != self.source_kind {
                self.source_kind = kind;
                if kind == SourceKind::Script && self.source_file.is_none() {
                    self.browse(ui);
                }
            }
            match self.source_kind {
                SourceKind::Connection => {
                    field_row(ui, label_width, t("Compare_Connection"), |ui, w| {
                        connection_combo(
                            ui,
                            "compare_source",
                            t("Compare_Source"),
                            sessions,
                            &mut self.source_id,
                            w,
                            t("Compare_ChooseSource"),
                        );
                    });
                    field_row(ui, label_width, t("Compare_Schema"), |ui, w| {
                        schema_field(ui, &mut self.source_container, w, t("Compare_SourceSchema"));
                    });
                }
                SourceKind::Script => {
                    let mut browse = false;
                    field_row(ui, label_width, t("Compare_ScriptFile"), |ui, w| {
                        let mut shown: &str = self.source_file.as_ref().map_or("", |f| &f.1);
                        widgets::name_field(
                            ui.add(
                                egui::TextEdit::singleline(&mut shown)
                                    .desired_width(w - BROWSE_WIDTH - ui.spacing().item_spacing.x)
                                    .hint_text(t("Compare_NoFile")),
                            ),
                            t("Compare_ScriptFile"),
                        );
                        browse = ui
                            .add_enabled(
                                self.file_dialog.is_none(),
                                egui::Button::new(t("Connection_Browse"))
                                    .min_size(Vec2::new(BROWSE_WIDTH, 0.0)),
                            )
                            .clicked();
                    });
                    if browse {
                        self.browse(ui);
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(label_width + ui.spacing().item_spacing.x);
                        ui.vertical(|ui| {
                            if self.file_skipped > 0 {
                                widgets::hint(ui, tf("Compare_FileSkipped", &[&self.file_skipped]));
                            } else {
                                widgets::hint(ui, t("Compare_FileHint"));
                            }
                        });
                    });
                }
            }
        })
    }

    /// Opens the file dialog that picks the DDL script.
    fn browse(&mut self, ui: &Ui) {
        if self.file_dialog.is_none() {
            self.file_dialog = Some(crate::file_dialogs::open_file(
                ui.ctx(),
                crate::file_dialogs::DialogPurpose::Other("compare_ddl".into()),
                t("Compare_ScriptFile").to_string(),
                vec![("SQL".into(), vec!["sql".into(), "ddl".into(), "txt".into()])],
            ));
        }
    }

    /// The Target card: connection and schema.
    fn target_card(
        &mut self,
        ui: &mut Ui,
        sessions: &[Arc<Session>],
        width: f32,
        min_height: f32,
    ) -> f32 {
        let label_width = self.view.columns.map_or(120.0, |c| c.0);
        card(ui, width, min_height, |ui| {
            card_title(ui, t("Transfer_Target"), |_| {});
            field_row(ui, label_width, t("Compare_Connection"), |ui, w| {
                connection_combo(
                    ui,
                    "compare_target",
                    t("Transfer_Target"),
                    sessions,
                    &mut self.target,
                    w,
                    t("Transfer_ChooseTarget"),
                );
            });
            field_row(ui, label_width, t("Compare_Schema"), |ui, w| {
                schema_field(ui, &mut self.target_container, w, t("Compare_TargetSchema"));
            });
        })
    }

    /// The swap button; swaps on click (only two connections can trade places).
    fn swap_button(&mut self, ui: &mut Ui) {
        let enabled = self.source_kind == SourceKind::Connection;
        if ui
            .add(IconButton::new(icons::SWAP, t("Compare_Swap")).enabled(enabled))
            .clicked()
        {
            self.swap();
        }
    }

    /// The two cards, side by side or stacked, kept the same height.
    fn cards(&mut self, ui: &mut Ui, sessions: &[Arc<Session>]) {
        let width = ui.available_width();
        let min_height = self.view.card_height;
        let tallest = if width < STACK_BELOW {
            let source = self.source_card(ui, sessions, width, 0.0);
            ui.vertical_centered(|ui| self.swap_button(ui));
            let target = self.target_card(ui, sessions, width, 0.0);
            source.max(target)
        } else {
            let card_width = (width - SWAP_LANE) / 2.0;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let source = self.source_card(ui, sessions, card_width, min_height);
                ui.allocate_ui_with_layout(
                    Vec2::new(SWAP_LANE, min_height.max(ROW_HEIGHT)),
                    Layout::top_down(Align::Center),
                    |ui| {
                        ui.set_min_width(SWAP_LANE);
                        ui.add_space((min_height - 28.0).max(0.0) / 2.0);
                        self.swap_button(ui);
                    },
                );
                let target = self.target_card(ui, sessions, card_width, min_height);
                source.max(target)
            })
            .inner
        };
        if (tallest - self.view.card_height).abs() > 0.5 {
            self.view.card_height = tallest;
            ui.ctx().request_repaint();
        }
    }

    /// The Options accordion: object kinds, what to ignore, exclusions and the drop toggle.
    fn options_section(&mut self, ui: &mut Ui) {
        let badge = self.view.options_badge.take().unwrap_or_else(|| {
            let o = &self.options;
            let ignored = [
                o.ignore_whitespace,
                o.ignore_comments,
                o.ignore_case,
                o.ignore_column_order,
                o.ignore_collation,
                o.ignore_permissions,
            ]
            .into_iter()
            .filter(|on| *on)
            .count();
            tf(
                "Compare_OptionsSummary",
                &[&self.kinds.len(), &FILTER_KINDS.len(), &ignored],
            )
        });
        let changed = Accordion::new("schema_compare_options")
            .section(ui, "options", t("Compare_Options"), Some(&badge), |ui| {
                self.options_body(ui)
            })
            .unwrap_or(false);
        if !changed {
            self.view.options_badge = Some(badge);
        }
    }

    /// The options inside the accordion; returns whether one that the badge counts changed.
    fn options_body(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let width = ui.available_width();
        let columns = ((width / OPTION_COLUMN).floor() as usize).clamp(2, 4);
        let spacing = 16.0;
        let column = (width - spacing * (columns - 1) as f32) / columns as f32;
        let grid = |id: &str| {
            egui::Grid::new(id)
                .num_columns(columns)
                .spacing([spacing, 6.0])
                .min_col_width(column)
                .max_col_width(column)
                .striped(false)
        };

        ui.horizontal(|ui| {
            subheading(ui, t("Compare_ObjectTypes"));
            at_right(ui, 22.0, |ui| {
                if ui.small_button(t("Wizard_Export_SelectNone")).clicked() {
                    self.kinds.clear();
                    changed = true;
                }
                if ui.small_button(t("Wizard_Export_SelectAll")).clicked() {
                    self.kinds = FILTER_KINDS.iter().map(|(k, _)| *k).collect();
                    changed = true;
                }
            });
        });
        grid("compare_kinds").show(ui, |ui| {
            for (i, (kind, key)) in FILTER_KINDS.into_iter().enumerate() {
                let mut on = self.kinds.contains(&kind);
                if ui.checkbox(&mut on, t(key)).changed() {
                    if on {
                        self.kinds.push(kind);
                    } else {
                        self.kinds.retain(|k| *k != kind);
                    }
                    changed = true;
                }
                if (i + 1) % columns == 0 {
                    ui.end_row();
                }
            }
        });
        if changed {
            // The kinds filter the list and the script at once.
            self.plan = None;
            self.visible = None;
        }

        ui.add_space(GAP);
        subheading(ui, t("Compare_IgnoreDifferences"));
        let o = &mut self.options;
        let ignore: [(&mut bool, &str); 6] = [
            (&mut o.ignore_whitespace, "Compare_IgnoreWhitespace"),
            (&mut o.ignore_comments, "Compare_IgnoreComments"),
            (&mut o.ignore_case, "Compare_IgnoreCase"),
            (&mut o.ignore_column_order, "Compare_IgnoreColumnOrder"),
            (&mut o.ignore_collation, "Compare_IgnoreCollation"),
            (&mut o.ignore_permissions, "Compare_IgnorePermissions"),
        ];
        grid("compare_ignore").show(ui, |ui| {
            for (i, (flag, key)) in ignore.into_iter().enumerate() {
                changed |= ui.checkbox(flag, t(key)).changed();
                if (i + 1) % columns == 0 {
                    ui.end_row();
                }
            }
        });

        ui.add_space(GAP);
        subheading(ui, t("Compare_Exclude"));
        widgets::name_field(
            ui.add(
                egui::TextEdit::singleline(&mut self.options.exclude)
                    .desired_width(f32::INFINITY)
                    .hint_text("tmp_*, audit_log"),
            ),
            t("Compare_Exclude"),
        );
        widgets::hint(ui, t("Compare_ExcludeHint"));

        ui.add_space(GAP);
        subheading(ui, t("Compare_Script"));
        ui.checkbox(&mut self.include_drops, t("Compare_IncludeDrops"));
        let p = Palette::of(ui.ctx());
        ui.horizontal(|ui| {
            ui.add_space(ui.spacing().icon_width + ui.spacing().icon_spacing);
            ui.add(
                egui::Label::new(
                    RichText::new(t("Compare_IncludeDropsHint"))
                        .size(11.0)
                        .color(if self.include_drops {
                            p.danger
                        } else {
                            p.muted
                        }),
                )
                .wrap(),
            );
        });
        changed
    }

    /// Compare, right-aligned where the eye ends, with what keeps it from running (or the
    /// running comparison) beside it.
    fn action_row(&mut self, ui: &mut Ui, state: &AppState, input: Result<Input, &'static str>) {
        let p = Palette::of(ui.ctx());
        let reason = input.as_ref().err().copied();
        let ready = input.is_ok() && self.loading.is_none();
        at_right(ui, FOOTER_HEIGHT, |ui| {
            let button = ui.add(
                AccentButton::new(t("Compare_Run"))
                    .icon(icons::DIFF)
                    .min_width(128.0)
                    .enabled(ready),
            );
            if button.clicked()
                && let Ok(input) = input
            {
                self.run(state, input);
            }
            ui.add_space(4.0);
            if self.loading.is_some() {
                ui.label(RichText::new(t("Metadata_Loading")).color(p.muted));
                ui.spinner();
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(150));
            } else if let Some(reason) = reason {
                ui.label(RichText::new(t(reason)).color(p.muted));
                ui.label(RichText::new(icons::INFO).color(p.muted));
            }
        });
    }

    /// Takes what finished since the last frame: the comparison, the file dialog, the save.
    fn poll(&mut self, state: &AppState) {
        match take_finished(&mut self.loading) {
            Some(Ok((rows, skipped))) => {
                self.rows = rows;
                self.compared = self.comparing.take();
                self.visible = None;
                self.plan = None;
                self.file_skipped = skipped;
            }
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
        if let Some(dialog) = &self.file_dialog
            && let Some(answer) = dialog.poll()
        {
            self.file_dialog = None;
            match answer {
                Some(path) => {
                    let shown = path.display().to_string();
                    self.source_file = Some((path, shown));
                    self.file_skipped = 0;
                }
                // Cancelled with no file yet: back to the connection.
                None if self.source_file.is_none() => self.source_kind = SourceKind::Connection,
                None => {}
            }
        }
        match take_finished(&mut self.saving) {
            Some(Ok(())) => state.notify(Notification::new(
                "Compare_ScriptSaved",
                NotificationSeverity::Success,
            )),
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
    }

    /// The list of objects and the detail of the one selected; a placeholder before the first
    /// comparison and when it found nothing.
    fn results(&mut self, ui: &mut Ui, state: &AppState, target: Option<&Arc<Session>>) {
        let p = Palette::of(ui.ctx());
        if self.rows.is_empty() {
            if self.loading.is_none() {
                let text = if self.compared.is_some() {
                    t("Compare_NothingFound")
                } else {
                    t("Compare_Empty")
                };
                widgets::card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(text).color(p.muted));
                    });
                    ui.add_space(18.0);
                });
            }
            return;
        }
        // Counted and written once per change of the rows or the filters, with the list.
        if self.visible.is_none() {
            self.counts = Some(self.counts_text());
        }
        ui.horizontal(|ui| {
            widgets::section_header(ui, t("Compare_Results"));
            if let Some((summary, _)) = &self.counts {
                ui.label(RichText::new(summary).size(12.0).color(p.muted));
            }
            at_right(ui, ROW_HEIGHT, |ui| {
                if ui
                    .checkbox(&mut self.hide_identical, t("Compare_HideIdentical"))
                    .changed()
                {
                    self.visible = None;
                }
            });
        });
        let visible = self.visible.take().unwrap_or_else(|| {
            (0..self.rows.len())
                .filter(|&i| self.shown(&self.rows[i]))
                .collect()
        });
        if let Some((_, Some(unreadable))) = &self.counts {
            ui.label(RichText::new(unreadable).size(12.0).color(p.danger));
        }
        ui.add_space(4.0);
        let kind_width = self.view.columns.map_or(110.0, |c| c.1);
        let mut checks_changed = false;
        let row_height = ui.spacing().interact_size.y.max(22.0);
        widgets::card_frame(p)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("compare_rows")
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, row_height, visible.len(), |ui, range| {
                        for &i in &visible[range] {
                            let Some(r) = self.rows.get_mut(i) else {
                                continue;
                            };
                            ui.horizontal(|ui| {
                                ui.set_min_height(row_height);
                                let mut check = ui.add_enabled(
                                    r.syncable(),
                                    egui::Checkbox::without_text(&mut r.include),
                                );
                                if r.order_only() {
                                    check = check.on_disabled_hover_text(t("Compare_OrderOnly"));
                                }
                                widgets::accessible_name(&check, || {
                                    tf("Compare_IncludeObject", &[&r.name])
                                });
                                checks_changed |= check.changed();
                                ui.allocate_ui_with_layout(
                                    Vec2::new(kind_width, row_height),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_min_width(kind_width);
                                        ui.label(
                                            RichText::new(kind_label(r.kind))
                                                .color(p.muted)
                                                .size(12.0),
                                        );
                                    },
                                );
                                if ui
                                    .selectable_label(self.selected == Some(i), &r.name)
                                    .clicked()
                                {
                                    self.selected = Some(i);
                                }
                                at_right(ui, row_height, |ui| {
                                    let color = match r.status {
                                        Status::Identical => p.muted,
                                        Status::Different => p.warning,
                                        Status::OnlySource => p.success,
                                        Status::OnlyTarget | Status::Error => p.danger,
                                    };
                                    let status = widgets::soft_badge(ui, t(r.status.key()), color);
                                    if let Some(e) = &r.error {
                                        status.on_hover_text(e);
                                    }
                                });
                            });
                        }
                    });
            });
        if checks_changed {
            self.plan = None;
        }
        let selected_shown = self.selected.filter(|i| visible.contains(i));
        self.visible = Some(visible);
        if let Some(i) = selected_shown {
            ui.add_space(GAP);
            self.detail(ui, state, i, target);
        }
    }

    /// The selected object: its DDL on both sides, differences highlighted, and its script.
    fn detail(&mut self, ui: &mut Ui, state: &AppState, i: usize, target: Option<&Arc<Session>>) {
        let p = Palette::of(ui.ctx());
        let Some(r) = self.rows.get(i) else {
            return;
        };
        let engine = target.map_or(Engine::Generic, |s| Engine::of(&s.provider().id()));
        if self
            .diff
            .as_ref()
            .is_none_or(|v| v.row != i || v.engine != engine)
        {
            let (left, right) = (r.source_ddl.clone(), r.target_ddl.clone());
            let schemas = self.schemas.clone();
            let descriptor = BackgroundTaskDescriptor::new("Admin_CompareSchemas")
                .category(BackgroundTaskCategory::Metadata);
            let computing = state.spawn(descriptor, move |_, cancel| {
                let schemas = [schemas[0].as_str(), schemas[1].as_str()];
                line_diff(&left, &right, &schemas, cancel).map(Arc::new)
            });
            self.diff = Some(SelectedView {
                row: i,
                engine,
                lines: None,
                computing: Some(computing),
                script: render_script(
                    engine,
                    &r.script
                        .iter()
                        .chain(&r.deferred)
                        .cloned()
                        .collect::<Vec<_>>(),
                    false,
                ),
            });
        }
        if let Some(e) = &r.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        if let Some(v) = &mut self.diff
            && let Some(done) = take_finished(&mut v.computing)
        {
            v.lines = Some(done.map_err(|e| {
                tf(
                    "Compare_DiffFailed",
                    &[&crate::results::file_io::error_text(&e)],
                )
            }));
        }
        match self.diff.as_ref().and_then(|v| v.lines.as_ref()) {
            Some(Ok(lines)) => {
                widgets::card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ddl_diff(ui, p, lines);
                });
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(p.danger));
            }
            None => {
                ui.spinner();
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        let script = self.diff.as_ref().map_or("", |v| v.script.as_str());
        ui.add_space(6.0);
        subheading(ui, t("Compare_Script"));
        egui::ScrollArea::both()
            .id_salt("compare_pane_script")
            .max_height(140.0)
            .show(ui, |ui| {
                let mut shown: &str = script;
                widgets::name_field(
                    ui.add(
                        egui::TextEdit::multiline(&mut shown)
                            .code_editor()
                            .desired_width(f32::INFINITY),
                    ),
                    t("A11y_Preview"),
                );
            });
    }

    /// The counts line over the list and the unreadable-objects line, if any.
    fn counts_text(&self) -> (String, Option<String>) {
        let counts = |s: Status| {
            self.rows
                .iter()
                .filter(|r| r.status == s && self.kinds.contains(&r.kind))
                .count()
        };
        let summary = format!(
            "{} {} · {} {} · {} {} · {} {}",
            counts(Status::Identical),
            t(Status::Identical.key()),
            counts(Status::Different),
            t(Status::Different.key()),
            counts(Status::OnlySource),
            t(Status::OnlySource.key()),
            counts(Status::OnlyTarget),
            t(Status::OnlyTarget.key())
        );
        let unreadable = counts(Status::Error);
        (
            summary,
            (unreadable > 0).then(|| tf("Compare_UnreadableCount", &[&unreadable])),
        )
    }

    /// Writes the migration script to the file chosen in the save dialog, if one was.
    fn poll_save(&mut self, state: &AppState, target: Option<&Arc<Session>>) {
        let Some(dialog) = &self.save_dialog else {
            return;
        };
        let Some(answer) = dialog.poll() else {
            return;
        };
        self.save_dialog = None;
        // The target changed (or closed) while the dialog was open: nothing is written, and the
        // reason is shown rather than the choice dropped in silence.
        if answer.is_some() && target.is_none() {
            self.error = Some(t("Compare_TargetChanged").to_string());
        }
        if let Some(path) = answer
            && let Some(target) = target
        {
            let engine = Engine::of(&target.provider().id());
            let sql = render_script(engine, self.plan(), true);
            let descriptor = BackgroundTaskDescriptor::new("Compare_SaveScript")
                .category(BackgroundTaskCategory::Export);
            self.error = None;
            self.saving = Some(state.spawn(descriptor, move |_, _| {
                gogosql_persistence::write_atomic(&path, sql.as_bytes())
                    .map_err(gogosql_abstractions::GgsError::from)
            }));
        }
    }

    /// Close on the left; Save script…, Open in editor and Apply to target on the right, Apply
    /// the accent only when there is something to apply.
    fn footer(
        &mut self,
        ui: &mut Ui,
        state: &mut AppState,
        target: Option<&Arc<Session>>,
    ) -> OverlayResult {
        let mut result = OverlayResult::Keep;
        let count = self.plan().len();
        let engine = target.map_or(Engine::Generic, |s| Engine::of(&s.provider().id()));
        if self
            .view
            .apply_label
            .as_ref()
            .is_none_or(|(n, _)| *n != count)
        {
            self.view.apply_label = Some((count, tf("Compare_Apply", &[&count])));
        }
        ui.add_space(GAP);
        widgets::hairline(ui);
        ui.add_space(GAP);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), FOOTER_HEIGHT),
            Layout::right_to_left(Align::Center),
            |ui| {
                let ready = count > 0 && target.is_some();
                let label = self
                    .view
                    .apply_label
                    .as_ref()
                    .map_or("", |(_, l)| l.as_str());
                let apply = if ready {
                    ui.add(AccentButton::new(label).icon(icons::PLAY))
                } else {
                    ui.add_enabled(
                        false,
                        egui::Button::new(label).min_size(Vec2::new(0.0, 30.0)),
                    )
                };
                if apply.clicked()
                    && let Some(target) = target
                {
                    let statements = self.plan().clone();
                    let shown = render_script(engine, &statements, false);
                    state.send(
                        ApplySql::new(target.clone(), t("Compare_Script"), String::new())
                            .statements(shown, statements)
                            .destructive()
                            .boxed(),
                    );
                }
                if widgets::button_enabled(ui, ready, None, t("Query_OpenInEditor")).clicked()
                    && let Some(target) = target
                {
                    let sql = render_script(engine, self.plan(), true);
                    state.send(open_query(
                        target,
                        t("Compare_Script").to_string(),
                        sql,
                        false,
                    ));
                }
                if widgets::button_enabled(
                    ui,
                    ready && self.save_dialog.is_none(),
                    None,
                    t("Compare_SaveScript"),
                )
                .clicked()
                {
                    self.save_dialog = Some(crate::file_dialogs::save_file(
                        ui.ctx(),
                        crate::file_dialogs::DialogPurpose::Other("compare_script".into()),
                        t("Compare_SaveScript").to_string(),
                        "migration.sql".into(),
                        vec![("SQL".into(), vec!["sql".into()])],
                    ));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if widgets::button(ui, None, t("Common_Close")).clicked() {
                        result = OverlayResult::Close;
                    }
                });
            },
        );
        result
    }
}

impl Overlay for SchemaCompare {
    fn width(&self) -> f32 {
        980.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        self.poll(state);
        if self.view.columns.is_none() {
            let labels = ["Compare_Connection", "Compare_Schema", "Compare_ScriptFile"];
            let label = labels
                .iter()
                .map(|k| text_width(ui, t(k), 14.0))
                .fold(0.0, f32::max);
            let kind = FILTER_KINDS
                .iter()
                .map(|(_, k)| text_width(ui, t(k), 12.0))
                .fold(0.0, f32::max);
            self.view.columns = Some((label + 12.0, kind + 12.0));
        }
        let sessions = state.sessions();
        let find = |id: Option<uuid::Uuid>| {
            id.and_then(|id| sessions.iter().find(|s| s.id() == id).cloned())
        };

        ui.label(
            RichText::new(t("Compare_Title"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        widgets::hint(ui, t("Compare_Intro"));
        ui.add_space(GAP);

        self.cards(ui, &sessions);
        ui.add_space(GAP);
        self.options_section(ui);
        let input = self.input(find(self.source_id), find(self.target));
        self.action_row(ui, state, input);

        // From here on the target is the one compared, never what the box shows now.
        let stale = self.compared.as_ref().is_some_and(|(id, container)| {
            Some(*id) != self.target || container != self.target_container.trim()
        });
        let compared = self
            .compared
            .as_ref()
            .filter(|_| !stale)
            .and_then(|(id, _)| find(Some(*id)));
        if stale && !self.rows.is_empty() {
            ui.label(RichText::new(t("Compare_TargetChanged")).color(p.warning));
        }
        if let Some(e) = &self.error {
            widgets::field_error(ui, e);
        }
        ui.add_space(GAP);
        self.results(ui, state, compared.as_ref());
        self.poll_save(state, compared.as_ref());
        self.footer(ui, state, compared.as_ref())
    }
}

fn kind_label(kind: MetadataNodeKind) -> &'static str {
    FILTER_KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, key)| t(key))
        .unwrap_or_default()
}

/// The source and target DDL side by side: lines only on one side, or changed, in the colour
/// of their side (source lines that go away, target lines that differ).
fn ddl_diff(ui: &mut Ui, p: &Palette, lines: &[DiffLine]) {
    ui.columns(2, |cols| {
        subheading(&mut cols[0], t("Compare_Source"));
        subheading(&mut cols[1], t("Transfer_Target"));
    });
    // Only the lines in view are laid out: a long routine body diffs to thousands of lines.
    let font = egui::FontId::monospace(12.0);
    let height = ui.fonts_mut(|f| f.row_height(&font));
    let half = (ui.available_width() / 2.0 - 8.0).max(80.0);
    egui::ScrollArea::vertical()
        .id_salt("compare_ddl_diff")
        .max_height(240.0)
        .auto_shrink([false, true])
        .show_rows(ui, height, lines.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (left, right, same) in &lines[range] {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (text, color) in [(left, p.danger), (right, p.success)] {
                        let line = RichText::new(text.as_deref().unwrap_or("")).font(font.clone());
                        let line = if *same { line } else { line.color(color) };
                        ui.allocate_ui_with_layout(
                            Vec2::new(half, height),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_min_width(half);
                                ui.add(egui::Label::new(line).truncate());
                            },
                        );
                    }
                });
            }
        });
}
