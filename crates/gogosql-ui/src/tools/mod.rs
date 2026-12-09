//! The tool panels of the dock. Each tool keeps its own view state here; everything shared lives
//! in [`AppState`].

pub mod activity;
pub mod assistant;
pub mod bookmarks;
pub mod cart;
pub mod connections;
pub mod explorer;
pub mod folders;
pub mod history;
pub mod name_pattern;
pub mod pg_listen;
pub mod properties;
pub mod sessions;

use crate::docking::ToolKind;
use crate::state::AppState;
use egui::Ui;

#[derive(Default)]
pub struct Tools {
    pub explorer: explorer::ExplorerTool,
    pub connections: connections::ConnectionsTool,
    pub properties: properties::PropertiesTool,
    pub messages: activity::MessagesTool,
    pub task_center: activity::TaskCenterTool,
    pub history: history::HistoryTool,
    pub bookmarks: bookmarks::BookmarksTool,
    pub assistant: assistant::AssistantTool,
    pub pg_listen: pg_listen::PgListenTool,
    pub cart: cart::CartTool,
    pub sessions: sessions::SessionsTool,
    /// The notification tool was drawn this frame (its entries count as seen).
    pub notifications_visible: bool,
}

impl Tools {
    pub fn ui(&mut self, kind: ToolKind, ui: &mut Ui, state: &mut AppState) {
        match kind {
            ToolKind::Explorer => self.explorer.ui(ui, state),
            ToolKind::Connections => self.connections.ui(ui, state),
            ToolKind::Properties => self.properties.ui(ui, state),
            ToolKind::TaskCenter => self.task_center.ui(ui, state),
            ToolKind::Notifications => {
                self.notifications_visible = true;
                activity::notifications(ui, state);
            }
            ToolKind::Messages => self.messages.ui(ui, state),
            ToolKind::QueryHistory => self.history.ui(ui, state),
            ToolKind::Bookmarks => self.bookmarks.ui(ui, state),
            ToolKind::Assistant => self.assistant.ui(ui, state),
            ToolKind::PgListen => self.pg_listen.ui(ui, state),
            ToolKind::Cart => self.cart.ui(ui, state),
            ToolKind::Sessions => self.sessions.ui(ui, state),
        }
    }

    /// A session closed: whatever the tools held for it goes.
    pub fn session_closed(&mut self, session_id: uuid::Uuid) {
        self.explorer.forget(session_id);
        self.properties.forget(session_id);
    }
}
