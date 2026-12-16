//! Open Anything (Ctrl+P): one fuzzy search over the open
//! tabs, the application's commands, bookmarks, saved connections, saved queries (listed from
//! disk in the background) and — searched on the servers in the background — the objects of
//! every open connection.

use super::{Overlay, OverlayResult};
use crate::commands::{AppCommand, EditorRequest};
use crate::docking::ToolKind;
use crate::documents::DocumentId;
use crate::i18n::t;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::Palette as Colors;
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use egui_phosphor::regular as ph;
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode};
use gogosql_data::Session;
use std::sync::Arc;

#[derive(Clone)]
enum Target {
    Document(DocumentId),
    Command(fn() -> AppCommand),
    /// A command of the active connection's engine, on that connection.
    Engine(crate::engine_commands::EngineCommand, Arc<Session>),
    Bookmark(gogosql_persistence::Bookmark),
    Connection(gogosql_abstractions::ConnectionDescriptor),
    Object(Arc<Session>, MetadataNode),
    Plugin(String, gogosql_plugins::Entry),
    SavedQuery(std::path::PathBuf),
}

#[derive(Clone)]
struct Entry {
    icon: &'static str,
    text: String,
    detail: String,
    target: Target,
}

/// Subsequence match, contiguous runs and word starts score higher; `None` when it does not match.
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = haystack.to_lowercase().chars().collect();
    let mut score = 0i64;
    let mut position = 0usize;
    let mut previous: Option<usize> = None;
    for c in needle.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let found = (position..hay.len()).find(|&i| hay[i] == c)?;
        score += 10;
        if previous.is_some_and(|p| p + 1 == found) {
            score += 15;
        }
        if found == 0 || !hay[found - 1].is_alphanumeric() {
            score += 8;
        }
        score -= (found - position) as i64;
        previous = Some(found);
        position = found + 1;
    }
    Some(score - hay.len() as i64 / 8)
}

type CommandEntry = (&'static str, &'static str, fn() -> AppCommand);

fn commands() -> Vec<CommandEntry> {
    vec![
        (ph::FILE_PLUS, "Menu_File_NewQuery", || {
            AppCommand::NewQuery(EditorRequest::default())
        }),
        (ph::FOLDER_OPEN, "Menu_File_Open", || AppCommand::OpenFile),
        (ph::PLUS_CIRCLE, "Menu_Database_NewConnection", || {
            AppCommand::NewConnection
        }),
        (ph::GEAR, "Menu_Tools_Preferences", || {
            AppCommand::ShowPreferences
        }),
        (ph::SQUARES_FOUR, "Menu_View_ResetLayout", || {
            AppCommand::ResetLayout
        }),
        (ph::SQUARES_FOUR, "PanelLayouts_Title", || {
            AppCommand::PanelLayout(crate::commands::PanelLayoutAction::Manage)
        }),
        (ph::TREE_VIEW, "Menu_View_ObjectExplorer", || {
            AppCommand::ShowTool(ToolKind::Explorer)
        }),
        (ph::DATABASE, "Menu_View_Connections", || {
            AppCommand::ShowTool(ToolKind::Connections)
        }),
        (
            ph::CLOCK_COUNTER_CLOCKWISE,
            "Menu_View_QueryHistory",
            || AppCommand::ShowTool(ToolKind::QueryHistory),
        ),
        (ph::BOOKMARK_SIMPLE, "Panel_Bookmarks", || {
            AppCommand::ShowTool(ToolKind::Bookmarks)
        }),
        (ph::HOURGLASS, "Menu_View_TaskCenter", || {
            AppCommand::ShowTool(ToolKind::TaskCenter)
        }),
        (
            ph::ARROW_COUNTER_CLOCKWISE,
            "Workbench_ReopenClosedTab",
            || wb(W::ReopenClosedTab),
        ),
        (ph::MAGNIFYING_GLASS, "Workbench_SearchData", || {
            wb(W::SearchData)
        }),
        (ph::CODE, "Workbench_SearchSource", || wb(W::SearchSource)),
        (ph::CLOCK_COUNTER_CLOCKWISE, "LocalHistory_Title", || {
            wb(W::LocalHistory)
        }),
        (ph::STACK, "WorkSession_Manage", || wb(W::ShowWorkSessions)),
        (ph::UPLOAD_SIMPLE, "Connections_Export", || {
            wb(W::ExportConnections)
        }),
        (ph::DOWNLOAD_SIMPLE, "Connections_Import", || {
            wb(W::ImportConnections)
        }),
        (ph::EYE_SLASH, "Privacy_Toggle", || wb(W::TogglePrivacy)),
        (ph::LOCK_KEY, "Lock_Now", || wb(W::Lock)),
        (ph::SPARKLE, "Assistant_Title", || wb(W::ShowAssistant)),
        (ph::PLUGS, "Menu_Database_Disconnect", || {
            AppCommand::DisconnectActive
        }),
        (ph::ARROWS_CLOCKWISE, "Menu_Database_Refresh", || {
            AppCommand::RefreshExplorer
        }),
        (ph::MAGIC_WAND, "Menu_Query_Format", || AppCommand::Format),
        (ph::TREE_STRUCTURE, "Menu_Query_Explain", || {
            AppCommand::Explain
        }),
    ]
}

