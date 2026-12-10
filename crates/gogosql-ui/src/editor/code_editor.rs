//! The SQL text editor: a monospaced, coloured
//! [`CodeView`] (several carets, column selection, folding) with a line-number gutter, a
//! find/replace bar, a go-to-line bar and an asynchronous completion popup fed by
//! `gogosql_data::completion::complete`.

use super::code_view::{CodeView, ViewParams};
use super::highlight::{Keywords, layout_job};
use super::text_ops;
use crate::commands::{AppCommand, EditorAction, ExecuteScope};
use crate::i18n::{t, tf};
use crate::icons;
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{
    Align, Color32, CornerRadius, Event, FontId, Id, Key, Margin, Modifiers, RichText, Stroke, Ui,
    Vec2,
};
use gogosql_abstractions::SplitterOptions;
use gogosql_data::Session;
use gogosql_sql::completion::{CompletionItem, CompletionItemKind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

/// What the editor needs from its document each frame.
pub struct EditorEnv<'a> {
    pub keywords: &'a Keywords,
    pub splitter: Option<&'a SplitterOptions>,
    /// The session completion reads the catalogue from; no completion without one.
    pub session: Option<Arc<Session>>,
    pub show_line_numbers: bool,
    pub font_size: f32,
    /// A line to mark (the line an error card points at), one-based.
    pub marked_line: Option<usize>,
}

/// What happened in the editor this frame.
#[derive(Default)]
pub struct EditorOutput {
    pub changed: bool,
    /// One-based line and column of the caret.
    pub caret: (usize, usize),
    /// Commands chosen in the editor's context menu.
    pub commands: Vec<AppCommand>,
    /// The identifier under the pointer (byte range and text), for the hover card.
    pub hovered: Option<(usize, usize, String)>,
    /// An identifier Ctrl+clicked: the document opens the object.
    pub ctrl_clicked: Option<String>,
}

/// Text dragged onto the editor (an object from the explorer): inserted where it is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropText(pub String);

/// What the document lays over the text each frame (owned, so the shared [`EditorEnv`] stays
/// as it is for the other editors).
#[derive(Debug, Clone, Default)]
pub struct Decorations {
    /// The statement Ctrl+Enter runs, as a byte range: underlined.
    pub current_statement: Option<(usize, usize)>,
    pub diagnostics: Vec<super::decorations::Diagnostic>,
    /// What is known about the identifier under the pointer: (identifier, card text).
    pub hover: Option<(String, String)>,
    /// Template triggers: a word typed and followed by Tab expands into its body.
    pub triggers: Vec<(String, String)>,
    /// Macros: a shortcut inserts a body with `$SELECTION$` replaced by the selection.
    pub macros: Vec<(egui::KeyboardShortcut, String)>,
    /// Parameters of the script (byte ranges), tinted like a variable.
    pub parameters: Vec<(usize, usize)>,
}

#[derive(Default)]
struct FindBar {
    open: bool,
    replace: bool,
    needle: String,
    replacement: String,
    match_case: bool,
    focus: bool,
    current: Option<(usize, usize)>,
}

#[derive(Default)]
struct GoToLine {
    open: bool,
    text: String,
    focus: bool,
}

struct Popup {
    /// Char index where the replaced word starts.
    replace_from: usize,
    items: Vec<CompletionItem>,
    /// Each item's text in lower case, made once when the list arrives.
    lowered: Vec<String>,
    /// The items matching what is typed, for a revision and caret: filtered once per change.
    visible: Option<VisibleItems>,
    selected: usize,
    /// The user moved through the list (arrows, or asked for it with Ctrl+Space).
    navigated: bool,
}

/// Whether Enter or Tab takes the completion: when the user chose it by
/// moving through the list, or when what they typed is a strict prefix of it. A word typed out
/// in full (`FROM` with `FROM` offered) is not completed: the key does what it does in the
/// editor, a new line or an indent, instead of being swallowed by the popup.
pub fn completion_takes_key(navigated: bool, typed: &str, item: &str) -> bool {
    if navigated {
        return true;
    }
    let typed = typed.to_lowercase();
    !typed.is_empty()
        && item.chars().count() > typed.chars().count()
        && item.to_lowercase().starts_with(&typed)
}

/// The popup's matching items for a revision and caret.
type VisibleItems = ((Revision, usize), Arc<[usize]>);

/// What the editor reads from the whole buffer around the caret; see
/// [`CodeEditor::caret_facts`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct CaretFacts {
    chars: usize,
    line_col: (usize, usize),
    brackets: Option<(usize, usize)>,
}

/// What is derived from a buffer once per revision (and splitter rules): its char count, its
/// round brackets and its byte/char index.
struct TextFacts {
    key: Revision,
    splitter: Option<SplitterOptions>,
    chars: usize,
    brackets: Arc<[(usize, char)]>,
    index: text_ops::CharIndex,
}

/// (revision, needle, match case, matches).
type FindCache = (Revision, String, bool, Matches);

/// The find bar's matches, shared without copying between the bar, the highlighter and the
/// style key.
type Matches = std::sync::Arc<[(usize, usize)]>;

/// Identifies one state of the buffer: the view's revision (its own edits and the outside
/// changes it synced) with the editor's count of outside changes not synced yet.
pub type Revision = (u64, u64);

struct CompletionJob {
    session: Arc<Session>,
    text: String,
    caret: usize,
    generation: u64,
    reply: std::sync::mpsc::Sender<CompletionReply>,
    ctx: egui::Context,
}

/// Starts the completion thread: it waits for a job, skips to the newest one queued, answers it,
/// and ends when the editor (the sender) is gone.
fn spawn_completion_worker() -> Option<std::sync::mpsc::Sender<CompletionJob>> {
    let (tx, rx) = channel::<CompletionJob>();
    std::thread::Builder::new()
        .name("gogosql-completion".into())
        .spawn(move || {
            while let Ok(mut job) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                let reply = gogosql_data::completion::complete(&job.session, &job.text, job.caret);
                let _ = job.reply.send((job.generation, job.caret, reply));
                job.ctx.request_repaint();
            }
        })
        .ok()?;
    Some(tx)
}

type CompletionReply = (
    u64,
    usize,
    gogosql_abstractions::GgsResult<(
        gogosql_sql::completion::CompletionContext,
        Vec<CompletionItem>,
    )>,
);

