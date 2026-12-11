//! The explorer's layouts, one Strategy (GoF) each over the same shared model: the per-session
//! catalogue trees, the expanded/selected state, the filter and the view switches all live in
//! [`ExplorerTool`], so switching layout is instant and keeps everything that was read or opened.
//! Every strategy reuses the tree walk (`tree_ui`), the node context menus and actions, the
//! connection menu of the Connections tool and its drag-and-drop folders.

use super::{
    ExplorerTool, NodeAction, ROOT, ViewOptions, context_menu, kind_icon, node_caption, node_color,
    open_command,
};
use crate::commands::AppCommand;
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::tools::connections::connection_menu;
use crate::tools::folders::{
    DraggedConnection, FolderPath, FolderTree, Item, drop_target, folder_row, folder_row_actions,
};
use crate::widgets::{self, IconButton};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{CornerRadius, RichText, Sense, Ui, Vec2};
use gogosql_abstractions::{ConnectionDescriptor, ExplorerLayout, MetadataNode, MetadataNodeKind};
use gogosql_data::Session;
use std::sync::Arc;

/// View state the layouts keep besides the shared model.
#[derive(Default)]
pub(super) struct LayoutView {
    /// The columns layout's display switches, compiled once per preference change.
    columns_view: Option<ViewOptions>,
    /// The nodes selected in each column, for `columns_session` (columns layout). Kept whole,
    /// so neither the details panel nor the level reads look a node up in the tree per frame.
    columns: Vec<MetadataNode>,
    columns_session: Option<uuid::Uuid>,
    /// The kept, filtered rows of each column (columns layout), rebuilt only on change.
    column_rows: Vec<ColumnRows>,
    /// The connection list every layout but the default draws, rebuilt only on change.
    entries: EntryCache,
}

/// The rows of one column of the columns layout: the indices of the nodes the display
/// switches and the filter keep, with their captions, for what they were computed from.
#[derive(Default)]
struct ColumnRows {
    key: Option<ColumnKey>,
    /// The filter text it was computed for (compared as `&str`, never cloned per frame).
    filter: String,
    /// The parent node id (`ROOT` for the first level).
    parent: String,
    rows: Vec<(usize, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ColumnKey {
    version: u64,
    view: u64,
    culture: u64,
}

/// A row of the connection list by index: borrowed back into an [`Entry`] each frame, so the
/// list is built once per change of the saved connections, the open sessions or the folders.
struct EntryRow {
    source: Source,
    session: Option<usize>,
    /// The folder of a saved connection (empty for none); `None` for an unsaved session.
    folder: Option<FolderPath>,
}

/// Where an entry's descriptor comes from.
#[derive(Clone, Copy)]
enum Source {
    /// An index into the saved connections.
    Saved(usize),
    /// An index into the open sessions (a session never saved).
    Unsaved(usize),
}

/// **Proxy** (GoF) over the connection list: a cached view keyed by the saved list's identity
/// (`Arc::ptr_eq`), the open sessions and the folders' revision.
struct EntryCache {
    saved: Option<Arc<Vec<ConnectionDescriptor>>>,
    sessions: Vec<uuid::Uuid>,
    folders_rev: u64,
    rows: Vec<EntryRow>,
    /// The folders over the saved rows (the user's empty ones included).
    tree: FolderTree,
    /// The lines in tree order, closed folders' contents left out: the unsaved sessions first,
    /// then the folders and the rows at the top level.
    items: Vec<Item>,
    /// The same lines with every folder open (the drop-down lists).
    all_items: Vec<Item>,
}

impl Default for EntryCache {
    fn default() -> Self {
        Self {
            saved: None,
            sessions: Vec::new(),
            folders_rev: u64::MAX,
            rows: Vec::new(),
            tree: FolderTree::build(&[], []),
            items: Vec::new(),
            all_items: Vec::new(),
        }
    }
}

impl EntryCache {
    fn refresh(
        &mut self,
        saved: &Arc<Vec<ConnectionDescriptor>>,
        sessions: &[Arc<Session>],
        folders: &crate::tools::folders::ConnectionFolders,
    ) {
        let current = self.saved.as_ref().is_some_and(|s| Arc::ptr_eq(s, saved))
            && self.sessions.len() == sessions.len()
            && self
                .sessions
                .iter()
                .zip(sessions)
                .all(|(a, b)| *a == b.id())
            && self.folders_rev == folders.rev;
        if current {
            return;
        }
        self.saved = Some(saved.clone());
        self.sessions = sessions.iter().map(|s| s.id()).collect();
        self.folders_rev = folders.rev;
        self.rows.clear();
        for (i, s) in sessions.iter().enumerate() {
            if !saved.iter().any(|d| d.id == s.descriptor().id) {
                self.rows.push(EntryRow {
                    source: Source::Unsaved(i),
                    session: Some(i),
                    folder: None,
                });
            }
        }
        for (i, d) in saved.iter().enumerate() {
            self.rows.push(EntryRow {
                source: Source::Saved(i),
                session: sessions.iter().position(|s| s.descriptor().id == d.id),
                folder: Some(gogosql_abstractions::connection_options::connection_folder(
                    d,
                )),
            });
        }
        self.tree = FolderTree::build(
            &folders.user,
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.folder.as_deref().map(|f| (i, f))),
        );
        let unsaved = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.folder.is_none())
            .map(|(row, _)| Item::Row { row, depth: 0 });
        self.items = unsaved.clone().collect();
        self.items
            .extend(self.tree.flatten(|p| folders.is_collapsed(p)));
        self.all_items = unsaved.collect();
        self.all_items.extend(self.tree.flatten(|_| false));
    }

