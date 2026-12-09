//! The Connections tool: saved connections with their environment and
//! read-only badges, which of them are open, and connect / disconnect / edit / duplicate /
//! forget; open sessions that were never saved are listed too.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, IconButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{Align, Layout, RichText, Ui, Vec2};
use gogosql_abstractions::ConnectionDescriptor;

#[derive(Default)]
pub struct ConnectionsTool {
    selected: Option<uuid::Uuid>,
    filter: String,
    /// The folder typed in a row's "Move to folder" field, for the connection it belongs to.
    folder_edit: FolderEdit,
    /// A folder being renamed: (old path, new name).
    renaming: Option<(String, String)>,
    /// The saved connections grouped by folder and filtered, rebuilt only when the list or the
    /// filter changes (never per frame).
    view: Option<SavedView>,
}

/// The "Move to folder" field's text and the connection it was typed for: the text belongs to
/// one connection, so opening another connection's menu starts from that one's folder.
pub(crate) type FolderEdit = Option<(uuid::Uuid, String)>;

/// A saved connection as the panel lists it: its index in the saved list and its open session.
type SavedRow = (usize, Option<std::sync::Arc<gogosql_data::Session>>);

/// The saved list as the panel shows it: indices into `source`, by folder, each with its open
/// session looked up once per change of the list or the sessions (never per row per frame).
struct SavedView {
    source: std::sync::Arc<Vec<ConnectionDescriptor>>,
    filter: String,
    folders: Vec<(String, Vec<SavedRow>)>,
    /// The sessions the list was built with, and the open ones that are not saved.
    sessions: crate::state::SessionsKey,
    unsaved: Vec<std::sync::Arc<gogosql_data::Session>>,
}

impl SavedView {
    fn is_for(
        &self,
        source: &std::sync::Arc<Vec<ConnectionDescriptor>>,
        filter: &str,
        sessions: crate::state::SessionsKey,
    ) -> bool {
        std::sync::Arc::ptr_eq(&self.source, source)
            && self.filter == filter
            && self.sessions == sessions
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
        let mut map: std::collections::BTreeMap<String, Vec<SavedRow>> = Default::default();
        for (i, d) in source.iter().enumerate() {
            if needle.is_empty() || d.display_name.to_lowercase().contains(&needle) {
                let folder =
                    gogosql_abstractions::connection_options::connection_folder(d).join("/");
                let open = sessions.iter().find(|s| s.descriptor().id == d.id).cloned();
                map.entry(folder).or_default().push((i, open));
            }
        }
        Self {
            source,
            filter: filter.to_string(),
            folders: map.into_iter().collect(),
            sessions: state.sessions_key(),
            unsaved,
        }
    }
}

/// The drag-and-drop payload of a saved connection row.
pub(crate) struct DraggedConnection(pub(crate) uuid::Uuid);

