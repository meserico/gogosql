//! Sequence editor: name, start, increment, bounds, cache and cycle, written by the
//! engine's strategy and applied through the [`super::apply_sql::ApplySql`] dialog.
//!
//! **State** pattern (GoF): the same dialog creates a new sequence or edits an existing one.
//! Editing reads the sequence's settings in the background (`sequence_query`), then writes an
//! ALTER SEQUENCE with only the clauses that changed, and a restart when a value is typed
//! (`alter_sequence`); the statement is shown below the form as it is typed.

use super::apply_sql::ApplySql;
use crate::i18n::{t, tf};
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode};
use gogosql_data::Session;
use gogosql_data::admin::{SequenceSpec, read_sequence_row};
use std::sync::Arc;

/// An existing sequence: its node, its settings as read, and the last value handed out.
struct Existing {
    node: MetadataNode,
    loading: Option<Pending<(SequenceSpec, Option<i64>)>>,
    original: Option<SequenceSpec>,
    last_value: Option<i64>,
    error: Option<String>,
}

pub struct SequenceEditor {
    session: Arc<Session>,
    schema: Option<String>,
    spec: SequenceSpec,
    min: String,
    max: String,
    cache: String,
    /// Edit mode: the value the sequence restarts at (empty: no restart).
    restart: String,
    existing: Option<Existing>,
    /// The statement as built from the form, with the inputs it was built from.
    preview: Option<(PreviewKey, Preview)>,
}

/// What the statement is built from.
#[derive(PartialEq)]
struct PreviewKey {
    spec: SequenceSpec,
    boxes: [String; 4],
    loaded: bool,
}

/// The statement the form makes.
enum Preview {
    /// A number box holds something that is not a number.
    Invalid,
    /// The increment is 0, which every engine refuses.
    ZeroIncrement,
    /// Nothing to run: the engine cannot, or nothing changed.
    Nothing,
    Sql(String),
}

/// An optional number typed in a box: empty is none, anything unreadable is an error.
fn optional(text: &str) -> Result<Option<i64>, ()> {
    let text = text.trim();
    if text.is_empty() {
        Ok(None)
    } else {
        text.parse().map(Some).map_err(|_| ())
    }
}