    fn len(&self) -> usize {
        self.rows.len()
    }

    /// Row `i`, borrowed from the lists it indexes.
    fn entry<'a>(
        &'a self,
        i: usize,
        saved: &'a [ConnectionDescriptor],
        sessions: &'a [Arc<Session>],
    ) -> Entry<'a> {
        let row = &self.rows[i];
        let session = row.session.and_then(|s| sessions.get(s));
        let descriptor = match row.source {
            Source::Saved(d) => &saved[d],
            Source::Unsaved(s) => sessions[s].descriptor(),
        };
        Entry {
            descriptor,
            session,
            folder: row.folder.as_deref(),
        }
    }
}

/// The connection list of the frame, from the cache (taken out of the tool while drawing, so
/// the rows can call back into it, and put back by [`put_entries`]).
fn take_entries(
    tool: &mut ExplorerTool,
    state: &AppState,
    sessions: &[Arc<Session>],
) -> EntryCache {
    let mut cache = std::mem::take(&mut tool.layout_view.entries);
    cache.refresh(
        &state.saved_connections,
        sessions,
        &state.connection_folders,
    );
    cache
}

fn put_entries(tool: &mut ExplorerTool, cache: EntryCache) {
    tool.layout_view.entries = cache;
}

/// The Strategy interface: draws the explorer panel in one arrangement.
pub(super) trait LayoutStrategy {
    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    );

    /// Whether the arrangement lists the connections itself, making the separate Connections
    /// panel redundant (the shell hides it while such a layout is chosen).
    fn lists_connections(&self) -> bool {
        true
    }
}

/// Whether `layout` lists the connections itself (every layout but the default one).
pub fn lists_connections(layout: ExplorerLayout) -> bool {
    strategy(layout).lists_connections()
}

struct DefaultLayout;
struct Unified;
struct Grouped;
struct Selector;
struct Columns;
struct Tabs;

/// The concrete strategy for a layout (stateless singletons: no allocation per frame).
pub(super) fn strategy(layout: ExplorerLayout) -> &'static dyn LayoutStrategy {
    match layout {
        ExplorerLayout::Default => &DefaultLayout,
        ExplorerLayout::Unified => &Unified,
        ExplorerLayout::Grouped => &Grouped,
        ExplorerLayout::Selector => &Selector,
        ExplorerLayout::Columns => &Columns,
        ExplorerLayout::Tabs => &Tabs,
    }
}

/// A connection as the layouts list it: open sessions that were never saved first, then the
/// saved connections (with their folder). Borrowed from the cached list, the session list and
/// the saved list: nothing is cloned per frame.
struct Entry<'a> {
    descriptor: &'a ConnectionDescriptor,
    session: Option<&'a Arc<Session>>,
    /// The folder of a saved connection (empty for none); `None` for an unsaved session.
    folder: Option<&'a [String]>,
}

fn current_session(state: &AppState, sessions: &[Arc<Session>]) -> Option<Arc<Session>> {
    state
        .explorer_session
        .and_then(|id| sessions.iter().find(|s| s.id() == id))
        .cloned()
}

/// Opens a connection that is not open yet; it becomes the explorer's once connected.
fn connect(tool: &mut ExplorerTool, state: &mut AppState, descriptor: &ConnectionDescriptor) {
    tool.pending_select = Some(descriptor.id);
    state.send(AppCommand::Connect(descriptor.clone()));
}

/// The common toolbar: new connection, refresh of the current connection, display switches.
fn toolbar(
    tool: &mut ExplorerTool,
    ui: &mut Ui,
    state: &mut AppState,
    current: Option<&Arc<Session>>,
    extra: impl FnOnce(&mut ExplorerTool, &mut Ui, &mut AppState),
) {
    let mut refresh = false;
    widgets::toolbar(ui, |ui| {
        extra(tool, ui, state);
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
            .add(
                IconButton::new(icons::REFRESH, t("Menu_Database_Refresh"))
                    .enabled(current.is_some()),
            )
            .clicked()
        {
            refresh = true;
        }
        tool.view_menu(ui, state, current.map(|s| s.descriptor().id.to_string()));
    });
    if refresh && let Some(s) = current {
        tool.invalidate(state, s.id());
    }
}

