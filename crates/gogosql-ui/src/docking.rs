//! The docked workspace: tools on the left (Explorer, Connections),
//! documents in the centre, tools along the bottom (Properties, Task center, Notifications,
//! Messages, Query history).
//!
//! Documents live *in* the dock tree as `Box<dyn Document>`; closing one always goes through
//! [`AppCommand::CloseDocuments`], so the unsaved-work question is asked in one place.

use crate::commands::AppCommand;
use crate::documents::{Document, DocumentId};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::theme::Palette;
use crate::tools::Tools;
use egui::{Color32, CornerRadius, Id, Margin, Stroke, Ui, WidgetText};
use egui_dock::tab_viewer::OnCloseResponse;
use egui_dock::{DockEdge, DockState, MinimizedTab, NodeIndex, SurfaceIndex, TabViewer};

/// The tool panels of the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ToolKind {
    Explorer,
    Connections,
    Properties,
    TaskCenter,
    Notifications,
    Messages,
    QueryHistory,
    Bookmarks,
    Assistant,
    PgListen,
    Cart,
    /// The work sessions, their connections and tabs.
    Sessions,
}

impl ToolKind {
    pub const LEFT: [ToolKind; 3] = [
        ToolKind::Explorer,
        ToolKind::Connections,
        ToolKind::Sessions,
    ];
    pub const BOTTOM: [ToolKind; 5] = [
        ToolKind::Properties,
        ToolKind::TaskCenter,
        ToolKind::Notifications,
        ToolKind::Messages,
        ToolKind::QueryHistory,
    ];

    /// The localization key of the panel's title.
    pub fn title_key(self) -> &'static str {
        match self {
            Self::Explorer => "Panel_ObjectExplorer",
            Self::Connections => "Panel_Connections",
            Self::Properties => "Panel_Properties",
            Self::TaskCenter => "Panel_TaskCenter",
            Self::Notifications => "Panel_Notifications",
            Self::Messages => "Panel_Messages",
            Self::QueryHistory => "Panel_QueryHistory",
            Self::Bookmarks => "Panel_Bookmarks",
            Self::Assistant => "Assistant_Title",
            Self::PgListen => "PgListen_Title",
            Self::Cart => "Panel_Cart",
            Self::Sessions => "Panel_Sessions",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Explorer => icons::EXPLORER,
            Self::Connections => icons::DATABASE,
            Self::Properties => icons::PROPERTIES,
            Self::TaskCenter => icons::TASKS,
            Self::Notifications => icons::BELL,
            Self::Messages => icons::MESSAGES,
            Self::QueryHistory => icons::HISTORY,
            Self::Bookmarks => egui_phosphor::regular::BOOKMARK_SIMPLE,
            Self::Assistant => egui_phosphor::regular::SPARKLE,
            Self::PgListen => egui_phosphor::regular::BROADCAST,
            Self::Cart => egui_phosphor::regular::SHOPPING_CART,
            Self::Sessions => egui_phosphor::regular::STACK,
        }
    }

    pub fn is_left(self) -> bool {
        Self::LEFT.contains(&self) || self == Self::Bookmarks
    }
}

/// One tab of the dock.
pub enum Tab {
    Tool(ToolKind),
    Document(Box<dyn Document>),
}

impl Tab {
    pub fn document_id(&self) -> Option<DocumentId> {
        match self {
            Tab::Document(d) => Some(d.id()),
            Tab::Tool(_) => None,
        }
    }
}

/// The default layout: a left column of 24 % with the work sessions on top (they are the centre
/// of the app, so they get their own group, never a tab squeezed beside others) and the explorer
/// below; the bottom 26 % of the centre column holds the other tools.
pub fn default_layout(documents: Vec<Box<dyn Document>>) -> DockState<Tab> {
    let mut dock = DockState::new(documents.into_iter().map(Tab::Document).collect());
    let surface = dock.main_surface_mut();
    let [center, left] = surface.split_left(
        NodeIndex::root(),
        0.24,
        ToolKind::LEFT
            .iter()
            .filter(|k| **k != ToolKind::Sessions)
            .map(|k| Tab::Tool(*k))
            .collect(),
    );
    surface.split_above(left, 0.28, vec![Tab::Tool(ToolKind::Sessions)]);
    surface.split_below(
        center,
        0.70,
        ToolKind::BOTTOM.iter().map(|k| Tab::Tool(*k)).collect(),
    );
    dock
}