/// The editor.
pub struct CodeEditor {
    id: Id,
    text: String,
    selection: (usize, usize),
    /// A selection to apply before the next frame's view (char indices).
    pending_selection: Option<(usize, usize)>,
    scroll_to_caret: bool,
    request_focus: bool,
    pending_actions: Vec<EditorAction>,
    /// The Edit menu's Paste, reading the clipboard off the frame; its text becomes a paste
    /// event in the frame it lands.
    paste_read: Option<Receiver<Option<String>>>,
    find: FindBar,
    goto: GoToLine,
    generation: u64,
    completion_rx: Option<Receiver<CompletionReply>>,
    /// The one thread that answers completion requests; it always takes the newest request and
    /// drops the ones typed over, so fast typing never piles up threads.
    completion_worker: Option<std::sync::mpsc::Sender<CompletionJob>>,
    /// Find matches for (revision, needle, match case): found once per change, not per call.
    find_cache: Option<FindCache>,
    /// Bumped whenever the editor replaces the text itself (templates, replace, formatting):
    /// with the view's revision it tells every cache whether the text changed.
    outside_edits: u64,
    /// The caret's line and column and the brackets around it, for a revision and caret.
    caret_facts: Option<(Revision, usize, CaretFacts)>,
    /// The buffer's char count and round brackets, for a revision: a caret move only searches
    /// them, it never tokenizes the buffer again.
    text_facts: Option<TextFacts>,
    /// The lexing rules of the connection's dialect, from the last frame's environment.
    splitter: Option<SplitterOptions>,
    popup: Option<Popup>,
    explicit_request: bool,
    /// What the document lays over the text.
    pub decorations: Decorations,
    /// The tab stops of the template being filled in (char ranges) and the one in use.
    tab_stops: Vec<(usize, usize)>,
    tab_stop: usize,
    tab_stop_end: Option<usize>,
    text_chars: usize,
    /// The user's editor preferences (tab width, spaces, wrap, completion), set by the document.
    pub settings: EditorSettings,
    /// The text widget: carets, undo history and folds.
    view: CodeView,
}

/// The editor preferences of `UserSettings.ext` the widget honours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EditorSettings {
    pub tab_width: usize,
    pub insert_spaces: bool,
    pub word_wrap: bool,
    pub auto_complete: bool,
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            tab_width: 4,
            insert_spaces: true,
            word_wrap: false,
            auto_complete: true,
        }
    }
}

impl EditorSettings {
    pub fn from_ext(ext: &gogosql_abstractions::ExtendedSettings) -> Self {
        Self {
            tab_width: ext.tab_width.clamp(1, 16),
            insert_spaces: ext.insert_spaces,
            word_wrap: ext.word_wrap,
            auto_complete: ext.auto_complete,
        }
    }
}

impl CodeEditor {
    pub fn new(id: Id, text: String) -> Self {
        let text_for_view = text.clone();
        Self {
            id,
            text,
            selection: (0, 0),
            pending_selection: None,
            scroll_to_caret: false,
            request_focus: true,
            pending_actions: Vec::new(),
            paste_read: None,
            find: FindBar::default(),
            goto: GoToLine::default(),
            generation: 0,
            completion_rx: None,
            completion_worker: None,
            find_cache: None,
            outside_edits: 0,
            caret_facts: None,
            text_facts: None,
            splitter: None,
            popup: None,
            explicit_request: false,
            decorations: Decorations::default(),
            tab_stops: Vec::new(),
            tab_stop: 0,
            tab_stop_end: None,
            text_chars: 0,
            settings: EditorSettings::default(),
            view: CodeView::new(id, &text_for_view),
        }
    }

    /// Inserts an expanded template at the selection and starts its tab stops.
    pub fn insert_template(&mut self, expanded: &crate::workbench::templates::Expanded) {
        let (s, e) = self.selection();
        self.replace_with_template(s, e, expanded);
    }

    fn replace_with_template(
        &mut self,
        s: usize,
        e: usize,
        expanded: &crate::workbench::templates::Expanded,
    ) {
        self.set_buffer(text_ops::replace_range(&self.text, s, e, &expanded.text));
        self.text_chars = self.text.chars().count();
        self.tab_stops = expanded.stops.iter().map(|(a, b)| (s + a, s + b)).collect();
        self.tab_stop = 0;
        self.tab_stop_end = expanded.cursor.map(|c| s + c);
        match self.tab_stops.first().copied() {
            Some((a, b)) => self.select(a, b),
            None => {
                let end = self
                    .tab_stop_end
                    .take()
                    .unwrap_or(s + expanded.text.chars().count());
                self.select(end, end);
            }
        }
    }

    /// Moves to the next tab stop; after the last, to the template's `${cursor}`.
    fn next_tab_stop(&mut self) {
        self.tab_stop += 1;
        if let Some((a, b)) = self.tab_stops.get(self.tab_stop).copied() {
            self.select(a, b);
        } else {
            self.tab_stops.clear();
            if let Some(end) = self.tab_stop_end.take() {
                let end = end.min(self.text.chars().count());
                self.select(end, end);
            }
        }
    }

    /// Duplicates the caret's line (or the selected lines) below itself.
    pub fn duplicate_line(&mut self) {
        let (s, e) = self.selection();
        let chars: Vec<char> = self.text.chars().collect();
        let mut start = s.min(chars.len());
        while start > 0 && chars[start - 1] != '\n' {
            start -= 1;
        }
        let mut end = e.min(chars.len());
        while end < chars.len() && chars[end] != '\n' {
            end += 1;
        }
        let block: String = chars[start..end].iter().collect();
        let insert = format!("\n{block}");
        self.set_buffer(text_ops::replace_range(&self.text, end, end, &insert));
        let shift = block.chars().count() + 1;
        self.select(s + shift, e + shift);
    }

    /// Every match of the find bar's needle, from the cache while text and needle are unchanged.
    fn find_matches(&mut self) -> Matches {
        let hash = self.revision();
        if let Some((h, needle, case, matches)) = &self.find_cache
            && *h == hash
            && *needle == self.find.needle
            && *case == self.find.match_case
        {
            return matches.clone();
        }
        let matches: Matches =
            text_ops::find_all(&self.text, &self.find.needle, self.find.match_case).into();
        self.find_cache = Some((
            hash,
            self.find.needle.clone(),
            self.find.match_case,
            matches.clone(),
        ));
        matches
    }

    /// Replaces the buffer from the editor itself (not through the view): the one way the
    /// editor writes its text, so the change is counted.
    fn set_buffer(&mut self, text: String) {
        self.text = text;
        self.outside_edits += 1;
    }

