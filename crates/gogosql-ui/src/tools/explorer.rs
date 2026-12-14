//! The Object explorer: one lazily
//! loaded catalogue tree per open session, a filter box that finds objects, and the context menus
//! that start everything an object can do — queries, scripts, the data editor, properties, and the
//! phase-2 designers.

use super::name_pattern::NamePattern;
use crate::commands::{AppCommand, EditorRequest, ErScope};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::name_prompt::NamePrompt;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{CornerRadius, Rect, RichText, Sense, Ui, Vec2};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode, MetadataNodeKind, ScriptKind,
};
use gogosql_data::Session;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[path = "explorer_layouts.rs"]
mod layouts;

pub(crate) use layouts::lists_connections;

/// The key the roots load under.
const ROOT: &str = "";

#[derive(Default)]
struct Tree {
    roots: Option<Vec<MetadataNode>>,
    children: HashMap<String, Vec<MetadataNode>>,
    expanded: HashSet<String>,
    loading: HashMap<String, Pending<Vec<MetadataNode>>>,
    errors: HashMap<String, String>,
    selected: Option<String>,
    /// The node to bring into view on the next frame (a server search result).
    scroll_to: Option<String>,
    /// Bumped whenever a level is read or dropped, so the filter's match set knows it is stale.
    version: u64,
    /// The nodes the filter keeps (matching, or holding a match), for a filter and a version;
    /// `true` for a node that matches itself.
    visible: Option<(String, u64, HashMap<String, bool>)>,
    /// The display switches, compiled once and rebuilt only when the preferences change.
    view: Option<ViewOptions>,
    /// Ctrl/Cmd-clicked nodes, for the bulk actions.
    multi: Vec<MetadataNode>,
    /// Row counts and sizes per schema key, then per table name.
    counts: HashMap<String, HashMap<String, String>>,
    counts_loading: HashMap<String, Pending<HashMap<String, String>>>,
    /// Bumped whenever `expanded` changes.
    expanded_rev: u64,
    /// The connection's own database node was opened when the first level arrived (once: a
    /// refresh keeps whatever the user closed since).
    default_opened: bool,
    /// The connection's favourites were checked against the database level once.
    favorites_moved: bool,
    /// The rows the tree shows, in order, for what they were computed from: rebuilt only when
    /// the catalogue, the open levels, the filter or the display switches change, so a frame
    /// draws only the rows in view (a schema of thousands of tables costs a few rows).
    flat: Option<(FlatKey, String, Vec<FlatRow>)>,
}

/// What the flat rows were computed from (the filter text is kept beside it, so a frame
/// compares it as `&str` without allocating).
#[derive(Clone, Copy, PartialEq, Eq)]
struct FlatKey {
    version: u64,
    expanded: u64,
    view: u64,
    loading: usize,
    errors: usize,
    depth: usize,
    culture: u64,
}

/// One row of the tree as drawn.
enum FlatRow {
    Node {
        node: Box<MetadataNode>,
        depth: usize,
        expanded: bool,
        caption: String,
        /// The caption laid out once (in the painter's colour) at the scale it was laid out
        /// for: drawing a row allocates nothing.
        galley: CaptionGalley,
        /// The schema key and lower-cased name its row count is looked up by.
        count_key: Option<(String, String)>,
    },
    /// A level that failed to read; `retry` when nothing of it was read.
    Error {
        id: String,
        text: String,
        depth: usize,
        retry: bool,
    },
    Loading {
        text: String,
        depth: usize,
    },
}

/// A row caption's galley, laid out on first draw and kept with the scale it was laid out at.
type CaptionGalley = std::cell::RefCell<Option<(f32, Arc<egui::Galley>)>>;

/// The height of every row of the tree (fixed, so only the rows in view are laid out).
const ROW_HEIGHT: f32 = crate::theme::TREE_ROW_HEIGHT;

impl Tree {
    fn toggle(&mut self, id: &str) {
        if !self.expanded.remove(id) {
            self.expanded.insert(id.to_string());
        }
        self.expanded_rev += 1;
    }
    /// Drops what was read; expanded nodes and the selection stay, so a refresh comes back to
    /// where the user was.
    fn reset(&mut self) {
        self.roots = None;
        self.children.clear();
        self.version += 1;
        self.errors.clear();
        self.counts.clear();
        for (_, pending) in self.loading.drain() {
            pending.cancel();
        }
        // Counts read before the refresh must not land in the new tree.
        for (_, pending) in self.counts_loading.drain() {
            pending.cancel();
        }
    }
}

#[derive(Default)]
pub struct ExplorerTool {
    /// The toolbar width not taken by the connection picker's text (its frame and arrow, the
    /// buttons), measured last frame: reserved beside the picker.
    toolbar_reserve: f32,
    trees: HashMap<uuid::Uuid, Tree>,
    filter: String,
    /// The filter as typed and its trimmed lower-case form, recomputed only when it changes.
    filter_lower: (String, String),
    /// A server search running, for a session.
    finding: Option<(uuid::Uuid, Pending<Option<Vec<FoundNode>>>)>,
    /// The last server search's answer: its session, and the objects (`None`: not supported).
    found: Option<(uuid::Uuid, Option<Vec<FoundNode>>)>,
    /// Favourites, hidden patterns and display switches, saved per connection.
    prefs: Option<ExplorerPrefs>,
    /// The preferences being read in the background (`None` in `prefs` until they land).
    prefs_loader: Option<Pending<(ExplorerPrefs, Option<gogosql_abstractions::GgsError>)>>,
    favorites_only: bool,
    /// The hidden-patterns prompt: the connection it edits, and where its answer lands.
    hidden_answer: (String, crate::overlays::name_prompt::Answer),
    /// Connections (descriptor ids) shown expanded by the unified and grouped layouts.
    expanded_connections: HashSet<uuid::Uuid>,
    /// A connection being opened from a layout, selected once it is open.
    pending_select: Option<uuid::Uuid>,
    /// The layouts' own view state.
    layout_view: layouts::LayoutView,
}

/// What the explorer remembers between runs: favourite objects
/// and "hide" patterns per connection, whether system objects show, whether row counts show.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct ExplorerPrefs {
    #[serde(default)]
    favorites: HashMap<String, Vec<String>>,
    #[serde(default)]
    hidden: HashMap<String, Vec<String>>,
    #[serde(default)]
    hide_system: bool,
    #[serde(default)]
    show_counts: bool,
    /// The connection folders kept here before each work session had its own: read once, by
    /// [`legacy_folders`], into the session that owned the connections of then; kept in the
    /// file as they were. Earlier files kept each as a `/`-separated path: read as its names.
    #[serde(default, deserialize_with = "read_folders")]
    folders: Vec<crate::tools::folders::FolderPath>,
    /// The folders closed in the trees, as `folders`.
    #[serde(default, rename = "collapsedFolders")]
    collapsed_folders: Vec<crate::tools::folders::FolderPath>,
    /// The file, opened once: a file that could not be read is never saved over, and a
    /// damaged one is set aside first.
    #[serde(skip)]
    file: Option<Arc<gogosql_persistence::JsonFile>>,
}

/// The user's folders of an explorer preferences file: each a list of names, or (files from
/// before folders nested) a `/`-separated path.
fn read_folders<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<crate::tools::folders::FolderPath>, D::Error> {
    use serde::Deserialize;
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Path(String),
        Names(Vec<String>),
    }
    Ok(Vec::<Stored>::deserialize(deserializer)?
        .into_iter()
        .map(|f| match f {
            Stored::Path(p) => gogosql_abstractions::connection_options::split_folder(&p),
            Stored::Names(n) => n,
        })
        .filter(|p| !p.is_empty())
        .collect())
}

/// The connection folders the explorer's preferences kept before each work session had its
/// own (empty when there are none, or the file does not read).
pub(crate) fn legacy_folders(
    paths: &gogosql_core::AppPaths,
) -> gogosql_persistence::SessionFolders {
    let file = gogosql_persistence::JsonFile::new(ExplorerPrefs::file_path(paths));
    let prefs = file
        .try_load::<ExplorerPrefs>()
        .ok()
        .flatten()
        .unwrap_or_default();
    gogosql_persistence::SessionFolders {
        user: prefs.folders,
        collapsed: prefs.collapsed_folders,
    }
}

impl ExplorerPrefs {
    fn file_path(paths: &gogosql_core::AppPaths) -> std::path::PathBuf {
        paths.user_data_dir().join("explorer.json")
    }

    fn path(state: &AppState) -> std::path::PathBuf {
        Self::file_path(&state.paths)
    }

    /// Starts reading the preferences in the background; missing or damaged (then set aside),
    /// they load as the defaults. A file that cannot be read is reported, and refuses to be
    /// saved over until it reads again.
    fn load(state: &AppState) -> Pending<(Self, Option<gogosql_abstractions::GgsError>)> {
        let file = Arc::new(gogosql_persistence::JsonFile::new(Self::path(state)));
        let task = gogosql_abstractions::BackgroundTaskDescriptor::new("Explorer_PrefsLoading")
            .category(gogosql_abstractions::BackgroundTaskCategory::General)
            .not_cancellable();
        state.spawn(task, move |_, _| {
            let (mut prefs, failure) = match file.try_load::<Self>() {
                Ok(prefs) => (prefs.unwrap_or_default(), None),
                Err(error) => (Self::default(), Some(error)),
            };
            prefs.file = Some(file);
            Ok((prefs, failure))
        })
    }

    /// Written on the stores' background writer (a keystroke in the hidden patterns saves).
    fn save(&self, state: &AppState) {
        let Some(file) = self.file.clone() else {
            return;
        };
        let Ok(json) = serde_json::to_vec_pretty(self) else {
            return;
        };
        state
            .stores
            .write_file("explorer preferences", move || file.write(&json));
    }
}

