//! The view editor and the routine editor. Both edit one object of the database
//! in place: the text is changed in a code editor and written back only when the user presses
//! Save (Ctrl+S), through the statement the engine's dialect writes for a change
//! (`write_view_replace` / `write_view_rename`, `write_routine_replace`). A connection tagged
//! production asks first; a read-only one refuses in the session itself.
//!
//! The routine editor also writes a call from the values typed into the parameter form
//! (`write_routine_call`): "Open the call" puts it in a SQL editor, "Run" does the same and runs
//! it there, so its results are shown where results always are.
//!
//! **Template Method** (GoF): [`SaveRun`] owns how a script runs and how its outcome is told;
//! each editor says which script to write and what to do once it is saved.

use super::source_editing::{editor_env, format_editor};
use super::{Document, DocumentId};
use crate::commands::{AppCommand, EditorRequest};
use crate::editor::code_editor::CodeEditor;
use crate::editor::highlight::Keywords;
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{Id, Margin, RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionEnvironment, ErrorDetail,
    ExecutionOptions, ExecutionRequest, MetadataNode, Notification, NotificationSeverity,
    RoutineArgument, RoutineDefinition, RoutineParameter, RoutineParameterDirection, ScriptKind,
    StatementResult,
};
use gogosql_data::Session;
use gogosql_sql::identifiers::IdentifierRules;
use gogosql_sql::view_statement::{self, ViewStatementParts};
use std::sync::Arc;
use std::time::Duration;

const SAVE: &str = "save";
const SAVE_CONFIRMED: &str = "save-confirmed";
const SAVE_CANCELLED: &str = "save-cancelled";

/// A script running on the object's session, and what it said.
#[derive(Default)]
struct SaveRun {
    pending: Option<Pending<Option<ErrorDetail>>>,
    /// The refusal, told in the tab next to what to fix, and the engine's own words.
    failure: Option<(String, Option<String>)>,
}

impl SaveRun {
    fn is_running(&self) -> bool {
        self.pending.is_some()
    }

    /// Runs `script` statement by statement and keeps the first error.
    fn start(
        &mut self,
        state: &AppState,
        session: &Arc<Session>,
        script: String,
        title_key: &str,
        name: &str,
    ) {
        let dialect = session.dialect();
        let request = ExecutionRequest {
            repeats: Vec::new(),
            statements: dialect.split(&script),
            options: ExecutionOptions::default(),
        };
        let session = session.clone();
        let descriptor = BackgroundTaskDescriptor::new(title_key)
            .category(BackgroundTaskCategory::Query)
            .owner(session.id().to_string())
            .args(&[&name]);
        self.failure = None;
        self.pending = Some(state.spawn(descriptor, move |ctx, cancel| {
            let mut first_error = None;
            session.execute(&request, ctx, cancel, &mut |result| {
                if let StatementResult::Error { error, .. } = result
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
            })?;
            Ok(first_error)
        }));
    }

    /// `Some(true)` once the script ran clean, `Some(false)` when it failed.
    fn poll(&mut self, state: &AppState, failed_key: &str) -> Option<bool> {
        let result = take_finished(&mut self.pending)?;
        match result {
            Ok(None) => Some(true),
            Ok(Some(error)) => {
                let message = crate::results::cards::error_text(&error);
                let detail = error
                    .technical_message
                    .clone()
                    .filter(|d| !message.contains(d.as_str()));
                self.failure = Some((message, detail));
                Some(false)
            }
            Err(error) if error.is_cancelled() => Some(false),
            Err(error) => {
                let detail = state.report(&error, failed_key);
                self.failure = Some((
                    t(failed_key).to_string(),
                    Some(crate::results::cards::error_text(&detail)),
                ));
                Some(false)
            }
        }
    }

    fn ui(&self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        if let Some((message, detail)) = &self.failure {
            egui::Frame::new()
                .fill(p.danger_soft)
                .corner_radius(6)
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("{}  {message}", icons::ERROR)).color(p.danger));
                    if let Some(detail) = detail {
                        ui.add(
                            egui::Label::new(RichText::new(detail).monospace().size(12.0)).wrap(),
                        );
                    }
                });
        }
    }
}

/// The schema shown before an object's name ("sales."), as two labels rather than a string
/// formatted every frame.
pub(crate) fn schema_prefix(ui: &mut Ui, schema: Option<&str>, colour: egui::Color32) {
    if let Some(schema) = schema {
        ui.label(RichText::new(schema).color(colour));
        ui.add_space(-ui.spacing().item_spacing.x);
        ui.label(RichText::new(".").color(colour));
    }
}

fn is_production(session: &Session) -> bool {
    session.descriptor().environment == ConnectionEnvironment::Production
}

/// Points `node` at the object a saved body renamed it to (when the name differs under the
/// engine's `rules`, the same rule that made the save a rename), so the tab, its reload and its
/// next DROP follow the object rather than describing one that is gone.
pub(crate) fn follow_rename(
    node: &mut MetadataNode,
    rules: IdentifierRules,
    schema: Option<String>,
    new_name: String,
) {
    if rules.same(&new_name, &node.name) {
        return;
    }
    node.id = match node.parent_id.as_deref().filter(|p| !p.is_empty()) {
        Some(parent) => format!("{parent}/{new_name}"),
        // No parent: the old id with its last segment replaced, never "/name".
        None => match node.id.rsplit_once('/') {
            Some((prefix, _)) => format!("{prefix}/{new_name}"),
            None => new_name.clone(),
        },
    };
    node.name = new_name;
    node.qualified_name = None;
    if schema.is_some() {
        node.schema_name = schema;
    }
}

/// What is wrong with a view's name, as a localization key.
pub fn view_name_error(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some("Validation_ViewNameRequired")
    } else if name.contains('.') {
        // A dotted name would move the view to another schema, which is not a rename.
        Some("Validation_ViewNamePlain")
    } else {
        None
    }
}