    /// The state of the buffer: different whenever the text may differ.
    pub fn revision(&self) -> Revision {
        (self.view.revision(), self.outside_edits)
    }

    /// The caret's line and column, the char count and the bracket pair beside the caret,
    /// computed once per change of the text or the caret instead of every frame.
    fn caret_facts(&mut self) -> CaretFacts {
        let key = self.revision();
        let caret = self.selection.1;
        if let Some((k, c, facts)) = self.caret_facts
            && k == key
            && c == caret
        {
            return facts;
        }
        self.text_facts();
        let Some(text_facts) = &self.text_facts else {
            return CaretFacts::default();
        };
        let caret_byte = text_facts.index.byte_of_char(&self.text, caret);
        let facts = CaretFacts {
            chars: text_facts.chars,
            line_col: text_ops::line_col(&self.text, caret),
            brackets: super::decorations::bracket_partner(&text_facts.brackets, caret_byte),
        };
        self.caret_facts = Some((key, caret, facts));
        facts
    }

    /// The facts of the current revision, computed when the text or the splitter rules changed.
    /// Bracket pairs follow the dialect's lexing (`#` comments, backtick names, dollar quotes),
    /// and a buffer past the highlighting limit is not scanned for them at all.
    fn text_facts(&mut self) -> &TextFacts {
        let key = self.revision();
        let facts = match self.text_facts.take() {
            Some(f) if f.key == key && f.splitter == self.splitter => f,
            _ => {
                let brackets = if self.text.len() > super::highlight::HIGHLIGHT_LIMIT {
                    Vec::new()
                } else {
                    super::decorations::bracket_tokens(&self.text, self.splitter.as_ref())
                };
                TextFacts {
                    key,
                    splitter: self.splitter.clone(),
                    chars: self.text.chars().count(),
                    brackets: brackets.into(),
                    index: text_ops::CharIndex::new(&self.text),
                }
            }
        };
        self.text_facts.insert(facts)
    }

    /// The text widget (carets, folds): read by the UI tests.
    pub fn view(&self) -> &CodeView {
        &self.view
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the whole text (open file, format); the caret goes to the start.
    pub fn set_text(&mut self, text: String) {
        self.set_buffer(text);
        self.select(0, 0);
    }

    /// Replaces the text keeping the caret where it was, as far as the new text allows.
    pub fn replace_text_keep_caret(&mut self, text: String) {
        let len = text.chars().count();
        let (s, e) = self.selection;
        self.set_buffer(text);
        self.pending_selection = Some((s.min(len), e.min(len)));
    }

    /// The selection as an ordered char range.
    pub fn selection(&self) -> (usize, usize) {
        (
            self.selection.0.min(self.selection.1),
            self.selection.0.max(self.selection.1),
        )
    }

    /// The selected text, when anything is selected.
    pub fn selected_text(&self) -> Option<String> {
        let (s, e) = self.selection();
        (s != e).then(|| self.text.chars().skip(s).take(e - s).collect())
    }

    /// The caret as a byte offset into the text.
    pub fn caret_byte(&self) -> usize {
        text_ops::byte_of_char(&self.text, self.selection.1)
    }

    /// Selects a char range and scrolls it into view.
    pub fn select(&mut self, start: usize, end: usize) {
        self.selection = (start, end);
        self.pending_selection = Some((start, end));
        self.scroll_to_caret = true;
        self.request_focus = true;
    }

    /// Selects a byte range (statement offsets come from the splitter in bytes).
    pub fn select_bytes(&mut self, start: usize, end: usize) {
        let s = text_ops::char_of_byte(&self.text, start);
        let e = text_ops::char_of_byte(&self.text, end);
        self.select(s, e);
    }

    pub fn focus(&mut self) {
        self.request_focus = true;
    }

    /// Inserts text at the caret, replacing the selection.
    pub fn insert(&mut self, insert: &str) {
        let (s, e) = self.selection();
        self.set_buffer(text_ops::replace_range(&self.text, s, e, insert));
        let caret = s + insert.chars().count();
        self.select(caret, caret);
    }

    /// Queues an editing action; it is applied at the start of the next frame, when the editor
    /// has focus again.
    pub fn apply(&mut self, action: EditorAction) {
        match action {
            EditorAction::Find => {
                self.find.open = true;
                self.find.replace = false;
                self.find.focus = true;
                if let Some(selected) = self.selected_text().filter(|s| !s.contains('\n')) {
                    self.find.needle = selected;
                }
            }
            EditorAction::Replace => {
                self.find.open = true;
                self.find.replace = true;
                self.find.focus = true;
            }
            EditorAction::GoToLine => {
                self.goto.open = true;
                self.goto.focus = true;
                self.goto.text = text_ops::line_col(&self.text, self.selection.1)
                    .0
                    .to_string();
            }
            EditorAction::ToggleComment => {
                let (s, e) = self.selection();
                let (text, ns, ne) = text_ops::toggle_line_comment(&self.text, s, e);
                self.set_buffer(text);
                self.select(ns, ne);
            }
            EditorAction::UpperCase | EditorAction::LowerCase => {
                let (s, e) = self.selection();
                let (text, ns, ne) =
                    text_ops::change_case(&self.text, s, e, action == EditorAction::UpperCase);
                self.set_buffer(text);
                self.select(ns, ne);
            }
            EditorAction::Complete => {
                self.pending_actions.push(action);
                self.request_focus = true;
            }
            _ => {
                self.pending_actions.push(action);
                self.request_focus = true;
            }
        }
    }

    /// Draws the editor filling the space given.
    pub fn show(&mut self, ui: &mut Ui, env: &EditorEnv<'_>) -> EditorOutput {
        let mut output = EditorOutput::default();
        let p = Palette::of(ui.ctx());
        self.receive_completion(ui.ctx());

        if self.find.open {
            self.find_bar(ui, &mut output);
        }
        if self.goto.open {
            self.goto_bar(ui);
        }

        let font = FontId::monospace(env.font_size.clamp(8.0, 40.0));
        let highlights: Option<Matches> = self.find.open.then(|| self.find_matches());
        let current = self.find.current;

        // Keys meant for the popup are taken before the TextEdit sees them.
        let editor_has_focus = ui.memory(|m| m.has_focus(self.id));
        let mut popup_accept = false;
        let mut dismiss = false;
        let (accept_typed, accept_item) = self.completion_candidate();
        if editor_has_focus && self.popup.is_some() {
            let visible = self.visible_items().len();
            ui.input_mut(|i| {
                let popup = self.popup.as_mut().expect("checked above");
                // The arrows wrap over the entries the popup shows, not the whole list.
                let count = visible.max(1);
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    popup.selected = (popup.selected + 1) % count;
                    popup.navigated = true;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    popup.selected = (popup.selected + count - 1) % count;
                    popup.navigated = true;
                }
                let commit_key = [Key::Enter, Key::Tab]
                    .into_iter()
                    .find(|k| i.modifiers.is_none() && i.key_pressed(*k));
                if let Some(key) = commit_key {
                    if completion_takes_key(popup.navigated, &accept_typed, &accept_item) {
                        i.consume_key(Modifiers::NONE, key);
                        popup_accept = true;
                    } else {
                        // Not taken: the popup goes away and the key reaches the editor.
                        dismiss = true;
                    }
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    self.popup = None;
                }
            });
        }
        // Escape only dismisses things (the popup, above, then the extra carets); with nothing
        // to dismiss the key is swallowed and the caret stays.
        if editor_has_focus && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.view.collapse_cursors();
        }
        if dismiss {
            self.popup = None;
        }
        if popup_accept {
            self.accept_completion();
        }

