//! The trigger editor: an existing trigger's CREATE TRIGGER, read from the database, edited in
//! a code editor and written back on Save (Ctrl+S) with the engine's own replace strategy
//! ([`gogosql_data::admin::ObjectAdmin::trigger_replace`]): CREATE OR REPLACE on Oracle, CREATE
//! OR ALTER on SQL Server, DROP and CREATE in one transaction on PostgreSQL and SQLite, DROP and
//! CREATE on MySQL. The statements are shown first in the "apply" dialog, which asks for the
//! acknowledgement a production connection needs and refuses a read-only one.
//!
//! **State** pattern (GoF): the document is loading, then editing; Save hands the statements to
//! the dialog (**Command**) and the document learns the outcome through a shared flag.

use super::source_editing::{editor_env, format_editor};
use super::{Document, DocumentId};
use crate::admin::apply_sql::ApplySql;
use crate::commands::AppCommand;
use crate::editor::code_editor::{CodeEditor, Revision};
use crate::editor::highlight::Keywords;
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::widgets::{self, AccentButton};
use egui::{Id, Margin, RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode, Notification,
    NotificationSeverity, ScriptKind,
};
use gogosql_data::Session;
use gogosql_data::admin::{Engine, TriggerReplace};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const SAVE: &str = "save";

/// The trigger's CREATE and DROP scripts as the engine writes them.
type Scripts = (Option<String>, Option<String>);

/// How Save writes the trigger on this engine, as a localization key for the hint line.
pub fn strategy_key(engine: Engine, atomic: bool) -> &'static str {
    match engine {
        Engine::Oracle => "Trigger_StrategyReplace",
        Engine::SqlServer => "Trigger_StrategyAlter",
        Engine::MySql => "Trigger_StrategyNotAtomic",
        _ if atomic => "Trigger_StrategyTransaction",
        _ => "Trigger_StrategyNotAtomic",
    }
}

pub struct TriggerEditorDocument {
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
    loading: Option<Pending<Scripts>>,
    loaded: bool,
    editor: CodeEditor,
    keywords: Keywords,
    original: String,
    drop: Option<String>,
    /// The text being saved, and the flag the apply dialog raises once it ran clean.
    saving: Option<(String, Arc<AtomicBool>)>,
    /// What the text means, worked out once per state of the buffer rather than every frame:
    /// cleared whenever the saved text, the DROP or the trigger's name change.
    derived: Option<(Revision, Derived)>,
}

/// What the editor's text means for Save.
struct Derived {
    /// The text differs from the one saved.
    changed: bool,
    /// The engine's replace statements for the text.
    replace: Option<TriggerReplace>,
}

impl TriggerEditorDocument {
    pub fn new(id: DocumentId, session: Arc<Session>, node: MetadataNode) -> Self {
        let keywords = Keywords::new(session.dialect().keywords().iter().copied());
        Self {
            id,
            session,
            node,
            loading: None,
            loaded: false,
            editor: CodeEditor::new(Id::unique(("trigger_editor", id)), String::new()),
            keywords,
            original: String::new(),
            drop: None,
            saving: None,
            derived: None,
        }
    }

    /// The definition as it stands in the editor.
    pub fn text(&self) -> &str {
        self.editor.text()
    }