/// The script that saves a view: the replace, or (when `name` differs from `original_name`)
/// the create under the new name followed by the drop of the old one.
///
/// With `parts` (the statement was read), the whole CREATE VIEW is written again: the name as
/// it is now, `text` as the query, and what the engine wrote around the query (DEFINER, a
/// column list) carried through. Without them the editor showed the complete statement the
/// reader could not split, so `text` is sent as written, never wrapped in another CREATE VIEW,
/// and never followed by a DROP: the name inside the statement is not provably the new one, so
/// a rename is refused there (see [`ViewEditorDocument::can_rename`]) rather than risking a
/// drop of the view the statement just created.
pub fn view_save_script(
    dialect: &dyn gogosql_sql::Dialect,
    parts: Option<&ViewStatementParts>,
    schema: Option<&str>,
    original_name: &str,
    name: &str,
    text: &str,
) -> String {
    let Some(parts) = parts else {
        return text.trim().to_string();
    };
    let renaming = !dialect.identifier_rules().same(name, original_name);
    let statement = view_statement::write(
        &ViewStatementParts {
            select: text.to_string(),
            ..parts.clone()
        },
        &dialect.qualified_name(schema, name),
    );
    if renaming {
        dialect.write_view_rename(schema, original_name, &statement)
    } else {
        dialect.write_view_replace(schema, original_name, &statement)
    }
}

/// The view editor.
pub struct ViewEditorDocument {
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
    loading: Option<Pending<Option<String>>>,
    loaded: bool,
    parts: Option<ViewStatementParts>,
    editor: CodeEditor,
    keywords: Keywords,
    name: String,
    original: String,
    original_name: String,
    save: SaveRun,
    /// The save running.
    saving: Option<ViewSave>,
    /// The save a production connection's confirmation is asked for: what the user confirms is
    /// what runs, whatever is typed while the question is open.
    confirming: Option<ViewSave>,
}

/// One save of a view: the script, and what the view holds once it ran.
#[derive(Debug, Clone)]
struct ViewSave {
    script: String,
    query: String,
    name: String,
    renaming: bool,
}

impl ViewEditorDocument {
    pub fn new(id: DocumentId, session: Arc<Session>, node: MetadataNode) -> Self {
        let keywords = Keywords::new(session.dialect().keywords().iter().copied());
        Self {
            id,
            name: node.name.clone(),
            original_name: node.name.clone(),
            session,
            node,
            loading: None,
            loaded: false,
            parts: None,
            editor: CodeEditor::new(Id::unique(("view_editor", id)), String::new()),
            keywords,
            original: String::new(),
            save: SaveRun::default(),
            saving: None,
            confirming: None,
        }
    }

    fn load(&mut self, definition: String) {
        // Only the query is edited. A statement the reader cannot make sense of is shown whole
        // rather than hidden, so nothing is ever lost behind a parser.
        match view_statement::try_parse(
            &definition,
            Some(self.session.dialect().splitter_options()),
        ) {
            Some(parts) => {
                self.editor.set_text(parts.select.clone());
                self.name = self
                    .session
                    .dialect()
                    .identifier_rules()
                    .stored(&parts.name);
                self.parts = Some(parts);
            }
            None => self.editor.set_text(definition),
        }
        self.original = self.editor.text().to_string();
        self.original_name = self.name.clone();
        self.loaded = true;
    }

    /// Whether the name field may change the view's name: only when the statement was split,
    /// so the name written is the one created and the DROP provably names another view.
    fn can_rename(&self) -> bool {
        self.parts.is_some()
    }

    /// Whether the name typed names another view, under the engine's identifier rule (the one
    /// [`view_save_script`] and [`follow_rename`] use): a case-only change is a rename where
    /// quoted names are exact, and nothing where names match whatever their case.
    fn is_renaming(&self) -> bool {
        let name = self.name.trim();
        self.can_rename()
            && !name.is_empty()
            && !self
                .session
                .dialect()
                .identifier_rules()
                .same(name, self.original_name.trim())
    }

    fn has_changes(&self) -> bool {
        self.loaded && (self.editor.text() != self.original || self.is_renaming())
    }