/// What a saved layout holds per tab: documents are not saved (they are work, not layout), only
/// where they went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SavedTab {
    Tool(ToolKind),
    DocumentArea,
}

/// The layout file's name in the user data folder.
pub const LAYOUT_FILE: &str = "layout.json";

/// The layout as JSON: tools where they are, each document replaced by a marker of the area.
pub fn layout_to_json(dock: &DockState<Tab>) -> Option<String> {
    let saved = dock.map_tabs(|tab| match tab {
        Tab::Tool(kind) => SavedTab::Tool(*kind),
        Tab::Document(_) => SavedTab::DocumentArea,
    });
    serde_json::to_string(&saved).ok()
}

/// Rebuilds a saved layout around `documents`: they go where the first document marker was
/// (other markers are dropped). A file that does not read, or holds no tool, is ignored: the
/// caller falls back to the default layout.
pub fn layout_from_json(
    json: &str,
    documents: Vec<Box<dyn Document>>,
) -> Result<DockState<Tab>, Vec<Box<dyn Document>>> {
    // Rects of nodes never laid out are infinite, which JSON writes as null; they are
    // recomputed on the first frame, so any number does.
    let json = json
        .replace("\"x\":null", "\"x\":0.0")
        .replace("\"y\":null", "\"y\":0.0");
    let saved = match serde_json::from_str::<DockState<SavedTab>>(&json) {
        Ok(saved) => saved,
        Err(error) => {
            tracing::debug!(target: "gogosql_ui", "The saved layout does not read: {error}");
            return Err(documents);
        }
    };
    if saved
        .iter_all_tabs()
        .all(|(_, t)| *t == SavedTab::DocumentArea)
    {
        return Err(documents);
    }
    let mut seen = std::collections::HashSet::new();
    let mut rest = documents.into_iter();
    let mut first_document = rest.next();
    let mut dock = saved.filter_map_tabs(|tab| match tab {
        // A tool saved twice (an old or edited file) appears once.
        SavedTab::Tool(kind) => seen.insert(*kind).then_some(Tab::Tool(*kind)),
        SavedTab::DocumentArea => first_document.take().map(Tab::Document),
    });
    if dock.main_surface().is_empty() {
        return Err(first_document.into_iter().chain(rest).collect());
    }
    if let Some(document) = first_document {
        open_document(&mut dock, document);
    }
    for document in rest {
        open_document(&mut dock, document);
    }
    Ok(dock)
}

/// Every document of the dock, in tree order.
pub fn documents(dock: &DockState<Tab>) -> impl Iterator<Item = &dyn Document> {
    dock.iter_all_tabs().filter_map(|(_, tab)| match tab {
        Tab::Document(d) => Some(d.as_ref()),
        Tab::Tool(_) => None,
    })
}

/// Finds a document by id.
pub fn document_mut(dock: &mut DockState<Tab>, id: DocumentId) -> Option<&mut Box<dyn Document>> {
    dock.iter_all_tabs_mut().find_map(|(_, tab)| match tab {
        Tab::Document(d) if d.id() == id => Some(d),
        _ => None,
    })
}

/// Takes a document out of the dock (to move it to another work session's dock): no close
/// hook runs, the document lives on wherever it goes.
pub fn take_document(dock: &mut DockState<Tab>, id: DocumentId) -> Option<Box<dyn Document>> {
    let path = dock.find_tab_from(|t| matches!(t, Tab::Document(d) if d.id() == id))?;
    match dock.remove_tab(path)? {
        Tab::Document(d) => Some(d),
        Tab::Tool(_) => None,
    }
}

/// The leaf documents open into: one that already holds a document, else the largest leaf that
/// holds no tool.
fn document_leaf(dock: &DockState<Tab>) -> Option<(SurfaceIndex, NodeIndex)> {
    let mut fallback = None;
    for (path, leaf) in dock.iter_leaves() {
        if path.surface != SurfaceIndex::main() {
            continue;
        }
        if leaf.tabs.iter().any(|t| matches!(t, Tab::Document(_))) {
            return Some((path.surface, path.node));
        }
        if leaf.tabs.iter().all(|t| !matches!(t, Tab::Tool(_))) && fallback.is_none() {
            fallback = Some((path.surface, path.node));
        }
    }
    fallback
}

