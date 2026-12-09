//! Connection folders, nested at any depth: the shared model (the user's folders and the
//! closed ones), the tree built over the saved connections, the rules a folder name and a move
//! obey, and the menus and drag-and-drop the Connections tool and every explorer layout share.
//!
//! A folder is a path of names, outermost first (see
//! `gogosql_abstractions::connection_options`). Every change goes through a
//! [`WorkbenchCommand`](crate::workspace::WorkbenchCommand) (**Command**, GoF); this module only
//! reads the state and queues them.

use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::name_prompt::NamePrompt;
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{CornerRadius, RichText, Sense, Ui, Vec2};
use gogosql_abstractions::ConnectionDescriptor;
use gogosql_abstractions::connection_options::{
    connection_folder, folder_name_problem, folder_within, same_folder_name,
};
use std::collections::BTreeSet;

/// A folder: its names, outermost first; empty for the top level.
pub type FolderPath = Vec<String>;

/// The folders besides those the saved connections name: the user's own (kept while empty)
/// and the ones closed in the trees. Kept in the explorer's preferences file.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct ConnectionFolders {
    pub user: Vec<FolderPath>,
    pub collapsed: BTreeSet<FolderPath>,
    /// Bumped by every change, so the views key their caches on it.
    pub rev: u64,
}

impl ConnectionFolders {
    pub fn is_collapsed(&self, path: &[String]) -> bool {
        self.collapsed.contains(path)
    }

    /// Adds `path` to the user's folders, once.
    pub fn add(&mut self, path: FolderPath) {
        if !path.is_empty() && !self.user.contains(&path) {
            self.user.push(path);
        }
        self.rev += 1;
    }

    /// Applies `map` to every path kept (the user's folders and the closed ones): `None` drops a
    /// path; one that lands on a path already kept merges with it.
    pub fn remap(&mut self, map: impl Fn(&FolderPath) -> Option<FolderPath>) {
        let mut seen = BTreeSet::new();
        self.user = std::mem::take(&mut self.user)
            .iter()
            .filter_map(&map)
            .filter(|p| !p.is_empty() && seen.insert(p.clone()))
            .collect();
        self.collapsed = std::mem::take(&mut self.collapsed)
            .iter()
            .filter_map(&map)
            .filter(|p| !p.is_empty())
            .collect();
        self.rev += 1;
    }
}

/// The names of the folders directly inside `parent`, from the saved connections and the
/// user's folders.
pub fn child_names(
    saved: &[ConnectionDescriptor],
    user: &[FolderPath],
    parent: &[String],
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut add = |path: &[String]| {
        if path.len() > parent.len()
            && folder_within(path, parent)
            && !names.iter().any(|n| *n == path[parent.len()])
        {
            names.push(path[parent.len()].clone());
        }
    };
    for d in saved {
        add(&connection_folder(d));
    }
    for p in user {
        add(p);
    }
    names
}

/// Why `name` cannot name a folder inside `parent` (empty, holding `/`, or the name of a
/// sibling with case folded); `except` is the folder being renamed, which may keep its name.
pub fn name_problem(
    state: &AppState,
    parent: &[String],
    name: &str,
    except: Option<&str>,
) -> Option<&'static str> {
    folder_name_problem(name).or_else(|| {
        let name = name.trim();
        child_names(
            &state.saved_connections,
            &state.connection_folders.user,
            parent,
        )
        .iter()
        .filter(|n| except.is_none_or(|e| e != n.as_str()))
        .any(|n| same_folder_name(n, name))
        .then_some("Folders_NameTaken")
    })
}

/// Whether folder `from` can move into `parent`: never into itself or a folder below it, not
/// where it already is, and not beside a folder of the same name.
pub fn can_move_folder(state: &AppState, from: &[String], parent: &[String]) -> bool {
    let Some((name, current)) = from.split_last() else {
        return false;
    };
    !folder_within(parent, from)
        && parent != current
        && name_problem(state, parent, name, None).is_none()
}

// ---- the tree ---------------------------------------------------------------------------------

/// A folder of a [`FolderTree`].
pub struct FolderNode {
    pub name: String,
    pub path: FolderPath,
    parent: Option<usize>,
    /// The folders inside, sorted by name.
    pub folders: Vec<usize>,
    /// The rows (the caller's indices) directly inside.
    pub rows: Vec<usize>,
    /// The connections inside, those of the folders below included.
    pub total: usize,
}