/// The display switches a node walk needs, with the hidden patterns compiled.
struct ViewOptions {
    hide_system: bool,
    show_counts: bool,
    favorites: HashSet<String>,
    favorites_only: bool,
    hidden: Vec<NamePattern>,
    /// The preference lists this was built from, to tell when it is stale.
    favorites_src: Vec<String>,
    hidden_src: Vec<String>,
    /// Different for every build, so the flat rows know the switches changed.
    rev: u64,
}

impl ViewOptions {
    /// The options in `slot`, rebuilt only when they no longer describe the preferences.
    fn refresh<'a>(
        slot: &'a mut Option<Self>,
        prefs: &ExplorerPrefs,
        conn_key: &str,
        favorites_only: bool,
        show_counts: bool,
    ) -> &'a Self {
        if !slot
            .as_ref()
            .is_some_and(|v| v.is_current(prefs, conn_key, favorites_only, show_counts))
        {
            *slot = Some(Self::build(prefs, conn_key, favorites_only, show_counts));
        }
        slot.get_or_insert_with(|| Self::build(prefs, conn_key, favorites_only, show_counts))
    }

    fn build(
        prefs: &ExplorerPrefs,
        conn_key: &str,
        favorites_only: bool,
        show_counts: bool,
    ) -> Self {
        let favorites_src = prefs.favorites.get(conn_key).cloned().unwrap_or_default();
        let hidden_src = prefs.hidden.get(conn_key).cloned().unwrap_or_default();
        Self {
            hide_system: prefs.hide_system,
            show_counts,
            favorites: favorites_src.iter().cloned().collect(),
            favorites_only,
            hidden: hidden_src
                .iter()
                .map(|p| NamePattern::contains_when_plain(p))
                .collect(),
            favorites_src,
            hidden_src,
            rev: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
        }
    }

    /// Whether it still describes these preferences (compared without allocating).
    fn is_current(
        &self,
        prefs: &ExplorerPrefs,
        conn_key: &str,
        favorites_only: bool,
        show_counts: bool,
    ) -> bool {
        self.hide_system == prefs.hide_system
            && self.show_counts == show_counts
            && self.favorites_only == favorites_only
            && prefs.favorites.get(conn_key).map_or(&[][..], Vec::as_slice)
                == self.favorites_src.as_slice()
            && prefs.hidden.get(conn_key).map_or(&[][..], Vec::as_slice)
                == self.hidden_src.as_slice()
    }

    /// Whether a node is kept by the system/hidden/favourite switches.
    fn keeps(&self, node: &MetadataNode) -> bool {
        if self.hide_system && is_system(node) {
            return false;
        }
        if node.kind != MetadataNodeKind::Folder
            && self.hidden.iter().any(|p| p.matches(&node.name))
        {
            return false;
        }
        if self.favorites_only && !self.favorites.is_empty() {
            let id = node.id.as_str();
            // `a` is `b` or lies under it (`b/...`).
            let under = |a: &str, b: &str| {
                a.len() > b.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'/'
            };
            return self
                .favorites
                .iter()
                .any(|f| f == id || under(f, id) || under(id, f));
        }
        true
    }
}

/// Schemas and databases the engine keeps for itself.
fn is_system(node: &MetadataNode) -> bool {
    // A database listed under the connection (its own, or one the user added) always shows.
    if node.kind == MetadataNodeKind::Database && node.database_name().is_some() {
        return false;
    }
    if !matches!(
        node.kind,
        MetadataNodeKind::Schema | MetadataNodeKind::Database
    ) {
        return false;
    }
    let n = node.name.to_lowercase();
    matches!(
        n.as_str(),
        "information_schema"
            | "pg_catalog"
            | "pg_toast"
            | "mysql"
            | "performance_schema"
            | "sys"
            | "master"
            | "model"
            | "msdb"
            | "tempdb"
            | "guest"
            | "db_owner"
            | "db_accessadmin"
            | "db_securityadmin"
            | "db_ddladmin"
            | "db_backupoperator"
            | "db_datareader"
            | "db_datawriter"
            | "db_denydatareader"
            | "db_denydatawriter"
            | "system"
            | "temp"
            | "outln"
            | "xdb"
            | "ctxsys"
            | "mdsys"
            | "olapsys"
            | "wmsys"
            | "ordsys"
            | "dbsnmp"
            | "appqossys"
            | "gsmadmin_internal"
            | "lbacsys"
            | "dvsys"
            | "audsys"
            | "ojvmsys"
            | "orddata"
    ) || n.starts_with("pg_temp")
        || n.starts_with("pg_toast_temp")
        || n.starts_with("apex_")
}

/// A node found on the server, with the ids of the nodes above it.
type FoundNode = (MetadataNode, Vec<String>);

/// How many objects a server search lists.
const FIND_LIMIT: usize = 200;

/// The glyph of a node kind.
pub fn kind_icon(kind: MetadataNodeKind) -> &'static str {
    match kind {
        MetadataNodeKind::Folder => icons::FOLDER,
        MetadataNodeKind::Database => icons::DATABASE,
        MetadataNodeKind::Schema => icons::SCHEMA,
        MetadataNodeKind::Table => icons::TABLE,
        MetadataNodeKind::View | MetadataNodeKind::MaterializedView => icons::VIEW,
        MetadataNodeKind::Column => icons::COLUMN,
        MetadataNodeKind::Index => icons::INDEX,
        MetadataNodeKind::Constraint => icons::KEY,
        MetadataNodeKind::Trigger => icons::TRIGGER,
        MetadataNodeKind::Procedure => icons::PROCEDURE,
        MetadataNodeKind::Function => icons::FUNCTION,
        MetadataNodeKind::Sequence => icons::SEQUENCE,
        MetadataNodeKind::User => icons::USER,
        MetadataNodeKind::Role => icons::ROLE,
        MetadataNodeKind::Job => icons::JOB,
    }
}

/// The colour of a node kind's glyph, the same in every layout: databases `info`, tables
/// `accent`, views `brand_ink`, routines `syn_number`, keys and indexes `warning`, the rest
/// (folders, schemas, columns…) `ink_muted`.
pub fn node_color(p: &Palette, kind: MetadataNodeKind) -> egui::Color32 {
    use crate::theme::ObjectTone as T;
    p.object(match kind {
        MetadataNodeKind::Database => T::Database,
        MetadataNodeKind::Table => T::Table,
        MetadataNodeKind::View | MetadataNodeKind::MaterializedView => T::View,
        MetadataNodeKind::Procedure | MetadataNodeKind::Function | MetadataNodeKind::Trigger => {
            T::Routine
        }
        MetadataNodeKind::Index | MetadataNodeKind::Constraint => T::Key,
        _ => T::Neutral,
    })
}

/// The localization key of a kind of catalogue object (hover cards, the details panel).
pub fn node_kind_key(kind: MetadataNodeKind) -> &'static str {
    match kind {
        MetadataNodeKind::Folder => "NodeKind_Folder",
        MetadataNodeKind::Database => "NodeKind_Database",
        MetadataNodeKind::Schema => "NodeKind_Schema",
        MetadataNodeKind::Table => "NodeKind_Table",
        MetadataNodeKind::View => "NodeKind_View",
        MetadataNodeKind::MaterializedView => "NodeKind_MaterializedView",
        MetadataNodeKind::Column => "NodeKind_Column",
        MetadataNodeKind::Index => "NodeKind_Index",
        MetadataNodeKind::Constraint => "NodeKind_Constraint",
        MetadataNodeKind::Trigger => "NodeKind_Trigger",
        MetadataNodeKind::Procedure => "NodeKind_Procedure",
        MetadataNodeKind::Function => "NodeKind_Function",
        MetadataNodeKind::Sequence => "NodeKind_Sequence",
        MetadataNodeKind::User => "NodeKind_User",
        MetadataNodeKind::Role => "NodeKind_Role",
        MetadataNodeKind::Job => "NodeKind_Job",
    }
}

/// The caption of a node: folders and other fixed nodes carry a localization key.
pub fn node_caption(node: &MetadataNode) -> String {
    match &node.display_name_key {
        Some(key) if !key.is_empty() => t(key).to_string(),
        _ => node.name.clone(),
    }
}

/// What a context-menu entry asks for.
enum NodeAction {
    Command(AppCommand),
    Refresh(String),
    CopyName(String),
    ToggleFavorite(String),
    ClearMulti,
    AddToCart(Arc<Session>, MetadataNode),
    /// Explorer tables dragged over a schema of this connection (see
    /// [`crate::admin::transfer::table_drop_target`]).
    DropTables {
        response: egui::Response,
        schema: String,
        /// The session of the node dropped on (its database's, for an added database).
        session: Arc<Session>,
    },
}

/// Favourites saved before the explorer listed the server's databases (ids without the database
/// level) are the connection's own database's objects: they move under its node. `true` when
/// one moved.
fn move_favorites_under(prefs: &mut ExplorerPrefs, conn_key: &str, own_database_id: &str) -> bool {
    let Some(list) = prefs.favorites.get_mut(conn_key) else {
        return false;
    };
    let databases = MetadataNode::database_id("");
    let mut moved = false;
    for id in list.iter_mut() {
        // The server's jobs stay beside the databases.
        if !id.starts_with(databases.as_str())
            && !id.starts_with(gogosql_data::jobs::JOBS_FOLDER_ID)
        {
            *id = format!("{own_database_id}/{id}");
            moved = true;
        }
    }
    moved
}

/// The tables whose row counts a row asks for: one schema of one database.
struct CountScope {
    /// The key the counts are kept under ([`count_scope_key`]).
    key: String,
    schema: Option<String>,
    database: Option<String>,
}