/// Opens a document in the document area and brings it to the front.
pub fn open_document(dock: &mut DockState<Tab>, document: Box<dyn Document>) {
    let id = document.id();
    match document_leaf(dock) {
        Some((surface, node)) => {
            if let Ok(leaf) = dock.leaf_mut(egui_dock::NodePath { surface, node }) {
                leaf.append_tab(Tab::Document(document));
            }
        }
        None => {
            // Every document was closed and its area went with it (the bottom tools grew into
            // its place). The area is made again where it was: above the bottom tools, or right
            // of the left tools when there are no bottom ones.
            let tools_leaf = |left: bool| {
                dock.iter_leaves()
                    .find(|(_, leaf)| {
                        leaf.tabs
                            .iter()
                            .any(|t| matches!(t, Tab::Tool(k) if k.is_left() == left))
                    })
                    .map(|(p, _)| p.node)
            };
            let tab = Tab::Document(document);
            if let Some(node) = tools_leaf(false) {
                dock.main_surface_mut().split_above(node, 0.70, vec![tab]);
            } else if let Some(node) = tools_leaf(true) {
                dock.main_surface_mut().split_right(node, 0.24, vec![tab]);
            } else {
                dock.main_surface_mut().push_to_first_leaf(tab);
            }
        }
    }
    focus_document(dock, id);
}

/// Brings a document to the front of its leaf and focuses the leaf.
pub fn focus_document(dock: &mut DockState<Tab>, id: DocumentId) {
    if let Some(path) = dock.find_tab_from(|t| t.document_id() == Some(id)) {
        let _ = dock.set_active_tab(path);
        dock.set_focused_node_and_surface(egui_dock::NodePath {
            surface: path.surface,
            node: path.node,
        });
    }
}

/// Shows a tool, adding it back where its group lives when it was closed.
pub fn show_tool(dock: &mut DockState<Tab>, kind: ToolKind) {
    if let Some(path) = dock.find_tab_from(|t| matches!(t, Tab::Tool(k) if *k == kind)) {
        let _ = dock.set_active_tab(path);
        return;
    }
    let group_leaf = dock
        .iter_leaves()
        .find(|(_, leaf)| {
            leaf.tabs
                .iter()
                .any(|t| matches!(t, Tab::Tool(k) if k.is_left() == kind.is_left()))
        })
        .map(|(p, _)| p);
    match group_leaf {
        Some(path) => {
            if let Ok(leaf) = dock.leaf_mut(path) {
                leaf.append_tab(Tab::Tool(kind));
                let index = leaf.tabs.len() - 1;
                let _ = leaf.set_active_tab(index);
            }
        }
        None => {
            let surface = dock.main_surface_mut();
            if kind.is_left() {
                surface.split_left(NodeIndex::root(), 0.24, vec![Tab::Tool(kind)]);
            } else {
                surface.split_below(NodeIndex::root(), 0.74, vec![Tab::Tool(kind)]);
            }
        }
    }
}