/// An object search running on one session.
type ObjectSearch = (
    Arc<Session>,
    Pending<Option<Vec<gogosql_data::session::FoundNode>>>,
);

pub struct Palette {
    query: String,
    fixed: Vec<Entry>,
    objects: Vec<Entry>,
    searching: Vec<ObjectSearch>,
    searched_for: String,
    typed_at: f64,
    selected: usize,
    focus: bool,
    /// Bookmarks and saved queries, read from disk on a background thread.
    saved: Option<std::sync::mpsc::Receiver<FromDisk>>,
    /// The entries matching `query`, best first, as (list, index) into `fixed` (0) and
    /// `objects` (1): scored again only when the query or the entries change.
    shown: Vec<(u8, usize)>,
    /// Whether `shown` needs scoring again.
    stale: bool,
}

/// What the palette reads from disk off the UI thread.
struct FromDisk {
    bookmarks: Vec<gogosql_persistence::Bookmark>,
    saved_queries: Vec<(String, std::path::PathBuf)>,
}

/// The saved queries under `dir` as `(name shown, path)`: the path relative to the folder,
/// without the extension, plus the `-- keyword:` of the query when it has one.
pub fn saved_query_entries(dir: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
    crate::documents::sql_editor::list_sql_files(dir)
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(dir).unwrap_or(&path).with_extension("");
            let mut name = relative.to_string_lossy().replace('\\', "/");
            if let Some(keyword) = keyword_of_file(&path) {
                name.push_str(&format!(" ({keyword})"));
            }
            (name, path)
        })
        .collect()
}

/// The `-- keyword:` of a saved query, read from its first lines only: a large file is
/// never read whole.
fn keyword_of_file(path: &std::path::Path) -> Option<String> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    let head: Vec<String> = std::io::BufReader::new(file)
        .lines()
        .take(KEYWORD_LINES)
        .map_while(Result::ok)
        .collect();
    crate::workbench::shared::keyword_of(&head.join("\n"))
}

/// How many leading lines may hold the keyword (as `workbench::shared::keyword_of` scans).
const KEYWORD_LINES: usize = 5;

