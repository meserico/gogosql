//! The Connections tool: saved connections with their environment and
//! read-only badges, which of them are open, and connect / disconnect / edit / duplicate /
//! forget; open sessions that were never saved are listed too.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::tools::folders::{
    DraggedConnection, FolderPath, FolderTree, Item, drop_target, folder_row, folder_row_actions,
};
use crate::widgets::{self, IconButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{Align, Layout, RichText, Ui, Vec2};
use gogosql_abstractions::ConnectionDescriptor;

#[derive(Default)]
pub struct ConnectionsTool {
    selected: Option<uuid::Uuid>,
    filter: String,
    /// The saved connections grouped by folder and filtered, rebuilt only when the list or the
    /// filter changes (never per frame).
    view: Option<SavedView>,
}

/// A saved connection as the panel lists it: its index in the saved list and its open session.
type SavedRow = (usize, Option<std::sync::Arc<gogosql_data::Session>>);

/// The saved list as the panel shows it: the filtered rows (indices into `source`, each with
/// its open session looked up once), their folder tree and its visible lines, rebuilt only when
/// the list, the filter, the sessions or the folders change (never per row per frame).
struct SavedView {
    source: std::sync::Arc<Vec<ConnectionDescriptor>>,
    filter: String,
    folders_rev: u64,
    rows: Vec<SavedRow>,
    paths: Vec<FolderPath>,
    tree: FolderTree,
    items: Vec<Item>,
    /// The sessions the list was built with, and the open ones that are not saved.
    sessions: crate::state::SessionsKey,
    unsaved: Vec<std::sync::Arc<gogosql_data::Session>>,
}

impl SavedView {
    fn is_for(
        &self,
        source: &std::sync::Arc<Vec<ConnectionDescriptor>>,
        filter: &str,
        state: &AppState,
    ) -> bool {
        std::sync::Arc::ptr_eq(&self.source, source)
            && self.filter == filter
            && self.sessions == state.sessions_key()
            && self.folders_rev == state.connection_folders.rev
    }

    fn build(
        source: std::sync::Arc<Vec<ConnectionDescriptor>>,
        filter: &str,
        state: &AppState,
    ) -> Self {
        let sessions = state.sessions();
        let unsaved = sessions
            .iter()
            .filter(|s| !source.iter().any(|d| d.id == s.descriptor().id))
            .cloned()
            .collect();
        let needle = filter.trim().to_lowercase();
        let mut rows = Vec::new();
        let mut paths = Vec::new();
        for (i, d) in source.iter().enumerate() {
            if needle.is_empty() || d.display_name.to_lowercase().contains(&needle) {
                let open = sessions.iter().find(|s| s.descriptor().id == d.id).cloned();
                rows.push((i, open));
                paths.push(gogosql_abstractions::connection_options::connection_folder(
                    d,
                ));
            }
        }
        // While filtering, only the folders holding a match show, all of them open.
        let folders = &state.connection_folders;
        let tree = FolderTree::build(
            if needle.is_empty() {
                &folders.user
            } else {
                &[]
            },
            paths.iter().enumerate().map(|(i, p)| (i, p.as_slice())),
        );
        let items = tree.flatten(|p| needle.is_empty() && folders.is_collapsed(p));
        Self {
            source,
            filter: filter.to_string(),
            folders_rev: folders.rev,
            rows,
            paths,
            tree,
            items,
            sessions: state.sessions_key(),
            unsaved,
        }
    }
}

/// The "New query on this folder" entry of a connection folder's menu: the query on several
/// servers with the folder's connections preselected (disabled on an empty folder).
pub(crate) fn folder_query_entry(
    ui: &mut Ui,
    state: &mut AppState,
    connections: &[&ConnectionDescriptor],
) {
    let response = ui.add_enabled(
        !connections.is_empty(),
        egui::Button::new(format!(
            "{}  {}",
            crate::icons::MONITOR,
            t("Connections_FolderQuery")
        )),
    );
    if response.clicked() {
        ui.close();
        let owned: Vec<ConnectionDescriptor> = connections.iter().map(|d| (*d).clone()).collect();
        let (dialog, connect) = crate::admin::multi_query::MultiQuery::for_folder(state, &owned);
        for command in connect {
            state.send(command);
        }
        state.send(crate::commands::AppCommand::ShowOverlay(Box::new(dialog)));
    }
}

impl ConnectionsTool {
    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        widgets::toolbar(ui, |ui| {
            if ui
                .add(IconButton::new(
                    icons::DATABASE_ADD,
                    t("Menu_Database_NewConnection"),
                ))
                .clicked()
            {
                state.send(AppCommand::NewConnection);
            }
            if ui
                .add(IconButton::new(icons::REFRESH, t("Metadata_Refresh")))
                .clicked()
            {
                state.send(AppCommand::ReloadSavedConnections);
            }
            if ui
                .add(IconButton::new(
                    egui_phosphor::regular::DOWNLOAD_SIMPLE,
                    t("Connections_Import"),
                ))
                .clicked()
            {
                state.send(wb(W::ImportConnections));
            }
            if ui
                .add(IconButton::new(
                    egui_phosphor::regular::UPLOAD_SIMPLE,
                    t("Connections_Export"),
                ))
                .clicked()
            {
                state.send(wb(W::ExportConnections));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                widgets::search_field(
                    ui,
                    &mut self.filter,
                    t("Connections_Filter"),
                    ui.available_width().min(200.0),
                );
            });
        });

        let all = state.saved_connections.clone();
        if !self
            .view
            .as_ref()
            .is_some_and(|v| v.is_for(&all, &self.filter, state))
        {
            self.view = Some(SavedView::build(all.clone(), &self.filter, state));
        }
        let view = self
            .view
            .take()
            .unwrap_or_else(|| SavedView::build(all.clone(), "", state));
        let any_saved = !view.items.is_empty();
        let unsaved = &view.unsaved;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(6, 6))
                    .show(ui, |ui| {
                        if !any_saved && unsaved.is_empty() {
                            ui.add_space(20.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(icons::DATABASE).size(28.0).color(p.ink_muted),
                                );
                                ui.label(RichText::new(t("Connections_Empty")).color(p.ink_muted));
                                ui.add_space(8.0);
                                if ui
                                    .add(
                                        widgets::AccentButton::new(t(
                                            "Menu_Database_NewConnection",
                                        ))
                                        .icon(icons::DATABASE_ADD),
                                    )
                                    .clicked()
                                {
                                    state.send(AppCommand::NewConnection);
                                }
                            });
                            return;
                        }
                        if !unsaved.is_empty() {
                            ui.label(
                                RichText::new(t("Connections_Open"))
                                    .size(11.5)
                                    .family(theme::semibold_family())
                                    .color(p.ink_muted),
                            );
                            for session in unsaved {
                                self.row(
                                    ui,
                                    state,
                                    session.descriptor(),
                                    Some(session.clone()),
                                    None,
                                );
                            }
                            ui.add_space(8.0);
                        }
                        if any_saved {
                            // Dropping a connection on this heading takes it out of its folder.
                            let saved_header = ui.label(
                                RichText::new(t("Connection_Saved"))
                                    .size(11.5)
                                    .family(theme::semibold_family())
                                    .color(p.ink_muted),
                            );
                            drop_target(ui, &saved_header, state, &[]);
                            for item in &view.items {
                                match *item {
                                    Item::Folder { node, depth } => {
                                        let node = &view.tree.nodes[node];
                                        let open =
                                            !state.connection_folders.is_collapsed(&node.path)
                                                || !view.filter.trim().is_empty();
                                        let r = folder_row(ui, node, depth, open);
                                        folder_row_actions(ui, &r, state, &node.path);
                                    }
                                    Item::Row { row, depth } => {
                                        let (i, session) = &view.rows[row];
                                        ui.horizontal(|ui| {
                                            ui.add_space(depth as f32 * 16.0);
                                            ui.vertical(|ui| {
                                                self.row(
                                                    ui,
                                                    state,
                                                    &all[*i],
                                                    session.clone(),
                                                    Some(&view.paths[row]),
                                                );
                                            });
                                        });
                                    }
                                }
                            }
                        }
                    });
            });
        self.view = Some(view);
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        state: &mut AppState,
        descriptor: &ConnectionDescriptor,
        session: Option<std::sync::Arc<gogosql_data::Session>>,
        // The folder of a saved connection; `None` for an open session that was never saved.
        folder: Option<&[String]>,
    ) {
        let saved = folder.is_some();
        let p = Palette::of(ui.ctx());
        let selected = self.selected == Some(descriptor.id);
        let provider_name = state
            .registry
            .find(&descriptor.provider_id)
            .map(|pr| t(pr.display_name_key()))
            .unwrap_or_default();
        // Looked up when the list was built, not per frame.
        let open = session.is_some();
        let mut connect = false;
        // Saved rows can be dragged onto a folder (or another row of it); the menu's "Move to
        // folder" stays for the keyboard.
        let sense = if saved {
            egui::Sense::click_and_drag()
        } else {
            egui::Sense::click()
        };
        let name = crate::workspace::connection_name(descriptor);
        let response = widgets::list_row_sensing(ui, selected, 44.0, sense, &name, |ui| {
            let env = p.environment(descriptor.environment);
            // A status dot: green when open, the environment colour otherwise.
            let (dot, _) = ui.allocate_exact_size(Vec2::new(12.0, 12.0), egui::Sense::hover());
            ui.painter().circle_filled(
                dot.center(),
                5.0,
                if open {
                    p.success
                } else {
                    env.gamma_multiply(0.5)
                },
            );
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.horizontal(|ui| {
                    // The user's colour is a band before the name, never the name's colour; it is
                    // dropped in high contrast, where it could be unreadable.
                    if !crate::workspace::prefs::high_contrast()
                        && let Some(rgb) =
                            gogosql_abstractions::connection_options::connection_color(descriptor)
                    {
                        ui.label(
                            RichText::new("\u{258D}")
                                .font(egui::FontId::monospace(13.0))
                                .color(crate::theme::rgb(rgb)),
                        );
                    }
                    ui.label(RichText::new(name.as_str()).family(theme::semibold_family()));
                    widgets::soft_badge(ui, t(descriptor.environment.key()), env);
                    if descriptor.is_read_only {
                        widgets::soft_badge(
                            ui,
                            &format!("{} {}", icons::LOCK, t("Connection_ReadOnlyBadge")),
                            p.warning,
                        );
                    }
                });
                let detail = session
                    .as_ref()
                    .and_then(|s| s.server_info())
                    .map(|i| format!("{} {}", i.product_name, i.server_version))
                    .unwrap_or_else(|| provider_name.to_string());
                ui.label(RichText::new(detail).size(11.5).color(p.ink_muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let menu = ui.menu_button(RichText::new(icons::MORE).size(15.0), |ui| {
                    connection_menu(ui, state, descriptor, session.as_ref(), saved);
                });
                // An icon-only button: the glyph is not a name.
                widgets::accessible_name(&menu.response, || {
                    tf(
                        "Connections_ActionsOf",
                        &[&crate::workspace::connection_name(descriptor)],
                    )
                });
                if open {
                    if ui
                        .add(IconButton::new(
                            icons::DISCONNECT,
                            t("Connection_Disconnect"),
                        ))
                        .clicked()
                        && let Some(s) = &session
                    {
                        state.send(AppCommand::Disconnect(s.id()));
                    }
                } else if ui
                    .add(IconButton::new(icons::CONNECT, t("Connection_Connect")))
                    .clicked()
                {
                    connect = true;
                }
            });
        });
        if let Some(folder) = folder {
            response.dnd_set_drag_payload(DraggedConnection(descriptor.id));
            if response.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
            drop_target(ui, &response, state, folder);
        }
        // Explorer tables dropped on another connection open the transfer to it.
        crate::admin::transfer::table_drop_target(
            ui,
            &response,
            state,
            crate::admin::transfer::DropTarget {
                descriptor,
                session: session.as_ref(),
                schema: None,
            },
        );
        if response.clicked() {
            self.selected = Some(descriptor.id);
            if let Some(s) = &session {
                state.explorer_session = Some(s.id());
            }
        }
        if response.double_clicked() && !open {
            connect = true;
        }
        if connect {
            state.send(AppCommand::Connect(descriptor.clone()));
        }
    }
}