/// The dock style built from the palette.
pub fn dock_style(ui: &Ui) -> egui_dock::Style {
    let p = Palette::of(ui.ctx());
    let mut style = egui_dock::Style::from_egui(ui.style());
    style.dock_area_padding = Some(Margin::same(0));
    style.main_surface_border_stroke = Stroke::NONE;
    style.separator.width = 1.0;
    style.separator.extra_interact_width = 6.0;
    style.separator.color_idle = p.border;
    style.separator.color_hovered = p.accent;
    style.separator.color_dragged = p.accent;

    style.tab_bar.bg_fill = p.bg;
    style.tab_bar.height = crate::theme::TAB_HEIGHT;
    style.tab_bar.hline_color = p.border;
    style.tab_bar.corner_radius = CornerRadius::ZERO;
    style.tab_bar.fill_tab_bar = false;

    // The active tab merges with its body and carries the 2 px accent line on top; the others
    // are text on the strip. Radius `sm`, top corners only.
    let r = crate::theme::RADIUS_SM;
    let radius = CornerRadius {
        nw: r,
        ne: r,
        sw: 0,
        se: 0,
    };
    style.tab.active.bg_fill = p.surface;
    style.tab.active.text_color = p.ink;
    style.tab.active.outline_color = p.border;
    style.tab.active.corner_radius = radius;
    style.tab.focused.bg_fill = p.surface;
    style.tab.focused.text_color = p.ink;
    style.tab.focused.outline_color = p.border;
    style.tab.focused.corner_radius = radius;
    style.tab.inactive.bg_fill = Color32::TRANSPARENT;
    style.tab.inactive.text_color = p.ink_muted;
    style.tab.inactive.outline_color = Color32::TRANSPARENT;
    style.tab.inactive.corner_radius = radius;
    style.tab.hovered.bg_fill = p.surface_hover;
    style.tab.hovered.text_color = p.ink;
    style.tab.active.outline_color = Color32::TRANSPARENT;
    style.tab.focused.outline_color = Color32::TRANSPARENT;
    style.tab.hovered.outline_color = Color32::TRANSPARENT;
    style.tab.hovered.corner_radius = radius;
    style.tab.active_with_kb_focus = style.tab.active.clone();
    style.tab.inactive_with_kb_focus = style.tab.inactive.clone();
    style.tab.focused_with_kb_focus = style.tab.focused.clone();
    style.tab.hline_below_active_tab_name = false;
    style.tab.active_top_line = Stroke::new(crate::theme::STROKE_FOCUS, p.accent);
    style.tab.spacing = 4.0;
    style.tab.tab_body.bg_fill = p.surface;
    style.tab.tab_body.stroke = Stroke::NONE;
    style.tab.tab_body.inner_margin = Margin::same(0);
    style.tab.tab_body.corner_radius = CornerRadius::ZERO;

    style.buttons.close_tab_bg_fill = p.surface_hover;
    style.buttons.close_tab_color = p.ink_muted;
    style.buttons.close_tab_active_color = p.ink;

    style.overlay.selection_color = p.accent.gamma_multiply(0.5);
    style.overlay.button_color = p.accent_soft;
    style.overlay.button_border_stroke = Stroke::new(1.0, p.accent);
    style
}

/// Tab captions built once per change, not per tab per frame: keyed by everything a caption
/// shows (title, unsaved mark, connection colour, unread count, language), bounded.
#[derive(Default)]
pub struct TabTitles {
    entries: std::collections::HashMap<Id, (u64, WidgetText, String)>,
}

impl TabTitles {
    const MAX: usize = 256;

    fn get(
        &mut self,
        id: Id,
        key: u64,
        build: impl FnOnce() -> (WidgetText, String),
    ) -> &(u64, WidgetText, String) {
        if self.entries.get(&id).is_none_or(|(k, _, _)| *k != key) {
            if self.entries.len() >= Self::MAX {
                self.entries.clear();
            }
            let (text, plain) = build();
            self.entries.insert(id, (key, text, plain));
        }
        &self.entries[&id]
    }
}

/// Draws tools and documents into the dock.
pub struct ShellTabViewer<'a> {
    pub state: &'a mut AppState,
    pub tools: &'a mut Tools,
    pub titles: &'a mut TabTitles,
}