/// A connection row (or accordion header): caret, open/environment dot, name in the
/// connection's colour. A click opens the connection or folds it; the menu is the Connections
/// tool's; saved rows drag into folders. Answers whether its tree is to be drawn below.
fn connection_row(
    tool: &mut ExplorerTool,
    ui: &mut Ui,
    state: &mut AppState,
    entry: &Entry,
    depth: usize,
    accordion: bool,
) -> bool {
    let p = Palette::of(ui.ctx());
    let id = entry.descriptor.id;
    let open = entry.session.is_some();
    let expanded = open && tool.expanded_connections.contains(&id);
    let selected = entry
        .session
        .as_ref()
        .is_some_and(|s| state.explorer_session == Some(s.id()));
    let height = if accordion {
        theme::CONTROL_HEIGHT
    } else {
        theme::TREE_ROW_HEIGHT
    };
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(200.0), height),
        Sense::click_and_drag(),
    );
    let name = crate::workspace::connection_name(entry.descriptor);
    crate::widgets::tree_item(&response, &name);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if selected {
            p.surface_active
        } else if response.hovered() {
            p.surface_hover
        } else if accordion {
            p.surface_raised
        } else {
            egui::Color32::TRANSPARENT
        };
        let row = rect;
        painter.rect_filled(row, CornerRadius::same(theme::RADIUS_SM), fill);
        let env = p.environment(entry.descriptor.environment);
        // The connection's own colour is a 3 px band at the row's left edge, never the name's
        // colour or a fill; it is dropped in high contrast, where it could be unreadable.
        let band = gogosql_abstractions::connection_options::connection_color(entry.descriptor)
            .filter(|_| !crate::workspace::prefs::high_contrast())
            .map(theme::rgb);
        if let Some(band) = band {
            painter.rect_filled(
                egui::Rect::from_min_size(
                    row.left_top(),
                    Vec2::new(theme::STROKE_ENV, row.height()),
                ),
                CornerRadius::same(1),
                band,
            );
        } else if accordion {
            painter.rect_filled(
                egui::Rect::from_min_size(
                    row.left_top() + Vec2::new(0.0, 3.0),
                    Vec2::new(3.0, row.height() - 6.0),
                ),
                CornerRadius::same(2),
                env,
            );
        }
        let mut x = rect.left() + 8.0 + depth as f32 * 16.0;
        let y = rect.center().y;
        painter.text(
            egui::pos2(x + 6.0, y),
            egui::Align2::CENTER_CENTER,
            if expanded {
                icons::CARET_DOWN
            } else {
                icons::CARET_RIGHT
            },
            egui::FontId::proportional(11.0),
            p.ink_muted,
        );
        x += 16.0;
        painter.circle_filled(
            egui::pos2(x + 6.0, y),
            4.5,
            if open {
                p.success
            } else {
                env.gamma_multiply(0.6)
            },
        );
        x += 16.0;
        let color = p.ink;
        let (note, note_color) = if tool.pending_select == Some(id) && !open {
            (t("Explorer_Connecting"), p.ink_muted)
        } else {
            (t(entry.descriptor.environment.key()), env)
        };
        crate::widgets::paint_name_and_annotation(
            painter,
            x,
            rect.right() - 12.0,
            y,
            &name,
            egui::FontId::new(13.0, theme::semibold_family()),
            color,
            note,
            egui::FontId::proportional(11.0),
            note_color,
        );
    }
    if response.clicked() {
        match &entry.session {
            Some(s) => {
                state.explorer_session = Some(s.id());
                if expanded {
                    tool.expanded_connections.remove(&id);
                } else {
                    tool.expanded_connections.insert(id);
                }
            }
            None => connect(tool, state, entry.descriptor),
        }
    }
    response.context_menu(|ui| {
        connection_menu(
            ui,
            state,
            entry.descriptor,
            entry.session,
            entry.folder.is_some(),
        );
    });
    if let Some(folder) = entry.folder {
        response.dnd_set_drag_payload(DraggedConnection(id));
        drop_target(ui, &response, state, folder);
    }
    // Explorer tables dropped on another connection open the transfer to it.
    crate::admin::transfer::table_drop_target(
        ui,
        &response,
        state,
        crate::admin::transfer::DropTarget {
            descriptor: entry.descriptor,
            session: entry.session,
            schema: None,
        },
    );
    open && tool.expanded_connections.contains(&id)
}

// ---- 1. default ----------------------------------------------------------------------------

impl LayoutStrategy for DefaultLayout {
    fn lists_connections(&self) -> bool {
        false
    }

    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    ) {
        tool.default_layout(ui, state, sessions);
    }
}

// ---- 2. unified: folders, connections, objects in one tree ---------------------------------

