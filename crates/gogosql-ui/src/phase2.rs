//! Entry points of the phase-2 features. Each [`crate::commands::AppCommand`] for a designer,
//! wizard, diagram, monitor or properties dialog is routed here and answered with the document
//! or overlay that serves it (**Factory Method**, GoF: the shell asks for "the thing for this
//! command" and never names a concrete type).

use crate::commands::{AppCommand, EditorRequest, ErScope};
use crate::documents::DocumentId;
use crate::documents::table_designer::TableDesignerDocument;
use crate::i18n::t;
use crate::overlays::confirmation::Confirmation;
use crate::state::AppState;
use gogosql_abstractions::{ExportSource, MetadataNode, NotificationSeverity};
use gogosql_data::Session;
use std::sync::Arc;

/// What phase 2 can hand back to the shell: a document to open, an overlay to show, or nothing.
pub enum Phase2Outcome {
    Nothing,
    Document(Box<dyn crate::documents::Document>),
    Overlay(Box<dyn crate::overlays::Overlay>),
    /// Open a SQL editor (for example with a generated script).
    Editor(EditorRequest),
}

pub fn open_table_designer(
    _state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
    tab: crate::documents::table_designer::DesignerTab,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(TableDesignerDocument::open(
        id, session, node, tab,
    )))
}

pub fn new_table(
    _state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    schema: Option<String>,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(TableDesignerDocument::new_table(
        id, session, schema,
    )))
}

pub fn open_view_editor(
    _state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(
        crate::documents::object_editor::ViewEditorDocument::new(id, session, node),
    ))
}

/// A view is a query with a name, and there are two honest ways to write one: draw it in the
/// builder, or write the statement. The question is asked once, here.
pub fn new_view(
    state: &mut AppState,
    _id: DocumentId,
    session: Arc<Session>,
    schema: Option<String>,
) -> Phase2Outcome {
    let statement = session.dialect().write_create_view(
        schema.as_deref(),
        "new_view",
        "SELECT *
FROM table_name",
    );
    let by_hand = AppCommand::NewQuery(EditorRequest {
        session: Some(session.clone()),
        sql: Some(statement),
        title: Some(t("Editor_NewView").to_string()),
        run: false,
        path: None,
    });
    let confirmation = Confirmation::new(
        t("Explorer_NewView"),
        t("Explorer_NewViewQuestion"),
        t("Explorer_NewViewWithBuilder"),
        vec![AppCommand::OpenQueryBuilder {
            session,
            node: None,
        }],
    )
    .alternative(t("Explorer_NewViewByHand"), vec![by_hand]);
    state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
    Phase2Outcome::Nothing
}

pub fn open_routine_editor(
    _state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(
        crate::documents::object_editor::RoutineEditorDocument::new(id, session, node),
    ))
}

pub fn open_trigger_editor(
    _state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    node: MetadataNode,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(
        crate::documents::trigger_editor::TriggerEditorDocument::new(id, session, node),
    ))
}

/// Starts a new routine from a skeleton in this engine's own shape.
pub fn new_routine(
    state: &mut AppState,
    _id: DocumentId,
    session: Arc<Session>,
    schema: Option<String>,
) -> Phase2Outcome {
    let dialect = session.dialect();
    let template = |is_function: bool| {
        let name = if is_function {
            "new_function"
        } else {
            "new_procedure"
        };
        dialect.write_routine_template(schema.as_deref(), name, is_function)
    };
    let (Some(procedure), Some(function)) = (template(false), template(true)) else {
        state.notify_simple(
            NotificationSeverity::Warning,
            "Explorer_NewRoutine",
            Some("Explorer_RoutinesUnsupported"),
            &[],
        );
        return Phase2Outcome::Nothing;
    };
    let open = |sql: String| {
        vec![AppCommand::NewQuery(EditorRequest {
            session: Some(session.clone()),
            sql: Some(sql),
            title: Some(t("Editor_NewRoutine").to_string()),
            run: false,
            path: None,
        })]
    };
    let confirmation = Confirmation::new(
        t("Explorer_NewRoutine"),
        t("Explorer_NewRoutineQuestion"),
        t("Explorer_NewRoutineProcedure"),
        open(procedure),
    )
    .alternative(t("Explorer_NewRoutineFunction"), open(function));
    state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
    Phase2Outcome::Nothing
}

pub fn open_query_builder(
    state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    node: Option<MetadataNode>,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(
        crate::documents::query_builder::QueryBuilderDocument::new(state, id, session, node),
    ))
}

pub fn open_er_diagram(
    state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
    scope: ErScope,
) -> Phase2Outcome {
    Phase2Outcome::Document(Box::new(
        crate::documents::er_diagram::ErDiagramDocument::new(state, id, session, scope),
    ))
}

pub fn export_wizard(
    state: &mut AppState,
    session: Option<Arc<Session>>,
    sources: Vec<ExportSource>,
) -> Phase2Outcome {
    Phase2Outcome::Overlay(Box::new(
        crate::overlays::export_wizard::ExportWizard::with_sources(state, session, sources),
    ))
}

pub fn import_wizard(
    state: &mut AppState,
    session: Option<Arc<Session>>,
    target: Option<MetadataNode>,
) -> Phase2Outcome {
    Phase2Outcome::Overlay(Box::new(crate::overlays::import_wizard::ImportWizard::new(
        state, session, target,
    )))
}

pub fn export_history(state: &mut AppState) -> Phase2Outcome {
    Phase2Outcome::Overlay(Box::new(
        crate::overlays::transfer_history::TransferHistory::exports(state),
    ))
}

pub fn import_history(state: &mut AppState) -> Phase2Outcome {
    Phase2Outcome::Overlay(Box::new(
        crate::overlays::transfer_history::TransferHistory::imports(state),
    ))
}

pub fn generate_scripts(
    state: &mut AppState,
    session: Arc<Session>,
    scope: Option<MetadataNode>,
) -> Phase2Outcome {
    Phase2Outcome::Overlay(Box::new(
        crate::overlays::export_wizard::ExportWizard::generate_scripts(state, session, scope),
    ))
}

pub fn activity_monitor(
    state: &mut AppState,
    id: DocumentId,
    session: Arc<Session>,
) -> Phase2Outcome {
    if session.provider().activity_query().is_none() {
        state.notify_simple(
            NotificationSeverity::Information,
            "Activity_Title",
            Some("Activity_Unsupported"),
            &[],
        );
        return Phase2Outcome::Nothing;
    }
    Phase2Outcome::Document(Box::new(
        crate::documents::activity_monitor::ActivityMonitorDocument::new(id, session),
    ))
}

pub fn server_properties(
    _state: &mut AppState,
    _id: DocumentId,
    session: Arc<Session>,
) -> Phase2Outcome {
    Phase2Outcome::Overlay(Box::new(
        crate::overlays::server_properties::ServerProperties::new(session),
    ))
}