/// One line of a flattened tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    /// A folder (a node index) at `depth` (0 for a top-level folder).
    Folder { node: usize, depth: usize },
    /// A row (the caller's index) at `depth`.
    Row { row: usize, depth: usize },
}

/// **Composite** (GoF): the folders as a tree over rows the caller indexes (saved connections,
/// explorer entries). Node 0 is the top level. Built once per change, never per frame.
pub struct FolderTree {
    pub nodes: Vec<FolderNode>,
}

impl FolderTree {
    /// The tree of `rows` (each a caller index with its folder) and the user's folders.
    pub fn build<'a>(
        user: &[FolderPath],
        rows: impl IntoIterator<Item = (usize, &'a [String])>,
    ) -> Self {
        let mut tree = Self {
            nodes: vec![FolderNode {
                name: String::new(),
                path: Vec::new(),
                parent: None,
                folders: Vec::new(),
                rows: Vec::new(),
                total: 0,
            }],
        };
        for path in user {
            tree.ensure(path);
        }
        for (row, path) in rows {
            let node = tree.ensure(path);
            tree.nodes[node].rows.push(row);
        }
        // Children are created after their parent: one backward pass sums the totals.
        for i in (1..tree.nodes.len()).rev() {
            tree.nodes[i].total += tree.nodes[i].rows.len();
            let (total, parent) = (tree.nodes[i].total, tree.nodes[i].parent);
            if let Some(parent) = parent {
                tree.nodes[parent].total += total;
            }
        }
        tree.nodes[0].total += tree.nodes[0].rows.len();
        let names: Vec<String> = tree.nodes.iter().map(|n| n.name.to_lowercase()).collect();
        for node in &mut tree.nodes {
            node.folders.sort_by(|a, b| names[*a].cmp(&names[*b]));
        }
        tree
    }

    /// The tree of the saved connections (rows are their indices) and the user's folders.
    pub fn of_state(state: &AppState) -> Self {
        let paths: Vec<FolderPath> = state
            .saved_connections
            .iter()
            .map(connection_folder)
            .collect();
        Self::build(
            &state.connection_folders.user,
            paths.iter().enumerate().map(|(i, p)| (i, p.as_slice())),
        )
    }

    fn ensure(&mut self, path: &[String]) -> usize {
        let mut at = 0;
        for (depth, name) in path.iter().enumerate() {
            at = match self.nodes[at]
                .folders
                .iter()
                .copied()
                .find(|&c| self.nodes[c].name == *name)
            {
                Some(child) => child,
                None => {
                    let child = self.nodes.len();
                    self.nodes.push(FolderNode {
                        name: name.clone(),
                        path: path[..=depth].to_vec(),
                        parent: Some(at),
                        folders: Vec::new(),
                        rows: Vec::new(),
                        total: 0,
                    });
                    self.nodes[at].folders.push(child);
                    child
                }
            };
        }
        at
    }

    /// The node of `path`, if it exists.
    pub fn find(&self, path: &[String]) -> Option<usize> {
        let mut at = 0;
        for name in path {
            at = *self.nodes[at]
                .folders
                .iter()
                .find(|&&c| self.nodes[c].name == *name)?;
        }
        Some(at)
    }

    /// The lines of the tree in order (each folder's subfolders, then its rows; the top level's
    /// rows last); the contents of a folder `collapsed` answers for are left out.
    pub fn flatten(&self, collapsed: impl Fn(&[String]) -> bool) -> Vec<Item> {
        let mut out = Vec::new();
        self.walk(0, 0, &collapsed, &mut out);
        out
    }

    fn walk(
        &self,
        node: usize,
        depth: usize,
        collapsed: &dyn Fn(&[String]) -> bool,
        out: &mut Vec<Item>,
    ) {
        let n = &self.nodes[node];
        for &child in &n.folders {
            out.push(Item::Folder { node: child, depth });
            if !collapsed(&self.nodes[child].path) {
                self.walk(child, depth + 1, collapsed, out);
            }
        }
        out.extend(n.rows.iter().map(|&row| Item::Row { row, depth }));
    }
}

// ---- drawing ----------------------------------------------------------------------------------