/// The key a table's row count is kept under: its schema, within its database where the node
/// lies in a database added to the tree (schemas of two databases share names: `dbo`).
fn count_scope_key(node: &MetadataNode) -> String {
    let schema = node.schema_name.as_deref().unwrap_or_default();
    match node.database_name() {
        Some(database) => format!("{database}\u{1f}{schema}"),
        None => schema.to_string(),
    }
}

impl ExplorerTool {
    /// The filter trimmed and lower-cased, recomputed only when its text changed.
    fn filter_lowercase(&mut self) -> &str {
        if self.filter_lower.0 != self.filter {
            self.filter_lower = (self.filter.clone(), self.filter.trim().to_lowercase());
        }
        &self.filter_lower.1
    }

    /// Drops cached catalogue and reloads what is shown (refresh, or a schema change).
    pub fn invalidate(&mut self, state: &AppState, session_id: uuid::Uuid) {
        if let Some(session) = state.find_session(session_id) {
            session.invalidate(None);
        }
        if let Some(tree) = self.trees.get_mut(&session_id) {
            tree.reset();
        }
    }

    /// Reads a session's first level again (the databases listed under it changed); what was
    /// read below stays, so the databases still listed come back as they were.
    pub fn reload_roots(&mut self, session_id: uuid::Uuid) {
        if let Some(tree) = self.trees.get_mut(&session_id) {
            if let Some(pending) = tree.loading.remove(ROOT) {
                pending.cancel();
            }
            tree.roots = None;
            tree.version += 1;
        }
    }

    pub fn forget(&mut self, session_id: uuid::Uuid) {
        if let Some(mut tree) = self.trees.remove(&session_id) {
            tree.reset();
        }
    }