    /// What is wrong with the name typed. The name the view already has is never refused (a
    /// view created as "a.b" stays saveable): only a name the user typed is checked.
    fn name_error(&self) -> Option<&'static str> {
        if self.name.trim() == self.original_name.trim() && !self.name.trim().is_empty() {
            None
        } else {
            view_name_error(&self.name)
        }
    }

    /// Why Save cannot run now, as a localization key: the one owner of the rule, read by the
    /// button (its disabled reason) and by Ctrl+S.
    #[cfg(test)]
    fn can_save(&self) -> bool {
        self.save_blocked().is_none()
    }

    fn save_blocked(&self) -> Option<&'static str> {
        if self.save.is_running() {
            Some("Save_Running")
        } else if !self.has_changes() {
            Some("Save_NoChanges")
        } else if self.editor.text().trim().is_empty() {
            Some("Save_Empty")
        } else {
            self.name_error()
        }
    }

    /// The save of the text and name as they are now.
    fn prepare_save(&self) -> ViewSave {
        let dialect = self.session.dialect();
        let name = self.name.trim().to_string();
        let query = self.editor.text().to_string();
        let renaming = self.is_renaming();
        let original_name = if renaming {
            self.original_name.as_str()
        } else {
            name.as_str()
        };
        let script = view_save_script(
            dialect.as_ref(),
            self.parts.as_ref(),
            self.node.schema_name.as_deref(),
            original_name,
            &name,
            &query,
        );
        ViewSave {
            script,
            query,
            name,
            renaming,
        }
    }

    fn request_save(&mut self, state: &mut AppState) {
        if self.save_blocked().is_some() {
            return;
        }
        let save = self.prepare_save();
        if is_production(&self.session) {
            state.send(AppCommand::ShowConfirmation(Box::new(
                Confirmation::new(
                    t("View_ProductionTitle"),
                    tf(
                        "View_ProductionMessage",
                        &[
                            &save.name,
                            &crate::workspace::connection_name(self.session.descriptor()),
                        ],
                    ),
                    t("View_Save"),
                    vec![AppCommand::DocumentAction {
                        id: self.id,
                        action: SAVE_CONFIRMED,
                    }],
                )
                .cancelled(vec![AppCommand::DocumentAction {
                    id: self.id,
                    action: SAVE_CANCELLED,
                }]),
            )));
            self.confirming = Some(save);
            return;
        }
        self.start_save(state, save);
    }

    fn start_save(&mut self, state: &mut AppState, save: ViewSave) {
        if self.save.is_running() {
            return;
        }
        self.save.start(
            state,
            &self.session,
            save.script.clone(),
            "View_Saving",
            &save.name,
        );
        self.saving = Some(save);
    }

    fn finish_save(&mut self, state: &mut AppState) {
        let Some(ok) = self.save.poll(state, "View_SaveFailed") else {
            return;
        };
        let Some(ViewSave {
            query,
            name,
            renaming,
            ..
        }) = self.saving.take()
        else {
            return;
        };
        if !ok {
            return;
        }
        // What was saved is what the database holds now; anything typed while it ran is still a
        // change to save.
        self.original = query;
        self.original_name = name.clone();
        if renaming {
            // The tab follows the view to its new name rather than describing one that is gone.
            let rules = self.session.dialect().identifier_rules();
            follow_rename(&mut self.node, rules, None, name.clone());
        }
        let key = if renaming {
            "View_Renamed"
        } else {
            "View_Saved"
        };
        state.notify(
            Notification::new("View_SavedTitle", NotificationSeverity::Success)
                .message(key, &[&name])
                .dismiss_after(Duration::from_secs(4)),
        );
        state.send(AppCommand::InvalidateExplorer {
            session_id: self.session.id(),
        });
    }

    fn format(&mut self) {
        format_editor(&mut self.editor, self.session.dialect().as_ref());
    }
}

impl Document for ViewEditorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::ViewEditor {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
            node: self.node.clone(),
        })
    }

    fn title(&self) -> String {
        tf("View_Title", &[&self.node.name])
    }

    fn icon(&self) -> &'static str {
        icons::VIEW
    }

    fn has_unsaved_work(&self) -> bool {
        self.has_changes()
    }

    fn save_work(&mut self, state: &mut AppState) -> bool {
        self.request_save(state);
        self.is_saving()
    }

    fn is_saving(&self) -> bool {
        self.confirming.is_some() || self.saving.is_some()
    }

    fn poll_save(&mut self, state: &mut AppState) {
        self.finish_save(state);
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
    }

    fn on_action(&mut self, action: &str, state: &mut AppState) {
        match action {
            SAVE => self.request_save(state),
            SAVE_CONFIRMED => {
                if let Some(save) = self.confirming.take() {
                    self.start_save(state, save);
                }
            }
            SAVE_CANCELLED => self.confirming = None,
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !self.loaded && self.loading.is_none() {
            let session = self.session.clone();
            let node = self.node.clone();
            let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                .category(BackgroundTaskCategory::Metadata)
                .owner(session.id().to_string());
            self.loading = Some(state.spawn(descriptor, move |_, _| {
                session.script(&node, ScriptKind::Create)
            }));
        }
        if let Some(result) = take_finished(&mut self.loading) {
            match result {
                Ok(definition) => self.load(definition.unwrap_or_default()),
                Err(error) => {
                    self.loaded = true;
                    if !error.is_cancelled() {
                        state.report(&error, "Error_MetadataLoadFailed");
                    }
                }
            }
        }
        if self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            widgets::placeholder(ui, t("Metadata_Loading"));
            return;
        }
        self.finish_save(state);
        if self.save.is_running() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let mut save = false;
        let mut format = false;
        widgets::toolbar(ui, |ui| {
            schema_prefix(ui, self.node.schema_name.as_deref(), p.ink_muted);
            let name_error = self.name_error();
            let can_rename = self.can_rename();
            let tip = if can_rename {
                t("View_NameTip")
            } else {
                t("View_RenameFromStatement")
            };
            widgets::name_field(
                ui.add_enabled(
                    can_rename,
                    egui::TextEdit::singleline(&mut self.name).desired_width(220.0),
                ),
                t("View_Name"),
            )
            .on_hover_text(tip)
            .on_disabled_hover_text(tip);
            if let Some(error) = name_error {
                ui.label(RichText::new(t(error)).color(p.danger).size(12.0));
            } else if self.is_renaming() {
                widgets::soft_badge(ui, t("View_WillRename"), p.warning);
            }
            widgets::toolbar_separator(ui);
            if widgets::button_enabled(
                ui,
                !self.editor.text().trim().is_empty() && !self.save.is_running(),
                Some(icons::FORMAT),
                t("View_Format"),
            )
            .clicked()
            {
                format = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let blocked = self.save_blocked();
                if ui
                    .add(
                        AccentButton::new(t("View_Save"))
                            .icon(icons::SAVE)
                            .enabled(blocked.is_none()),
                    )
                    .on_disabled_hover_text(blocked.map(t).unwrap_or_default())
                    .clicked()
                {
                    save = true;
                }
                if self.save.is_running() {
                    widgets::indeterminate_bar(ui, 80.0, 4.0);
                }
            });
        });
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                widgets::hint(ui, t("View_SourceHint"));
                self.save.ui(ui);
            });
        let dialect = self.session.dialect();
        let env = editor_env(
            &self.keywords,
            Some(dialect.splitter_options()),
            &self.session,
            state,
        );
        let output = self.editor.show(ui, &env);
        for command in output.commands {
            state.send(command);
        }
        if format {
            self.format();
        }
        if save {
            self.request_save(state);
        }
    }
}