    /// Replaces the whole definition, as typing it would (scripted tests, the assistant).
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.editor.replace_text_keep_caret(text.into());
    }

    /// The text as edited, written as the engine replaces the trigger.
    fn replacement(&self) -> Option<TriggerReplace> {
        self.session.provider().admin().trigger_replace(
            self.editor.text(),
            &self.node.name,
            self.drop.as_deref(),
            Some(self.session.dialect().splitter_options()),
        )
    }

    /// Works out [`Derived`] again when the buffer changed since the last time.
    fn refresh_derived(&mut self) {
        let revision = self.editor.revision();
        if self.derived.as_ref().is_some_and(|(r, _)| *r == revision) {
            return;
        }
        let derived = Derived {
            changed: self.editor.text() != self.original,
            replace: self.replacement(),
        };
        self.derived = Some((revision, derived));
    }

    /// [`Derived`] for the buffer as it is now: the cached one, or worked out on the spot when
    /// the text changed since (outside a frame, where nothing refreshed it).
    fn with_derived<R>(&self, f: impl FnOnce(&Derived) -> R) -> R {
        match &self.derived {
            Some((revision, d)) if *revision == self.editor.revision() => f(d),
            _ => f(&Derived {
                changed: self.editor.text() != self.original,
                replace: self.replacement(),
            }),
        }
    }

    fn has_changes(&self) -> bool {
        self.loaded
            && match &self.derived {
                Some((revision, d)) if *revision == self.editor.revision() => d.changed,
                _ => self.editor.text() != self.original,
            }
    }

    /// Why Save cannot run now, as a localization key: the one owner of the rule, read by the
    /// button (its disabled reason) and by Ctrl+S.
    fn save_blocked(&self) -> Option<&'static str> {
        let engine = self.session.provider().admin().engine();
        if matches!(engine, Engine::DuckDb | Engine::Generic) {
            Some("Trigger_NotSupported")
        } else if self.saving.is_some() {
            Some("Save_Running")
        } else if !self.loaded {
            Some("Metadata_Loading")
        } else if !self.has_changes() {
            Some("Save_NoChanges")
        } else if !self.with_derived(|d| d.replace.is_some()) {
            Some("Trigger_CannotWrite")
        } else {
            None
        }
    }

    fn request_save(&mut self, state: &mut AppState) {
        if self.save_blocked().is_some() {
            return;
        }
        let Some(replace) = self.with_derived(|d| d.replace.clone()) else {
            return;
        };
        let engine = self.session.provider().admin().engine();
        let dialect = self.session.dialect();
        let separator = dialect.script_separator();
        let shown = replace.statements.join(&separator);
        let flag = Arc::new(AtomicBool::new(false));
        state.send(
            ApplySql::new(
                self.session.clone(),
                tf("Trigger_SaveTitle", &[&self.node.name]),
                String::new(),
            )
            .statements(shown, replace.statements.clone())
            .atomic(replace.atomic)
            .message(t(strategy_key(engine, replace.atomic)))
            .signal(flag.clone())
            .boxed(),
        );
        self.saving = Some((self.editor.text().to_string(), flag));
    }

    /// Once the dialog ran the statements, what was saved is what the database holds.
    fn poll_saved(&mut self, state: &mut AppState) {
        let Some((text, flag)) = &self.saving else {
            return;
        };
        if flag.load(Ordering::Acquire) {
            self.original = text.clone();
            self.saving = None;
            self.derived = None;
            state.notify(
                Notification::new("Trigger_SavedTitle", NotificationSeverity::Success)
                    .message("Trigger_Saved", &[&self.node.name])
                    .dismiss_after(Duration::from_secs(4)),
            );
            state.send(AppCommand::InvalidateExplorer {
                session_id: self.session.id(),
            });
            // A body that names another trigger renamed it: the tab, the reload and the next
            // DROP follow the new one.
            let rules = self.session.dialect().identifier_rules();
            if let Some((schema, name)) = gogosql_sql::routine_header::try_read_stored_trigger_name(
                rules,
                &self.original,
                Some(self.session.dialect().splitter_options()),
            ) {
                super::object_editor::follow_rename(&mut self.node, rules, schema, name);
            }
            // The DROP of the trigger as it now is (a rename changes it).
            self.loaded = false;
            self.drop = None;
        } else if Arc::strong_count(flag) == 1 {
            // The dialog was closed without running, or the run failed: editing goes on.
            self.saving = None;
        }
    }

    fn start_loading(&mut self, state: &AppState) {
        let session = self.session.clone();
        let node = self.node.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.loading = Some(state.spawn(descriptor, move |_, _| {
            let create = session.script(&node, ScriptKind::Create)?;
            let drop = session.script(&node, ScriptKind::Drop)?;
            Ok((create, drop))
        }));
    }

    fn format(&mut self) {
        format_editor(&mut self.editor, self.session.dialect().as_ref());
    }
}