impl ShellTabViewer<'_> {
    /// The caption of a tab, from the cache when nothing it shows changed.
    fn caption(&mut self, tab: &Tab) -> &(u64, WidgetText, String) {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        gogosql_localization::version().hash(&mut h);
        match tab {
            Tab::Tool(kind) => {
                let id = Id::unique(("tool", *kind));
                let unread = if *kind == ToolKind::Notifications {
                    self.state.notifications.unread_count()
                } else {
                    0
                };
                unread.hash(&mut h);
                self.titles.get(id, h.finish(), || {
                    let mut title = format!("{}  {}", kind.icon(), t(kind.title_key()));
                    if unread > 0 {
                        title.push_str(&format!("  ({unread})"));
                    }
                    (
                        WidgetText::RichText(std::sync::Arc::new(
                            egui::RichText::new(title.as_str()).font(crate::theme::font::label()),
                        )),
                        title,
                    )
                })
            }
            Tab::Document(d) => {
                let id = Id::unique(("document", d.id()));
                d.hash_title(&mut h);
                // A buffer never saved holds unsaved work too: the dot marks every tab whose
                // work exists nowhere else.
                let dirty = d.has_unsaved_work()
                    || d.has_unapplied_grid_edits()
                    || d.status().pending_transaction;
                // A connection with its own colour marks its tabs with a band.
                let color = d.session().and_then(|s| {
                    gogosql_abstractions::connection_options::connection_color(s.descriptor())
                });
                // A tab waiting for its save to close says so.
                let saving = self.state.closing_documents.contains(&d.id());
                // The unsaved dot follows the theme.
                let dark = crate::theme::Palette::of(&self.state.ctx).dark;
                (dirty, color, saving, dark).hash(&mut h);
                let icon = d.icon();
                self.titles.get(id, h.finish(), || {
                    let title = d.title();
                    let text = if saving {
                        format!("{icon}  {}", tf("Shell_TabSaving", &[&title]))
                    } else {
                        format!("{icon}  {title}")
                    };
                    let font = crate::theme::font::label();
                    let plain = |color| egui::TextFormat {
                        color,
                        font_id: font.clone(),
                        ..Default::default()
                    };
                    let mut job = egui::text::LayoutJob::default();
                    // The connection's colour: a 3 px band before the name, never a fill.
                    if let Some(rgb) = color {
                        job.append(
                            "\u{258D}",
                            0.0,
                            egui::TextFormat {
                                color: crate::theme::rgb(rgb),
                                font_id: egui::FontId::monospace(13.0),
                                ..Default::default()
                            },
                        );
                    }
                    // Unsaved work: a dot in the run colour before the name.
                    if dirty {
                        let run = crate::theme::Palette::for_dark(dark).run;
                        job.append("\u{25CF}", 2.0, plain(run));
                    }
                    // PLACEHOLDER: the dock paints the name in the tab state's colour.
                    job.append(&text, 4.0, plain(egui::Color32::PLACEHOLDER));
                    let plain_text = if dirty { format!("• {text}") } else { text };
                    (WidgetText::LayoutJob(job.into()), plain_text)
                })
            }
        }
    }
}

impl TabViewer for ShellTabViewer<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> Id {
        match tab {
            Tab::Tool(kind) => Id::unique(("tool", *kind)),
            Tab::Document(d) => Id::unique(("document", d.id())),
        }
    }

    fn title(&mut self, tab: &mut Tab) -> WidgetText {
        self.caption(tab).1.clone()
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Tab) {
        // Ctrl+F7 lands on this anchor; Tab continues inside the panel, Shift+F10 opens the
        // tab's own menu.
        let id = self.id(tab);
        let anchor = {
            let label = &self.caption(tab).2;
            crate::workspace::keyboard::panel_anchor(ui, id, label)
        };
        if let Tab::Document(d) = tab {
            let popup = egui::Popup::menu(&anchor).id(id.with("tab_menu"));
            let popup = if anchor.has_focus() && crate::workspace::keyboard::consume_context_key(ui)
            {
                popup.open_memory(Some(egui::SetOpenCommand::Bool(true)))
            } else {
                popup.open_memory(None)
            };
            let doc_id = d.id();
            popup.show(|ui| {
                if ui.button(t("Common_Close")).clicked() {
                    self.state.send(AppCommand::CloseDocuments {
                        ids: vec![doc_id],
                        force: false,
                    });
                    ui.close();
                }
            });
        }
        match tab {
            Tab::Tool(kind) => self.tools.ui(*kind, ui, self.state),
            Tab::Document(d) => d.ui(ui, self.state),
        }
    }

    fn on_close(&mut self, tab: &mut Tab) -> OnCloseResponse {
        match tab {
            Tab::Tool(_) => OnCloseResponse::Close,
            Tab::Document(d) => {
                // Closing goes through the shell, which asks about unsaved work first.
                self.state.send(AppCommand::CloseDocuments {
                    ids: vec![d.id()],
                    force: false,
                });
                OnCloseResponse::Ignore
            }
        }
    }

    fn context_menu(&mut self, ui: &mut Ui, tab: &mut Tab, _path: egui_dock::NodePath) {
        match tab {
            Tab::Document(d) => {
                if self.state.closing_documents.contains(&d.id())
                    && ui.button(t("Dock_CancelClose")).clicked()
                {
                    self.state.send(AppCommand::CancelClose(d.id()));
                    ui.close();
                }
                if ui.button(t("Common_Close")).clicked() {
                    self.state.send(AppCommand::CloseDocuments {
                        ids: vec![d.id()],
                        force: false,
                    });
                    ui.close();
                }
                if ui.button(t("Dock_CloseOthers")).clicked() {
                    self.state.send(AppCommand::CloseOtherDocuments(d.id()));
                    ui.close();
                }
                if ui.button(t("Dock_CloseAll")).clicked() {
                    self.state.send(AppCommand::CloseAllDocuments);
                    ui.close();
                }
            }
            // Close follows, added by the dock itself.
            Tab::Tool(kind) => {
                if ui.button(t("Dock_Minimize")).clicked() {
                    self.state.send(AppCommand::MinimizeTool(*kind));
                    ui.close();
                }
                if ui.button(t("Dock_Move")).clicked() {
                    self.state.send(AppCommand::MoveTool(*kind));
                    ui.close();
                }
            }
        }
    }

    fn is_minimizable(&self, tab: &Tab) -> bool {
        matches!(tab, Tab::Tool(_))
    }

    fn on_minimize(&mut self, tab: &mut Tab) {
        if let Tab::Tool(kind) = tab {
            self.state.send(AppCommand::MinimizeTool(*kind));
        }
    }

    fn scroll_bars(&self, _tab: &Tab) -> [bool; 2] {
        // Every view manages its own scrolling: grids and editors must fill the tab exactly.
        [false, false]
    }

    fn allowed_in_windows(&self, _tab: &mut Tab) -> bool {
        false
    }
}