    fn load(
        tree: &mut Tree,
        state: &AppState,
        session: &Arc<Session>,
        node: Option<&MetadataNode>,
    ) {
        let key = node
            .map(|n| n.id.clone())
            .unwrap_or_else(|| ROOT.to_string());
        if tree.loading.contains_key(&key) {
            return;
        }
        let worker = session.clone();
        let target = node.cloned();
        let name = node
            .map(node_caption)
            .unwrap_or_else(|| crate::workspace::connection_name(session.descriptor()));
        let descriptor = BackgroundTaskDescriptor::new("Metadata_LoadingChildren")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string())
            .args(&[&name]);
        let pending = state.spawn(descriptor, move |_, _| match &target {
            Some(node) => worker.children(node),
            None => worker.explorer_roots(),
        });
        tree.errors.remove(&key);
        tree.loading.insert(key, pending);
    }

    /// Takes in the levels read. A level that failed shows the server's own error with its
    /// code (a database added to the tree that no longer exists, or that the login may no
    /// longer open, says so), as the reporter translates it.
    fn poll(tree: &mut Tree, state: &AppState) {
        let finished: Vec<String> = tree
            .loading
            .iter()
            .filter(|(_, p)| p.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        for key in finished {
            let Some(pending) = tree.loading.remove(&key) else {
                continue;
            };
            match pending.poll() {
                Some(Ok(nodes)) => {
                    if key == ROOT {
                        // The database the connection opens is shown open from the start.
                        if !std::mem::replace(&mut tree.default_opened, true) {
                            for node in nodes.iter().filter(|n| n.is_connection_database()) {
                                tree.expanded.insert(node.id.clone());
                            }
                            tree.expanded_rev += 1;
                        }
                        tree.roots = Some(nodes);
                    } else {
                        tree.children.insert(key, nodes);
                    }
                    tree.version += 1;
                }
                Some(Err(error)) => {
                    if !error.is_cancelled() {
                        tree.errors.insert(
                            key.clone(),
                            crate::overlays::error_message(
                                state,
                                &error,
                                "Error_MetadataLoadFailed",
                            ),
                        );
                    }
                    if key == ROOT {
                        tree.roots.get_or_insert_with(Vec::new);
                    }
                }
                None => {}
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let sessions = state.sessions();
        // Trees of sessions that went away are dropped.
        self.trees
            .retain(|id, _| sessions.iter().any(|s| s.id() == *id));
        if state
            .explorer_session
            .is_none_or(|id| !sessions.iter().any(|s| s.id() == id))
        {
            state.explorer_session = sessions.first().map(|s| s.id());
        }
        self.poll_prefs(state);
        // A connection opened from a layout becomes the explorer's once it is open.
        if let Some(wanted) = self.pending_select
            && let Some(s) = sessions.iter().find(|s| s.descriptor().id == wanted)
        {
            state.explorer_session = Some(s.id());
            self.expanded_connections.insert(wanted);
            self.pending_select = None;
        }
        // A failed connect or a cancelled password prompt: stop showing "Connecting…".
        if let Some(wanted) = self.pending_select
            && !state.is_connecting(wanted)
        {
            self.pending_select = None;
        }
        self.poll_find(state);
        layouts::strategy(state.settings.ext.explorer_layout).show(self, ui, state, &sessions);
    }

    /// The default layout: a connection picker above the selected connection's tree (the
    /// connections themselves live in their own panel).
    fn default_layout(&mut self, ui: &mut Ui, state: &mut AppState, sessions: &[Arc<Session>]) {
        let mut refresh = false;
        widgets::toolbar(ui, |ui| {
            let current = state
                .explorer_session
                .and_then(|id| sessions.iter().find(|s| s.id() == id))
                .cloned();
            // The picker comes first (left, and first in Tab order) and takes only the width the
            // rest leaves: everything beside the picker's text width (its frame, arrow and the
            // button strip) is measured each frame and reserved, so the toolbar never runs past
            // the panel.
            let left = ui.cursor().left();
            let reserve = if self.toolbar_reserve > 0.0 {
                self.toolbar_reserve
            } else {
                6.0 * (ui.spacing().interact_size.y + ui.spacing().item_spacing.x)
            };
            let picker_width = (ui.available_width() - reserve).max(40.0);
            let label = current
                .as_ref()
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| t("Connection_None").to_string());
            // A picker sized to its share: its text is cut (`truncate`) at the width given.
            let picker_size = egui::vec2(picker_width, ui.spacing().interact_size.y);
            ui.allocate_ui_with_layout(
                picker_size,
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    let combo = egui::ComboBox::from_id_salt("explorer_session")
                        .selected_text(format!("{}  {label}", icons::DATABASE))
                        .width(picker_width)
                        .truncate()
                        .show_ui(ui, |ui| {
                            for s in sessions {
                                let selected = Some(s.id()) == state.explorer_session;
                                if ui
                                    .selectable_label(
                                        selected,
                                        crate::workspace::connection_name(s.descriptor()),
                                    )
                                    .clicked()
                                {
                                    state.explorer_session = Some(s.id());
                                }
                            }
                        });
                    crate::widgets::name_combo(&combo.response, t("Explorer_ConnectionPicker"));
                },
            );
            if ui
                .add(
                    IconButton::new(icons::REFRESH, t("Menu_Database_Refresh"))
                        .enabled(current.is_some()),
                )
                .clicked()
            {
                refresh = true;
            }
            if ui
                .add(IconButton::new(
                    icons::DATABASE_ADD,
                    t("Menu_Database_NewConnection"),
                ))
                .clicked()
            {
                state.send(AppCommand::NewConnection);
            }
            let conn_key = current.as_ref().map(|s| s.descriptor().id.to_string());
            self.view_menu(ui, state, conn_key);
            if ui
                .add(
                    IconButton::new(icons::MONITOR, t("Admin_MultiQuery"))
                        .enabled(!sessions.is_empty()),
                )
                .clicked()
            {
                state.send(AppCommand::ShowOverlay(Box::new(
                    crate::admin::multi_query::MultiQuery::new(current.clone()),
                )));
            }
            self.toolbar_reserve = ui.min_rect().right() - left - picker_width;
        });
        let Some(session) = state
            .explorer_session
            .and_then(|id| sessions.iter().find(|s| s.id() == id))
            .cloned()
        else {
            Self::no_connection(ui, state);
            return;
        };
        if refresh {
            self.invalidate(state, session.id());
        }
        self.filter_bar(ui, state, Some(&session));
        self.found_panel(ui, state, &session);
        egui::ScrollArea::both()
            .id_salt("explorer_tree")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.tree_ui(ui, state, &session, 0);
            });
    }

    /// Starts reading the preferences (once) and takes them in when read.
    fn poll_prefs(&mut self, state: &mut AppState) {
        if self.prefs.is_some() {
            return;
        }
        let loader = self
            .prefs_loader
            .get_or_insert_with(|| ExplorerPrefs::load(state));
        if let Some(outcome) = loader.poll() {
            self.prefs_loader = None;
            // The task itself cannot fail; the defaults keep the explorer usable if it ever did.
            let (prefs, failure) = outcome.unwrap_or_default();
            if let Some(error) = failure {
                state.report(&error, "Explorer_PrefsLoadFailed");
            }
            self.prefs = Some(prefs);
        }
    }

    /// The display switches menu (counts, system objects, favourites, hidden patterns).
    fn view_menu(&mut self, ui: &mut Ui, state: &mut AppState, conn_key: Option<String>) {
        self.poll_prefs(state);
        let mut save = false;
        // The patterns accepted in the prompt, for the connection whose menu asked.
        let answer = self.hidden_answer.1.lock().take();
        if let Some(text) = answer
            && let Some(prefs) = self.prefs.as_mut()
        {
            let list: Vec<String> = text
                // Separated as every other name-pattern list is.
                .split([',', ';'])
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            prefs.hidden.insert(self.hidden_answer.0.clone(), list);
            save = true;
        }
        let menu = ui
            .menu_button(icons::FILTER, |ui| {
                let Some(prefs) = self.prefs.as_mut() else {
                    return;
                };
                save |= ui
                    .checkbox(&mut prefs.show_counts, t("Explorer_ShowCounts"))
                    .changed();
                save |= ui
                    .checkbox(&mut prefs.hide_system, t("Explorer_HideSystem"))
                    .changed();
                ui.checkbox(&mut self.favorites_only, t("Explorer_FavoritesOnly"));
                if let Some(key) = &conn_key {
                    ui.separator();
                    if ui
                        .button(format!(
                            "{}  {}",
                            icons::FILTER,
                            t("Explorer_HiddenPatternsItem")
                        ))
                        .clicked()
                    {
                        ui.close();
                        let current = prefs
                            .hidden
                            .get(key)
                            .map(|v| v.join(", "))
                            .unwrap_or_default();
                        self.hidden_answer.0 = key.clone();
                        state.send(
                            NamePrompt::answering(
                                t("Explorer_HiddenPatterns"),
                                t("Explorer_HiddenPatterns"),
                                current,
                                &self.hidden_answer.1,
                            )
                            .check(|_| None)
                            .hint("tmp_*, *_old")
                            .command(),
                        );
                    }
                }
            })
            .response;
        // An icon-only button: the glyph is not a name.
        widgets::accessible_name(&menu, || t("Explorer_ViewOptions").to_string());
        menu.on_hover_text(t("Explorer_ViewOptions"));
        if save && let Some(prefs) = &self.prefs {
            prefs.save(state);
        }
    }

    /// Empty-state shown when no connection is open.
    fn no_connection(ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(icons::DISCONNECT)
                    .size(28.0)
                    .color(p.ink_muted),
            );
            ui.label(RichText::new(t("Connection_None")).color(p.ink_muted));
            ui.add_space(8.0);
            if ui
                .add(
                    widgets::AccentButton::new(t("Menu_Database_NewConnection"))
                        .icon(icons::DATABASE_ADD),
                )
                .clicked()
            {
                state.send(AppCommand::NewConnection);
            }
        });
    }

    /// The filter box; with a session it can also search the server.
    fn filter_bar(&mut self, ui: &mut Ui, state: &mut AppState, session: Option<&Arc<Session>>) {
        let Some(session) = session else {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    let width = ui.available_width();
                    widgets::search_field(ui, &mut self.filter, t("Explorer_Filter"), width);
                });
            return;
        };
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let width =
                        ui.available_width() - if self.filter.is_empty() { 0.0 } else { 60.0 };
                    let field =
                        widgets::search_field(ui, &mut self.filter, t("Explorer_Filter"), width);
                    let entered =
                        field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if !self.filter.is_empty() {
                        let find = ui
                            .add(
                                IconButton::new(icons::SEARCH, t("Explorer_FindOnServer"))
                                    .enabled(self.finding.is_none()),
                            )
                            .clicked();
                        if (find || entered) && self.finding.is_none() {
                            let worker = session.clone();
                            let text = self.filter.trim().to_string();
                            let descriptor = BackgroundTaskDescriptor::new("Explorer_Finding")
                                .category(BackgroundTaskCategory::Metadata)
                                .owner(session.id().to_string());
                            self.finding = Some((
                                session.id(),
                                state.spawn(descriptor, move |_, cancel| {
                                    worker.find_objects_cancellable(&text, FIND_LIMIT, cancel)
                                }),
                            ));
                        }
                        if ui
                            .add(IconButton::new(icons::CLOSE, t("Results_ClearFilter")))
                            .clicked()
                        {
                            self.filter.clear();
                            self.found = None;
                        }
                    }
                });
            });
    }

    /// Takes in a finished server search.
    fn poll_find(&mut self, state: &mut AppState) {
        if let Some((id, pending)) = &self.finding
            && let Some(result) = pending.poll()
        {
            let id = *id;
            self.finding = None;
            match result {
                Ok(found) => self.found = Some((id, found)),
                Err(error) if !error.is_cancelled() => {
                    state.report(&error, "Error_MetadataLoadFailed");
                }
                Err(_) => {}
            }
        }
    }

    /// The server search's answer for `session` (and its spinner while it runs).
    fn found_panel(&mut self, ui: &mut Ui, state: &mut AppState, session: &Arc<Session>) {
        let p = Palette::of(ui.ctx());
        let tree = self.trees.entry(session.id()).or_default();
        let mut open_found: Option<MetadataNode> = None;
        if self
            .finding
            .as_ref()
            .is_some_and(|(id, _)| *id == session.id())
        {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.spinner();
                ui.label(RichText::new(t("Explorer_Finding")).color(p.ink_muted));
            });
        }
        let mut close_found = false;
        if let Some((id, found)) = &self.found
            && *id == session.id()
        {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let caption = match found {
                            None => t("Explorer_FindUnsupported").to_string(),
                            Some(nodes) if nodes.is_empty() => t("Explorer_NoMatches").to_string(),
                            Some(nodes) => tf("Explorer_FoundOnServer", &[&nodes.len()]),
                        };
                        ui.add(
                            egui::Label::new(RichText::new(caption).size(12.0).color(p.ink_muted))
                                .wrap(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(IconButton::new(icons::CLOSE, t("Common_Close")))
                                .clicked()
                            {
                                close_found = true;
                            }
                        });
                    });
                    if let Some(nodes) = found.as_ref().filter(|n| !n.is_empty()) {
                        egui::ScrollArea::vertical()
                            .id_salt("explorer_found")
                            .max_height(180.0)
                            .show(ui, |ui| {
                                for (node, path) in nodes {
                                    let caption = match &node.schema_name {
                                        // A hit in a database added to the tree names it.
                                        Some(schema) if !schema.is_empty() => {
                                            match node.database_name() {
                                                Some(database) => format!(
                                                    "{}  {database}.{schema}.{}",
                                                    kind_icon(node.kind),
                                                    node.name
                                                ),
                                                None => format!(
                                                    "{}  {schema}.{}",
                                                    kind_icon(node.kind),
                                                    node.name
                                                ),
                                            }
                                        }
                                        _ => format!("{}  {}", kind_icon(node.kind), node.name),
                                    };
                                    let selected =
                                        tree.selected.as_deref() == Some(node.id.as_str());
                                    let response = ui.selectable_label(selected, caption);
                                    if response.clicked() {
                                        // Revealed: every level above it opens (and is read if it was not).
                                        tree.expanded.extend(path.iter().cloned());
                                        tree.expanded_rev += 1;
                                        tree.selected = Some(node.id.clone());
                                        tree.scroll_to = Some(node.id.clone());
                                    }
                                    if response.double_clicked() {
                                        open_found = Some(node.clone());
                                    }
                                }
                            });
                    }
                });
            ui.separator();
        }
        if close_found {
            self.found = None;
        }
        if let Some(node) = open_found
            && let Some(command) = open_command(&session.for_node(&node), &node)
        {
            state.send(command);
        }
    }

    /// Draws `session`'s catalogue tree, its roots indented by `depth`, and starts whatever
    /// it asks for (levels to read, counts, menu actions). No scroll area: the layout owns it.
    /// Answers how many nodes were drawn.
    fn tree_ui(
        &mut self,
        ui: &mut Ui,
        state: &mut AppState,
        session: &Arc<Session>,
        depth: usize,
    ) -> usize {
        let p = Palette::of(ui.ctx());
        self.filter_lowercase();
        let tree = self.trees.entry(session.id()).or_default();
        Self::poll(tree, state);
        if !tree.favorites_moved
            && let (Some(roots), Some(prefs)) = (&tree.roots, self.prefs.as_mut())
        {
            tree.favorites_moved = true;
            if let Some(own) = roots.iter().find(|n| n.is_default_database())
                && move_favorites_under(prefs, &session.descriptor().id.to_string(), &own.id)
            {
                prefs.save(state);
            }
        }
        if tree.roots.is_none() && !tree.loading.contains_key(ROOT) {
            Self::load(tree, state, session, None);
        }
        if !tree.loading.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }

        let filter = self.filter_lower.1.as_str();
        // What the filter keeps, worked out once per change instead of per node per frame.
        if !filter.is_empty()
            && tree
                .visible
                .as_ref()
                .is_none_or(|(f, v, _)| *f != filter || *v != tree.version)
        {
            let set = visible_set(tree, filter);
            tree.visible = Some((filter.to_string(), tree.version, set));
        }
        // Taken out of the tree for the walk (which borrows the tree) and put back after.
        let visible_cache = tree.visible.take();
        let no_filter = HashMap::new();
        let visible = if filter.is_empty() {
            &no_filter
        } else {
            visible_cache
                .as_ref()
                .map(|(_, _, s)| s)
                .unwrap_or(&no_filter)
        };
        let view_cache = {
            // Until the preferences land, the tree shows with the defaults.
            let defaults;
            let prefs = match &self.prefs {
                Some(prefs) => prefs,
                None => {
                    defaults = ExplorerPrefs::default();
                    &defaults
                }
            };
            let mut buffer = uuid::Uuid::encode_buffer();
            let conn_key: &str = session
                .descriptor()
                .id
                .hyphenated()
                .encode_lower(&mut buffer);
            let mut slot = tree.view.take();
            ViewOptions::refresh(
                &mut slot,
                prefs,
                conn_key,
                self.favorites_only,
                prefs.show_counts,
            );
            slot.unwrap_or_else(|| {
                ViewOptions::build(prefs, conn_key, self.favorites_only, prefs.show_counts)
            })
        };
        let view = &view_cache;
        let finished: Vec<String> = tree
            .counts_loading
            .iter()
            .filter(|(_, p)| p.is_finished())
            .map(|(k, _)| k.clone())
            .collect();
        for key in finished {
            if let Some(p) = tree.counts_loading.remove(&key) {
                let counts = match p.poll() {
                    Some(Ok(c)) => c,
                    _ => HashMap::new(),
                };
                tree.counts.insert(key, counts);
            }
        }
        let mut actions: Vec<NodeAction> = Vec::new();
        let mut to_load: Vec<MetadataNode> = Vec::new();
        let mut to_count: Vec<CountScope> = Vec::new();
        let mut shown_total = 0;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match tree.roots.is_some() {
                false => {
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.spinner();
                        ui.label(RichText::new(t("Metadata_Loading")).color(p.ink_muted));
                    });
                }
                true => {
                    if let Some(error) = tree.errors.get(ROOT) {
                        ui.label(
                            RichText::new(format!("{}  {error}", icons::ERROR)).color(p.danger),
                        );
                    }
                    let key = FlatKey {
                        version: tree.version,
                        expanded: tree.expanded_rev,
                        view: view.rev,
                        loading: tree.loading.len(),
                        errors: tree.errors.len(),
                        depth,
                        culture: gogosql_localization::version(),
                    };
                    let (rows, rows_filter) = match tree.flat.take() {
                        Some((k, f, rows)) if k == key && f == filter => (rows, f),
                        _ => (
                            flatten(tree, depth, filter, visible, view, &mut to_load),
                            filter.to_string(),
                        ),
                    };
                    let shown = rows
                        .iter()
                        .filter(|r| matches!(r, FlatRow::Node { .. }))
                        .count();
                    let reading = !to_load.is_empty();
                    draw_rows(
                        ui,
                        tree,
                        session,
                        &rows,
                        (&mut actions, &mut to_count),
                        view,
                        reading,
                    );
                    tree.flat = Some((key, rows_filter, rows));
                    shown_total = shown;
                    if shown == 0 && !filter.is_empty() {
                        ui.add_space(12.0);
                        ui.label(RichText::new(t("Explorer_NoMatches")).color(p.ink_muted));
                    }
                }
            }
        });
        tree.visible = visible_cache;
        tree.view = Some(view_cache);
        for node in to_load {
            Self::load(tree, state, session, Some(&node));
        }
        for CountScope {
            key,
            schema,
            database,
        } in to_count
        {
            if tree.counts.contains_key(&key) || tree.counts_loading.contains_key(&key) {
                continue;
            }
            // Counted on the session of the tables' database.
            let Some(session) = (match &database {
                Some(database) => session.database_session(database),
                None => Some(session.clone()),
            }) else {
                tree.counts.insert(key, HashMap::new());
                continue;
            };
            let admin = session.provider().admin();
            let Some(sql) = admin.table_counts_query(session.dialect().as_ref(), schema.as_deref())
            else {
                tree.counts.insert(key, HashMap::new());
                continue;
            };
            let worker = session.clone();
            let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                .category(BackgroundTaskCategory::Metadata)
                .owner(session.id().to_string());
            tree.counts_loading.insert(
                key,
                // Cancellable: a refresh drops the pending and stops the query with it.
                state.spawn(descriptor, move |_, cancel| {
                    let (_, rows) =
                        worker.with_connection_cancellable(cancel, |c| c.query(&sql, &[]))?;
                    Ok(rows
                        .into_iter()
                        .filter_map(|r| {
                            let mut it = r.into_iter().map(|v| v.to_invariant_string());
                            let name = it.next()??;
                            let count = it.next().flatten().unwrap_or_default();
                            let size = it.next().flatten().unwrap_or_default();
                            let text = match (count.is_empty(), size.is_empty()) {
                                (false, false) => format!("{count} · {size}"),
                                (false, true) => count,
                                (true, false) => size,
                                (true, true) => return None,
                            };
                            Some((name.to_lowercase(), text))
                        })
                        .collect())
                }),
            );
        }
        self.apply_actions(ui, state, session, actions);
        shown_total
    }

    /// Carries out what the tree's rows and menus asked for (Command pattern: each
    /// [`NodeAction`] is queued during the walk and executed here).
    fn apply_actions(
        &mut self,
        ui: &Ui,
        state: &mut AppState,
        session: &Arc<Session>,
        actions: Vec<NodeAction>,
    ) {
        if actions.is_empty() {
            return;
        }
        let tree = self.trees.entry(session.id()).or_default();
        for action in actions {
            match action {
                NodeAction::Command(command) => state.send(command),
                NodeAction::CopyName(name) => ui.ctx().copy_text(name),
                NodeAction::ClearMulti => tree.multi.clear(),
                NodeAction::DropTables {
                    response,
                    schema,
                    session,
                } => {
                    crate::admin::transfer::table_drop_target(
                        ui,
                        &response,
                        state,
                        crate::admin::transfer::DropTarget {
                            descriptor: session.descriptor(),
                            session: Some(&session),
                            schema: Some(schema),
                        },
                    );
                }
                NodeAction::AddToCart(session, node) => {
                    crate::tools::cart::add(state, &session, &node);
                    state.send(AppCommand::ShowTool(crate::docking::ToolKind::Cart));
                }
                NodeAction::ToggleFavorite(id) => {
                    if let Some(prefs) = self.prefs.as_mut() {
                        let list = prefs
                            .favorites
                            .entry(session.descriptor().id.to_string())
                            .or_default();
                        if let Some(i) = list.iter().position(|x| *x == id) {
                            list.remove(i);
                        } else {
                            list.push(id);
                        }
                        prefs.save(state);
                    }
                }
                NodeAction::Refresh(id) => {
                    if id == ROOT {
                        session.invalidate(None);
                        tree.reset();
                    } else {
                        let node = find_node(tree, &id);
                        session.invalidate(node.as_ref());
                        // Every cached level below goes too: the ids are hierarchical.
                        tree.children
                            .retain(|k, _| k != &id && !k.starts_with(&format!("{id}/")));
                        tree.version += 1;
                    }
                }
            }
        }
    }
}