/// A folder row: caret, folder icon, name and the count of the connections inside (nested
/// ones included), indented by `depth`. Clicks and drags are the caller's.
pub fn folder_row(ui: &mut Ui, node: &FolderNode, depth: usize, open: bool) -> egui::Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(200.0), 26.0),
        Sense::click_and_drag(),
    );
    crate::widgets::tree_item(&response, &node.name);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(
                rect.shrink2(Vec2::new(4.0, 1.0)),
                CornerRadius::same(6),
                p.hover,
            );
        }
        let y = rect.center().y;
        let x = rect.left() + 8.0 + depth as f32 * 16.0;
        painter.text(
            egui::pos2(x + 6.0, y),
            egui::Align2::CENTER_CENTER,
            if open {
                icons::CARET_DOWN
            } else {
                icons::CARET_RIGHT
            },
            egui::FontId::proportional(11.0),
            p.muted,
        );
        painter.text(
            egui::pos2(x + 23.0, y),
            egui::Align2::CENTER_CENTER,
            icons::FOLDER,
            egui::FontId::proportional(14.0),
            p.muted,
        );
        painter.text(
            egui::pos2(x + 36.0, y),
            egui::Align2::LEFT_CENTER,
            &node.name,
            egui::FontId::new(13.0, theme::semibold_family()),
            p.foreground,
        );
        painter.text(
            egui::pos2(rect.right() - 12.0, y),
            egui::Align2::RIGHT_CENTER,
            node.total.to_string(),
            egui::FontId::proportional(11.0),
            p.muted,
        );
    }
    response
}

/// Everything a folder row does besides drawing: a click opens or closes it, it drags onto
/// another folder, takes drops, and its context menu is [`folder_menu`].
pub fn folder_row_actions(
    ui: &Ui,
    response: &egui::Response,
    state: &mut AppState,
    path: &[String],
) {
    if response.clicked() {
        state.send(wb(W::ToggleFolder(path.to_vec())));
    }
    response.dnd_set_drag_payload(DraggedFolder(path.to_vec()));
    if response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    drop_target(ui, response, state, path);
    response.context_menu(|ui| folder_menu(ui, state, path));
}

/// The drag-and-drop payload of a saved connection row.
pub(crate) struct DraggedConnection(pub(crate) uuid::Uuid);

/// The drag-and-drop payload of a folder row.
pub(crate) struct DraggedFolder(pub(crate) FolderPath);

/// Drops a dragged connection or folder on `response` into `folder` (the top level when empty),
/// highlighting the target while hovered when the drop is allowed (a folder never goes into
/// itself or a folder below it).
pub(crate) fn drop_target(
    ui: &Ui,
    response: &egui::Response,
    state: &mut AppState,
    folder: &[String],
) {
    // Releasing takes the payload whatever its type: only a connection's or a folder's is
    // taken here, so a table dragged from the explorer reaches the transfer drop target.
    let allowed = if let Some(dragged) = response.dnd_hover_payload::<DraggedConnection>() {
        state
            .saved_connections
            .iter()
            .find(|d| d.id == dragged.0)
            .is_some_and(|d| connection_folder(d) != folder)
    } else if let Some(dragged) = response.dnd_hover_payload::<DraggedFolder>() {
        can_move_folder(state, &dragged.0, folder)
    } else {
        return;
    };
    if !allowed {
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
        state.send(wb(W::MoveConnection {
            id: dragged.0,
            folder: folder.to_vec(),
        }));
    } else if let Some(dragged) = response.dnd_release_payload::<DraggedFolder>() {
        state.send(wb(moved_folder(&dragged.0, folder)));
    }
}

/// The command moving folder `from` into `parent`, keeping its name.
fn moved_folder(from: &[String], parent: &[String]) -> W {
    let mut to = parent.to_vec();
    to.extend(from.last().cloned());
    W::MoveFolder {
        from: from.to_vec(),
        to,
    }
}

// ---- menus ------------------------------------------------------------------------------------

/// The hierarchy as indented menu items (every folder, in tree order), for a "Move to folder"
/// submenu; `offer(path)` says whether a folder is listed, `enabled(path)` whether it can be
/// chosen. Answers the folder clicked.
fn hierarchy_items(
    ui: &mut Ui,
    tree: &FolderTree,
    offer: impl Fn(&[String]) -> bool,
    enabled: impl Fn(&[String]) -> bool,
) -> Option<FolderPath> {
    let mut chosen = None;
    for item in tree.flatten(|_| false) {
        let Item::Folder { node, depth } = item else {
            continue;
        };
        let node = &tree.nodes[node];
        if !offer(&node.path) {
            continue;
        }
        let indent = "    ".repeat(depth);
        if ui
            .add_enabled(
                enabled(&node.path),
                egui::Button::new(format!("{indent}{}  {}", icons::FOLDER, node.name)),
            )
            .clicked()
        {
            chosen = Some(node.path.clone());
        }
    }
    chosen
}