/// The lines of the connection list (folders and connections, nested) as the unified and
/// grouped layouts draw them; each open connection's tree follows its row in the unified one.
fn connection_lines(
    tool: &mut ExplorerTool,
    ui: &mut Ui,
    state: &mut AppState,
    sessions: &[Arc<Session>],
    cache: &EntryCache,
    accordion: bool,
) {
    let saved = state.saved_connections.clone();
    for item in &cache.items {
        match *item {
            Item::Folder { node, depth } => {
                let node = &cache.tree.nodes[node];
                let open = !state.connection_folders.is_collapsed(&node.path);
                let r = folder_row(ui, node, depth, open);
                folder_row_actions(ui, &r, state, &node.path);
            }
            Item::Row { row, depth } => {
                let entry = cache.entry(row, &saved, sessions);
                let depth = depth + usize::from(entry.folder.is_some_and(|f| !f.is_empty()));
                if connection_row(tool, ui, state, &entry, depth, accordion)
                    && let Some(s) = entry.session
                {
                    if accordion {
                        tool.tree_ui(ui, state, s, depth);
                        ui.add_space(4.0);
                    } else {
                        tool.tree_ui(ui, state, s, depth + 1);
                    }
                }
                if accordion {
                    ui.add_space(2.0);
                }
            }
        }
    }
}

/// The toolbar button opening the prompt of a new top-level folder.
fn new_folder_button(ui: &mut Ui, state: &mut AppState) {
    if ui
        .add(IconButton::new(
            egui_phosphor::regular::FOLDER_SIMPLE_PLUS,
            t("Explorer_NewFolder"),
        ))
        .clicked()
    {
        let taken = crate::tools::folders::child_names(
            &state.saved_connections,
            &state.connection_folders.user,
            &[],
        );
        state.send(
            crate::overlays::name_prompt::NamePrompt::sending(
                t("Explorer_NewFolder"),
                t("Explorer_NewFolder"),
                "",
                |name| wb(W::CreateFolder(vec![name])),
            )
            .check(move |name| {
                gogosql_abstractions::connection_options::folder_name_problem(name).or_else(|| {
                    taken
                        .iter()
                        .any(|n| {
                            gogosql_abstractions::connection_options::same_folder_name(
                                n,
                                name.trim(),
                            )
                        })
                        .then_some("Folders_NameTaken")
                })
            })
            .command(),
        );
    }
}

impl LayoutStrategy for Unified {
    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    ) {
        let current = current_session(state, sessions);
        toolbar(tool, ui, state, current.as_ref(), |_, ui, state| {
            new_folder_button(ui, state)
        });
        tool.filter_bar(ui, state, current.as_ref());
        if let Some(s) = &current {
            tool.found_panel(ui, state, s);
        }
        let cache = take_entries(tool, state, sessions);
        egui::ScrollArea::both()
            .id_salt("explorer_unified")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if cache.len() == 0 && cache.tree.nodes.len() == 1 {
                    ExplorerTool::no_connection(ui, state);
                    return;
                }
                connection_lines(tool, ui, state, sessions, &cache, false);
                // The space below the list takes drops to the top level.
                let rest = ui.allocate_response(
                    Vec2::new(ui.available_width(), ui.available_height().max(24.0)),
                    Sense::hover(),
                );
                drop_target(ui, &rest, state, &[]);
            });
        put_entries(tool, cache);
    }
}

// ---- 3. grouped: one accordion header per connection ---------------------------------------

impl LayoutStrategy for Grouped {
    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    ) {
        let current = current_session(state, sessions);
        toolbar(tool, ui, state, current.as_ref(), |_, ui, state| {
            new_folder_button(ui, state)
        });
        tool.filter_bar(ui, state, current.as_ref());
        if let Some(s) = &current {
            tool.found_panel(ui, state, s);
        }
        let cache = take_entries(tool, state, sessions);
        egui::ScrollArea::both()
            .id_salt("explorer_grouped")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if cache.len() == 0 {
                    ExplorerTool::no_connection(ui, state);
                    return;
                }
                connection_lines(tool, ui, state, sessions, &cache, true);
                let rest = ui.allocate_response(
                    Vec2::new(ui.available_width(), ui.available_height().max(24.0)),
                    Sense::hover(),
                );
                drop_target(ui, &rest, state, &[]);
            });
        put_entries(tool, cache);
    }
}

// ---- 4. selector: a drop-down of the active connection --------------------------------------

/// The tree of the current connection under the filter (selector and tabs layouts).
fn single_tree(
    tool: &mut ExplorerTool,
    ui: &mut Ui,
    state: &mut AppState,
    current: Option<Arc<Session>>,
) {
    let Some(session) = current else {
        ExplorerTool::no_connection(ui, state);
        return;
    };
    tool.filter_bar(ui, state, Some(&session));
    tool.found_panel(ui, state, &session);
    egui::ScrollArea::both()
        .id_salt("explorer_single")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            tool.tree_ui(ui, state, &session, 0);
        });
}