impl Document for TriggerEditorDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn snapshot(&self) -> Option<super::snapshot::DocumentSnapshot> {
        Some(super::snapshot::DocumentSnapshot::TriggerEditor {
            connection_id: super::connection_id(&self.session),
            database: super::database_of(&self.session),
            node: self.node.clone(),
        })
    }

    fn title(&self) -> String {
        tf("Trigger_Title", &[&self.node.name])
    }

    fn hash_title(&self, h: &mut dyn std::hash::Hasher) {
        h.write(self.node.name.as_bytes());
    }

    fn icon(&self) -> &'static str {
        icons::TRIGGER
    }

    fn has_unsaved_work(&self) -> bool {
        self.has_changes()
    }

    fn save_work(&mut self, state: &mut AppState) -> bool {
        self.request_save(state);
        self.is_saving()
    }

    fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    fn poll_save(&mut self, state: &mut AppState) {
        self.poll_saved(state);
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
        if action == SAVE {
            self.request_save(state);
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if !self.loaded && self.loading.is_none() {
            self.start_loading(state);
        }
        if let Some(result) = take_finished(&mut self.loading) {
            self.loaded = true;
            match result {
                Ok((create, drop)) => {
                    // A reload after a save keeps what is being typed.
                    // An empty script never replaces the text shown.
                    if let Some(text) = create.filter(|c| !c.trim().is_empty())
                        && (self.original.is_empty() || self.editor.text() == self.original)
                    {
                        self.editor.set_text(text.clone());
                        self.original = text;
                    }
                    self.drop = drop;
                    self.derived = None;
                }
                Err(error) => {
                    if !error.is_cancelled() {
                        state.report(&error, "Error_MetadataLoadFailed");
                    }
                }
            }
        }
        if self.loading.is_some() && self.original.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            widgets::placeholder(ui, t("Metadata_Loading"));
            return;
        }
        self.poll_saved(state);
        if self.saving.is_some() || self.loading.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let engine = self.session.provider().admin().engine();
        self.refresh_derived();
        let atomic = self.with_derived(|d| d.replace.as_ref().is_some_and(|r| r.atomic));
        let supported = !matches!(engine, Engine::DuckDb | Engine::Generic);
        let mut save = false;
        let mut format = false;
        widgets::toolbar(ui, |ui| {
            ui.label(RichText::new(icons::TRIGGER).color(p.ink_muted));
            super::object_editor::schema_prefix(ui, self.node.schema_name.as_deref(), p.ink_muted);
            ui.label(RichText::new(&self.node.name).strong());
            if self.has_changes() {
                widgets::soft_badge(ui, t("Trigger_Modified"), p.warning);
            }
            widgets::toolbar_separator(ui);
            if widgets::button_enabled(
                ui,
                !self.editor.text().trim().is_empty(),
                Some(icons::FORMAT),
                t("View_Format"),
            )
            .clicked()
            {
                format = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let blocked = self.save_blocked();
                let button = ui
                    .add(
                        AccentButton::new(t("Trigger_Save"))
                            .icon(icons::SAVE)
                            .enabled(blocked.is_none()),
                    )
                    .on_disabled_hover_text(blocked.map(t).unwrap_or_default());
                let button = if blocked.is_none() {
                    button.on_hover_text(crate::gestures::text(&crate::gestures::effective(
                        &crate::gestures::SAVE_FILE,
                    )))
                } else {
                    button
                };
                if button.clicked() {
                    save = true;
                }
                if self.saving.is_some() {
                    widgets::indeterminate_bar(ui, 80.0, 4.0);
                }
            });
        });
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                if supported {
                    let atomic = atomic || matches!(engine, Engine::PostgreSql | Engine::Sqlite);
                    widgets::hint(ui, t(strategy_key(engine, atomic)));
                } else {
                    ui.label(RichText::new(t("Trigger_NotSupported")).color(p.danger));
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_engine_with_triggers_names_its_strategy() {
        assert_eq!(
            strategy_key(Engine::PostgreSql, true),
            "Trigger_StrategyTransaction"
        );
        assert_eq!(
            strategy_key(Engine::Oracle, false),
            "Trigger_StrategyReplace"
        );
        assert_eq!(
            strategy_key(Engine::SqlServer, false),
            "Trigger_StrategyAlter"
        );
        assert_eq!(
            strategy_key(Engine::MySql, false),
            "Trigger_StrategyNotAtomic"
        );
    }

    fn editor(provider: &str) -> TriggerEditorDocument {
        let id = gogosql_abstractions::ProviderId::new(provider);
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "t".into(),
            provider_id: id.clone(),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let session = Arc::new(Session::new(
            gogosql_providers::registry()
                .get_required(&id)
                .expect("provider"),
            descriptor,
        ));
        let node = MetadataNode::new("tr", "tr", gogosql_abstractions::MetadataNodeKind::Trigger);
        TriggerEditorDocument::new(1, session, node)
    }

    /// A disabled Save always says why, in the order the user meets the reasons.
    #[test]
    fn a_disabled_save_says_why() {
        assert_eq!(
            editor("duckdb").save_blocked(),
            Some("Trigger_NotSupported")
        );
        let mut doc = editor("postgresql");
        assert_eq!(doc.save_blocked(), Some("Metadata_Loading"));
        doc.loaded = true;
        assert_eq!(doc.save_blocked(), Some("Save_NoChanges"));
        doc.set_text("CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();");
        // DROP and CREATE: without the trigger's DROP read, nothing can be written.
        assert_eq!(doc.save_blocked(), Some("Trigger_CannotWrite"));
        doc.drop = Some("DROP TRIGGER tr ON t;".into());
        doc.derived = None;
        assert_eq!(doc.save_blocked(), None);
    }
}