/// The "Move to folder" submenu of a connection: the folders as a tree (the current one left
/// out), "(no folder)" when it is in one, and "New folder…", which asks the name of a new
/// top-level folder and moves the connection into it.
pub fn move_to_folder_menu(ui: &mut Ui, state: &mut AppState, descriptor: &ConnectionDescriptor) {
    let current = connection_folder(descriptor);
    let id = descriptor.id;
    let tree = FolderTree::of_state(state);
    let mut chosen = hierarchy_items(ui, &tree, |p| p != current.as_slice(), |_| true);
    if !current.is_empty() && ui.button(t("Connections_NoFolder")).clicked() {
        chosen = Some(Vec::new());
    }
    ui.separator();
    if ui.button(t("Connections_NewFolderItem")).clicked() {
        ui.close();
        let taken = child_names(
            &state.saved_connections,
            &state.connection_folders.user,
            &[],
        );
        state.send(
            NamePrompt::sending(
                t("Explorer_NewFolder"),
                t("Explorer_NewFolder"),
                "",
                move |name| {
                    wb(W::MoveConnection {
                        id,
                        folder: vec![name],
                    })
                },
            )
            .check(move |name| sibling_check(&taken, name))
            .command(),
        );
    }
    if let Some(folder) = chosen {
        ui.close();
        state.send(wb(W::MoveConnection { id, folder }));
    }
}

/// The name check of a prompt for a folder beside `taken`.
fn sibling_check(taken: &[String], name: &str) -> Option<&'static str> {
    folder_name_problem(name).or_else(|| {
        taken
            .iter()
            .any(|n| same_folder_name(n, name.trim()))
            .then_some("Folders_NameTaken")
    })
}

/// A folder's context menu: New query on this folder (its connections, nested ones included),
/// New subfolder…, Rename…, Move to folder (the hierarchy and "Top level") and Delete folder.
pub fn folder_menu(ui: &mut Ui, state: &mut AppState, path: &[String]) {
    let Some((name, parent)) = path.split_last() else {
        return;
    };
    // Held while the menu is open only: the saved list is shared, not cloned.
    let saved = state.saved_connections.clone();
    let inside: Vec<&ConnectionDescriptor> = saved
        .iter()
        .filter(|d| folder_within(&connection_folder(d), path))
        .collect();
    crate::tools::connections::folder_query_entry(ui, state, &inside);
    ui.separator();
    if ui
        .button(format!(
            "{}  {}",
            egui_phosphor::regular::FOLDER_SIMPLE_PLUS,
            t("Folders_NewSubfolder")
        ))
        .clicked()
    {
        ui.close();
        let taken = child_names(
            &state.saved_connections,
            &state.connection_folders.user,
            path,
        );
        let base = path.to_vec();
        state.send(
            NamePrompt::sending(
                t("Folders_NewSubfolderTitle"),
                t("Folders_NewSubfolderTitle"),
                "",
                move |name| {
                    let mut path = base;
                    path.push(name);
                    wb(W::CreateFolder(path))
                },
            )
            .check(move |name| sibling_check(&taken, name))
            .command(),
        );
    }
    if ui
        .button(format!("{}  {}", icons::EDIT, t("Common_RenameItem")))
        .clicked()
    {
        ui.close();
        let mut taken = child_names(
            &state.saved_connections,
            &state.connection_folders.user,
            parent,
        );
        // The folder keeps its own name (a change of case included).
        taken.retain(|n| n != name);
        let from = path.to_vec();
        state.send(
            NamePrompt::sending(
                t("Connections_RenameFolder"),
                t("Connections_RenameFolder"),
                name.as_str(),
                move |new| {
                    let mut to = from.clone();
                    if let Some(last) = to.last_mut() {
                        *last = new;
                    }
                    wb(W::MoveFolder { from, to })
                },
            )
            .check(move |text| sibling_check(&taken, text))
            .command(),
        );
    }
    ui.menu_button(t("Connection_MoveToFolder"), |ui| {
        let mut chosen = None;
        if !parent.is_empty() && ui.button(t("Folders_TopLevel")).clicked() {
            chosen = Some(Vec::new());
        }
        let tree = FolderTree::of_state(state);
        chosen = chosen.or(hierarchy_items(
            ui,
            &tree,
            |p| !folder_within(p, path),
            |p| can_move_folder(state, path, p),
        ));
        if let Some(target) = chosen {
            ui.close();
            state.send(wb(moved_folder(path, &target)));
        }
    });
    ui.separator();
    if ui
        .button(
            RichText::new(format!("{}  {}", icons::DELETE, t("Explorer_DeleteFolder")))
                .color(Palette::of(ui.ctx()).danger),
        )
        .clicked()
    {
        ui.close();
        state.send(wb(W::DeleteFolder(path.to_vec())));
    }
}