        // Template tab stops, triggers and macros take their keys before the view does (with one
        // caret: they work on the selection).
        if editor_has_focus && self.popup.is_none() && !self.view.cursors.is_multi() {
            let tab = ui.input_mut(|i| i.key_pressed(Key::Tab) && i.modifiers.is_none());
            if tab && !self.tab_stops.is_empty() {
                ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
                self.next_tab_stop();
            } else if tab
                && self.selection.0 == self.selection.1
                && let Some((start, word)) =
                    super::decorations::word_before(&self.text, self.selection.1)
                && let Some((_, body)) = self
                    .decorations
                    .triggers
                    .iter()
                    .find(|(t, _)| t.eq_ignore_ascii_case(&word))
                    .cloned()
            {
                ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
                let expanded = crate::workbench::templates::expand(&body, "");
                let end = self.selection.1;
                self.replace_with_template(start, end, &expanded);
                output.changed = true;
            }
            // The shortcuts are read first; only the body of a pressed one is copied.
            let pressed: Vec<usize> = (0..self.decorations.macros.len())
                .filter(|&k| {
                    let shortcut = &self.decorations.macros[k].0;
                    ui.input_mut(|i| i.consume_shortcut(shortcut))
                })
                .collect();
            for k in pressed {
                let body = self.decorations.macros[k].1.clone();
                let selected = self.selected_text().unwrap_or_default();
                let expanded = crate::workbench::templates::expand(&body, &selected);
                self.insert_template(&expanded);
                output.changed = true;
            }
            if ui.input_mut(|i| {
                i.consume_shortcut(&crate::gestures::effective(
                    &crate::gestures::DUPLICATE_LINE,
                ))
            }) {
                self.duplicate_line();
                output.changed = true;
            }
        }

        // Whether this frame's typing should ask for completion: a letter, `_` or `.`.
        let typed_trigger = editor_has_focus
            && self.settings.auto_complete
            && ui.input(|i| {
                i.events.iter().any(|e| matches!(e, Event::Text(t) if t.chars().count() == 1 && t.chars().all(|c| c.is_alphabetic() || c == '_' || c == '.')))
            });
        let typed_other = editor_has_focus
            && ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(t) if !t.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.'))));
        if typed_other {
            self.popup = None;
        }
        let mut explicit_complete = false;