/// Where a tool panel was when it was hidden, so it can return to the same group and position.
/// **Memento** pattern: the dock's own state is not touched beyond removing the tab.
#[derive(Debug, Clone, Copy)]
pub struct HiddenTool {
    path: egui_dock::TabPath,
}

/// Removes a tool panel from the dock, remembering where it was. `None` when it was not open.
/// A minimized panel is taken off its strip, remembering where it was docked.
pub fn hide_tool(dock: &mut DockState<Tab>, kind: ToolKind) -> Option<HiddenTool> {
    if let Some(index) = minimized_index(dock, kind) {
        let minimized = dock.minimized_mut().remove(index);
        return Some(HiddenTool {
            path: minimized.origin,
        });
    }
    let path = dock.find_tab_from(|t| matches!(t, Tab::Tool(k) if *k == kind))?;
    dock.remove_tab(path)?;
    Some(HiddenTool { path })
}

// ---- minimized tool panels -------------------------------------------------------------------
//
// A minimized panel leaves the tree for the dock's own list (vendored egui_dock patch), which
// keeps the tab, the place it left, the edge it sat against and its size: a **Memento** saved
// with the layout and dropped with it by Reset layout.

/// Where `kind` sits in the minimized list, if it is minimized.
pub fn minimized_index(dock: &DockState<Tab>, kind: ToolKind) -> Option<usize> {
    dock.minimized()
        .iter()
        .position(|m| matches!(m.tab, Tab::Tool(k) if k == kind))
}

/// The minimized tool panels, in the order they were minimized.
pub fn minimized_tools(dock: &DockState<Tab>) -> impl Iterator<Item = (ToolKind, DockEdge, f32)> {
    dock.minimized().iter().filter_map(|m| match m.tab {
        Tab::Tool(kind) => Some((kind, m.edge, m.extent)),
        Tab::Document(_) => None,
    })
}

/// The edge a leaf sits against and its size across that edge: the bottom for a wide leaf on
/// the bottom edge, else the left or right edge it touches; a leaf touching none (or never laid
/// out) goes by the panel's usual side.
fn edge_of(dock: &DockState<Tab>, node: egui_dock::NodePath, kind: ToolKind) -> (DockEdge, f32) {
    const NEAR: f32 = 2.0;
    let area = dock.main_surface()[NodeIndex::root()].rect();
    let leaf = dock[node].rect();
    if let (Some(a), Some(r)) = (area, leaf)
        && a.is_finite()
        && r.is_finite()
    {
        let bottom = (r.bottom() - a.bottom()).abs() < NEAR;
        let left = (r.left() - a.left()).abs() < NEAR;
        let right = (r.right() - a.right()).abs() < NEAR;
        if bottom && r.width() > r.height() {
            return (DockEdge::Bottom, r.height());
        }
        if left && !right {
            return (DockEdge::Left, r.width());
        }
        if right && !left {
            return (DockEdge::Right, r.width());
        }
        if bottom {
            return (DockEdge::Bottom, r.height());
        }
    }
    if kind.is_left() {
        (DockEdge::Left, 280.0)
    } else {
        (DockEdge::Bottom, 220.0)
    }
}