/// Drops a dragged connection on `response` into `folder`, highlighting the target while hovered.
pub(crate) fn drop_target(ui: &Ui, response: &egui::Response, state: &mut AppState, folder: &str) {
    // Releasing takes the payload whatever its type: only a connection's is taken here, so a
    // table dragged from the explorer reaches the transfer drop target.
    if response.dnd_hover_payload::<DraggedConnection>().is_none() {
        return;
    }
    let p = Palette::of(ui.ctx());
    ui.painter().rect_stroke(
        response.rect.expand(1.0),
        4.0,
        egui::Stroke::new(2.0, p.accent),
        egui::StrokeKind::Outside,
    );
    if let Some(dragged) = response.dnd_release_payload::<DraggedConnection>() {
        let already = state
            .saved_connections
            .iter()
            .find(|d| d.id == dragged.0)
            .is_some_and(|d| {
                gogosql_abstractions::connection_options::connection_folder(d).join("/") == folder
            });
        if !already {
            state.send(wb(W::MoveConnection {
                id: dragged.0,
                folder: folder.to_string(),
            }));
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

/// The new path of folder `path` when folder `from` is renamed to `to`: the folder itself and
/// every folder below it move (`from` → `to`, `from/sub` → `to/sub`); `None` for any other.
/// The one rule for connections and for the explorer's empty user folders alike.
pub(crate) fn renamed_folder(path: &str, from: &str, to: &str) -> Option<String> {
    let rest = path.strip_prefix(from)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    Some(format!("{to}{rest}").trim_matches('/').to_string())
}

#[cfg(test)]
mod folder_tests {
    use super::renamed_folder;

    #[test]
    fn a_rename_moves_the_folder_and_what_is_below_it_only() {
        assert_eq!(renamed_folder("a", "a", "b").as_deref(), Some("b"));
        assert_eq!(renamed_folder("a/sub", "a", "b").as_deref(), Some("b/sub"));
        assert_eq!(
            renamed_folder("a/x/y", "a", "b/c").as_deref(),
            Some("b/c/x/y")
        );
        assert_eq!(renamed_folder("ab", "a", "b"), None);
        assert_eq!(renamed_folder("other", "a", "b"), None);
    }
}

/// The "Rename folder" field of a folder's context menu. The text being edited belongs to one
/// folder: opening another folder's menu starts over from that folder's name. Returns
/// `(from, to)` when OK was pressed.
pub(crate) fn rename_folder_entry(
    ui: &mut Ui,
    renaming: &mut Option<(String, String)>,
    folder: &str,
) -> Option<(String, String)> {
    if renaming.as_ref().is_none_or(|(of, _)| of != folder) {
        *renaming = Some((folder.to_string(), folder.to_string()));
    }
    ui.label(t("Connections_RenameFolder"));
    if let Some(editing) = renaming.as_mut() {
        crate::widgets::name_field(
            ui.text_edit_singleline(&mut editing.1),
            t("Connections_RenameFolder"),
        );
    }
    if ui.button(t("Common_Ok")).clicked() {
        ui.close();
        return renaming.take();
    }
    None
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
            .is_some_and(|v| v.is_for(&all, &self.filter, state.sessions_key()))
        {
            self.view = Some(SavedView::build(all.clone(), &self.filter, state));
        }
        let view = self
            .view
            .take()
            .unwrap_or_else(|| SavedView::build(all.clone(), "", state));
        let any_saved = view.folders.iter().any(|(_, l)| !l.is_empty());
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
                                ui.label(RichText::new(icons::DATABASE).size(28.0).color(p.muted));
                                ui.label(RichText::new(t("Connections_Empty")).color(p.muted));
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
                                    .color(p.muted),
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
                                    .color(p.muted),
                            );
                            drop_target(ui, &saved_header, state, "");
                            for (folder, indices) in &view.folders {
                                if folder.is_empty() {
                                    for (i, session) in indices {
                                        self.row(ui, state, &all[*i], session.clone(), Some(""));
                                    }
                                    continue;
                                }
                                let header = egui::CollapsingHeader::new(
                                    RichText::new(format!(
                                        "{}  {folder}",
                                        egui_phosphor::regular::FOLDER
                                    ))
                                    .family(theme::semibold_family()),
                                )
                                .id_salt(("connection_folder", &folder))
                                .default_open(true)
                                .show(ui, |ui| {
                                    for (i, session) in indices {
                                        self.row(
                                            ui,
                                            state,
                                            &all[*i],
                                            session.clone(),
                                            Some(folder),
                                        );
                                    }
                                });
                                drop_target(ui, &header.header_response, state, folder);
                                header.header_response.context_menu(|ui| {
                                    let list: Vec<&ConnectionDescriptor> =
                                        indices.iter().map(|(i, _)| &all[*i]).collect();
                                    folder_query_entry(ui, state, &list);
                                    ui.separator();
                                    if let Some((from, to)) =
                                        rename_folder_entry(ui, &mut self.renaming, folder)
                                    {
                                        state.send(wb(W::RenameFolder { from, to }));
                                    }
                                });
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
        folder: Option<&str>,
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
                    let mut text = RichText::new(name.as_str()).family(theme::semibold_family());
                    // The user's colour is dropped in high contrast, where it could be unreadable.
                    if !crate::workspace::prefs::high_contrast()
                        && let Some([r, g, b]) =
                            gogosql_abstractions::connection_options::connection_color(descriptor)
                    {
                        text = text.color(crate::theme::rgb([r, g, b]));
                    }
                    ui.label(text);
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
                ui.label(RichText::new(detail).size(11.5).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let menu = ui.menu_button(RichText::new(icons::MORE).size(15.0), |ui| {
                    connection_menu(
                        ui,
                        state,
                        descriptor,
                        session.as_ref(),
                        saved,
                        &mut self.folder_edit,
                    );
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

/// The "Move to folder" field of a connection's menu, started from the connection's own folder
/// whenever it belongs to another connection. Returns the folder when OK was pressed.
pub(crate) fn move_to_folder_entry(
    ui: &mut Ui,
    edit: &mut FolderEdit,
    descriptor: &ConnectionDescriptor,
) -> Option<String> {
    if edit.as_ref().is_none_or(|(id, _)| *id != descriptor.id) {
        let folder =
            gogosql_abstractions::connection_options::connection_folder(descriptor).join("/");
        *edit = Some((descriptor.id, folder));
    }
    if let Some((_, text)) = edit.as_mut() {
        crate::widgets::name_field(ui.text_edit_singleline(text), t("Connection_MoveToFolder"));
    }
    if ui.button(t("Common_Ok")).clicked() {
        return edit.take().map(|(_, text)| text);
    }
    None
}

/// The actions of a connection (connect or disconnect, new query, folder, edit, duplicate,
/// forget), shared by the Connections tool and every explorer layout that lists connections.
pub(crate) fn connection_menu(
    ui: &mut Ui,
    state: &mut AppState,
    descriptor: &ConnectionDescriptor,
    session: Option<&std::sync::Arc<gogosql_data::Session>>,
    saved: bool,
    folder_edit: &mut FolderEdit,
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
            if let Some(folder) = move_to_folder_entry(ui, folder_edit, descriptor) {
                state.send(wb(W::MoveConnection {
                    id: descriptor.id,
                    folder,
                }));
                ui.close();
            }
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

#[cfg(test)]
mod tests {
    use super::{FolderEdit, move_to_folder_entry, rename_folder_entry};

    #[test]
    fn the_move_field_belongs_to_the_connection_whose_menu_is_open() {
        let descriptor = |name: &str| gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: name.into(),
            provider_id: gogosql_abstractions::ProviderId::new("sqlite"),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let (a, b) = (descriptor("a"), descriptor("b"));
        let mut h = egui_kittest::Harness::new_ui_state(
            |ui,
             s: &mut (
                Vec<gogosql_abstractions::ConnectionDescriptor>,
                usize,
                FolderEdit,
            )| {
                let d = s.0[s.1].clone();
                let _ = move_to_folder_entry(ui, &mut s.2, &d);
            },
            (vec![a.clone(), b.clone()], 0, None),
        );
        h.run();
        // Text typed for A, its menu closed without OK.
        h.state_mut().2.as_mut().unwrap().1 = "typed for A".into();
        h.state_mut().1 = 1;
        h.run();
        assert_eq!(h.state().2, Some((b.id, String::new())));
    }

    #[test]
    fn the_rename_field_belongs_to_the_folder_whose_menu_is_open() {
        // (folder whose menu is open, the field's state)
        let mut h = egui_kittest::Harness::new_ui_state(
            |ui, s: &mut (String, Option<(String, String)>)| {
                let _ = rename_folder_entry(ui, &mut s.1, &s.0);
            },
            ("A".to_string(), None),
        );
        h.run();
        assert_eq!(h.state().1, Some(("A".into(), "A".into())));
        // Folder A's menu closed without OK, folder B's opened: B is what gets renamed.
        h.state_mut().0 = "B".into();
        h.run();
        assert_eq!(h.state().1, Some(("B".into(), "B".into())));
    }
}