        // The Edit menu's Paste lands as the paste event the view already understands.
        if let Some(rx) = &self.paste_read {
            match rx.try_recv() {
                Ok(text) => {
                    self.paste_read = None;
                    if let Some(text) = text {
                        ui.memory_mut(|m| m.request_focus(self.id));
                        ui.input_mut(|i| i.events.push(Event::Paste(text)));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.paste_read = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        // Edit-menu actions arrive as the events the view already understands.
        if !self.pending_actions.is_empty() {
            ui.memory_mut(|m| m.request_focus(self.id));
            let actions = std::mem::take(&mut self.pending_actions);
            ui.input_mut(|i| {
                for action in actions {
                    let event = match action {
                        EditorAction::Undo => Some(key_event(Key::Z, Modifiers::COMMAND)),
                        EditorAction::Redo => Some(key_event(Key::Y, Modifiers::COMMAND)),
                        EditorAction::SelectAll => Some(key_event(Key::A, Modifiers::COMMAND)),
                        EditorAction::Cut => Some(Event::Cut),
                        EditorAction::Copy => Some(Event::Copy),
                        EditorAction::Paste => {
                            self.paste_read = Some(super::clipboard::read_text(ui.ctx()));
                            None
                        }
                        EditorAction::Complete => {
                            explicit_complete = true;
                            None
                        }
                        _ => None,
                    };
                    if let Some(event) = event {
                        i.events.push(event);
                    }
                }
            });
        }

        // A change made from outside (a template, a replace, the formatter) is one undo step,
        // recorded before its selection replaces the carets.
        if self.splitter.as_ref() != env.splitter {
            self.splitter = env.splitter.cloned();
        }
        let time = ui.input(|i| i.time);
        self.view
            .sync(&self.text, env.splitter, time, self.outside_edits);
        if let Some((s, e)) = self.pending_selection.take() {
            let len = self.text.chars().count();
            self.view.set_selection(s.min(len), e.min(len));
        }
        if std::mem::take(&mut self.request_focus) {
            ui.memory_mut(|m| m.request_focus(self.id));
        }

        let keywords = env.keywords;
        let splitter = env.splitter;
        let layout_font = font.clone();
        // What the highlighting depends on besides the text; the view keeps the laid-out text
        // until this or the text's revision changes, so the closure below runs only then.
        let style_key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            // The matches are named by what they were found from, never hashed one by one.
            if highlights.is_some()
                && let Some((revision, needle, case, _)) = &self.find_cache
            {
                (revision, needle, case).hash(&mut h);
            }
            current.hash(&mut h);
            // By content, never by address: a list replaced in place or a per-frame clone of the
            // options must rebuild exactly when the words or the rules differ.
            keywords.content_id().hash(&mut h);
            splitter.hash(&mut h);
            layout_font.size.to_bits().hash(&mut h);
            [p.foreground, p.syntax_keyword, p.syntax_comment, p.warning].hash(&mut h);
            h.finish()
        };
        let mut highlight = move |_: &Ui, text: &str| {
            layout_job(
                text,
                keywords,
                splitter,
                p,
                layout_font.clone(),
                highlights.as_deref().unwrap_or_default(),
                current,
            )
        };

        let available = ui.available_size();
        let mut caret_rect = None;
        let mut text_response = None;
        let scroll_to_caret = std::mem::take(&mut self.scroll_to_caret);
        egui::Frame::new().fill(p.surface).show(ui, |ui| {
            ui.set_min_size(available);
            let params = ViewParams {
                font: font.clone(),
                word_wrap: self.settings.word_wrap,
                show_line_numbers: env.show_line_numbers,
                marked_line: env.marked_line,
                tab_width: self.settings.tab_width,
                insert_spaces: self.settings.insert_spaces,
                splitter: env.splitter,
                scroll_to_caret,
                min_size: Vec2::new(available.x.max(50.0), available.y.max(40.0)),
                style_key,
                outside_edits: self.outside_edits,
            };
            let out = self.view.show(ui, &mut self.text, &mut highlight, &params);
            if out.changed {
                output.changed = true;
            }
            let primary = self.view.cursors.primary();
            self.selection = (primary.anchor, primary.head);
            self.decorate(ui, &out, &mut output);
            caret_rect = Some(out.caret_rect);
            text_response = Some(out.response.clone());
        });

        if let Some(response) = &text_response {
            response.context_menu(|ui| self.context_menu(ui, &mut output));
        }

        let facts = self.caret_facts();
        let chars = facts.chars;
        if output.changed && !self.tab_stops.is_empty() {
            // Typing inside a stop grows or shrinks it and moves the stops after it.
            let delta = chars as isize - self.text_chars as isize;
            let current = self.tab_stop;
            let shift = |v: usize| (v as isize + delta).max(0) as usize;
            for (i, stop) in self.tab_stops.iter_mut().enumerate() {
                if i == current {
                    stop.1 = shift(stop.1).max(stop.0);
                } else if i > current {
                    *stop = (shift(stop.0), shift(stop.1));
                }
            }
            if let Some(end) = self.tab_stop_end.as_mut() {
                *end = shift(*end);
            }
        }
        self.text_chars = chars;
        output.caret = facts.line_col;
        if output.changed
            && let Some(popup) = &self.popup
        {
            // Typing on while the list is open narrows it; leaving the word closes it.
            if self.selection.1 < popup.replace_from {
                self.popup = None;
            }
        }
        if ((typed_trigger && output.changed) || explicit_complete)
            && let Some(session) = env.session.clone()
        {
            // Asked for with Ctrl+Space, the list is the user's choice: Enter takes it.
            self.explicit_request = explicit_complete;
            self.request_completion(ui.ctx(), session);
        }

        if let (Some(rect), Some(_)) = (caret_rect, &self.popup) {
            self.show_popup(ui, rect);
        }
        output
    }

    /// Paints the decorations over the laid-out text and reads the pointer for hover, Ctrl+click
    /// and drops.
    fn decorate(
        &mut self,
        ui: &mut Ui,
        out: &super::code_view::ViewOutput,
        output: &mut EditorOutput,
    ) {
        use super::decorations::{Mark, paint};
        let brackets = self.caret_facts().brackets;
        // Offsets convert through the revision's line index, never a scan from the start.
        self.text_facts();
        let no_index = text_ops::CharIndex::default();
        let index = self.text_facts.as_ref().map_or(&no_index, |f| &f.index);
        let p = Palette::of(ui.ctx());
        let painter = ui.painter_at(out.response.rect);
        let galley = &out.galley;
        let origin = out.origin;
        let map = &out.map;
        // Decorations come in buffer offsets (bytes, or chars for the tab stops); the galley
        // holds the shown text, folds replaced by their placeholder.
        let shown = |c: usize| map.to_display(c);
        let to_char = |b: usize| shown(index.char_of_byte(&self.text, b));
        let char_at =
            |pos| super::decorations::char_at(galley, origin, pos).map(|c| map.to_buffer(c));
        // Only what lies in the visible rows is painted: a long script's other marks cost
        // nothing but a comparison.
        let clip = painter.clip_rect();
        let visible = (
            char_at(clip.left_top())
                .map_or(0, |c| index.byte_of_char(&self.text, c))
                .saturating_sub(1),
            char_at(clip.right_bottom()).map_or(self.text.len(), |c| {
                index.byte_of_char(&self.text, c.saturating_add(1))
            }),
        );
        let in_view = |s: usize, e: usize| e >= visible.0 && s <= visible.1;
        for (s, e) in self
            .decorations
            .parameters
            .iter()
            .filter(|(s, e)| in_view(*s, *e))
        {
            paint(
                &painter,
                galley,
                origin,
                to_char(*s),
                to_char(*e),
                Mark::Fill(p.accent.gamma_multiply(0.12)),
            );
        }
        if let Some((s, e)) = self.decorations.current_statement {
            paint(
                &painter,
                galley,
                origin,
                to_char(s),
                to_char(e),
                Mark::Underline(p.accent.gamma_multiply(0.55)),
            );
        }
        for d in self
            .decorations
            .diagnostics
            .iter()
            .filter(|d| in_view(d.start, d.end))
        {
            let color = if d.error { p.danger } else { p.warning };
            let (s, e) = (to_char(d.start), to_char(d.end.max(d.start + 1)));
            paint(&painter, galley, origin, s, e, Mark::Wavy(color));
        }
        if let Some((a, b)) = self.tab_stops.get(self.tab_stop).copied() {
            paint(
                &painter,
                galley,
                origin,
                shown(a),
                shown(b.max(a + 1)),
                Mark::Box(p.accent),
            );
        }
        // The bracket beside the caret and its partner.
        if self.selection.0 == self.selection.1
            && let Some((open, close)) = brackets
        {
            for b in [open, close] {
                let c = to_char(b);
                paint(
                    &painter,
                    galley,
                    origin,
                    c,
                    c + 1,
                    Mark::Box(p.syntax_keyword),
                );
            }
        }
        let response = &out.response;
        if let Some(pos) = response.hover_pos()
            && let Some(c) = char_at(pos)
        {
            let byte = index.byte_of_char(&self.text, c);
            // A diagnostic under the pointer explains itself.
            if let Some(d) = self
                .decorations
                .diagnostics
                .iter()
                .find(|d| byte >= d.start && byte <= d.end.max(d.start + 1))
            {
                response.clone().on_hover_text(d.message.clone());
            } else if let Some((s, e)) = super::decorations::identifier_at(&self.text, byte) {
                let word = self.text[s..e].to_string();
                if let Some((known, card)) = &self.decorations.hover
                    && known.eq_ignore_ascii_case(&word)
                {
                    response.clone().on_hover_ui(|ui| {
                        ui.set_max_width(420.0);
                        ui.label(RichText::new(card).monospace().size(12.0));
                        ui.label(
                            RichText::new(t("Editor_CtrlClickToOpen"))
                                .size(11.0)
                                .color(p.muted),
                        );
                    });
                }
                if ui.input(|i| i.modifiers.command) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    paint(
                        &painter,
                        galley,
                        origin,
                        to_char(s),
                        to_char(e),
                        Mark::Underline(p.accent),
                    );
                    if response.clicked() {
                        output.ctrl_clicked = Some(word.clone());
                    }
                }
                output.hovered = Some((s, e, word));
            }
        }
        // An object dropped from the explorer: its name goes where it lands.
        let dropped = response
            .dnd_release_payload::<DropText>()
            .map(|d| d.0.clone())
            .or_else(|| {
                response
                    .dnd_release_payload::<gogosql_abstractions::MetadataNode>()
                    .map(|node| drop_text(&node))
            });
        if let Some(text) = dropped {
            let at = ui
                .input(|i| i.pointer.interact_pos())
                .and_then(char_at)
                .unwrap_or(self.selection.1);
            self.set_buffer(text_ops::replace_range(&self.text, at, at, &text));
            let caret = at + text.chars().count();
            self.select(caret, caret);
            output.changed = true;
        }
    }

    fn find_bar(&mut self, ui: &mut Ui, output: &mut EditorOutput) {
        let _ = output;
        let p = Palette::of(ui.ctx());
        let matches = self.find_matches();
        widgets::toolbar(ui, |ui| {
            let find_name = t("Editor_FindPlaceholder");
            let r = widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.find.needle)
                        .hint_text(find_name)
                        .desired_width(200.0)
                        .margin(Margin::symmetric(6, 3)),
                ),
                find_name,
            );
            if std::mem::take(&mut self.find.focus) {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            // Escape in the search box closes the bar and hands the caret back to the text, as
            // a search panel should; egui alone would only drop the focus.
            let escape = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape));
            if r.changed() {
                self.find.current = None;
            }
            if ui
                .add(
                    IconButton::new(icons::ARROW_UP, t("Editor_FindPrevious"))
                        .enabled(!matches.is_empty()),
                )
                .clicked()
            {
                self.find_step(false);
            }
            if ui
                .add(
                    IconButton::new(icons::ARROW_DOWN, t("Editor_FindNext"))
                        .enabled(!matches.is_empty()),
                )
                .clicked()
                || enter
            {
                self.find_step(true);
                if enter {
                    r.request_focus();
                }
            }
            ui.add(IconButton::new("Aa", t("Editor_MatchCase")).selected(self.find.match_case))
                .clicked()
                .then(|| {
                    self.find.match_case = !self.find.match_case;
                    self.find.current = None;
                });
            let counter = match self
                .find
                .current
                // The matches are in text order: a binary search, not a scan per repaint.
                .and_then(|c| matches.binary_search(&c).ok())
            {
                Some(i) => tf("Editor_FindCount", &[&(i + 1), &matches.len()]),
                None if self.find.needle.is_empty() => String::new(),
                None if matches.is_empty() => t("Editor_FindNoMatches").to_string(),
                None => tf("Editor_FindTotal", &[&matches.len()]),
            };
            ui.label(RichText::new(counter).size(12.0).color(p.muted));
            if self.find.replace {
                widgets::toolbar_separator(ui);
                let replace_name = t("Editor_ReplacePlaceholder");
                widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut self.find.replacement)
                            .hint_text(replace_name)
                            .desired_width(180.0)
                            .margin(Margin::symmetric(6, 3)),
                    ),
                    replace_name,
                );
                if widgets::button_enabled(ui, !matches.is_empty(), None, t("Editor_ReplaceOne"))
                    .clicked()
                {
                    self.replace_current();
                }
                if widgets::button_enabled(ui, !matches.is_empty(), None, t("Editor_ReplaceAll"))
                    .clicked()
                {
                    let (text, _) = text_ops::replace_all(
                        &self.text,
                        &self.find.needle,
                        &self.find.replacement,
                        self.find.match_case,
                    );
                    self.set_buffer(text);
                    self.find.current = None;
                    self.pending_selection = Some((0, 0));
                }
            } else if ui
                .add(IconButton::new(icons::CARET_DOWN, t("Menu_Edit_Replace")))
                .clicked()
            {
                self.find.replace = true;
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Common_Close")))
                    .clicked()
                    || escape
                {
                    self.find.open = false;
                    self.find.current = None;
                    self.request_focus = true;
                }
            });
        });
    }

    fn find_step(&mut self, forward: bool) {
        let (s, e) = self.selection();
        let hit = if forward {
            text_ops::find_next(
                &self.text,
                &self.find.needle,
                self.find.match_case,
                if s == e { e } else { s + 1 },
            )
        } else {
            text_ops::find_previous(&self.text, &self.find.needle, self.find.match_case, s)
        };
        if let Some((a, b)) = hit {
            self.find.current = Some((a, b));
            self.selection = (a, b);
            self.pending_selection = Some((a, b));
            self.scroll_to_caret = true;
        }
    }

    fn replace_current(&mut self) {
        let matches = self.find_matches();
        let target = self
            .find
            .current
            .filter(|c| matches.contains(c))
            .or_else(|| {
                let (s, _) = self.selection();
                text_ops::find_next(&self.text, &self.find.needle, self.find.match_case, s)
            });
        if let Some((a, b)) = target {
            self.set_buffer(text_ops::replace_range(
                &self.text,
                a,
                b,
                &self.find.replacement,
            ));
            let after = a + self.find.replacement.chars().count();
            self.selection = (after, after);
            self.find.current = None;
            self.find_step(true);
        }
    }

    fn goto_bar(&mut self, ui: &mut Ui) {
        let lines = text_ops::line_count(&self.text);
        widgets::toolbar(ui, |ui| {
            let label = ui.label(tf("Editor_GoToLinePrompt", &[&lines]));
            let r = ui
                .add(
                    egui::TextEdit::singleline(&mut self.goto.text)
                        .desired_width(80.0)
                        .margin(Margin::symmetric(6, 3)),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.goto.focus) {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let valid = self
                .goto
                .text
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|n| *n >= 1);
            if (widgets::button_enabled(ui, valid.is_some(), None, t("Editor_GoTo")).clicked()
                || enter)
                && let Some(line) = valid
            {
                let at = text_ops::line_start(&self.text, line.min(lines));
                self.select(at, at);
                self.goto.open = false;
            }
            if ui
                .add(IconButton::new(icons::CLOSE, t("Common_Close")))
                .clicked()
                // Only an Escape meant for this bar closes it (as in the find bar): one meant
                // for the completion list, the find bar or a dialog leaves it open.
                || (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)))
            {
                self.goto.open = false;
                self.request_focus = true;
            }
        });
    }

    fn context_menu(&mut self, ui: &mut Ui, output: &mut EditorOutput) {
        let has_selection = self.selected_text().is_some();
        let item = |ui: &mut Ui,
                    enabled: bool,
                    icon: &str,
                    key: &str,
                    shortcut: Option<egui::KeyboardShortcut>| {
            let mut b = egui::Button::new(format!("{icon}  {}", t(key)));
            if let Some(s) = shortcut {
                b = b.shortcut_text(crate::gestures::text(&s));
            }
            ui.add_enabled(enabled, b).clicked()
        };
        use crate::gestures as g;
        if item(
            ui,
            true,
            icons::PLAY,
            "Menu_Query_Execute",
            Some(g::EXECUTE),
        ) {
            output
                .commands
                .push(AppCommand::Execute(ExecuteScope::Default));
            ui.close();
        }
        if item(
            ui,
            has_selection,
            icons::PLAY,
            "Menu_Query_ExecuteSelection",
            Some(g::EXECUTE_SELECTION),
        ) {
            output
                .commands
                .push(AppCommand::Execute(ExecuteScope::Selection));
            ui.close();
        }
        if item(
            ui,
            true,
            icons::PLAY,
            "Menu_Query_ExecuteCurrent",
            Some(g::EXECUTE_CURRENT),
        ) {
            output
                .commands
                .push(AppCommand::Execute(ExecuteScope::CurrentStatement));
            ui.close();
        }
        if item(
            ui,
            true,
            icons::EXPLAIN,
            "Menu_Query_Explain",
            Some(g::EXPLAIN),
        ) {
            output.commands.push(AppCommand::Explain);
            ui.close();
        }
        ui.separator();
        for (action, icon, key, shortcut) in [
            (EditorAction::Cut, icons::CUT_ICON, "Menu_Edit_Cut", None),
            (EditorAction::Copy, icons::COPY, "Menu_Edit_Copy", None),
            (
                EditorAction::Paste,
                icons::PASTE_ICON,
                "Menu_Edit_Paste",
                None,
            ),
        ] {
            let enabled = action == EditorAction::Paste || has_selection;
            if item(ui, enabled, icon, key, shortcut) {
                self.apply(action);
                ui.close();
            }
        }
        ui.separator();
        if item(
            ui,
            true,
            icons::FORMAT,
            "Menu_Query_Format",
            Some(g::FORMAT),
        ) {
            output.commands.push(AppCommand::Format);
            ui.close();
        }
        if item(
            ui,
            true,
            icons::SCRIPT,
            "Menu_Edit_ToggleComment",
            Some(g::TOGGLE_COMMENT),
        ) {
            self.apply(EditorAction::ToggleComment);
            ui.close();
        }
        if item(
            ui,
            true,
            icons::ARROW_UP,
            "Menu_Edit_UpperCase",
            Some(g::UPPER_CASE),
        ) {
            self.apply(EditorAction::UpperCase);
            ui.close();
        }
        if item(
            ui,
            true,
            icons::ARROW_DOWN,
            "Menu_Edit_LowerCase",
            Some(g::LOWER_CASE),
        ) {
            self.apply(EditorAction::LowerCase);
            ui.close();
        }
        if self.view.has_folds() {
            ui.menu_button(
                format!("{}  {}", icons::CARET_DOWN, t("Editor_Folding")),
                |ui| {
                    use crate::gestures as g;
                    let entries: [(&str, egui::KeyboardShortcut, u8); 4] = [
                        ("Editor_Fold", g::FOLD, 0),
                        ("Editor_Unfold", g::UNFOLD, 1),
                        ("Editor_FoldAll", g::FOLD_ALL, 2),
                        ("Editor_UnfoldAll", g::UNFOLD_ALL, 3),
                    ];
                    for (key, shortcut, action) in entries {
                        let b = egui::Button::new(t(key))
                            .shortcut_text(crate::gestures::text(&g::effective(&shortcut)));
                        if ui.add(b).clicked() {
                            match action {
                                0 => self.view.fold_current(&self.text),
                                1 => self.view.unfold_current(&self.text),
                                2 => self.view.fold_all(),
                                _ => self.view.unfold_all(),
                            }
                            ui.close();
                        }
                    }
                },
            );
        }
        ui.separator();
        ui.menu_button(
            format!("{}  {}", icons::SNIPPET, t("Editor_Snippets")),
            |ui| {
                for snippet in super::snippets::SNIPPETS {
                    if ui
                        .button(snippet.label)
                        .on_hover_text(snippet.body)
                        .clicked()
                    {
                        output
                            .commands
                            .push(AppCommand::InsertSnippet(snippet.body.to_string()));
                        ui.close();
                    }
                }
            },
        );
    }

    // ---- completion ------------------------------------------------------------------------

    fn request_completion(&mut self, ctx: &egui::Context, session: Arc<Session>) {
        // Each keystroke replaces the previous request; a reply for an older one is dropped.
        self.generation += 1;
        let generation = self.generation;
        let text = self.text.clone();
        let caret = self.caret_byte();
        let (tx, rx) = channel();
        self.completion_rx = Some(rx);
        if self.completion_worker.is_none() {
            self.completion_worker = spawn_completion_worker();
        }
        let job = CompletionJob {
            session,
            text,
            caret,
            generation,
            reply: tx,
            ctx: ctx.clone(),
        };
        let sent = self
            .completion_worker
            .as_ref()
            .is_some_and(|w| w.send(job).is_ok());
        if !sent {
            // The worker is gone (it could not start): no completion rather than a hang.
            self.completion_worker = None;
            self.completion_rx = None;
        }
    }

    fn receive_completion(&mut self, _ctx: &egui::Context) {
        let Some(rx) = &self.completion_rx else {
            return;
        };
        let Ok((generation, caret, reply)) = rx.try_recv() else {
            return;
        };
        self.completion_rx = None;
        if generation != self.generation || caret != self.caret_byte() {
            // The user typed on while the catalogue was read: the list belongs to another word.
            return;
        }
        match reply {
            Ok((context, items)) if !items.is_empty() => {
                let replace_from = text_ops::char_of_byte(&self.text, context.replace_from);
                let items: Vec<CompletionItem> = items.into_iter().take(200).collect();
                self.popup = Some(Popup {
                    replace_from,
                    lowered: items.iter().map(|i| i.text.to_lowercase()).collect(),
                    visible: None,
                    items,
                    selected: 0,
                    navigated: self.explicit_request,
                });
            }
            // Completion is a convenience: a catalogue that will not answer must never interrupt
            // the person typing.
            Ok(_) => self.popup = None,
            Err(error) => {
                tracing::debug!(target: "gogosql_ui", "Completion failed: {error}");
                self.popup = None;
            }
        }
    }

    /// The indices of the items that start with what is typed of the word.
    fn visible_items(&mut self) -> Arc<[usize]> {
        let key = (self.revision(), self.selection.1);
        let Some(popup) = &mut self.popup else {
            return Arc::from([]);
        };
        if let Some((k, visible)) = &popup.visible
            && *k == key
        {
            return Arc::clone(visible);
        }
        let typed: String = self
            .text
            .chars()
            .skip(popup.replace_from)
            .take(self.selection.1.saturating_sub(popup.replace_from))
            .collect::<String>()
            .to_lowercase();
        let visible: Arc<[usize]> = popup
            .lowered
            .iter()
            .enumerate()
            .filter(|(_, item)| item.starts_with(&typed))
            .map(|(i, _)| i)
            .collect();
        popup.visible = Some((key, Arc::clone(&visible)));
        visible
    }

    /// What has been typed of the word, and the item Enter would put in its place.
    fn completion_candidate(&mut self) -> (String, String) {
        if self.popup.is_none() {
            return Default::default();
        }
        let visible = self.visible_items();
        let Some(popup) = &self.popup else {
            return Default::default();
        };
        let typed: String = self
            .text
            .chars()
            .skip(popup.replace_from)
            .take(self.selection.1.saturating_sub(popup.replace_from))
            .collect();
        let item = visible
            .get(popup.selected.min(visible.len().saturating_sub(1)))
            .map(|i| popup.items[*i].text.clone())
            .unwrap_or_default();
        (typed, item)
    }

    fn accept_completion(&mut self) {
        let visible = self.visible_items();
        let Some(popup) = self.popup.take() else {
            return;
        };
        let Some(index) = visible.get(popup.selected.min(visible.len().saturating_sub(1))) else {
            return;
        };
        let item = &popup.items[*index];
        let end = self.selection.1.max(popup.replace_from);
        self.set_buffer(text_ops::replace_range(
            &self.text,
            popup.replace_from,
            end,
            &item.text,
        ));
        let caret = popup.replace_from + item.text.chars().count();
        self.selection = (caret, caret);
        self.pending_selection = Some((caret, caret));
        self.request_focus = true;
    }

    fn show_popup(&mut self, ui: &mut Ui, caret: egui::Rect) {
        let visible = self.visible_items();
        if visible.is_empty() {
            self.popup = None;
            return;
        }
        let p = Palette::of(ui.ctx());
        let selected = {
            let popup = self.popup.as_mut().expect("checked by caller");
            popup.selected = popup.selected.min(visible.len() - 1);
            popup.selected
        };
        let mut clicked = None;
        egui::Area::new(self.id.with("completion"))
            .order(egui::Order::Foreground)
            .fixed_pos(caret.left_bottom() + Vec2::new(0.0, 2.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(8))
                    .shadow(p.float_shadow())
                    .inner_margin(Margin::same(4))
                    .show(ui, |ui| {
                        ui.set_width(320.0);
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                let popup = self.popup.as_ref().expect("checked by caller");
                                for (row, index) in visible.iter().enumerate() {
                                    let item = &popup.items[*index];
                                    let r = widgets::list_row(
                                        ui,
                                        row == selected,
                                        22.0,
                                        &item.text,
                                        |ui| {
                                            ui.label(
                                                RichText::new(kind_icon(item.kind))
                                                    .color(kind_color(item.kind, p)),
                                            );
                                            ui.label(RichText::new(&item.text).monospace());
                                            if let Some(detail) = &item.detail {
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(detail)
                                                                .size(11.0)
                                                                .color(p.muted),
                                                        );
                                                    },
                                                );
                                            }
                                        },
                                    );
                                    if row == selected {
                                        r.scroll_to_me(None);
                                    }
                                    if r.clicked() {
                                        clicked = Some(row);
                                    }
                                }
                            });
                    });
            });
        if let Some(row) = clicked {
            if let Some(popup) = self.popup.as_mut() {
                popup.selected = row;
            }
            self.accept_completion();
        }
    }
}