impl LayoutStrategy for Selector {
    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    ) {
        let current = current_session(state, sessions);
        let cache = take_entries(tool, state, sessions);
        let saved = state.saved_connections.clone();
        toolbar(tool, ui, state, current.as_ref(), |tool, ui, state| {
            let label = current
                .as_ref()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| t("Explorer_OpenConnection").to_string());
            let p = Palette::of(ui.ctx());
            let combo = egui::ComboBox::from_id_salt("explorer_selector")
                .selected_text(format!("{}  {label}", icons::DATABASE))
                .width((ui.available_width() - 100.0).max(80.0))
                .show_ui(ui, |ui| {
                    for item in &cache.all_items {
                        let (i, depth) = match *item {
                            Item::Folder { node, depth } => {
                                let indent = "    ".repeat(depth);
                                let name = &cache.tree.nodes[node].name;
                                ui.label(
                                    RichText::new(format!("{indent}{}  {name}", icons::FOLDER))
                                        .color(p.ink_muted),
                                );
                                continue;
                            }
                            Item::Row { row, depth } => (row, depth),
                        };
                        let entry = cache.entry(i, &saved, sessions);
                        let depth =
                            depth + usize::from(entry.folder.is_some_and(|f| !f.is_empty()));
                        let indent = "    ".repeat(depth);
                        let selected = entry
                            .session
                            .as_ref()
                            .is_some_and(|s| Some(s.id()) == state.explorer_session);
                        let dot = if entry.session.is_some() {
                            p.success
                        } else {
                            p.environment(entry.descriptor.environment)
                        };
                        let text = RichText::new(format!(
                            "{indent}●  {}",
                            crate::workspace::connection_name(entry.descriptor)
                        ))
                        .color(if entry.session.is_some() {
                            p.ink
                        } else {
                            p.ink_muted
                        });
                        let r = ui.selectable_label(selected, text);
                        let dot_x = r.rect.left() + 8.0 + depth as f32 * 4.0 * 3.5;
                        ui.painter()
                            .circle_filled(egui::pos2(dot_x, r.rect.center().y), 4.0, dot);
                        if r.clicked() {
                            match &entry.session {
                                Some(s) => state.explorer_session = Some(s.id()),
                                None => connect(tool, state, entry.descriptor),
                            }
                        }
                    }
                });
            crate::widgets::name_combo(&combo.response, t("Explorer_ConnectionPicker"));
        });
        put_entries(tool, cache);
        single_tree(tool, ui, state, current);
    }
}

// ---- 5. tabs: one tab per open connection ----------------------------------------------------

impl LayoutStrategy for Tabs {
    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    ) {
        let p = Palette::of(ui.ctx());
        let current = current_session(state, sessions);
        let cache = take_entries(tool, state, sessions);
        let saved = state.saved_connections.clone();
        egui::Frame::new()
            .fill(p.bg)
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for s in sessions {
                        let selected = Some(s.id()) == state.explorer_session;
                        let name = crate::workspace::connection_name(s.descriptor());
                        let r = ui.selectable_label(
                            selected,
                            RichText::new(name).family(theme::semibold_family()),
                        );
                        let env = p.environment(s.descriptor().environment);
                        ui.painter().line_segment(
                            [
                                r.rect.left_bottom() + Vec2::new(2.0, 1.0),
                                r.rect.right_bottom() + Vec2::new(-2.0, 1.0),
                            ],
                            egui::Stroke::new(if selected { 3.0 } else { 1.5 }, env),
                        );
                        if r.clicked() {
                            state.explorer_session = Some(s.id());
                        }
                        if r.middle_clicked()
                            || ui
                                .add(IconButton::new(icons::CLOSE, t("Connection_Disconnect")))
                                .clicked()
                        {
                            state.send(AppCommand::Disconnect(s.id()));
                        }
                    }
                    let menu = ui
                        .menu_button(icons::PLUS, |ui| {
                            for entry in (0..cache.len())
                                .map(|i| cache.entry(i, &saved, sessions))
                                .filter(|e| e.session.is_none())
                            {
                                let name = crate::workspace::connection_name(entry.descriptor);
                                if ui.button(format!("{}  {name}", icons::CONNECT)).clicked() {
                                    connect(tool, state, entry.descriptor);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui
                                .button(format!(
                                    "{}  {}",
                                    icons::DATABASE_ADD,
                                    t("Menu_Database_NewConnection")
                                ))
                                .clicked()
                            {
                                state.send(AppCommand::NewConnection);
                                ui.close();
                            }
                        })
                        .response;
                    // An icon-only button: the glyph is not a name.
                    widgets::accessible_name(&menu, || t("Explorer_OpenConnection").to_string());
                    menu.on_hover_text(t("Explorer_OpenConnection"));
                });
            });
        put_entries(tool, cache);
        toolbar(tool, ui, state, current.as_ref(), |_, _, _| {});
        single_tree(tool, ui, state, current);
    }
}