/// What deleting folder `path` would take: the connections inside (nested ones included) and
/// the folders below it.
pub fn contents(state: &AppState, path: &[String]) -> (Vec<uuid::Uuid>, usize) {
    let connections = state
        .saved_connections
        .iter()
        .filter(|d| folder_within(&connection_folder(d), path))
        .map(|d| d.id)
        .collect();
    let tree = FolderTree::of_state(state);
    let below = tree.find(path).map_or(0, |n| {
        let mut count = 0;
        let mut stack = tree.nodes[n].folders.clone();
        while let Some(c) = stack.pop() {
            count += 1;
            stack.extend(&tree.nodes[c].folders);
        }
        count
    });
    (connections, below)
}

/// The confirmation a non-empty folder's Delete opens: delete the contents too (stating how
/// many connections are forgotten, with a box to tick), move them to the top level, or Cancel.
pub fn delete_confirmation(
    path: &[String],
    connections: usize,
    subfolders: usize,
) -> crate::overlays::confirmation::Confirmation {
    let name = path.last().map(String::as_str).unwrap_or_default();
    let confirmation = crate::overlays::confirmation::Confirmation::new(
        t("Explorer_DeleteFolder"),
        tf(
            "Folders_DeleteMessage",
            &[&name, &connections.to_string(), &subfolders.to_string()],
        ),
        t("Folders_DeleteContents"),
        vec![wb(W::DeleteFolderWith {
            path: path.to_vec(),
            forget: true,
        })],
    )
    .alternative(
        t("Folders_MoveContentsUp"),
        vec![wb(W::DeleteFolderWith {
            path: path.to_vec(),
            forget: false,
        })],
    );
    if connections > 0 {
        confirmation.acknowledge(tf("Folders_ForgetCount", &[&connections.to_string()]))
    } else {
        confirmation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> FolderPath {
        gogosql_abstractions::connection_options::split_folder(text)
    }

    #[test]
    fn the_tree_nests_sorts_and_counts_nested_connections() {
        let rows = [p("b/x"), p("a"), p("b"), p("")];
        let tree = FolderTree::build(
            &[p("b/empty")],
            rows.iter().enumerate().map(|(i, r)| (i, r.as_slice())),
        );
        let b = tree.find(&p("b")).unwrap();
        assert_eq!(tree.nodes[b].total, 2);
        assert_eq!(tree.nodes[0].total, 4);
        let lines = tree.flatten(|_| false);
        let names: Vec<String> = lines
            .iter()
            .map(|i| match i {
                Item::Folder { node, depth } => format!("{depth}:{}", tree.nodes[*node].name),
                Item::Row { row, depth } => format!("{depth}:#{row}"),
            })
            .collect();
        assert_eq!(
            names,
            [
                "0:a", "1:#1", "0:b", "1:empty", "1:x", "2:#0", "1:#2", "0:#3"
            ]
        );
        // A closed folder hides what is inside it.
        let closed = tree.flatten(|path| path == ["b"]);
        assert_eq!(closed.len(), 4);
    }

    #[test]
    fn remapping_merges_and_drops() {
        let mut folders = ConnectionFolders {
            user: vec![p("a"), p("b"), p("a/sub"), p("c")],
            collapsed: [p("a/sub")].into_iter().collect(),
            rev: 0,
        };
        let (from, to) = (p("a"), p("b"));
        folders.remap(|f| {
            gogosql_abstractions::connection_options::rebased_folder(f, &from, &to)
                .or_else(|| Some(f.clone()))
        });
        assert_eq!(folders.user, [p("b"), p("b/sub"), p("c")]);
        assert!(folders.is_collapsed(&p("b/sub")));
    }
}