/// The parameter values typed in, as the arguments of a call: an empty box is NULL, which keeps
/// the call runnable while the rest is filled in.
pub fn call_arguments(parameters: &[RoutineParameter], values: &[String]) -> Vec<RoutineArgument> {
    parameters
        .iter()
        .zip(values)
        .filter(|(p, _)| {
            matches!(
                p.direction,
                RoutineParameterDirection::In | RoutineParameterDirection::InOut
            )
        })
        .map(|(p, v)| RoutineArgument {
            name: p.name.clone(),
            value: if v.trim().is_empty() {
                "NULL".into()
            } else {
                v.trim().to_string()
            },
        })
        .collect()
}

/// The values typed for the parameters that are still there after the signature changed: by
/// name, or by position for the parameters the engine names none
/// (keyed by name alone, two unnamed parameters would collide).
pub fn carry_values(
    old: &[RoutineParameter],
    values: &[String],
    new: &[RoutineParameter],
) -> Vec<String> {
    new.iter()
        .map(|parameter| {
            old.iter()
                .zip(values)
                .find(|(o, _)| {
                    if parameter.name.is_empty() || o.name.is_empty() {
                        parameter.name.is_empty()
                            && o.name.is_empty()
                            && o.position == parameter.position
                    } else {
                        o.name.eq_ignore_ascii_case(&parameter.name)
                    }
                })
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        })
        .collect()
}

fn shown_parameters(definition: &RoutineDefinition) -> Vec<RoutineParameter> {
    definition
        .parameters
        .iter()
        .filter(|p| p.direction != RoutineParameterDirection::Return)
        .cloned()
        .collect()
}

/// The routine editor.
pub struct RoutineEditorDocument {
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
    loading: Option<Pending<(Option<RoutineDefinition>, Option<String>)>>,
    reloading: Option<Pending<Option<RoutineDefinition>>>,
    loaded: bool,
    definition: Option<RoutineDefinition>,
    parameters: Vec<RoutineParameter>,
    /// What each parameter is called on screen (its name, or "Parameter 2"), written once per
    /// signature rather than every frame.
    parameter_labels: Vec<String>,
    values: Vec<String>,
    /// The call written for the values typed in; `None` once they or the definition change.
    call_text: Option<String>,
    editor: CodeEditor,
    keywords: Keywords,
    original: String,
    save: SaveRun,
    /// The body being saved.
    saving: Option<String>,
    /// The save a production connection's confirmation is asked for: the script and the body,
    /// as confirmed.
    confirming: Option<(String, String)>,
}

impl RoutineEditorDocument {
    pub fn new(id: DocumentId, session: Arc<Session>, node: MetadataNode) -> Self {
        let keywords = Keywords::new(session.dialect().keywords().iter().copied());
        Self {
            id,
            session,
            node,
            loading: None,
            reloading: None,
            loaded: false,
            definition: None,
            parameters: Vec::new(),
            parameter_labels: Vec::new(),
            values: Vec::new(),
            call_text: None,
            editor: CodeEditor::new(Id::unique(("routine_editor", id)), String::new()),
            keywords,
            original: String::new(),
            save: SaveRun::default(),
            saving: None,
            confirming: None,
        }
    }

    /// Takes a signature: its parameters, their labels, and the values typed for the ones
    /// still there.
    fn set_definition(&mut self, definition: Option<RoutineDefinition>) {
        if let Some(definition) = &definition {
            let parameters = shown_parameters(definition);
            self.values = carry_values(&self.parameters, &self.values, &parameters);
            self.parameter_labels = parameters
                .iter()
                .map(|p| {
                    if p.name.is_empty() {
                        tf("Routine_PositionalParameter", &[&p.position])
                    } else {
                        p.name.clone()
                    }
                })
                .collect();
            self.parameters = parameters;
        }
        self.definition = definition;
        self.call_text = None;
    }

    /// The call for the values typed in, written again only after they or the definition
    /// change.
    fn call(&mut self) -> &str {
        let (definition, parameters, values, session) = (
            &self.definition,
            &self.parameters,
            &self.values,
            &self.session,
        );
        self.call_text.get_or_insert_with(|| match definition {
            Some(definition) => session
                .dialect()
                .write_routine_call(definition, &call_arguments(parameters, values)),
            None => String::new(),
        })
    }

    fn has_changes(&self) -> bool {
        self.loaded && self.editor.text() != self.original
    }

    /// Why Save cannot run now, as a localization key: the one owner of the rule, read by the
    /// button (its disabled reason) and by Ctrl+S. While the signature is read again after a
    /// save, the definition is stale (a rename or a new parameter list), so saving waits.
    #[cfg(test)]
    fn can_save(&self) -> bool {
        self.save_blocked().is_none()
    }