fn find_node(tree: &Tree, id: &str) -> Option<MetadataNode> {
    tree.roots
        .iter()
        .flatten()
        .chain(tree.children.values().flatten())
        .find(|n| n.id == id)
        .cloned()
}

/// The ids of the nodes the filter keeps: those matching, and those holding a match among what
/// was loaded below them. A node whose children were never read stays visible: what it holds is
/// unknown, and hiding it would hide the match too. One walk of the loaded tree: each node is
/// looked at once, where asking node by node walked every subtree again at each level.
fn visible_set(tree: &Tree, filter: &str) -> HashMap<String, bool> {
    fn walk(
        tree: &Tree,
        node: &MetadataNode,
        filter: &str,
        out: &mut HashMap<String, bool>,
    ) -> bool {
        let below = match tree.children.get(&node.id) {
            // Every child is walked (no short-circuit), so each gets its own answer.
            Some(children) if node.has_children => {
                let mut any = false;
                for c in children {
                    any |= walk(tree, c, filter, out);
                }
                any
            }
            Some(_) => false,
            None => {
                node.has_children
                    && matches!(
                        node.kind,
                        MetadataNodeKind::Folder
                            | MetadataNodeKind::Schema
                            | MetadataNodeKind::Database
                    )
            }
        };
        let matches = node_caption(node).to_lowercase().contains(filter);
        if below || matches {
            out.insert(node.id.clone(), matches);
        }
        below || matches
    }
    let mut out = HashMap::new();
    for root in tree.roots.iter().flatten() {
        walk(tree, root, filter, &mut out);
    }
    out
}

/// The package a node is or belongs to (an Oracle package, its specification or its body).
fn package_name(node: &MetadataNode) -> Option<&str> {
    node.annotation
        .as_deref()
        .filter(|a| a.starts_with("PACKAGE"))?;
    Some(
        node.attributes
            .get("package")
            .map_or(node.name.as_str(), String::as_str),
    )
}

/// Opens the package editor on the package of `node`, when the engine has one.
fn package_editor_command(session: &Arc<Session>, node: &MetadataNode) -> Option<AppCommand> {
    let name = package_name(node)?;
    let admin = session.provider().admin();
    admin.package_source_query(node.schema_name.as_deref(), name)?;
    Some(AppCommand::ShowOverlay(Box::new(
        crate::admin::package_editor::PackageEditor::open(
            session.clone(),
            node.schema_name.clone(),
            name.to_string(),
        ),
    )))
}

/// What double-clicking an object does: tables open in the data editor, views are selected
/// from, routines open in their editor.
fn open_command(session: &Arc<Session>, node: &MetadataNode) -> Option<AppCommand> {
    match node.kind {
        MetadataNodeKind::Table => Some(AppCommand::OpenDataEditor {
            session: session.clone(),
            node: node.clone(),
        }),
        MetadataNodeKind::View | MetadataNodeKind::MaterializedView => Some(AppCommand::Script {
            session: session.clone(),
            node: node.clone(),
            kind: ScriptKind::SelectRows,
        }),
        MetadataNodeKind::Procedure if package_name(node).is_some() => {
            package_editor_command(session, node)
        }
        MetadataNodeKind::Procedure | MetadataNodeKind::Function => {
            Some(AppCommand::OpenRoutineEditor {
                session: session.clone(),
                node: node.clone(),
            })
        }
        MetadataNodeKind::Trigger | MetadataNodeKind::Sequence => {
            crate::admin::explorer_menu::edit_command(session, node)
        }
        MetadataNodeKind::Job => gogosql_data::session::job_of(node).map(|(flavour, job)| {
            AppCommand::ShowOverlay(Box::new(crate::admin::jobs::JobEditor::edit(
                session.clone(),
                flavour,
                job,
            )))
        }),
        _ => None,
    }
}