fn shown(value: Option<i64>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

impl SequenceEditor {
    pub fn new(session: Arc<Session>, schema: Option<String>) -> Self {
        Self {
            session,
            schema,
            spec: SequenceSpec {
                name: "new_sequence".into(),
                ..Default::default()
            },
            min: String::new(),
            max: String::new(),
            cache: String::new(),
            restart: String::new(),
            existing: None,
            preview: None,
        }
    }

    /// Edits the existing sequence `node`; its settings are read when the dialog first shows.
    pub fn edit(session: Arc<Session>, node: MetadataNode) -> Self {
        let mut editor = Self::new(session, node.schema_name.clone());
        editor.spec.name = node.name.clone();
        editor.existing = Some(Existing {
            node,
            loading: None,
            original: None,
            last_value: None,
            error: None,
        });
        editor
    }

    /// Edits `node` with settings already read (the tests, and a reload).
    pub fn edit_loaded(
        session: Arc<Session>,
        node: MetadataNode,
        spec: SequenceSpec,
        last_value: Option<i64>,
    ) -> Self {
        let mut editor = Self::edit(session, node);
        editor.loaded(spec, last_value);
        editor
    }

    fn loaded(&mut self, spec: SequenceSpec, last_value: Option<i64>) {
        self.min = shown(spec.min_value);
        self.max = shown(spec.max_value);
        self.cache = shown(spec.cache);
        self.spec = spec.clone();
        if let Some(existing) = &mut self.existing {
            existing.original = Some(spec);
            existing.last_value = last_value;
        }
    }

    /// The settings as typed, or `None` while a box holds something that is not a number.
    fn typed(&self) -> Option<SequenceSpec> {
        let mut spec = self.spec.clone();
        spec.min_value = optional(&self.min).ok()?;
        spec.max_value = optional(&self.max).ok()?;
        spec.cache = optional(&self.cache).ok()?;
        Some(spec)
    }

    /// The statement, rebuilt only when the form changed.
    fn refresh_preview(&mut self) {
        let loaded = self.existing.as_ref().is_some_and(|e| e.original.is_some());
        // Compared field by field: nothing is cloned on a frame where the form is unchanged.
        if self.preview.as_ref().is_some_and(|(at, _)| {
            at.loaded == loaded
                && at.spec == self.spec
                && at.boxes
                    == [&self.min, &self.max, &self.cache, &self.restart].map(|b| b.as_str())
        }) {
            return;
        }
        let key = PreviewKey {
            spec: self.spec.clone(),
            boxes: [
                self.min.clone(),
                self.max.clone(),
                self.cache.clone(),
                self.restart.clone(),
            ],
            loaded,
        };
        let invalid =
            self.typed().is_none() || (self.existing.is_some() && optional(&self.restart).is_err());
        let preview = if invalid {
            Preview::Invalid
        } else if self.spec.increment == 0 {
            Preview::ZeroIncrement
        } else {
            self.sql().map_or(Preview::Nothing, Preview::Sql)
        };
        self.preview = Some((key, preview));
    }

    fn sql(&self) -> Option<String> {
        let spec = self.typed()?;
        let admin = self.session.provider().admin();
        let dialect = self.session.dialect();
        match &self.existing {
            Some(existing) => {
                let original = existing.original.as_ref()?;
                let restart = optional(&self.restart).ok()?;
                admin.alter_sequence(dialect.as_ref(), &existing.node, original, &spec, restart)
            }
            None => admin.create_sequence(dialect.as_ref(), self.schema.as_deref(), &spec),
        }
    }

    fn start_loading(&mut self, state: &AppState) {
        let Some(existing) = &mut self.existing else {
            return;
        };
        if existing.original.is_some() || existing.loading.is_some() || existing.error.is_some() {
            return;
        }
        let session = self.session.clone();
        let node = existing.node.clone();
        let Some(query) = session
            .provider()
            .admin()
            .sequence_query(session.dialect().as_ref(), &node)
        else {
            existing.error = Some(t("Sequence_NotSupported").to_string());
            return;
        };
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        existing.loading = Some(state.spawn(descriptor, move |_, cancel| {
            let (_, rows) =
                session.with_connection_cancellable(cancel, |c| c.query(&query, &[]))?;
            let row: Vec<Option<String>> = rows
                .first()
                .map(|r| r.iter().map(|v| v.to_invariant_string()).collect())
                .unwrap_or_default();
            if row.is_empty() {
                return Err(gogosql_abstractions::GgsError::detailed(
                    gogosql_abstractions::ErrorDetail::new("Sequence_NotFound")
                        .code("GGS-ADM-0107")
                        .arg(&node.name),
                ));
            }
            Ok(read_sequence_row(&node.name, &row))
        }));
    }

    fn poll(&mut self) {
        let Some(existing) = &mut self.existing else {
            return;
        };
        match take_finished(&mut existing.loading) {
            Some(Ok((spec, last))) => self.loaded(spec, last),
            Some(Err(error)) => existing.error = Some(crate::results::file_io::error_text(&error)),
            None => {}
        }
    }

    /// A number box named by the label beside it.
    fn number_box(ui: &mut Ui, text: &mut String, label: &str) {
        let label = ui.label(label);
        let valid = optional(text).is_ok();
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(text)
                    .desired_width(180.0)
                    .hint_text(t("Sequence_NoLimit")),
            )
            .labelled_by(label.id);
            if !valid {
                ui.label(
                    RichText::new(t("Sequence_NotANumber"))
                        .size(12.0)
                        .color(Palette::of(ui.ctx()).danger),
                );
            }
        });
    }
}