/// What dropping an explorer object writes: its qualified name (with its database, for an
/// object of a database added to the tree); a routine with its brackets.
pub fn drop_text(node: &gogosql_abstractions::MetadataNode) -> String {
    use gogosql_abstractions::MetadataNodeKind as K;
    let name = node
        .reference_name()
        .map_or_else(|| node.name.clone(), str::to_string);
    match node.kind {
        K::Function | K::Procedure => {
            let arguments = node
                .attributes
                .get("arguments")
                .or_else(|| node.attributes.get("parameters"))
                .cloned()
                .unwrap_or_default();
            format!("{name}({arguments})")
        }
        _ => name,
    }
}

fn kind_icon(kind: CompletionItemKind) -> &'static str {
    match kind {
        CompletionItemKind::Keyword => icons::KEY_WORD,
        CompletionItemKind::Table => icons::TABLE,
        CompletionItemKind::Column => icons::COLUMN,
        CompletionItemKind::Alias => icons::LINK,
        CompletionItemKind::Schema => icons::SCHEMA,
    }
}

fn kind_color(kind: CompletionItemKind, p: &Palette) -> Color32 {
    match kind {
        CompletionItemKind::Keyword => p.syntax_keyword,
        CompletionItemKind::Table => p.accent,
        CompletionItemKind::Column => p.success,
        CompletionItemKind::Alias => p.warning,
        CompletionItemKind::Schema => p.muted,
    }
}

fn key_event(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_word_does_not_take_enter_but_a_prefix_or_a_choice_does() {
        assert!(!completion_takes_key(false, "FROM", "FROM"));
        assert!(!completion_takes_key(false, "from", "FROM"));
        assert!(completion_takes_key(false, "fr", "FROM"));
        assert!(!completion_takes_key(false, "", "FROM"));
        assert!(completion_takes_key(true, "FROM", "FROM"));
    }
}