/// Minimizes a docked tool panel to the strip of its edge. `false` when it is not docked.
pub fn minimize_tool(dock: &mut DockState<Tab>, kind: ToolKind) -> bool {
    let Some(path) = dock.find_tab_from(|t| matches!(t, Tab::Tool(k) if *k == kind)) else {
        return false;
    };
    let (edge, extent) = edge_of(dock, path.node_path(), kind);
    let Some(tab) = dock.remove_tab(path) else {
        return false;
    };
    dock.minimized_mut().push(MinimizedTab {
        tab,
        origin: path,
        edge,
        extent,
    });
    true
}

/// Docks a minimized panel back, in front: into the group it left when that group of tools is
/// still there, otherwise in a new group along its edge, as wide (or tall) as it was.
pub fn restore_minimized(dock: &mut DockState<Tab>, kind: ToolKind) {
    let Some(index) = minimized_index(dock, kind) else {
        return;
    };
    let MinimizedTab {
        tab,
        origin,
        edge,
        extent,
    } = dock.minimized_mut().remove(index);
    if let Ok(leaf) = dock.leaf_mut(origin.node_path())
        && leaf.tabs.iter().any(|t| matches!(t, Tab::Tool(_)))
    {
        let at = origin.tab.0.min(leaf.tabs.len());
        leaf.insert_tab(at, tab);
        leaf.active = egui_dock::TabIndex(at);
        return;
    }
    let surface = dock.main_surface_mut();
    let area = surface[NodeIndex::root()].rect().filter(|r| r.is_finite());
    let share = |across: Option<f32>| {
        across
            .filter(|a| *a > 0.0)
            .map_or(0.25, |a| (extent / a).clamp(0.1, 0.6))
    };
    match edge {
        DockEdge::Left => {
            surface.split_left(NodeIndex::root(), share(area.map(|r| r.width())), vec![tab]);
        }
        DockEdge::Right => {
            let f = share(area.map(|r| r.width()));
            surface.split_right(NodeIndex::root(), 1.0 - f, vec![tab]);
        }
        DockEdge::Bottom => {
            let f = share(area.map(|r| r.height()));
            surface.split_below(NodeIndex::root(), 1.0 - f, vec![tab]);
        }
    }
}

/// Closes a minimized panel: it leaves the strip. `false` when it was not minimized.
pub fn close_minimized(dock: &mut DockState<Tab>, kind: ToolKind) -> bool {
    match minimized_index(dock, kind) {
        Some(index) => {
            dock.minimized_mut().remove(index);
            true
        }
        None => false,
    }
}

/// Starts moving a docked tool panel as press-and-hold does: it follows the pointer until a
/// click drops it on a dock target (vendored egui_dock patch).
pub fn start_move(dock: &mut DockState<Tab>, kind: ToolKind) {
    if let Some(path) = dock.find_tab_from(|t| matches!(t, Tab::Tool(k) if *k == kind)) {
        dock.start_tab_move(path);
    }
}