impl Overlay for SequenceEditor {
    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(p) = self.existing.as_ref().and_then(|e| e.loading.as_ref()) {
            p.cancel();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        self.start_loading(state);
        self.poll();
        let mut result = OverlayResult::Keep;
        let editing = self.existing.is_some();
        let title = if editing {
            tf("Sequence_EditTitle", &[&self.spec.name])
        } else {
            t("Admin_NewSequence").to_string()
        };
        ui.label(
            RichText::new(&title)
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        if let Some(existing) = &self.existing {
            if let Some(error) = &existing.error {
                ui.label(RichText::new(error).color(p.danger));
                ui.add_space(8.0);
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
                return result;
            }
            if existing.original.is_none() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t("Metadata_Loading"));
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
                if ui.button(t("Common_Cancel")).clicked() {
                    result = OverlayResult::Close;
                }
                return result;
            }
        }
        let last_value = self.existing.as_ref().and_then(|e| e.last_value);
        egui::Grid::new("sequence_editor")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                let label = ui.label(t("Admin_NewName"));
                if editing {
                    ui.label(RichText::new(&self.spec.name).strong());
                } else {
                    ui.text_edit_singleline(&mut self.spec.name)
                        .labelled_by(label.id);
                }
                ui.end_row();
                if editing {
                    ui.label(t("Sequence_LastValue"));
                    ui.label(
                        RichText::new(
                            last_value
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| t("Sequence_NotUsedYet").to_string()),
                        )
                        .color(p.muted),
                    );
                    ui.end_row();
                } else {
                    let label = ui.label(t("Admin_SeqStart"));
                    ui.add(egui::DragValue::new(&mut self.spec.start))
                        .labelled_by(label.id);
                    ui.end_row();
                }
                let label = ui.label(t("Admin_SeqIncrement"));
                ui.add(egui::DragValue::new(&mut self.spec.increment))
                    .labelled_by(label.id);
                ui.end_row();
                Self::number_box(ui, &mut self.min, t("Admin_SeqMin"));
                ui.end_row();
                Self::number_box(ui, &mut self.max, t("Admin_SeqMax"));
                ui.end_row();
                Self::number_box(ui, &mut self.cache, t("Admin_SeqCache"));
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut self.spec.cycle, t("Admin_SeqCycle"));
                ui.end_row();
                if editing {
                    Self::number_box(ui, &mut self.restart, t("Sequence_RestartWith"));
                    ui.end_row();
                }
            });
        ui.add_space(8.0);
        self.refresh_preview();
        let preview = self.preview.as_ref().map(|(_, p)| p);
        let sql = match preview {
            Some(Preview::Sql(sql)) => Some(sql.as_str()),
            _ => None,
        };
        ui.label(
            RichText::new(t("Sequence_Statement"))
                .size(12.0)
                .color(p.muted),
        );
        let mut shown: &str = sql.unwrap_or("");
        if sql.is_none() {
            ui.label(
                RichText::new(match preview {
                    Some(Preview::Invalid) => t("Sequence_InvalidNumber"),
                    Some(Preview::ZeroIncrement) => t("Sequence_ZeroIncrement"),
                    _ if editing => t("Sequence_NoChanges"),
                    _ => t("Admin_NotSupported"),
                })
                .size(12.0)
                .color(p.muted),
            );
        } else {
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut shown)
                        .code_editor()
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                ),
                t("A11y_Preview"),
            );
        }
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(t("Admin_Preview")).enabled(sql.is_some()))
                    .clicked()
                    && let Some(sql) = sql
                {
                    state.send(
                        ApplySql::new(self.session.clone(), title.clone(), sql.to_string()).boxed(),
                    );
                    result = OverlayResult::Close;
                }
                if ui.button(t("Common_Cancel")).clicked() {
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
    fn number_boxes_accept_empty_and_refuse_text() {
        assert_eq!(optional(""), Ok(None));
        assert_eq!(optional(" 12 "), Ok(Some(12)));
        assert_eq!(optional("-3"), Ok(Some(-3)));
        assert!(optional("ten").is_err());
    }

    #[test]
    fn an_increment_of_zero_is_refused() {
        let provider = gogosql_providers::registry()
            .get_required(&gogosql_abstractions::ProviderId::new("postgresql"))
            .expect("postgresql provider");
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "pg".into(),
            provider_id: gogosql_abstractions::ProviderId::new("postgresql"),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let mut form = SequenceEditor::new(Arc::new(Session::new(provider, descriptor)), None);
        form.spec.name = "s".into();
        form.spec.increment = 0;
        form.refresh_preview();
        assert!(matches!(form.preview, Some((_, Preview::ZeroIncrement))));
        form.spec.increment = 2;
        form.refresh_preview();
        assert!(matches!(form.preview, Some((_, Preview::Sql(_)))));
    }
}