    fn save_blocked(&self) -> Option<&'static str> {
        if self.save.is_running() {
            Some("Save_Running")
        } else if self.reloading.is_some() {
            Some("Save_Reloading")
        } else if self.definition.is_none() {
            Some("Designer_CannotRead")
        } else if !self.has_changes() {
            Some("Save_NoChanges")
        } else if self.editor.text().trim().is_empty() {
            // An empty body would replace the routine with nothing.
            Some("Save_Empty")
        } else {
            None
        }
    }

    fn request_save(&mut self, state: &mut AppState) {
        if self.save_blocked().is_some() {
            return;
        }
        let Some(definition) = &self.definition else {
            return;
        };
        let body = self.editor.text().to_string();
        let script = self
            .session
            .dialect()
            .write_routine_replace(definition, &body);
        if is_production(&self.session) {
            state.send(AppCommand::ShowConfirmation(Box::new(
                Confirmation::new(
                    t("Routine_ProductionTitle"),
                    tf(
                        "Routine_ProductionMessage",
                        &[
                            &self.node.name,
                            &crate::workspace::connection_name(self.session.descriptor()),
                        ],
                    ),
                    t("Routine_Save"),
                    vec![AppCommand::DocumentAction {
                        id: self.id,
                        action: SAVE_CONFIRMED,
                    }],
                )
                .cancelled(vec![AppCommand::DocumentAction {
                    id: self.id,
                    action: SAVE_CANCELLED,
                }]),
            )));
            self.confirming = Some((script, body));
            return;
        }
        self.start_save(state, script, body);
    }

    fn start_save(&mut self, state: &mut AppState, script: String, body: String) {
        if self.save.is_running() || self.reloading.is_some() {
            return;
        }
        let name = self
            .definition
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        self.save
            .start(state, &self.session, script, "Routine_Saving", &name);
        self.saving = Some(body);
    }

    fn finish_save(&mut self, state: &mut AppState) {
        let Some(ok) = self.save.poll(state, "Routine_SaveFailed") else {
            return;
        };
        let Some(body) = self.saving.take() else {
            return;
        };
        if !ok {
            return;
        }
        self.original = body.clone();
        let name = self
            .definition
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        state.notify(
            Notification::new("Routine_SavedTitle", NotificationSeverity::Success)
                .message("Routine_Saved", &[&name])
                .dismiss_after(Duration::from_secs(4)),
        );
        // A body saved under another name renamed the routine: this tab follows it.
        let rules = self.session.dialect().identifier_rules();
        if let Some((schema, new_name)) = gogosql_sql::routine_header::try_read_stored_name(
            rules,
            &body,
            Some(self.session.dialect().splitter_options()),
        ) {
            follow_rename(&mut self.node, rules, schema, new_name);
        }
        // The signature may have changed with the body.
        let session = self.session.clone();
        let node = self.node.clone();
        self.start_reload(state, move |_, _| session.routine_definition(&node));
        state.send(AppCommand::InvalidateExplorer {
            session_id: self.session.id(),
        });
    }

    /// Reads the signature again with `work`. A reload still running is replaced, and
    /// dropping its [`Pending`] cancels it, so only the newest answer lands.
    fn start_reload(
        &mut self,
        state: &AppState,
        work: impl FnOnce(
            &dyn gogosql_abstractions::TaskContext,
            &gogosql_abstractions::CancellationToken,
        ) -> gogosql_abstractions::GgsResult<Option<RoutineDefinition>>
        + Send
        + 'static,
    ) {
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(self.session.id().to_string());
        self.reloading = Some(state.spawn(descriptor, work));
    }

    /// Takes the reloaded signature once it arrived: the values typed in are kept for the
    /// parameters still there; a failure keeps the old form and is reported.
    fn poll_reload(&mut self, state: &AppState) {
        match take_finished(&mut self.reloading) {
            Some(Ok(Some(reloaded))) => self.set_definition(Some(reloaded)),
            // Saved, but not found again (renamed past what the catalogue follows): the form
            // keeps the earlier signature, and says so.
            Some(Ok(None)) => state.notify_simple(
                NotificationSeverity::Warning,
                "Routine_SavedTitle",
                Some("Routine_NotReadAgain"),
                std::slice::from_ref(&self.node.name),
            ),
            Some(Err(error)) if !error.is_cancelled() => {
                state.report(&error, "Error_MetadataLoadFailed");
            }
            _ => {}
        }
    }

    fn open_call(&mut self, state: &mut AppState, run: bool) {
        let call = self.call().to_string();
        state.send(
            EditorRequest {
                session: Some(self.session.clone()),
                sql: Some(call),
                title: Some(self.node.name.clone()),
                run,
                path: None,
            }
            .into_command(),
        );
    }

    /// The parameters and their values; `true` when a value was changed.
    fn parameters_ui(&mut self, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        ui.label(RichText::new(t("Routine_Parameters")).family(theme::semibold_family()));
        if self.parameters.is_empty() {
            ui.label(RichText::new(t("Routine_NoParameters")).color(p.ink_muted));
            return false;
        }
        let mut changed = false;
        egui::Grid::new(("routine_parameters", self.id))
            .num_columns(4)
            .spacing([12.0, 6.0])
            .striped(true)
            .show(ui, |ui| {
                for ((parameter, value), name) in self
                    .parameters
                    .iter()
                    .zip(self.values.iter_mut())
                    .zip(&self.parameter_labels)
                {
                    ui.label(RichText::new(name).family(theme::semibold_family()));
                    ui.label(
                        RichText::new(&parameter.type_name)
                            .color(p.ink_muted)
                            .monospace(),
                    );
                    let direction = match parameter.direction {
                        RoutineParameterDirection::In => "Enum_RoutineParameterDirection_In",
                        RoutineParameterDirection::Out => "Enum_RoutineParameterDirection_Out",
                        RoutineParameterDirection::InOut => "Enum_RoutineParameterDirection_InOut",
                        RoutineParameterDirection::Return => {
                            "Enum_RoutineParameterDirection_Return"
                        }
                    };
                    ui.label(RichText::new(t(direction)).color(p.ink_muted).size(12.0));
                    let input = matches!(
                        parameter.direction,
                        RoutineParameterDirection::In | RoutineParameterDirection::InOut
                    );
                    if widgets::name_field(
                        ui.add_enabled(
                            input,
                            egui::TextEdit::singleline(value)
                                .desired_width(220.0)
                                .hint_text("NULL"),
                        ),
                        name,
                    )
                    .changed()
                    {
                        changed = true;
                    }
                    ui.end_row();
                }
            });
        widgets::hint(ui, t("Routine_ValueHint"));
        changed
    }
}