/// Puts a hidden tool panel back: at its old place when that group of tools still exists there,
/// otherwise with the tools of its side. The active tab of the group does not change. Does
/// nothing when the panel is already open (the user showed it meanwhile).
pub fn restore_tool(dock: &mut DockState<Tab>, kind: ToolKind, hidden: Option<HiddenTool>) {
    if dock
        .find_tab_from(|t| matches!(t, Tab::Tool(k) if *k == kind))
        .is_some()
    {
        return;
    }
    if let Some(HiddenTool { path }) = hidden
        && let Ok(leaf) = dock.leaf_mut(path.node_path())
        && leaf
            .tabs
            .iter()
            .any(|t| matches!(t, Tab::Tool(k) if k.is_left() == kind.is_left()))
    {
        let active = leaf.active;
        let index = path.tab.0.min(leaf.tabs.len());
        leaf.insert_tab(index, Tab::Tool(kind));
        leaf.active = if active.0 >= index {
            egui_dock::TabIndex(active.0 + 1)
        } else {
            active
        };
        return;
    }
    show_tool(dock, kind);
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn a_layout_round_trips_and_a_corrupt_one_is_refused() {
        let dock = default_layout(Vec::new());
        let json = layout_to_json(&dock).expect("serializes");
        let restored = layout_from_json(&json, Vec::new())
            .ok()
            .expect("reads back");
        let tools = |d: &DockState<Tab>| {
            d.iter_all_tabs()
                .filter(|(_, t)| matches!(t, Tab::Tool(_)))
                .count()
        };
        assert_eq!(tools(&restored), tools(&dock));
        assert!(layout_from_json("{not json", Vec::new()).is_err());
        assert!(layout_from_json("[]", Vec::new()).is_err());
    }

    #[test]
    fn a_document_after_all_were_closed_goes_back_above_the_bottom_tools() {
        use crate::documents::{DocumentIds, welcome::WelcomeDocument};
        let mut ids = DocumentIds::default();
        let mut dock = default_layout(vec![Box::new(WelcomeDocument::new(ids.next_id()))]);
        let first = dock
            .find_tab_from(|t| matches!(t, Tab::Document(_)))
            .expect("the welcome page");
        dock.remove_tab(first);
        open_document(&mut dock, Box::new(WelcomeDocument::new(ids.next_id())));
        let doc = dock
            .find_tab_from(|t| matches!(t, Tab::Document(_)))
            .expect("the new document");
        let tools = dock
            .find_tab_from(|t| matches!(t, Tab::Tool(ToolKind::Properties)))
            .expect("the bottom tools");
        let parent = doc.node.parent().expect("a split");
        assert_eq!(tools.node.parent(), Some(parent), "siblings of one split");
        assert!(
            dock.main_surface()[parent].is_vertical(),
            "one above the other"
        );
        assert!(doc.node.is_left(), "the document area on top");
    }

    #[test]
    fn a_minimized_tool_is_saved_with_the_layout_and_docks_back() {
        let mut dock = default_layout(Vec::new());
        assert!(minimize_tool(&mut dock, ToolKind::Messages));
        assert!(!minimize_tool(&mut dock, ToolKind::Messages));
        assert!(
            dock.find_tab_from(|t| matches!(t, Tab::Tool(ToolKind::Messages)))
                .is_none()
        );
        let json = layout_to_json(&dock).expect("serializes");
        let mut restored = layout_from_json(&json, Vec::new())
            .ok()
            .expect("reads back");
        let kinds: Vec<_> = minimized_tools(&restored).map(|(k, ..)| k).collect();
        assert_eq!(kinds, vec![ToolKind::Messages]);
        restore_minimized(&mut restored, ToolKind::Messages);
        assert!(minimized_index(&restored, ToolKind::Messages).is_none());
        assert!(
            restored
                .find_tab_from(|t| matches!(t, Tab::Tool(ToolKind::Messages)))
                .is_some()
        );
        // A lone panel whose group went away comes back in a group of its own.
        assert!(minimize_tool(&mut restored, ToolKind::Sessions));
        restore_minimized(&mut restored, ToolKind::Sessions);
        assert!(
            restored
                .find_tab_from(|t| matches!(t, Tab::Tool(ToolKind::Sessions)))
                .is_some()
        );
    }

    #[test]
    fn a_hidden_tool_returns_to_its_place_without_changing_the_active_tab() {
        let mut dock = default_layout(Vec::new());
        let find =
            |d: &DockState<Tab>| d.find_tab_from(|t| matches!(t, Tab::Tool(ToolKind::Connections)));
        let before = find(&dock).expect("connections in the default layout");
        let active = dock.leaf_mut(before.node_path()).ok().map(|l| l.active);
        let hidden = hide_tool(&mut dock, ToolKind::Connections);
        assert!(hidden.is_some() && find(&dock).is_none());
        assert!(hide_tool(&mut dock, ToolKind::Connections).is_none());
        restore_tool(&mut dock, ToolKind::Connections, hidden);
        let after = find(&dock).expect("back");
        assert_eq!((after.node, after.tab), (before.node, before.tab));
        assert_eq!(
            dock.leaf_mut(after.node_path()).ok().map(|l| l.active),
            active
        );
        // Restoring again does not duplicate it.
        restore_tool(&mut dock, ToolKind::Connections, None);
        let count = dock
            .iter_all_tabs()
            .filter(|(_, t)| matches!(t, Tab::Tool(ToolKind::Connections)))
            .count();
        assert_eq!(count, 1);
    }
}