/// The rows the tree shows, in order: the nodes the display switches and the filter keep, the
/// open levels' children, and a line for a level that failed or is being read. Levels open but
/// never read are added to `to_load`.
fn flatten(
    tree: &Tree,
    depth: usize,
    filter: &str,
    visible: &HashMap<String, bool>,
    view: &ViewOptions,
    to_load: &mut Vec<MetadataNode>,
) -> Vec<FlatRow> {
    #[allow(clippy::too_many_arguments)]
    fn walk(
        tree: &Tree,
        node: &MetadataNode,
        depth: usize,
        filter: &str,
        visible: &HashMap<String, bool>,
        parent_matched: bool,
        view: &ViewOptions,
        out: &mut Vec<FlatRow>,
        to_load: &mut Vec<MetadataNode>,
    ) {
        if !view.keeps(node) {
            return;
        }
        let self_matches =
            parent_matched || filter.is_empty() || visible.get(&node.id) == Some(&true);
        if !self_matches && !visible.contains_key(&node.id) {
            return;
        }
        // While filtering, folders whose contents are already read open by themselves so the
        // matches below them show; a level never read is not fetched just because of the filter
        // (that would read the whole catalogue on the first keystroke).
        let expanded = tree.expanded.contains(&node.id)
            || (!filter.is_empty()
                && !self_matches
                && node.has_children
                && tree.children.contains_key(&node.id));
        let count_key = (view.show_counts && node.kind == MetadataNodeKind::Table)
            .then(|| (count_scope_key(node), node.name.to_lowercase()));
        out.push(FlatRow::Node {
            node: Box::new(node.clone()),
            depth,
            expanded,
            caption: node_caption(node),
            galley: CaptionGalley::default(),
            count_key,
        });
        if !(expanded && node.has_children) {
            return;
        }
        match tree.children.get(&node.id) {
            Some(children) => {
                if let Some(error) = tree.errors.get(&node.id) {
                    out.push(FlatRow::Error {
                        id: node.id.clone(),
                        text: error.clone(),
                        depth,
                        retry: false,
                    });
                }
                for child in children {
                    walk(
                        tree,
                        child,
                        depth + 1,
                        filter,
                        visible,
                        self_matches && !filter.is_empty(),
                        view,
                        out,
                        to_load,
                    );
                }
            }
            None if tree.loading.contains_key(&node.id) => out.push(FlatRow::Loading {
                text: tf("Metadata_LoadingChildren", &[&node_caption(node)]),
                depth,
            }),
            None => match tree.errors.get(&node.id) {
                Some(error) => out.push(FlatRow::Error {
                    id: node.id.clone(),
                    text: error.clone(),
                    depth,
                    retry: true,
                }),
                None => to_load.push(node.clone()),
            },
        }
    }
    let mut out = Vec::new();
    for node in tree.roots.as_deref().unwrap_or_default() {
        walk(
            tree, node, depth, filter, visible, false, view, &mut out, to_load,
        );
    }
    out
}

/// Draws the rows in view; the others only take their space.
/// `reading`: levels are about to be read (the scroll target may be below them).
fn draw_rows(
    ui: &mut Ui,
    tree: &mut Tree,
    session: &Arc<Session>,
    rows: &[FlatRow],
    (actions, to_count): (&mut Vec<NodeAction>, &mut Vec<CountScope>),
    view: &ViewOptions,
    reading: bool,
) {
    let top = ui.cursor().top();
    let clip = ui.clip_rect();
    let width = ui.available_width().max(200.0);
    let first = (((clip.top() - top) / ROW_HEIGHT).floor().max(0.0) as usize).min(rows.len());
    let last =
        ((((clip.bottom() - top) / ROW_HEIGHT).ceil().max(0.0) as usize) + 1).min(rows.len());
    let last = last.max(first);
    // A row asked to come into view (a server search result) is scrolled to even off screen.
    // Its parents may still be loading; once nothing is, a row that is not there (hidden by
    // the filter or the display switches) is given up on instead of being looked for forever.
    if let Some(target) = tree.scroll_to.as_deref() {
        match rows
            .iter()
            .position(|r| matches!(r, FlatRow::Node { node, .. } if node.id == target))
        {
            Some(index) if !(first..last).contains(&index) => {
                let y = top + index as f32 * ROW_HEIGHT;
                ui.scroll_to_rect(
                    egui::Rect::from_min_size(
                        egui::pos2(ui.cursor().left(), y),
                        Vec2::new(width, ROW_HEIGHT),
                    ),
                    Some(egui::Align::Center),
                );
            }
            Some(_) => {}
            None if !reading && tree.loading.is_empty() => tree.scroll_to = None,
            None => {}
        }
    }
    #[cfg(feature = "demo")]
    demo_target(ui, tree, session, rows, actions);
    if first > 0 {
        ui.allocate_space(Vec2::new(width, first as f32 * ROW_HEIGHT));
    }
    for row in &rows[first..last] {
        match row {
            FlatRow::Node {
                node,
                depth,
                expanded,
                caption,
                galley,
                count_key,
            } => {
                let draw = RowDraw {
                    node,
                    depth: *depth,
                    expanded: *expanded,
                    caption,
                    galley,
                    count_key: count_key.as_ref(),
                };
                row_ui(ui, tree, session, &draw, actions, view, to_count);
            }
            FlatRow::Error {
                id,
                text,
                depth,
                retry,
            } => {
                let p = Palette::of(ui.ctx());
                ui.allocate_ui(Vec2::new(width, ROW_HEIGHT), |ui| {
                    ui.set_height(ROW_HEIGHT);
                    ui.horizontal_centered(|ui| {
                        ui.add_space(crate::theme::tree_x(0.0, *depth) + crate::theme::SPACE_4);
                        ui.label(RichText::new(text).size(12.0).color(p.danger));
                        if *retry && ui.small_button(t("Common_Retry")).clicked() {
                            tree.errors.remove(id);
                        }
                    });
                });
            }
            FlatRow::Loading { text, depth } => {
                let p = Palette::of(ui.ctx());
                ui.allocate_ui(Vec2::new(width, ROW_HEIGHT), |ui| {
                    ui.set_height(ROW_HEIGHT);
                    ui.horizontal_centered(|ui| {
                        ui.add_space(crate::theme::tree_x(0.0, *depth) + crate::theme::SPACE_4);
                        ui.label(RichText::new(text).size(12.0).color(p.ink_muted));
                    });
                });
            }
        }
    }
    if last < rows.len() {
        ui.allocate_space(Vec2::new(width, (rows.len() - last) as f32 * ROW_HEIGHT));
    }
}

/// Scripted screenshots act on a row by name: unfold it or select it, and publish where it is.
#[cfg(feature = "demo")]
fn demo_target(
    ui: &mut Ui,
    tree: &mut Tree,
    session: &Arc<Session>,
    rows: &[FlatRow],
    actions: &mut Vec<NodeAction>,
) {
    let target = egui::Id::unique("ggs_demo_target");
    let Some((name, act)) = ui.data(|d| d.get_temp::<(String, u8)>(target)) else {
        return;
    };
    if act == 0 {
        return;
    }
    let top = ui.cursor().top();
    let Some((index, node)) = rows.iter().enumerate().find_map(|(i, r)| match r {
        FlatRow::Node { node, caption, .. } if caption.eq_ignore_ascii_case(&name) => {
            Some((i, node))
        }
        _ => None,
    }) else {
        return;
    };
    match act {
        1 => {
            tree.expanded.insert(node.id.clone());
            tree.expanded_rev += 1;
        }
        2 => {
            tree.selected = Some(node.id.clone());
            actions.push(NodeAction::Command(AppCommand::ShowProperties {
                session: session.clone(),
                node: (**node).clone(),
            }));
        }
        _ => {}
    }
    let rect = egui::Rect::from_min_size(
        egui::pos2(ui.cursor().left(), top + index as f32 * ROW_HEIGHT),
        Vec2::new(ui.available_width().max(200.0), ROW_HEIGHT),
    );
    ui.data_mut(|d| {
        d.insert_temp(target, (name, 0u8));
        d.insert_temp(target.with("rect"), rect);
    });
}

/// A node row as `draw_rows` hands it over.
struct RowDraw<'a> {
    node: &'a MetadataNode,
    depth: usize,
    expanded: bool,
    caption: &'a str,
    galley: &'a CaptionGalley,
    count_key: Option<&'a (String, String)>,
}