impl Palette {
    pub fn new(state: &AppState, documents: Vec<(DocumentId, String)>) -> Self {
        let mut fixed = Vec::new();
        for (id, title) in documents {
            fixed.push(Entry {
                icon: ph::FILE_SQL,
                text: title,
                detail: t("Palette_Tab").to_string(),
                target: Target::Document(id),
            });
        }
        for (icon, key, make) in commands() {
            fixed.push(Entry {
                icon,
                text: t(key).to_string(),
                detail: t("Palette_Command").to_string(),
                target: Target::Command(make),
            });
        }
        // The engine-only commands, listed only when the active connection's engine has them.
        if let Some(session) = crate::workbench::active_session(state) {
            for c in crate::engine_commands::EngineCommand::ALL {
                if c.applies(&session) {
                    fixed.push(Entry {
                        icon: c.icon(),
                        text: t(c.label_key()).to_string(),
                        detail: t("Palette_Command").to_string(),
                        target: Target::Engine(c, session.clone()),
                    });
                }
            }
        }
        for o in crate::workspace::plugins::offers(state) {
            fixed.push(Entry {
                icon: ph::PUZZLE_PIECE,
                text: o.title,
                detail: o.plugin_name,
                target: Target::Plugin(o.plugin, o.entry),
            });
        }
        for d in state.saved_connections.iter() {
            fixed.push(Entry {
                icon: ph::PLUGS_CONNECTED,
                text: crate::workspace::connection_name(d),
                detail: t("Palette_Connection").to_string(),
                target: Target::Connection(d.clone()),
            });
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = crate::workbench::shared::saved_queries_dir(state.paths.user_data_dir());
        let bookmarks = state.stores.bookmarks.clone();
        std::thread::spawn(move || {
            let _ = tx.send(FromDisk {
                bookmarks: bookmarks.load(),
                saved_queries: saved_query_entries(&dir),
            });
        });
        Self {
            saved: Some(rx),
            query: String::new(),
            fixed,
            objects: Vec::new(),
            searching: Vec::new(),
            searched_for: String::new(),
            typed_at: 0.0,
            selected: 0,
            focus: true,
            shown: Vec::new(),
            stale: true,
        }
    }

    fn start_search(&mut self, state: &AppState) {
        for (_, p) in self.searching.drain(..) {
            p.cancel();
        }
        self.objects.clear();
        self.stale = true;
        let text = self.query.trim().to_string();
        self.searched_for = text.clone();
        if text.chars().count() < 2 {
            return;
        }
        for session in state.sessions().iter().filter(|&s| s.is_open()).cloned() {
            let worker = session.clone();
            let needle = text.clone();
            let task = BackgroundTaskDescriptor::new("Palette_Searching")
                .category(BackgroundTaskCategory::Metadata)
                .owner(session.id().to_string())
                .args(&[&crate::workspace::connection_name(session.descriptor())]);
            let pending = state.spawn(task, move |_, cancel| {
                worker.find_objects_cancellable(&needle, 40, cancel)
            });
            self.searching.push((session, pending));
        }
    }

    fn poll(&mut self, state: &AppState) {
        if let Some(rx) = &self.saved {
            match rx.try_recv() {
                Ok(found) => {
                    self.saved = None;
                    self.stale = true;
                    self.fixed.extend(found.bookmarks.into_iter().map(|b| {
                        // Masked in privacy mode, as the bookmarks panel shows them.
                        let (text, detail) = crate::workspace::bookmark_names(state, &b);
                        Entry {
                            icon: ph::BOOKMARK_SIMPLE,
                            text,
                            detail,
                            target: Target::Bookmark(b),
                        }
                    }));
                    self.fixed
                        .extend(found.saved_queries.into_iter().map(|(name, path)| Entry {
                            icon: ph::FLOPPY_DISK,
                            text: name,
                            detail: t("Palette_SavedQuery").to_string(),
                            target: Target::SavedQuery(path),
                        }));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.saved = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut done = Vec::new();
        for (index, (session, pending)) in self.searching.iter().enumerate() {
            if let Some(outcome) = pending.poll() {
                done.push(index);
                self.stale = true;
                if let Ok(Some(found)) = outcome {
                    for (node, _) in found {
                        self.objects.push(Entry {
                            icon: crate::icons::DATABASE,
                            text: node.qualified_name.clone().unwrap_or(node.name.clone()),
                            detail: crate::workspace::connection_name(session.descriptor()),
                            target: Target::Object(session.clone(), node),
                        });
                    }
                }
            }
        }
        for index in done.into_iter().rev() {
            self.searching.remove(index);
        }
    }

    /// Scores the entries again when the query or the entries changed.
    fn refresh_matches(&mut self) {
        if !self.stale {
            return;
        }
        self.stale = false;
        let q = self.query.trim();
        let mut scored: Vec<(i64, (u8, usize))> = self
            .fixed
            .iter()
            .enumerate()
            .map(|(i, e)| ((0u8, i), e))
            .chain(self.objects.iter().enumerate().map(|(i, e)| ((1u8, i), e)))
            .filter_map(|(at, e)| fuzzy_score(q, &e.text).map(|s| (s, at)))
            .collect();
        scored.sort_by_key(|s| std::cmp::Reverse(s.0));
        self.shown.clear();
        self.shown
            .extend(scored.into_iter().take(60).map(|(_, at)| at));
    }

    fn entry(&self, (list, index): (u8, usize)) -> &Entry {
        if list == 0 {
            &self.fixed[index]
        } else {
            &self.objects[index]
        }
    }

    fn choose(entry: Entry, state: &mut AppState) {
        match entry.target {
            Target::Document(id) => state.send(wb(W::FocusDocument(id))),
            Target::Command(make) => state.send(make()),
            Target::Engine(c, session) => state.send(c.command(&session)),
            Target::Bookmark(b) => state.send(wb(W::OpenBookmark(b))),
            Target::Connection(d) => state.send(AppCommand::Connect(d)),
            Target::Plugin(plugin, entry) => state.send(wb(W::RunPlugin { plugin, entry })),
            Target::SavedQuery(path) => state.send(AppCommand::Studio(
                crate::workbench::StudioCommand::OpenSavedQuery(path),
            )),
            Target::Object(session, node) => {
                state.explorer_session = Some(session.id());
                if node.is_relation() {
                    state.send(AppCommand::OpenDataEditor {
                        session: session.clone(),
                        node: node.clone(),
                    });
                }
                state.send(AppCommand::ShowProperties { session, node });
            }
        }
    }
}

impl Overlay for Palette {
    fn width(&self) -> f32 {
        600.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Colors::of(ui.ctx());
        self.poll(state);
        let now = ui.input(|i| i.time);
        let response = crate::workspace::keyboard::named(
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text(t("Palette_Placeholder"))
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Heading)
                    .margin(egui::Margin::symmetric(10, 8)),
            ),
            crate::i18n::t("Palette_Placeholder"),
        );
        if std::mem::take(&mut self.focus) {
            response.request_focus();
        }
        if response.changed() {
            self.typed_at = now;
            self.selected = 0;
            self.stale = true;
        }
        // The servers are asked once the typing pauses.
        if self.query.trim() != self.searched_for && now - self.typed_at > 0.35 {
            self.start_search(state);
        }
        if !self.searching.is_empty()
            || self.saved.is_some()
            || self.query.trim() != self.searched_for
        {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.refresh_matches();
        let count = self.shown.len();
        let (down, up, enter) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
            )
        });
        if down {
            self.selected = (self.selected + 1).min(count.saturating_sub(1));
        }
        if up {
            self.selected = self.selected.saturating_sub(1);
        }
        let mut result = OverlayResult::Keep;
        if enter && let Some(&at) = self.shown.get(self.selected) {
            Self::choose(self.entry(at).clone(), state);
            return OverlayResult::Close;
        }
        ui.add_space(6.0);
        if !self.searching.is_empty() {
            ui.horizontal(|ui| {
                crate::widgets::indeterminate_bar(ui, 80.0, 3.0);
                ui.label(
                    RichText::new(t("Palette_SearchingObjects"))
                        .font(crate::theme::font::caption())
                        .color(p.ink_muted),
                );
            });
        }
        let mut clicked = None;
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .show(ui, |ui| {
                for (index, &at) in self.shown.iter().enumerate() {
                    let entry = self.entry(at);
                    let selected = index == self.selected;
                    let r = crate::widgets::list_row(
                        ui,
                        selected,
                        crate::theme::CONTROL_HEIGHT,
                        &entry.text,
                        |ui| {
                            let icon = if selected { p.accent } else { p.ink_muted };
                            ui.label(RichText::new(entry.icon).color(icon));
                            ui.label(&entry.text);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(&entry.detail)
                                            .font(crate::theme::font::caption())
                                            .color(p.ink_faint),
                                    );
                                },
                            );
                        },
                    );
                    if selected && (down || up) {
                        r.scroll_to_me(None);
                    }
                    if r.clicked() {
                        clicked = Some(at);
                    }
                }
                if count == 0 {
                    ui.label(RichText::new(t("Palette_NoMatch")).color(p.ink_muted));
                }
            });
        if let Some(at) = clicked {
            Self::choose(self.entry(at).clone(), state);
            result = OverlayResult::Close;
        }
        result
    }
}

/// Object searches still running end with the palette, however it closes (Escape, Enter, a
/// click on an entry).
impl Drop for Palette {
    fn drop(&mut self) {
        for (_, p) in self.searching.drain(..) {
            p.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fuzzy_score;

    #[test]
    fn fuzzy_prefers_contiguous_matches() {
        assert!(fuzzy_score("cust", "customers") > fuzzy_score("cust", "c_u_s_t"));
        assert!(fuzzy_score("xyz", "customers").is_none());
    }
}

#[cfg(test)]
mod keyword_tests {
    use super::*;

    #[test]
    fn keyword_is_read_from_the_first_lines_only() {
        let dir = std::env::temp_dir().join(format!("ggs-kw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let with = dir.join("a.sql");
        std::fs::write(&with, "-- note\n-- keyword: daily\nSELECT 1;\n").unwrap();
        let late = dir.join("b.sql");
        std::fs::write(&late, "\n\n\n\n\n\n-- keyword: late\nSELECT 1;\n").unwrap();
        assert_eq!(keyword_of_file(&with).as_deref(), Some("daily"));
        assert_eq!(keyword_of_file(&late), None);
        let entries = saved_query_entries(&dir);
        assert!(entries.iter().any(|(name, _)| name == "a (daily)"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
