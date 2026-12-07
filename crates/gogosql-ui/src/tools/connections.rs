//! The Connections tool: saved connections with their environment and
//! read-only badges, which of them are open, and connect / disconnect / edit / duplicate /
//! forget; open sessions that were never saved are listed too.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::t;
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
    /// The folder typed in a row's "Move to folder" field.
    folder_edit: String,
    /// A folder being renamed: (old path, new name).
    renaming: Option<(String, String)>,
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
    connections: &[ConnectionDescriptor],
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
        let (dialog, connect) =
            crate::admin::multi_query::MultiQuery::for_folder(state, connections);
        for command in connect {
            state.send(command);
        }
        state.send(crate::commands::AppCommand::ShowOverlay(Box::new(dialog)));
    }
}

/// Saved connections grouped by folder path (`""` for none), folders sorted.
pub(crate) fn by_folder(
    saved: &[ConnectionDescriptor],
) -> std::collections::BTreeMap<String, Vec<ConnectionDescriptor>> {
    let mut map: std::collections::BTreeMap<String, Vec<ConnectionDescriptor>> = Default::default();
    for d in saved {
        let folder = gogosql_abstractions::connection_options::connection_folder(d).join("/");
        map.entry(folder).or_default().push(d.clone());
    }
    map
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
                    &t("Connections_Filter"),
                    ui.available_width().min(200.0),
                );
            });
        });

        let sessions = state.sessions();
        let open_of =
            |d: &ConnectionDescriptor| sessions.iter().find(|s| s.descriptor().id == d.id).cloned();
        let needle = self.filter.trim().to_lowercase();
        let saved: Vec<ConnectionDescriptor> = state
            .saved_connections
            .iter()
            .filter(|d| needle.is_empty() || d.display_name.to_lowercase().contains(&needle))
            .cloned()
            .collect();
        let unsaved: Vec<_> = sessions
            .iter()
            .filter(|s| {
                !state
                    .saved_connections
                    .iter()
                    .any(|d| d.id == s.descriptor().id)
            })
            .cloned()
            .collect();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(6, 6))
                    .show(ui, |ui| {
                        if saved.is_empty() && unsaved.is_empty() {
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
                            for session in &unsaved {
                                let descriptor = session.descriptor().clone();
                                self.row(ui, state, &descriptor, Some(session.clone()), None);
                            }
                            ui.add_space(8.0);
                        }
                        if !saved.is_empty() {
                            // Dropping a connection on this heading takes it out of its folder.
                            let saved_header = ui.label(
                                RichText::new(t("Connection_Saved"))
                                    .size(11.5)
                                    .family(theme::semibold_family())
                                    .color(p.muted),
                            );
                            drop_target(ui, &saved_header, state, "");
                            for (folder, list) in by_folder(&saved) {
                                if folder.is_empty() {
                                    for descriptor in &list {
                                        let session = open_of(descriptor);
                                        self.row(ui, state, descriptor, session, Some(""));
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
                                    for descriptor in &list {
                                        let session = open_of(descriptor);
                                        self.row(ui, state, descriptor, session, Some(&folder));
                                    }
                                });
                                drop_target(ui, &header.header_response, state, &folder);
                                header.header_response.context_menu(|ui| {
                                    folder_query_entry(ui, state, &list);
                                    ui.separator();
                                    let editing = self
                                        .renaming
                                        .get_or_insert_with(|| (folder.clone(), folder.clone()));
                                    ui.label(t("Connections_RenameFolder"));
                                    crate::widgets::name_field(
                                        ui.text_edit_singleline(&mut editing.1),
                                        &t("Connections_RenameFolder"),
                                    );
                                    if ui.button(t("Common_Ok")).clicked() {
                                        if let Some((from, to)) = self.renaming.take() {
                                            state.send(wb(W::RenameFolder { from, to }));
                                        }
                                        ui.close();
                                    }
                                });
                            }
                        }
                    });
            });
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
        // Looked up once per frame by the caller, not once per row.
        let open = session.is_some();
        let mut connect = false;
        // Saved rows can be dragged onto a folder (or another row of it); the menu's "Move to
        // folder" stays for the keyboard.
        let sense = if saved {
            egui::Sense::click_and_drag()
        } else {
            egui::Sense::click()
        };
        let response = widgets::list_row_sensing(ui, selected, 44.0, sense, |ui| {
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
                    let name = crate::workspace::connection_name(descriptor);
                    let mut text = RichText::new(name).family(theme::semibold_family());
                    // The user's colour is dropped in high contrast, where it could be unreadable.
                    if !crate::workspace::prefs::high_contrast()
                        && let Some([r, g, b]) =
                            gogosql_abstractions::connection_options::connection_color(descriptor)
                    {
                        text = text.color(crate::theme::rgb([r, g, b]));
                    }
                    ui.label(text);
                    widgets::soft_badge(ui, &t(descriptor.environment.key()), env);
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
                    .unwrap_or(provider_name.clone());
                ui.label(RichText::new(detail).size(11.5).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button(RichText::new(icons::MORE).size(15.0), |ui| {
                    connection_menu(
                        ui,
                        state,
                        descriptor,
                        &session,
                        saved,
                        &mut self.folder_edit,
                    );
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
pub(crate) fn connection_menu(
    ui: &mut Ui,
    state: &mut AppState,
    descriptor: &ConnectionDescriptor,
    session: &Option<std::sync::Arc<gogosql_data::Session>>,
    saved: bool,
    folder_edit: &mut String,
) {
    let p = Palette::of(ui.ctx());
    let open = session.is_some();
    if open {
        if ui
            .button(format!("{}  {}", icons::NEW_QUERY, t("Menu_File_NewQuery")))
            .clicked()
        {
            state.send(AppCommand::NewQuery(EditorRequest {
                session: session.clone(),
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
            && let Some(s) = &session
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
            crate::widgets::name_field(
                ui.text_edit_singleline(folder_edit),
                &t("Connection_MoveToFolder"),
            );
            if ui.button(t("Common_Ok")).clicked() {
                state.send(wb(W::MoveConnection {
                    id: descriptor.id,
                    folder: std::mem::take(folder_edit),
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