// ---- 6. columns: connection → level → … with details ------------------------------------------

const COLUMN_WIDTH: f32 = 200.0;

/// One compact row of a column: icon, caption, a caret when it has children.
fn column_row(
    ui: &mut Ui,
    icon: &str,
    icon_color: egui::Color32,
    caption: &str,
    selected: bool,
    more: bool,
) -> egui::Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(COLUMN_WIDTH - 8.0, 22.0), Sense::click_and_drag());
    crate::widgets::tree_item(&response, caption);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if selected {
            p.accent_soft
        } else if response.hovered() {
            p.surface_hover
        } else {
            egui::Color32::TRANSPARENT
        };
        painter.rect_filled(
            rect.shrink2(Vec2::new(2.0, 1.0)),
            CornerRadius::same(5),
            fill,
        );
        let y = rect.center().y;
        painter.text(
            egui::pos2(rect.left() + 12.0, y),
            egui::Align2::CENTER_CENTER,
            icon,
            egui::FontId::proportional(13.0),
            icon_color,
        );
        let clip = painter.with_clip_rect(
            rect.shrink2(Vec2::new(22.0, 0.0))
                .translate(Vec2::new(4.0, 0.0)),
        );
        clip.text(
            egui::pos2(rect.left() + 24.0, y),
            egui::Align2::LEFT_CENTER,
            caption,
            egui::FontId::proportional(12.5),
            p.ink,
        );
        if more {
            painter.text(
                egui::pos2(rect.right() - 8.0, y),
                egui::Align2::CENTER_CENTER,
                icons::CARET_RIGHT,
                egui::FontId::proportional(10.0),
                p.ink_muted,
            );
        }
    }
    response
}

/// The height of a column row (fixed, so a column lays out only the rows in view).
const COLUMN_ROW_HEIGHT: f32 = theme::TREE_ROW_HEIGHT;

/// A column: a fixed-width, independently scrolled list of `rows` rows, of which only those in
/// view are drawn (`show_rows`), and an optional line above them (loading, empty).
fn column(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    rows: usize,
    header: impl FnOnce(&mut Ui),
    mut add: impl FnMut(&mut Ui, usize),
) {
    let height = ui.available_height();
    ui.allocate_ui_with_layout(
        Vec2::new(COLUMN_WIDTH, height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_min_size(Vec2::new(COLUMN_WIDTH, height));
            header(ui);
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt(salt)
                .auto_shrink([false, false])
                .show_rows(ui, COLUMN_ROW_HEIGHT, rows, |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for row in range {
                        add(ui, row);
                    }
                });
        },
    );
    ui.separator();
}

/// The caption of a catalogue attribute key in the details panel; `None` for the engine's
/// internal keys (object ids, flags), which mean nothing to a reader.
fn attribute_caption(key: &str) -> Option<&'static str> {
    match key {
        "table" => Some("NodeKind_Table"),
        _ => None,
    }
}

fn details(ui: &mut Ui, node: Option<&MetadataNode>) {
    let p = Palette::of(ui.ctx());
    crate::widgets::overline(ui, t("Explorer_Details"));
    let Some(node) = node else {
        return;
    };
    egui::ScrollArea::vertical()
        .id_salt("explorer_details")
        .show(ui, |ui| {
            egui::Grid::new("explorer_details_grid")
                .num_columns(2)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    let row = |ui: &mut Ui, k: &str, v: &str| {
                        ui.label(RichText::new(k).color(p.ink_muted));
                        ui.label(v);
                        ui.end_row();
                    };
                    row(ui, t("Detail_Name"), &node_caption(node));
                    row(ui, t("Explorer_Kind"), t(super::node_kind_key(node.kind)));
                    if let Some(schema) = node.schema_name.as_deref().filter(|s| !s.is_empty()) {
                        row(ui, t("Explorer_Schema"), schema);
                    }
                    if let Some(q) = &node.qualified_name {
                        row(ui, t("Explorer_QualifiedName"), q);
                    }
                    if let Some(a) = &node.annotation {
                        row(ui, "", a);
                    }
                    for (k, v) in &node.attributes {
                        if let Some(key) = attribute_caption(k) {
                            row(ui, t(key), v);
                        }
                    }
                });
        });
}