fn row_ui(
    ui: &mut Ui,
    tree: &mut Tree,
    session: &Arc<Session>,
    row: &RowDraw<'_>,
    actions: &mut Vec<NodeAction>,
    view: &ViewOptions,
    to_count: &mut Vec<CountScope>,
) {
    let RowDraw {
        node,
        depth,
        expanded,
        caption,
        galley,
        count_key,
    } = *row;
    // Everything started from a node of an added database goes to that database's session.
    let owner;
    let session = match node.database_name() {
        Some(_) => {
            owner = session.for_node(node);
            &owner
        }
        None => session,
    };
    let p = Palette::of(ui.ctx());
    let selected = tree.selected.as_deref() == Some(node.id.as_str())
        || tree.multi.iter().any(|m| m.id == node.id);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(200.0), ROW_HEIGHT),
        Sense::click_and_drag(),
    );
    crate::widgets::tree_item(&response, caption);
    {
        // No zebra and no borders between rows: hover `surface_hover`, selection
        // `surface_active`, plus a 2 px accent bar on the left while the tree has the focus.
        let fill = crate::widgets::row_fill(ui, &response, selected);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(crate::theme::RADIUS_SM), fill);
        if selected && response.has_focus() {
            ui.painter().rect_filled(
                Rect::from_min_size(
                    rect.min,
                    Vec2::new(crate::theme::STROKE_FOCUS, rect.height()),
                ),
                CornerRadius::ZERO,
                p.accent,
            );
        }
        let mut x = crate::theme::tree_x(rect.left(), depth);
        let y = rect.center().y;
        if node.has_children {
            let caret = if expanded {
                icons::CARET_DOWN
            } else {
                icons::CARET_RIGHT
            };
            ui.painter().text(
                egui::pos2(x + 6.0, y),
                egui::Align2::CENTER_CENTER,
                caret,
                egui::FontId::proportional(11.0),
                p.ink_faint,
            );
        }
        x += crate::theme::SPACE_4;
        let icon_color = node_color(p, node.kind);
        ui.painter().text(
            egui::pos2(x + 7.0, y),
            egui::Align2::CENTER_CENTER,
            kind_icon(node.kind),
            egui::FontId::proportional(crate::theme::ICON_SIZE),
            icon_color,
        );
        x += crate::theme::ICON_SIZE + crate::theme::SPACE_2;
        let ppp = ui.ctx().pixels_per_point();
        let galley = {
            let mut slot = galley.borrow_mut();
            match &*slot {
                Some((scale, g)) if *scale == ppp => g.clone(),
                _ => {
                    // The placeholder colour takes the painter's colour, so a theme change
                    // needs no new layout.
                    // The database the connection opens stands out among the others.
                    let font = if node.is_connection_database() {
                        crate::theme::font::heading()
                    } else {
                        crate::theme::font::body()
                    };
                    let g = ui.painter().layout_no_wrap(
                        caption.to_string(),
                        font,
                        egui::Color32::PLACEHOLDER,
                    );
                    *slot = Some((ppp, g.clone()));
                    g
                }
            }
        };
        let w = galley.size().x;
        ui.painter()
            .galley(egui::pos2(x, y - galley.size().y / 2.0), galley, p.ink);
        let mut right = rect.right() - 14.0;
        if view.favorites.contains(&node.id) {
            ui.painter().text(
                egui::pos2(right, y),
                egui::Align2::CENTER_CENTER,
                icons::PIN,
                egui::FontId::proportional(11.0),
                p.accent,
            );
            right -= 16.0;
        }
        if let Some((schema, name)) = count_key {
            match tree.counts.get(schema) {
                Some(map) => {
                    if let Some(text) = map.get(name) {
                        let drawn = ui.painter().text(
                            egui::pos2(right, y),
                            egui::Align2::RIGHT_CENTER,
                            text,
                            crate::theme::font::code_small(),
                            p.ink_faint,
                        );
                        right = drawn.left() - crate::widgets::ANNOTATION_GAP;
                    }
                }
                None => to_count.push(CountScope {
                    key: schema.clone(),
                    schema: node.schema_name.clone(),
                    database: node.database_name().map(str::to_string),
                }),
            }
        }
        // The annotation (a column's type) is cut short before whatever stands at the right
        // (the favourite pin, the row count), never drawn under it.
        if let Some(annotation) = &node.annotation {
            let left = x + w + crate::widgets::ANNOTATION_GAP;
            if right - left > 8.0 {
                let galley = crate::widgets::elided(
                    ui.painter(),
                    annotation,
                    crate::theme::font::code_small(),
                    p.ink_faint,
                    right - left,
                );
                ui.painter().galley(
                    egui::pos2(left, y - galley.size().y / 2.0),
                    galley,
                    p.ink_faint,
                );
            }
        }
        if tree.loading.contains_key(&node.id) {
            ui.painter().text(
                egui::pos2(rect.right() - 14.0, y),
                egui::Align2::CENTER_CENTER,
                icons::TASKS,
                egui::FontId::proportional(12.0),
                p.ink_muted,
            );
        }
    }
    // Dragged onto a SQL editor, the node is dropped there as its name (cloned only when a
    // drag starts, never per frame).
    if node.kind != MetadataNodeKind::Folder && response.drag_started() {
        response.dnd_set_drag_payload(node.clone());
    }
    // Tables dragged onto another connection start a transfer: the drag remembers its session
    // and, for a table of the multiple selection, every selected table.
    if response.drag_started() {
        let tables: Vec<MetadataNode> = if node.kind != MetadataNodeKind::Table {
            Vec::new()
        } else if tree.multi.iter().any(|m| m.id == node.id) {
            tree.multi
                .iter()
                .filter(|m| {
                    m.kind == MetadataNodeKind::Table && m.database_name() == node.database_name()
                })
                .cloned()
                .collect()
        } else {
            vec![node.clone()]
        };
        crate::admin::transfer::start_table_drag(ui.ctx(), session, tables);
    }
    if matches!(
        node.kind,
        MetadataNodeKind::Schema | MetadataNodeKind::Database
    ) && let Some(dragged) = crate::admin::transfer::dragged_tables(ui.ctx())
        && dragged.session.id() != session.id()
    {
        actions.push(NodeAction::DropTables {
            response: response.clone(),
            schema: node.name.clone(),
            session: session.clone(),
        });
    }
    // A file dragged from the desktop onto a table or schema opens the import wizard for it.
    if matches!(
        node.kind,
        MetadataNodeKind::Table | MetadataNodeKind::Schema
    ) {
        let over = ui
            .input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()))
            .is_some_and(|pos| rect.contains(pos));
        if over && ui.input(|i| !i.raw.hovered_files.is_empty()) {
            ui.painter().rect_stroke(
                rect.shrink2(Vec2::new(4.0, 1.0)),
                CornerRadius::same(6),
                egui::Stroke::new(1.5, p.accent),
                egui::StrokeKind::Inside,
            );
        }
        if over
            && let Some(path) =
                ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()))
        {
            actions.push(NodeAction::Command(AppCommand::ShowOverlay(Box::new(
                crate::overlays::import_wizard::DroppedFileImport::new(
                    session.clone(),
                    node.clone(),
                    path,
                ),
            ))));
        }
    }
    // The caret, or an activation without the pointer (Enter/Space on the focused row, a
    // screen reader's click), folds the node.
    let caret_hit = response.clicked()
        && response
            .interact_pointer_pos()
            .is_none_or(|pos| pos.x < crate::theme::tree_x(rect.left(), depth) + 16.0);
    let toggle_multi = response.clicked() && ui.input(|i| i.modifiers.command);
    if toggle_multi && node.kind != MetadataNodeKind::Folder {
        // The node selected before the first Ctrl-click joins the selection too.
        if tree.multi.is_empty()
            && let Some(current) = tree.selected.as_deref()
            && current != node.id
            && let Some(first) = find_node(tree, current)
            && first.kind != MetadataNodeKind::Folder
        {
            tree.multi.push(first);
        }
        if let Some(i) = tree.multi.iter().position(|m| m.id == node.id) {
            tree.multi.remove(i);
        } else {
            tree.multi.push(node.clone());
        }
    } else if response.clicked() {
        tree.multi.clear();
    }
    if response.clicked() {
        tree.selected = Some(node.id.clone());
        if node.kind != MetadataNodeKind::Folder {
            actions.push(NodeAction::Command(AppCommand::ShowProperties {
                session: session.clone(),
                node: node.clone(),
            }));
        }
    }
    if (caret_hit || (response.double_clicked() && node.has_children && !node.is_relation()))
        && node.has_children
    {
        tree.toggle(&node.id);
    } else if response.double_clicked()
        && let Some(command) = open_command(session, node)
    {
        actions.push(NodeAction::Command(command));
    }
    if tree.scroll_to.as_deref() == Some(node.id.as_str()) {
        response.scroll_to_me(Some(egui::Align::Center));
        tree.scroll_to = None;
    }
    response.context_menu(|ui| {
        tree.selected = Some(node.id.clone());
        if tree.multi.len() > 1 && tree.multi.iter().any(|m| m.id == node.id) {
            // Only the selected objects of this node's database: the actions run on its
            // session, and must never reach a same-named object of another database.
            let same_database: Vec<MetadataNode> = tree
                .multi
                .iter()
                .filter(|m| m.database_name() == node.database_name())
                .cloned()
                .collect();
            let mut out = Vec::new();
            crate::admin::explorer_menu::bulk_menu(ui, session, &same_database, &mut out);
            if !out.is_empty() {
                actions.extend(out.into_iter().map(NodeAction::Command));
                actions.push(NodeAction::ClearMulti);
            }
        } else {
            context_menu(
                ui,
                session,
                node,
                actions,
                view.favorites.contains(&node.id),
            );
        }
    });
}

