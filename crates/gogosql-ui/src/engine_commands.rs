//! The commands that belong to some engines only. They never appear in the main menus: the
//! object explorer offers them on the connection it acts on, the SQL editor on its own menu,
//! and the command palette for the active connection, each only where [`EngineCommand::applies`]
//! says the engine supports them. This is the one place that decides it.

use crate::commands::AppCommand;
use crate::icons;
use crate::workbench::{self, EditorOp, Engine, StudioCommand};
use gogosql_data::Session;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineCommand {
    /// PostgreSQL's LISTEN/NOTIFY panel, bound to the connection.
    ListenNotify,
    /// SQL Server's Query Store.
    QueryStore,
    /// "Add database…": further databases of the server in the connection's explorer tree
    /// (engines whose explorer lists databases: SQL Server).
    AddDatabase,
    /// SQLCMD mode of the SQL editor (SQL Server).
    Sqlcmd,
    /// Explain analyze of the SQL editor: engines whose plan reader runs the statement.
    ExplainAnalyze,
}

impl EngineCommand {
    /// Commands acting on a connection: the explorer's connection and database menus.
    pub const CONNECTION: [Self; 3] = [Self::ListenNotify, Self::QueryStore, Self::AddDatabase];
    /// Commands acting on the SQL editor: its own menu.
    pub const EDITOR: [Self; 2] = [Self::Sqlcmd, Self::ExplainAnalyze];
    pub const ALL: [Self; 5] = [
        Self::ListenNotify,
        Self::QueryStore,
        Self::AddDatabase,
        Self::Sqlcmd,
        Self::ExplainAnalyze,
    ];

    /// Whether the engine of `session` supports the command.
    pub fn applies(self, session: &Session) -> bool {
        match self {
            Self::ListenNotify => workbench::engine_of(session) == Engine::PostgreSql,
            Self::QueryStore | Self::Sqlcmd => workbench::engine_of(session) == Engine::SqlServer,
            Self::ExplainAnalyze => session.can_analyze(),
            Self::AddDatabase => session.lists_databases(),
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::ListenNotify => "PgListen_Title",
            Self::QueryStore => "QueryStore_Title",
            Self::AddDatabase => "Explorer_TreeDatabases",
            Self::Sqlcmd => "Editor_Sqlcmd",
            Self::ExplainAnalyze => "Plan_ExplainAnalyze",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::ListenNotify => egui_phosphor::regular::BROADCAST,
            Self::QueryStore => egui_phosphor::regular::VAULT,
            Self::AddDatabase => icons::DATABASE_ADD,
            Self::Sqlcmd => icons::TERMINAL,
            Self::ExplainAnalyze => icons::EXPLAIN,
        }
    }

    /// The command acting on `session` (editor commands act on the editor in front).
    pub fn command(self, session: &Arc<Session>) -> AppCommand {
        match self {
            Self::ListenNotify => AppCommand::ListenNotify(session.clone()),
            Self::QueryStore => workbench::cmd(StudioCommand::OpenQueryStore(session.id())),
            Self::AddDatabase => crate::overlays::tree_databases::TreeDatabases::command(session),
            Self::Sqlcmd => workbench::op(EditorOp::ToggleSqlcmd),
            Self::ExplainAnalyze => {
                workbench::op(EditorOp::ExplainWith(workbench::prefs::analyze_options()))
            }
        }
    }
}

/// The connection commands `session`'s engine supports, as menu entries; `None` when closed.
pub fn connection_items(ui: &mut egui::Ui, session: &Arc<Session>) -> Option<AppCommand> {
    let mut chosen = None;
    let supported: Vec<_> = EngineCommand::CONNECTION
        .into_iter()
        .filter(|c| session.is_open() && c.applies(session))
        .collect();
    if supported.is_empty() {
        return None;
    }
    ui.separator();
    for c in supported {
        if ui
            .button(format!("{}  {}", c.icon(), crate::i18n::t(c.label_key())))
            .clicked()
        {
            chosen = Some(c.command(session));
            ui.close();
        }
    }
    chosen
}