/// The actions of a connection (connect or disconnect, new query, folder, edit, duplicate,
/// forget), shared by the Connections tool and every explorer layout that lists connections.
pub fn connection_menu(
    ui: &mut Ui,
    state: &mut AppState,
    descriptor: &ConnectionDescriptor,
    session: Option<&std::sync::Arc<gogosql_data::Session>>,
    saved: bool,
) {
    let p = Palette::of(ui.ctx());
    let open = session.is_some();
    if open {
        if ui
            .button(format!("{}  {}", icons::NEW_QUERY, t("Menu_File_NewQuery")))
            .clicked()
        {
            state.send(AppCommand::NewQuery(EditorRequest {
                session: session.cloned(),
                ..Default::default()
            }));
            ui.close();
        }
        if ui
            .button(format!(
                "{}  {}",
                icons::DISCONNECT,
                t("Connection_Disconnect")
            ))
            .clicked()
            && let Some(s) = session
        {
            state.send(AppCommand::Disconnect(s.id()));
            ui.close();
        }
        // The engine's own commands (LISTEN/NOTIFY, Query Store…), only where it has them.
        if let Some(s) = session
            && let Some(command) = crate::engine_commands::connection_items(ui, s)
        {
            state.send(command);
        }
    } else if ui
        .button(format!("{}  {}", icons::CONNECT, t("Connection_Connect")))
        .clicked()
    {
        state.send(AppCommand::Connect(descriptor.clone()));
        ui.close();
    }
    if saved {
        ui.separator();
        if ui.button(t("Connection_CopyUrl")).clicked() {
            state.send(wb(W::CopyConnectionUrl(descriptor.id)));
            ui.close();
        }
        ui.menu_button(t("Connection_MoveToFolder"), |ui| {
            crate::tools::folders::move_to_folder_menu(ui, state, descriptor);
        });
        ui.separator();
        if ui
            .button(format!("{}  {}", icons::EDIT, t("Connection_Edit")))
            .clicked()
        {
            state.send(AppCommand::EditConnection(descriptor.id));
            ui.close();
        }
        if ui
            .button(format!(
                "{}  {}",
                icons::DUPLICATE,
                t("Connection_Duplicate")
            ))
            .clicked()
        {
            state.send(AppCommand::DuplicateConnection(descriptor.id));
            ui.close();
        }
        ui.separator();
        if ui
            .button(
                RichText::new(format!("{}  {}", icons::DELETE, t("Connection_Forget")))
                    .color(p.danger),
            )
            .clicked()
        {
            state.send(AppCommand::DeleteConnection(descriptor.id));
            ui.close();
        }
    }
}