fn context_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    actions: &mut Vec<NodeAction>,
    favorite: bool,
) {
    let s = session.clone();
    let mut item = |ui: &mut Ui, icon: &str, key: &str, action: NodeAction| {
        if ui.button(format!("{icon}  {}", t(key))).clicked() {
            actions.push(action);
            ui.close();
        }
    };
    let cmd = NodeAction::Command;
    let schema = match node.kind {
        MetadataNodeKind::Schema => Some(node.name.clone()),
        _ => node.schema_name.clone(),
    };

    item(
        ui,
        icons::NEW_QUERY,
        "Menu_File_NewQuery",
        cmd(AppCommand::NewQuery(EditorRequest {
            session: Some(s.clone()),
            ..Default::default()
        })),
    );
    match node.kind {
        MetadataNodeKind::Table | MetadataNodeKind::View | MetadataNodeKind::MaterializedView => {
            item(
                ui,
                icons::PLAY,
                "Metadata_SelectTop",
                cmd(AppCommand::Script {
                    session: s.clone(),
                    node: node.clone(),
                    kind: ScriptKind::SelectRows,
                }),
            );
            if node.kind == MetadataNodeKind::Table {
                item(
                    ui,
                    icons::DATA_EDITOR,
                    "Explorer_OpenData",
                    cmd(AppCommand::OpenDataEditor {
                        session: s.clone(),
                        node: node.clone(),
                    }),
                );
            }
            item(
                ui,
                icons::BUILDER,
                "Explorer_BuildQuery",
                cmd(AppCommand::OpenQueryBuilder {
                    session: s.clone(),
                    node: Some(node.clone()),
                }),
            );
            ui.separator();
            script_items(ui, session, node, actions);
            admin_items(ui, session, node, actions);
            ui.separator();
            if node.kind == MetadataNodeKind::Table {
                if ui
                    .button(format!("{}  {}", icons::DESIGN, t("Explorer_DesignTable")))
                    .clicked()
                {
                    actions.push(cmd(AppCommand::OpenTableDesigner {
                        session: s.clone(),
                        node: node.clone(),
                        tab: crate::documents::table_designer::DesignerTab::Columns,
                    }));
                    ui.close();
                }
                if ui
                    .button(format!("{}  {}", icons::IMPORT, t("Menu_Tools_Import")))
                    .clicked()
                {
                    actions.push(cmd(AppCommand::ImportWizard {
                        session: Some(s.clone()),
                        target: Some(node.clone()),
                    }));
                    ui.close();
                }
                if ui
                    .button(format!(
                        "{}  {}",
                        icons::DIAGRAM,
                        t("Menu_Database_ErDiagram")
                    ))
                    .clicked()
                {
                    actions.push(cmd(AppCommand::OpenErDiagram {
                        session: s.clone(),
                        scope: ErScope::Tables(vec![node.clone()]),
                    }));
                    ui.close();
                }
            } else if ui
                .button(format!("{}  {}", icons::EDIT, t("Explorer_EditView")))
                .clicked()
            {
                actions.push(cmd(AppCommand::OpenViewEditor {
                    session: s.clone(),
                    node: node.clone(),
                }));
                ui.close();
            }
            if ui
                .button(format!("{}  {}", icons::EXPORT, t("Menu_Tools_Export")))
                .clicked()
            {
                let source = gogosql_abstractions::ExportSource::Table {
                    qualified_name: node
                        .qualified_name
                        .clone()
                        .unwrap_or_else(|| node.name.clone()),
                    display_name: node.name.clone(),
                };
                actions.push(cmd(AppCommand::ExportWizard {
                    session: Some(s.clone()),
                    sources: vec![source],
                }));
                ui.close();
            }
        }
        MetadataNodeKind::Procedure if package_name(node).is_some() => {
            if ui
                .button(format!("{}  {}", icons::EDIT, t("Explorer_OpenPackage")))
                .clicked()
            {
                if let Some(command) = package_editor_command(&s, node) {
                    actions.push(cmd(command));
                }
                ui.close();
            }
            ui.separator();
            script_items(ui, session, node, actions);
            admin_items(ui, session, node, actions);
        }
        MetadataNodeKind::Procedure | MetadataNodeKind::Function => {
            if ui
                .button(format!("{}  {}", icons::EDIT, t("Explorer_OpenRoutine")))
                .clicked()
            {
                actions.push(cmd(AppCommand::OpenRoutineEditor {
                    session: s.clone(),
                    node: node.clone(),
                }));
                ui.close();
            }
            let debuggable = crate::documents::routine_debugger::availability(&s);
            let debug = ui
                .add_enabled(
                    debuggable.is_ok(),
                    egui::Button::new(format!(
                        "{}  {}",
                        egui_phosphor::regular::BUG,
                        t("Debugger_Debug")
                    )),
                )
                .on_disabled_hover_text(debuggable.err().map(t).unwrap_or_default());
            if debug.clicked() {
                actions.push(cmd(AppCommand::Studio(
                    crate::workbench::StudioCommand::DebugRoutine {
                        session: s.id(),
                        node: Box::new(node.clone()),
                    },
                )));
                ui.close();
            }
            ui.separator();
            script_items(ui, session, node, actions);
            admin_items(ui, session, node, actions);
        }
        MetadataNodeKind::Folder if node.id == gogosql_data::jobs::JOBS_FOLDER_ID => {
            ui.separator();
            let mut out = Vec::new();
            crate::admin::jobs::folder_menu(ui, session, node, &mut out);
            actions.extend(out.into_iter().map(NodeAction::Command));
        }
        MetadataNodeKind::Job => {
            ui.separator();
            let mut out = Vec::new();
            crate::admin::jobs::job_menu(ui, session, node, &mut out);
            actions.extend(out.into_iter().map(NodeAction::Command));
        }
        MetadataNodeKind::Schema | MetadataNodeKind::Database | MetadataNodeKind::Folder => {
            ui.separator();
            if ui
                .button(format!("{}  {}", icons::TABLE, t("Explorer_NewTable")))
                .clicked()
            {
                actions.push(cmd(AppCommand::NewTable {
                    session: s.clone(),
                    schema: schema.clone(),
                }));
                ui.close();
            }
            if ui
                .button(format!("{}  {}", icons::VIEW, t("Explorer_NewView")))
                .clicked()
            {
                actions.push(cmd(AppCommand::NewView {
                    session: s.clone(),
                    schema: schema.clone(),
                }));
                ui.close();
            }
            if ui
                .button(format!("{}  {}", icons::FUNCTION, t("Explorer_NewRoutine")))
                .clicked()
            {
                actions.push(cmd(AppCommand::NewRoutine {
                    session: s.clone(),
                    schema: schema.clone(),
                }));
                ui.close();
            }
            if node.kind != MetadataNodeKind::Folder {
                ui.separator();
                if ui
                    .button(format!(
                        "{}  {}",
                        icons::DIAGRAM,
                        t("Menu_Database_ErDiagram")
                    ))
                    .clicked()
                {
                    actions.push(cmd(AppCommand::OpenErDiagram {
                        session: s.clone(),
                        scope: ErScope::Schema(schema.clone()),
                    }));
                    ui.close();
                }
                if ui
                    .button(format!(
                        "{}  {}",
                        icons::SCRIPT,
                        t("Menu_Database_GenerateScripts")
                    ))
                    .clicked()
                {
                    actions.push(cmd(AppCommand::GenerateScripts {
                        session: s.clone(),
                        scope: Some(node.clone()),
                    }));
                    ui.close();
                }
            }
            if node.kind == MetadataNodeKind::Database
                && let Some(command) = crate::engine_commands::connection_items(ui, session)
            {
                actions.push(cmd(command));
            }
            // An added database leaves the tree (only the tree: the server is not touched);
            // the connection's own database cannot, nor any while "Show all databases" lists
            // them all.
            if node.kind == MetadataNodeKind::Database
                && !node.is_default_database()
                && !session.shows_all_databases()
                && let Some(database) = node.database_name()
                && ui
                    .button(format!(
                        "{}  {}",
                        icons::CLOSE,
                        t("Explorer_RemoveDatabase")
                    ))
                    .clicked()
            {
                actions.push(cmd(AppCommand::RemoveExplorerDatabase {
                    connection: session.descriptor().id,
                    database: database.to_string(),
                }));
                ui.close();
            }
            ui.separator();
            let mut out = Vec::new();
            crate::admin::explorer_menu::container_menu(ui, session, node, &mut out);
            actions.extend(out.into_iter().map(NodeAction::Command));
        }
        _ => {
            ui.separator();
            script_items(ui, session, node, actions);
            admin_items(ui, session, node, actions);
        }
    }
    ui.separator();
    if node.kind != MetadataNodeKind::Folder
        && ui
            .button(format!("{}  {}", icons::PROPERTIES, t("Panel_Properties")))
            .clicked()
    {
        actions.push(cmd(AppCommand::ShowProperties {
            session: s.clone(),
            node: node.clone(),
        }));
        ui.close();
    }
    if node.kind != MetadataNodeKind::Folder
        && ui
            .button(format!("{}  {}", icons::COPY, t("Metadata_CopyName")))
            .clicked()
    {
        actions.push(NodeAction::CopyName(
            node.reference_name()
                .map_or_else(|| node.name.clone(), str::to_string),
        ));
        ui.close();
    }
    if node.kind != MetadataNodeKind::Folder {
        let key = if favorite {
            "Explorer_RemoveFavorite"
        } else {
            "Explorer_AddFavorite"
        };
        if ui.button(format!("{}  {}", icons::PIN, t(key))).clicked() {
            actions.push(NodeAction::ToggleFavorite(node.id.clone()));
            ui.close();
        }
        if ui
            .button(format!("{}  {}", icons::BOOKMARK, t("Bookmarks_AddObject")))
            .clicked()
        {
            actions.push(NodeAction::Command(crate::workspace::wb(
                crate::workspace::WorkbenchCommand::BookmarkObject {
                    session: session.clone(),
                    node: node.clone(),
                },
            )));
            ui.close();
        }
        if !matches!(
            node.kind,
            MetadataNodeKind::Database | MetadataNodeKind::Schema | MetadataNodeKind::Job
        ) && ui
            .button(format!(
                "{}  {}",
                egui_phosphor::regular::SHOPPING_CART,
                t("Cart_Add")
            ))
            .clicked()
        {
            actions.push(NodeAction::AddToCart(session.clone(), node.clone()));
            ui.close();
        }
    }
    if node.has_children
        && ui
            .button(format!("{}  {}", icons::REFRESH, t("Metadata_Refresh")))
            .clicked()
    {
        actions.push(NodeAction::Refresh(node.id.clone()));
        ui.close();
    }
}

fn script_items(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    actions: &mut Vec<NodeAction>,
) {
    // SELECT is the "Select first rows" entry above, which runs; CREATE and DROP open for reading.
    for (kind, key) in [
        (ScriptKind::Create, "Explorer_ScriptCreate"),
        (ScriptKind::Drop, "Explorer_ScriptDrop"),
    ] {
        let enabled = session.can_script(node, kind);
        let response = ui.add_enabled(
            enabled,
            egui::Button::new(format!("{}  {}", icons::SCRIPT, t(key))),
        );
        if response.clicked() {
            actions.push(NodeAction::Command(AppCommand::Script {
                session: session.clone(),
                node: node.clone(),
                kind,
            }));
            ui.close();
        }
    }
}

/// The administration entries (phase 6): script as, rename/truncate/drop, maintenance,
/// statistics, dependencies, transfer, compare, permissions.
fn admin_items(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    actions: &mut Vec<NodeAction>,
) {
    let mut out = Vec::new();
    crate::admin::explorer_menu::object_menu(ui, session, node, &mut out);
    actions.extend(out.into_iter().map(NodeAction::Command));
}
