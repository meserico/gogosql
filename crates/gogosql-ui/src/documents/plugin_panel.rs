//! A plugin's dialog docked as a document tab (`"placement": "panel"`, see
//! `docs/development/plugin-api.md`).
//!
//! **Proxy** (GoF): the document holds only the plugin's id and stands in for the panel kept by
//! the plugin runtime (`workspace::plugins`), which the plugin's worker updates through
//! `ui_show`. The tab can be docked anywhere, stays open after the plugin answers or finishes,
//! and closing it answers a waiting plugin "closed".

use super::{Document, DocumentId};
use crate::i18n::t;
use crate::state::AppState;
use crate::workspace::plugins;

pub struct PluginPanelDocument {
    id: DocumentId,
    plugin: String,
}

impl PluginPanelDocument {
    pub fn new(id: DocumentId, plugin: String) -> Self {
        Self { id, plugin }
    }

    /// The plugin whose panel this is.
    pub fn plugin(&self) -> &str {
        &self.plugin
    }
}

impl Document for PluginPanelDocument {
    fn id(&self) -> DocumentId {
        self.id
    }

    fn title(&self) -> String {
        plugins::panel_title(&self.plugin).unwrap_or_else(|| t("Plugins_Title").to_string())
    }

    fn icon(&self) -> &'static str {
        egui_phosphor::regular::PUZZLE_PIECE
    }

    fn ui(&mut self, ui: &mut egui::Ui, _state: &mut AppState) {
        egui::ScrollArea::vertical()
            .id_salt(("plugin_panel", self.id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !plugins::panel_ui(ui, &self.plugin) {
                    ui.weak(t("Plugins_PanelGone"));
                }
            });
    }

    fn on_close(&mut self, _state: &mut AppState) {
        plugins::close_panel(&self.plugin);
    }
}