impl Document for RoutineEditorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::RoutineEditor {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
            node: self.node.clone(),
        })
    }

    fn title(&self) -> String {
        tf("Routine_Title", &[&self.node.name])
    }

    fn icon(&self) -> &'static str {
        match &self.definition {
            Some(d) if d.is_function => icons::FUNCTION,
            _ => icons::PROCEDURE,
        }
    }

    fn has_unsaved_work(&self) -> bool {
        self.has_changes()
    }

    fn save_work(&mut self, state: &mut AppState) -> bool {
        self.request_save(state);
        self.is_saving()
    }

    fn is_saving(&self) -> bool {
        self.confirming.is_some() || self.saving.is_some()
    }

    fn poll_save(&mut self, state: &mut AppState) {
        self.finish_save(state);
    }

    fn session(&self) -> Option<Arc<Session>> {
        Some(self.session.clone())
    }

    fn on_close(&mut self, _state: &mut AppState) {
        if let Some(p) = self.loading.take() {
            p.cancel();
        }
        if let Some(p) = self.reloading.take() {
            p.cancel();
        }
    }

    fn on_action(&mut self, action: &str, state: &mut AppState) {
        match action {
            SAVE => self.request_save(state),
            SAVE_CONFIRMED => {
                if let Some((script, body)) = self.confirming.take() {
                    self.start_save(state, script, body);
                }
            }
            SAVE_CANCELLED => self.confirming = None,
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !self.loaded && self.loading.is_none() {
            let session = self.session.clone();
            let node = self.node.clone();
            let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                .category(BackgroundTaskCategory::Metadata)
                .owner(session.id().to_string());
            self.loading = Some(state.spawn(descriptor, move |_, _| {
                let definition = session.routine_definition(&node)?;
                let source = session.script(&node, ScriptKind::Create)?;
                Ok((definition, source))
            }));
        }
        if let Some(result) = take_finished(&mut self.loading) {
            self.loaded = true;
            match result {
                Ok((definition, source)) => {
                    self.set_definition(definition);
                    self.editor.set_text(source.unwrap_or_default());
                    self.original = self.editor.text().to_string();
                }
                Err(error) => {
                    if !error.is_cancelled() {
                        state.report(&error, "Error_MetadataLoadFailed");
                    }
                }
            }
        }
        self.poll_reload(state);
        if self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            widgets::placeholder(ui, t("Metadata_Loading"));
            return;
        }
        if self.definition.is_none() {
            widgets::placeholder(ui, t("Designer_CannotRead"));
            return;
        }
        self.finish_save(state);
        if self.save.is_running() || self.reloading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let mut save = false;
        let mut format = false;
        let mut open_call = None;
        widgets::toolbar(ui, |ui| {
            let definition = self.definition.as_ref();
            let kind = if definition.is_some_and(|d| d.is_function) {
                t("Routine_Function")
            } else {
                t("Routine_Procedure")
            };
            ui.label(RichText::new(&self.node.name).family(theme::semibold_family()));
            widgets::soft_badge(ui, kind, p.accent);
            if let Some(returns) = definition
                .filter(|d| d.is_function)
                .and_then(|d| d.return_type_name.as_deref())
            {
                ui.label(RichText::new(tf("Routine_Returns", &[&returns])).color(p.ink_muted));
            }
            widgets::toolbar_separator(ui);
            if widgets::button(ui, Some(icons::PLAY), t("Routine_Run")).clicked() {
                open_call = Some(true);
            }
            if widgets::button(ui, Some(icons::NEW_QUERY), t("Routine_OpenCall")).clicked() {
                open_call = Some(false);
            }
            let debuggable = super::routine_debugger::availability(&self.session);
            if widgets::button_enabled(
                ui,
                debuggable.is_ok(),
                Some(egui_phosphor::regular::BUG),
                t("Debugger_Debug"),
            )
            .on_disabled_hover_text(debuggable.err().map(t).unwrap_or_default())
            .clicked()
            {
                state.send(crate::commands::AppCommand::Studio(
                    crate::workbench::StudioCommand::DebugRoutine {
                        session: self.session.id(),
                        node: Box::new(self.node.clone()),
                    },
                ));
            }
            if widgets::button_enabled(
                ui,
                !self.editor.text().trim().is_empty() && !self.save.is_running(),
                Some(icons::FORMAT),
                t("View_Format"),
            )
            .clicked()
            {
                format = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let blocked = self.save_blocked();
                if ui
                    .add(
                        AccentButton::new(t("Routine_Save"))
                            .icon(icons::SAVE)
                            .enabled(blocked.is_none()),
                    )
                    .on_disabled_hover_text(blocked.map(t).unwrap_or_default())
                    .clicked()
                {
                    save = true;
                }
                if self.save.is_running() {
                    widgets::indeterminate_bar(ui, 80.0, 4.0);
                }
            });
        });

        egui::Panel::top(Id::unique(("routine_form", self.id)))
            .resizable(true)
            .frame(egui::Frame::new().inner_margin(Margin::same(10)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if self.parameters_ui(ui) {
                            self.call_text = None;
                        }
                        let call = self.call();
                        ui.add_space(6.0);
                        ui.label(RichText::new(t("Routine_Call")).family(theme::semibold_family()));
                        widgets::card_frame(p).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(egui::Label::new(RichText::new(call).monospace()).wrap());
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t("Routine_Source")).family(theme::semibold_family()),
                        );
                        widgets::hint(ui, t("Routine_SourceHint"));
                        self.save.ui(ui);
                    });
            });
        let dialect = self.session.dialect();
        let env = editor_env(
            &self.keywords,
            Some(dialect.splitter_options()),
            &self.session,
            state,
        );
        let output = self.editor.show(ui, &env);
        for command in output.commands {
            state.send(command);
        }
        if format {
            format_editor(&mut self.editor, dialect.as_ref());
        }
        if let Some(run) = open_call {
            self.open_call(state, run);
        }
        if save {
            self.request_save(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameter(
        name: &str,
        position: usize,
        direction: RoutineParameterDirection,
    ) -> RoutineParameter {
        RoutineParameter {
            name: name.into(),
            type_name: "int".into(),
            direction,
            position,
        }
    }

    #[test]
    fn view_names_are_plain_and_present() {
        assert_eq!(view_name_error("  "), Some("Validation_ViewNameRequired"));
        assert_eq!(view_name_error("s.v"), Some("Validation_ViewNamePlain"));
        assert_eq!(view_name_error("v"), None);
    }

    #[test]
    fn an_empty_value_is_null_and_outputs_are_left_out() {
        let parameters = vec![
            parameter("a", 1, RoutineParameterDirection::In),
            parameter("b", 2, RoutineParameterDirection::Out),
            parameter("c", 3, RoutineParameterDirection::InOut),
        ];
        let arguments = call_arguments(&parameters, &[" ".into(), "x".into(), " 'y' ".into()]);
        assert_eq!(arguments.len(), 2);
        assert_eq!(arguments[0].value, "NULL");
        assert_eq!(arguments[1].value, "'y'");
    }

    #[test]
    fn typed_values_survive_a_new_signature_and_unnamed_ones_do_not_collide() {
        let old = vec![
            parameter("", 1, RoutineParameterDirection::In),
            parameter("", 2, RoutineParameterDirection::In),
            parameter("Name", 3, RoutineParameterDirection::In),
        ];
        let values = vec!["1".to_string(), "2".to_string(), "'n'".to_string()];
        let new = vec![
            parameter("name", 1, RoutineParameterDirection::In),
            parameter("", 2, RoutineParameterDirection::In),
            parameter("other", 3, RoutineParameterDirection::In),
        ];
        assert_eq!(
            carry_values(&old, &values, &new),
            vec!["'n'".to_string(), "2".to_string(), String::new()]
        );
    }

    #[test]
    fn a_view_statement_keeps_what_the_engine_wrote_around_the_query() {
        let dialect = gogosql_providers::all()[1].dialect();
        let parts =
            view_statement::try_parse("CREATE VIEW v (a) AS SELECT 1", None).expect("parsed");
        let written = view_save_script(
            dialect.as_ref(),
            Some(&parts),
            Some("s"),
            "w",
            "w",
            "SELECT 2",
        );
        assert!(written.contains("SELECT 2"), "{written}");
        assert!(written.contains("(a)"), "{written}");
        assert!(
            written.contains("\"w\"") || written.contains("w"),
            "{written}"
        );
    }

    #[test]
    fn a_statement_the_reader_could_not_split_is_saved_as_written_and_never_dropped() {
        let text = "/* kept */ CREATE OR REPLACE VIEW v AS SELECT 1";
        for provider in gogosql_providers::all() {
            let dialect = provider.dialect();
            for name in ["v", "w"] {
                let saved = view_save_script(dialect.as_ref(), None, None, "v", name, text);
                assert_eq!(saved, text);
                assert!(!saved.contains("DROP"), "{saved}");
            }
        }
    }

    #[test]
    fn a_renamed_trigger_is_followed_by_its_tab() {
        let mut node = MetadataNode::new(
            "main/triggers/t_old",
            "t_old",
            gogosql_abstractions::MetadataNodeKind::Trigger,
        );
        let body = "CREATE TRIGGER t_new AFTER INSERT ON x BEGIN SELECT 1; END";
        let sqlite = IdentifierRules::CASE_INSENSITIVE;
        let (schema, name) =
            gogosql_sql::routine_header::try_read_stored_trigger_name(sqlite, body, None)
                .expect("named");
        follow_rename(&mut node, sqlite, schema, name);
        assert_eq!(node.name, "t_new");
        assert_eq!(node.id, "main/triggers/t_new");
        // Where names match whatever their case (SQLite), another case is the same trigger.
        follow_rename(&mut node, sqlite, None, "T_NEW".into());
        assert_eq!(node.name, "t_new");
        // Where quoted names are exact (PostgreSQL), it is another one: the tab follows it, as
        // the save that renamed it decided with the same rule.
        follow_rename(&mut node, IdentifierRules::FOLD_LOWER, None, "T_NEW".into());
        assert_eq!(node.name, "T_NEW");
        assert_eq!(node.id, "main/triggers/T_NEW");
    }

    fn view_editor(provider: &str, name: &str) -> ViewEditorDocument {
        view_editor_in(provider, name, Default::default())
    }

    fn view_editor_in(
        provider: &str,
        name: &str,
        environment: ConnectionEnvironment,
    ) -> ViewEditorDocument {
        let registry = gogosql_providers::registry();
        let id = gogosql_abstractions::ProviderId::new(provider);
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "v".into(),
            provider_id: id.clone(),
            parameters: Default::default(),
            environment,
            is_read_only: false,
        };
        let session = Arc::new(Session::new(
            registry.get_required(&id).expect("provider"),
            descriptor,
        ));
        let node = MetadataNode::new(name, name, gogosql_abstractions::MetadataNodeKind::View);
        ViewEditorDocument::new(1, session, node)
    }

    #[test]
    fn a_routine_waits_for_its_signature_before_saving_again() {
        use crate::documents::test_support::{state, until_cancelled};
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let view = view_editor("postgresql", "f");
        let node = MetadataNode::new("f", "f", gogosql_abstractions::MetadataNodeKind::Function);
        let mut routine = RoutineEditorDocument::new(2, view.session.clone(), node);
        routine.loaded = true;
        routine.set_definition(Some(RoutineDefinition {
            name: "f".into(),
            ..Default::default()
        }));
        routine
            .editor
            .set_text("CREATE FUNCTION f() RETURNS int AS 'select 1'".into());
        assert!(routine.can_save());
        let (_cancelled, work) = until_cancelled();
        routine.start_reload(&state, work);
        assert_eq!(routine.save_blocked(), Some("Save_Reloading"));
    }

    #[test]
    fn a_routine_not_found_after_its_save_is_told() {
        use crate::documents::test_support::state;
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let view = view_editor("postgresql", "f");
        let node = MetadataNode::new("f", "f", gogosql_abstractions::MetadataNodeKind::Function);
        let mut routine = RoutineEditorDocument::new(2, view.session.clone(), node);
        let before = state.notifications.history().len();
        routine.start_reload(&state, |_, _| Ok(None));
        let start = std::time::Instant::now();
        while routine.reloading.is_some() && start.elapsed() < std::time::Duration::from_secs(5) {
            routine.poll_reload(&state);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(state.notifications.history().len() > before);
    }

    #[test]
    fn a_confirmed_save_runs_what_was_confirmed() {
        use crate::documents::test_support::state;
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let mut editor = view_editor_in("postgresql", "orders", ConnectionEnvironment::Production);
        editor.load("CREATE VIEW orders AS SELECT 1".into());
        editor.editor.set_text("SELECT 2".into());
        editor.request_save(&mut state);
        assert!(editor.saving.is_none(), "production asks first");
        editor.editor.set_text("SELECT 3".into());
        editor.on_action(SAVE_CONFIRMED, &mut state);
        let saving = editor.saving.as_ref().expect("the confirmed save runs");
        assert_eq!(saving.query, "SELECT 2");
        assert!(saving.script.contains("SELECT 2"), "{}", saving.script);
    }

    #[test]
    fn a_disabled_save_says_why() {
        let mut editor = view_editor("postgresql", "orders");
        editor.load("CREATE VIEW orders AS SELECT 1".into());
        assert_eq!(editor.save_blocked(), Some("Save_NoChanges"));
        editor.name = "orders2 ".into();
        assert!(editor.is_renaming());
        editor.editor.set_text("  ".into());
        assert_eq!(editor.save_blocked(), Some("Save_Empty"));
    }

    #[test]
    fn a_view_named_with_a_dot_stays_saveable() {
        let mut editor = view_editor("postgresql", "a.b");
        editor.load("CREATE VIEW \"a.b\" AS SELECT 1".into());
        assert_eq!(editor.name, "a.b");
        editor.editor.set_text("SELECT 2".into());
        assert!(editor.can_save(), "the name it already has is not refused");
        // Typing a dotted name is still refused.
        editor.name = "c.d".into();
        assert!(!editor.can_save());
    }

    #[test]
    fn a_case_only_view_rename_follows_the_engine_rule() {
        let mut pg = view_editor("postgresql", "orders");
        pg.load("CREATE VIEW orders AS SELECT 1".into());
        pg.name = "Orders".into();
        assert!(pg.is_renaming(), "quoted names are exact on PostgreSQL");
        let mut sqlite = view_editor("sqlite", "orders");
        sqlite.load("CREATE VIEW orders AS SELECT 1".into());
        sqlite.name = "Orders".into();
        assert!(
            !sqlite.is_renaming(),
            "SQLite matches names whatever their case"
        );
    }

    #[test]
    fn a_new_reload_cancels_the_previous_and_a_failed_one_is_reported() {
        use crate::documents::test_support::{raised, state, until_cancelled};
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let view = view_editor("postgresql", "f");
        let node = MetadataNode::new("f", "f", gogosql_abstractions::MetadataNodeKind::Function);
        let mut routine = RoutineEditorDocument::new(2, view.session.clone(), node);
        let (first, work) = until_cancelled();
        routine.start_reload(&state, work);
        routine.start_reload(&state, |_, _| {
            Err(gogosql_abstractions::GgsError::other("gone"))
        });
        assert!(raised(&first), "the first reload is cancelled");
        let before = state.notifications.history().len();
        let start = std::time::Instant::now();
        while routine.reloading.is_some() && start.elapsed() < std::time::Duration::from_secs(5) {
            routine.poll_reload(&state);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(routine.reloading.is_none());
        assert!(
            state.notifications.history().len() > before,
            "the failure is told to the user"
        );
    }

    #[test]
    fn spaces_around_the_view_name_are_no_rename() {
        let mut editor = view_editor("postgresql", "orders");
        editor.load("CREATE VIEW orders AS SELECT 1".into());
        editor.name = " orders ".into();
        assert!(!editor.is_renaming(), "the save trims the name");
        assert!(!editor.has_changes());
        assert!(!editor.can_save());
    }

    #[test]
    fn formatting_never_empties_the_text() {
        let dialect = gogosql_providers::all()[0].dialect();
        let formatted = super::super::source_editing::formatted;
        assert!(formatted("   ", dialect.as_ref()).is_none());
        assert!(formatted("select 1", dialect.as_ref()).is_some());
    }

    #[test]
    fn a_case_only_view_rename_is_one_rule_for_the_script_and_the_tab() {
        let parts =
            view_statement::try_parse("CREATE VIEW orders AS SELECT 1", None).expect("parsed");
        let pg = gogosql_providers::all()[1].dialect();
        let script = view_save_script(
            pg.as_ref(),
            Some(&parts),
            None,
            "orders",
            "Orders",
            "SELECT 1",
        );
        assert!(script.contains("DROP VIEW \"orders\""), "{script}");
        let sqlite = gogosql_providers::all()[0].dialect();
        let script = view_save_script(
            sqlite.as_ref(),
            Some(&parts),
            None,
            "orders",
            "Orders",
            "SELECT 1",
        );
        // Where names match whatever their case (SQLite), it is the replace: nothing is dropped
        // after the view is written (a rename would end with the DROP of the old name).
        assert!(script.trim_end().ends_with("SELECT 1;"), "{script}");
    }

    #[test]
    fn renaming_a_view_on_a_real_sqlite_file_keeps_it_under_the_new_name() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("views.db");
        let db = rusqlite::Connection::open(&path).expect("open");
        db.execute_batch("CREATE TABLE t (a INTEGER); CREATE VIEW v AS SELECT a FROM t;")
            .expect("seed");
        let dialect = gogosql_provider_sqlite::SqliteDialect::instance();
        let definition: String = db
            .query_row("SELECT sql FROM sqlite_master WHERE name = 'v'", [], |r| {
                r.get(0)
            })
            .expect("definition");
        let parts = view_statement::try_parse(&definition, None).expect("parsed");
        let script = view_save_script(
            dialect.as_ref(),
            Some(&parts),
            None,
            "v",
            "w",
            &parts.select,
        );
        db.execute_batch(&script).expect("rename script");
        let names: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'view' ORDER BY name")
            .and_then(|mut s| {
                s.query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<String>, _>>()
            })
            .expect("views");
        assert_eq!(names, vec!["w".to_string()], "{script}");
    }
}