/// The rows of a column: rebuilt only when the catalogue, the display switches, the filter or
/// the language changed, never per frame.
fn column_rows<'a>(
    cache: &'a mut ColumnRows,
    key: ColumnKey,
    parent: &str,
    filter: &str,
    nodes: &[MetadataNode],
    view: &ViewOptions,
) -> &'a [(usize, String)] {
    if cache.key == Some(key) && cache.filter == filter && cache.parent == parent {
        return &cache.rows;
    }
    cache.key = Some(key);
    cache.filter.clear();
    cache.filter.push_str(filter);
    cache.parent.clear();
    cache.parent.push_str(parent);
    cache.rows.clear();
    for (i, node) in nodes.iter().enumerate() {
        if !view.keeps(node) {
            continue;
        }
        let caption = node_caption(node);
        let filtered = !filter.is_empty()
            && !matches!(
                node.kind,
                MetadataNodeKind::Folder | MetadataNodeKind::Database | MetadataNodeKind::Schema
            )
            && !caption.to_lowercase().contains(filter);
        if !filtered {
            cache.rows.push((i, caption));
        }
    }
    &cache.rows
}

impl LayoutStrategy for Columns {
    fn show(
        &self,
        tool: &mut ExplorerTool,
        ui: &mut Ui,
        state: &mut AppState,
        sessions: &[Arc<Session>],
    ) {
        let p = Palette::of(ui.ctx());
        let current = current_session(state, sessions);
        toolbar(tool, ui, state, current.as_ref(), |_, _, _| {});
        tool.filter_bar(ui, state, None);
        let cache = take_entries(tool, state, sessions);
        let saved = state.saved_connections.clone();
        let session_id = current.as_ref().map(|s| s.id());
        if tool.layout_view.columns_session != session_id {
            tool.layout_view.columns.clear();
            tool.layout_view.columns_session = session_id;
        }
        tool.filter_lowercase();
        let ExplorerTool {
            trees,
            prefs,
            layout_view,
            favorites_only,
            filter_lower,
            ..
        } = tool;
        let filter = filter_lower.1.as_str();
        let mut actions: Vec<NodeAction> = Vec::new();
        let mut clicked: Option<(usize, MetadataNode)> = None;
        let mut connect_to: Option<ConnectionDescriptor> = None;
        let mut select_session: Option<uuid::Uuid> = None;
        let mut retry: Option<String> = None;
        let tree = current.as_ref().map(|s| {
            let tree = trees.entry(s.id()).or_default();
            ExplorerTool::poll(tree, state);
            if tree.roots.is_none() && !tree.loading.contains_key(ROOT) {
                ExplorerTool::load(tree, state, s, None);
            }
            // Every level on the selected path is read when it is not yet (the nodes are kept
            // whole, so no lookup is needed).
            for node in &layout_view.columns {
                if node.has_children
                    && !tree.children.contains_key(&node.id)
                    && !tree.loading.contains_key(&node.id)
                    && !tree.errors.contains_key(&node.id)
                {
                    ExplorerTool::load(tree, state, s, Some(node));
                }
            }
            if !tree.loading.is_empty() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            tree
        });
        let empty_prefs;
        let mut buffer = uuid::Uuid::encode_buffer();
        let (prefs, key): (&super::ExplorerPrefs, &str) = match (&current, prefs.as_ref()) {
            (Some(s), Some(prefs)) => (
                prefs,
                s.descriptor().id.hyphenated().encode_lower(&mut buffer),
            ),
            _ => {
                empty_prefs = super::ExplorerPrefs::default();
                (&empty_prefs, "")
            }
        };
        let favorites_only = current.is_some() && *favorites_only;
        let LayoutView {
            columns_view,
            columns,
            column_rows: rows_cache,
            ..
        } = layout_view;
        let view = ViewOptions::refresh(columns_view, prefs, key, favorites_only, false);
        egui::Panel::bottom(egui::Id::unique("explorer_columns_details"))
            .resizable(true)
            .default_size(110.0)
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 6)))
            .show(ui, |ui| details(ui, columns.last()));
        egui::ScrollArea::horizontal()
            .id_salt("explorer_columns")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    column(
                        ui,
                        "explorer_col_connections",
                        cache.items.len(),
                        |ui| {
                            if cache.items.is_empty() {
                                ui.label(RichText::new(t("Connections_Empty")).color(p.ink_muted));
                            }
                        },
                        |ui, line| {
                            let (i, depth) = match cache.items[line] {
                                Item::Folder { node, depth } => {
                                    let node = &cache.tree.nodes[node];
                                    let indent = "  ".repeat(depth);
                                    let r = column_row(
                                        ui,
                                        icons::FOLDER,
                                        p.ink_muted,
                                        &format!("{indent}{}", node.name),
                                        false,
                                        false,
                                    );
                                    folder_row_actions(ui, &r, state, &node.path);
                                    return;
                                }
                                Item::Row { row, depth } => (row, depth),
                            };
                            let entry = cache.entry(i, &saved, sessions);
                            let depth =
                                depth + usize::from(entry.folder.is_some_and(|f| !f.is_empty()));
                            let selected =
                                entry.session.is_some_and(|s| Some(s.id()) == session_id);
                            let name = crate::workspace::connection_name(entry.descriptor);
                            let dot = if entry.session.is_some() {
                                p.success
                            } else {
                                p.environment(entry.descriptor.environment)
                            };
                            let name = format!("{}{name}", "  ".repeat(depth));
                            let r = column_row(ui, "●", dot, &name, selected, true);
                            if r.clicked() {
                                match entry.session {
                                    Some(s) => select_session = Some(s.id()),
                                    None => connect_to = Some(entry.descriptor.clone()),
                                }
                            }
                            r.context_menu(|ui| {
                                connection_menu(
                                    ui,
                                    state,
                                    entry.descriptor,
                                    entry.session,
                                    entry.folder.is_some(),
                                );
                            });
                        },
                    );
                    let (Some(session), Some(tree)) = (&current, tree.as_ref()) else {
                        return;
                    };
                    let levels = columns.len() + 1;
                    if rows_cache.len() < levels {
                        rows_cache.resize_with(levels, ColumnRows::default);
                    }
                    for level in 0..levels {
                        let parent = if level == 0 {
                            ROOT
                        } else {
                            columns[level - 1].id.as_str()
                        };
                        let nodes = if level == 0 {
                            tree.roots.as_ref()
                        } else {
                            tree.children.get(parent)
                        };
                        // A failed root read leaves an empty list behind: its error shows too.
                        let root_failed = level == 0 && tree.errors.contains_key(ROOT);
                        if root_failed || (nodes.is_none() && !tree.loading.contains_key(parent)) {
                            // A level that failed to read shows why, with Retry (as the tree
                            // does); otherwise a leaf was selected: no further column.
                            if let Some(error) = tree.errors.get(parent) {
                                column(
                                    ui,
                                    ("explorer_col", level),
                                    0,
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!("{}  {error}", icons::ERROR))
                                                    .size(12.0)
                                                    .color(p.danger),
                                            )
                                            .wrap(),
                                        );
                                        if ui.small_button(t("Common_Retry")).clicked() {
                                            retry = Some(parent.to_string());
                                        }
                                    },
                                    |_, _| {},
                                );
                            }
                            break;
                        }
                        let chosen = columns.get(level).map(|n| n.id.as_str());
                        let Some(nodes) = nodes else {
                            column(
                                ui,
                                ("explorer_col", level),
                                0,
                                |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new(t("Metadata_Loading")).color(p.ink_muted),
                                        );
                                    });
                                },
                                |_, _| {},
                            );
                            continue;
                        };
                        let key = ColumnKey {
                            version: tree.version,
                            view: view.rev,
                            culture: gogosql_localization::version(),
                        };
                        let rows =
                            column_rows(&mut rows_cache[level], key, parent, filter, nodes, view);
                        column(
                            ui,
                            ("explorer_col", level),
                            rows.len(),
                            |_| {},
                            |ui, row| {
                                let (index, caption) = &rows[row];
                                let node = &nodes[*index];
                                let selected = chosen == Some(node.id.as_str());
                                let r = column_row(
                                    ui,
                                    kind_icon(node.kind),
                                    node_color(p, node.kind),
                                    caption,
                                    selected,
                                    node.has_children,
                                );
                                // Cloned only when a drag starts, never per frame.
                                if node.kind != MetadataNodeKind::Folder && r.drag_started() {
                                    r.dnd_set_drag_payload(node.clone());
                                }
                                if r.clicked() {
                                    clicked = Some((level, node.clone()));
                                }
                                if r.double_clicked()
                                    && let Some(command) =
                                        open_command(&session.for_node(node), node)
                                {
                                    actions.push(NodeAction::Command(command));
                                }
                                r.context_menu(|ui| {
                                    context_menu(
                                        ui,
                                        &session.for_node(node),
                                        node,
                                        &mut actions,
                                        view.favorites.contains(&node.id),
                                    );
                                });
                            },
                        );
                    }
                });
            });
        put_entries(tool, cache);
        if let Some(id) = select_session {
            state.explorer_session = Some(id);
        }
        // Retry: forgetting the error makes the next frame read the level again (the roots,
        // kept empty after a failure, are dropped so they are read again too).
        if let (Some(id), Some(s)) = (retry, &current)
            && let Some(tree) = tool.trees.get_mut(&s.id())
        {
            if id == ROOT {
                tree.roots = None;
                tree.version += 1;
            }
            tree.errors.remove(&id);
        }
        if let Some(d) = connect_to {
            connect(tool, state, &d);
        }
        if let Some((level, node)) = clicked {
            tool.layout_view.columns.truncate(level);
            tool.layout_view.columns.push(node.clone());
            if let Some(s) = &current {
                let tree = tool.trees.entry(s.id()).or_default();
                tree.selected = Some(node.id.clone());
                if node.kind != MetadataNodeKind::Folder {
                    actions.push(NodeAction::Command(AppCommand::ShowProperties {
                        session: s.for_node(&node),
                        node,
                    }));
                }
            }
        }
        if let Some(s) = &current {
            tool.apply_actions(ui, state, s, actions);
        }
    }
}
