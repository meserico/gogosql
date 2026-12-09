//! The workbench's own preferences, kept beside the user settings in `workbench.json`: run
//! options (stop on error, commit every N), the formatter's options, user templates, remembered
//! variable values, saved grid filters, user reports and column formats.
//!
//! **Singleton** (GoF): one process-wide copy, loaded on first use and written back whenever a
//! view changes it; a file that fails to load leaves the defaults, as every preference does.

use crate::i18n::t;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_sql::formatter::{CommaStyle, FormatOptions, KeywordCase};
use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// A user template or macro.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct UserTemplate {
    pub name: String,
    /// Typed in the editor and followed by Tab, it expands into the body.
    pub trigger: String,
    /// `${cursor}`, `${name}` / `${name:default}` tab stops, `$SELECTION$`.
    pub body: String,
    /// A shortcut such as `Ctrl+Alt+1` (a macro).
    pub shortcut: String,
}

/// A remembered value of a script variable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct RememberedValue {
    pub text: String,
    /// `text`, `number`, `raw`, `null`.
    pub kind: String,
}

/// One condition of a saved grid filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedCondition {
    pub column: String,
    pub operator: String,
    pub value: String,
    pub value2: String,
}

/// A grid filter saved for a table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedFilter {
    pub name: String,
    pub any: bool,
    pub conditions: Vec<SavedCondition>,
}

/// A user report: a query with parameters, shown as a grid, chart or value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct UserReport {
    pub name: String,
    pub folder: String,
    pub sql: String,
    /// `grid`, `chart`, `value`.
    pub view: String,
    /// A chart directive body (`bar x=a y=b`) when the view is a chart.
    pub chart: String,
}

/// Everything in `workbench.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    pub stop_on_error: bool,
    pub commit_every: usize,
    /// `upper`, `lower`, `preserve`.
    pub keyword_case: String,
    pub indent: usize,
    /// `inline`, `trailing`, `leading`.
    pub commas: String,
    pub templates: Vec<UserTemplate>,
    pub variables: BTreeMap<String, RememberedValue>,
    /// Saved filters per lower-cased qualified table name.
    pub filters: BTreeMap<String, Vec<SavedFilter>>,
    pub reports: Vec<UserReport>,
    /// The parameter values last given to each report, by report name.
    pub report_params: BTreeMap<String, BTreeMap<String, RememberedValue>>,
    /// Virtual keys per lower-cased qualified table: the columns that identify a row.
    pub virtual_keys: BTreeMap<String, Vec<String>>,
    /// FK description columns per lower-cased referenced table.
    pub description_columns: BTreeMap<String, String>,
    pub explain_buffers: bool,
    pub explain_verbose: bool,
    pub explain_settings: bool,
    pub explain_wal: bool,
    /// Draw geometries over a tile map (fetches tiles from `map_tile_url`); off by default.
    pub map_tiles: bool,
    /// An XYZ tile URL template with `{z}`, `{x}`, `{y}` (and optionally `{s}`).
    pub map_tile_url: String,
    pub map_attribution: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            stop_on_error: true,
            commit_every: 0,
            keyword_case: "upper".into(),
            indent: 4,
            commas: "inline".into(),
            templates: default_templates(),
            variables: BTreeMap::new(),
            filters: BTreeMap::new(),
            reports: Vec::new(),
            report_params: BTreeMap::new(),
            virtual_keys: BTreeMap::new(),
            description_columns: BTreeMap::new(),
            explain_buffers: true,
            explain_verbose: false,
            explain_settings: false,
            explain_wal: false,
            map_tiles: false,
            map_tile_url: crate::results::map_tiles::DEFAULT_TILE_URL.into(),
            map_attribution: crate::results::map_tiles::DEFAULT_ATTRIBUTION.into(),
        }
    }
}

fn default_templates() -> Vec<UserTemplate> {
    vec![
        UserTemplate {
            name: crate::i18n::t("Templates_DefaultSelect").to_string(),
            trigger: "sel".into(),
            body: "SELECT ${columns:*}\nFROM ${table}\nWHERE ${cursor};".into(),
            shortcut: String::new(),
        },
        UserTemplate {
            name: crate::i18n::t("Templates_DefaultCount").to_string(),
            trigger: "cnt".into(),
            body: "SELECT COUNT(*) FROM ${table};${cursor}".into(),
            shortcut: String::new(),
        },
        UserTemplate {
            name: crate::i18n::t("Templates_DefaultWrapCount").to_string(),
            trigger: String::new(),
            body: "SELECT COUNT(*) FROM (\n$SELECTION$\n) t".into(),
            shortcut: "Ctrl+Alt+1".into(),
        },
    ]
}

impl Prefs {
    pub fn format_options(&self) -> FormatOptions {
        FormatOptions {
            keyword_case: match self.keyword_case.as_str() {
                "lower" => KeywordCase::Lower,
                "preserve" => KeywordCase::Preserve,
                _ => KeywordCase::Upper,
            },
            indent: self.indent.clamp(1, 12),
            commas: match self.commas.as_str() {
                "trailing" => CommaStyle::Trailing,
                "leading" => CommaStyle::Leading,
                _ => CommaStyle::Inline,
            },
        }
    }
}

struct Store {
    /// The file, through the stores' shared rule: a file that could not be read is never
    /// saved over, and a damaged one is set aside before the defaults are written.
    file: Option<std::sync::Arc<gogosql_persistence::JsonFile>>,
    prefs: Prefs,
    /// The file is being read on a background thread ([`start_loading`]).
    loading: bool,
}

/// Signalled when a background load has finished.
static LOADED: parking_lot::Condvar = parking_lot::Condvar::new();

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| {
        Mutex::new(Store {
            file: None,
            prefs: Prefs::default(),
            loading: false,
        })
    })
}

/// Points the store at the profile folder and loads it, on the calling thread.
pub fn init(user_data_dir: &std::path::Path) {
    let (file, prefs) = read_file(user_data_dir);
    let mut s = store().lock();
    s.file = Some(std::sync::Arc::new(file));
    s.prefs = prefs;
    REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Starts reading the preferences on a background thread, once: called by the shell every
/// frame ([`super::poll_pending`]), so the first view that needs them finds them read and the
/// interface thread never touches the file.
pub fn start_loading(user_data_dir: &std::path::Path) {
    {
        let mut s = store().lock();
        if s.file.is_some() || s.loading {
            return;
        }
        s.loading = true;
    }
    let dir = user_data_dir.to_path_buf();
    let finish = move || {
        let (file, prefs) = read_file(&dir);
        let mut s = store().lock();
        // `init` may have run meanwhile (tests): its copy stays.
        if s.file.is_none() {
            s.file = Some(std::sync::Arc::new(file));
            s.prefs = prefs;
            REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        s.loading = false;
        LOADED.notify_all();
    };
    let spawned = std::thread::Builder::new()
        .name("gogosql-workbench-prefs-load".into())
        .spawn(finish.clone());
    if spawned.is_err() {
        // No thread: read here rather than never.
        finish();
    }
}

/// The preferences file and what it holds.
fn read_file(user_data_dir: &std::path::Path) -> (gogosql_persistence::JsonFile, Prefs) {
    let file = gogosql_persistence::JsonFile::new(user_data_dir.join("workbench.json"));
    // Missing: the defaults. Damaged: set aside, then the defaults. Unreadable (a permission,
    // invalid bytes, an I/O error): the defaults for now, and no save overwrites the file
    // until it can be read again.
    let prefs = match file.try_load::<Prefs>() {
        Ok(prefs) => prefs.unwrap_or_default(),
        Err(error) => {
            tracing::warn!("workbench preferences could not be read: {error}");
            Prefs::default()
        }
    };
    (file, prefs)
}

/// Bumped on every load and save, so views that cache what they read from the preferences can
/// tell when to read them again without copying them every frame.
static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The preferences' revision: it changes whenever they are loaded or saved.
pub fn revision() -> u64 {
    REVISION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Makes sure the store was loaded from `state`'s profile: normally the background load the
/// shell started has finished long before; otherwise it is started and waited for.
pub fn ensure(state: &AppState) {
    if store().lock().file.is_some() {
        return;
    }
    start_loading(state.paths.user_data_dir());
    let mut s = store().lock();
    while s.loading {
        LOADED.wait(&mut s);
    }
}

/// Reads the preferences through `read` without copying them.
pub fn read<R>(read: impl FnOnce(&Prefs) -> R) -> R {
    read(&store().lock().prefs)
}

/// The preferences, locked for reading or changing; call [`save`] after a change.
pub fn get() -> MappedMutexGuard<'static, Prefs> {
    // Only the field is handed out; the path stays private to the store.
    MutexGuard::map(store().lock(), |s| &mut s.prefs)
}

/// Writes the preferences back: serialized under the store's lock, then handed to a writer
/// thread, so a slow profile folder never stalls a frame. Only the newest text waits to be
/// written (an older one it replaces is out of date anyway); the file is written atomically.
pub fn save() {
    REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (file, text) = {
        let s = store().lock();
        let Some(file) = s.file.clone() else {
            return;
        };
        match serde_json::to_vec_pretty(&s.prefs) {
            Ok(text) => (file, text),
            Err(error) => {
                tracing::warn!("workbench preferences could not be written: {error}");
                return;
            }
        }
    };
    writer::queue(file, text);
}

/// Waits until the newest preferences are on disk (at shutdown, and in tests).
pub fn flush() {
    writer::flush();
}

/// The background writer of [`save`]: one slot holding the newest text, one thread writing it.
mod writer {
    use gogosql_persistence::JsonFile;
    use parking_lot::{Condvar, Mutex};
    use std::sync::Arc;

    #[derive(Default)]
    struct Slot {
        next: Option<(Arc<JsonFile>, Vec<u8>)>,
        writing: bool,
        thread: bool,
    }

    static SLOT: Mutex<Slot> = Mutex::new(Slot {
        next: None,
        writing: false,
        thread: false,
    });
    static IDLE: Condvar = Condvar::new();

    fn write((file, text): (Arc<JsonFile>, Vec<u8>)) {
        // Atomic; refused (GGS-STORE-0002) while the file on disk could not be read.
        if let Err(error) = file.write(&text) {
            tracing::warn!("workbench preferences could not be written: {error}");
        }
    }

    pub(super) fn queue(file: Arc<JsonFile>, text: Vec<u8>) {
        let mut slot = SLOT.lock();
        slot.next = Some((file, text));
        if slot.thread {
            IDLE.notify_all();
            return;
        }
        slot.thread = true;
        let spawned = std::thread::Builder::new()
            .name("gogosql-workbench-prefs".into())
            .spawn(run);
        if spawned.is_err() {
            // No thread: written here rather than lost.
            slot.thread = false;
            if let Some(next) = slot.next.take() {
                drop(slot);
                write(next);
            }
        }
    }

    fn run() {
        let mut slot = SLOT.lock();
        loop {
            match slot.next.take() {
                Some(next) => {
                    slot.writing = true;
                    drop(slot);
                    write(next);
                    slot = SLOT.lock();
                    slot.writing = false;
                    IDLE.notify_all();
                }
                None => {
                    IDLE.wait(&mut slot);
                }
            }
        }
    }

    pub(super) fn flush() {
        let mut slot = SLOT.lock();
        while slot.next.is_some() || slot.writing {
            IDLE.wait(&mut slot);
        }
    }
}

/// Changes the preferences and writes them back.
pub fn update(change: impl FnOnce(&mut Prefs)) {
    {
        let mut s = store().lock();
        change(&mut s.prefs);
    }
    save();
}

/// A copy of the preferences.
pub fn snapshot() -> Prefs {
    store().lock().prefs.clone()
}

// ---- run options ---------------------------------------------------------------------------

/// Query → Run options: stop on error or go on, and commit every N statements.
/// Holds only the two values it edits, read once when it opens.
#[derive(Default)]
pub struct RunOptionsOverlay {
    loaded: Option<(bool, usize)>,
}

impl Overlay for RunOptionsOverlay {
    fn width(&self) -> f32 {
        440.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        ensure(state);
        let p = Palette::of(ui.ctx());
        let (stop_on_error, commit_every) = self
            .loaded
            .get_or_insert_with(|| read(|p| (p.stop_on_error, p.commit_every)));
        ui.label(
            RichText::new(t("RunOptions_Title"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(10.0);
        widgets::checkbox(ui, stop_on_error, t("RunOptions_StopOnError"));
        widgets::hint(ui, t("RunOptions_StopOnErrorTip"));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(t("RunOptions_CommitEvery"));
            crate::widgets::name_field(
                ui.add(egui::DragValue::new(commit_every).range(0..=100_000)),
                t("RunOptions_CommitEvery"),
            );
        });
        ui.label(
            RichText::new(t("RunOptions_CommitEveryTip"))
                .size(12.0)
                .color(p.muted),
        );
        ui.add_space(14.0);
        let mut result = OverlayResult::Keep;
        ui.horizontal(|ui| {
            if ui.add(AccentButton::new(t("Common_Save"))).clicked() {
                let (stop_on_error, commit_every) = (*stop_on_error, *commit_every);
                update(|p| {
                    p.stop_on_error = stop_on_error;
                    p.commit_every = commit_every;
                });
                result = OverlayResult::Close;
            }
            if ui.button(t("Common_Cancel")).clicked() {
                result = OverlayResult::Close;
            }
        });
        result
    }
}

// ---- formatter options -----------------------------------------------------------------------

const SAMPLE: &str = "select o.id, c.name, sum(o.total) as total from orders o inner join customers c on c.id = o.customer_id where o.status = 'paid' and o.total > 10 group by o.id, c.name order by total desc;";

/// Preferences → Formatting with a before/after preview.
pub struct FormatterOverlay {
    /// Only the three values this dialog edits, in a `Prefs` of its own so the shared
    /// `format_options` applies; the rest is left at its defaults, never copied.
    prefs: Prefs,
    sample: String,
    dialect: Option<std::sync::Arc<dyn gogosql_sql::Dialect>>,
    /// Bumped whenever the sample is edited, so the cache key never copies or compares it.
    sample_revision: u64,
    /// The formatted sample and what it was made from (sample revision, case, indent,
    /// commas): formatted again only when one of them changes.
    after: Option<(FormatterInput, String)>,
}

type FormatterInput = (u64, String, usize, String);

/// The most of the sample the preview formats: formatting runs on the UI thread at each
/// change, so a large pasted script is previewed in its first part only.
const PREVIEW_LIMIT: usize = 16 * 1024;

/// The part of `sample` the preview formats, and whether it was cut.
fn preview_part(sample: &str) -> (&str, bool) {
    if sample.len() <= PREVIEW_LIMIT {
        return (sample, false);
    }
    let mut cut = PREVIEW_LIMIT;
    while !sample.is_char_boundary(cut) {
        cut -= 1;
    }
    (&sample[..cut], true)
}

impl FormatterOverlay {
    pub fn new(state: &AppState) -> Self {
        ensure(state);
        let dialect = super::active_session(state)
            .map(|s| s.dialect())
            .or_else(|| state.registry.providers().first().map(|p| p.dialect()));
        let prefs = read(|p| Prefs {
            keyword_case: p.keyword_case.clone(),
            indent: p.indent,
            commas: p.commas.clone(),
            templates: Vec::new(),
            ..Prefs::default()
        });
        Self {
            prefs,
            sample: SAMPLE.to_string(),
            sample_revision: 0,
            dialect,
            after: None,
        }
    }
}

impl Overlay for FormatterOverlay {
    fn width(&self) -> f32 {
        820.0
    }

    fn ui(&mut self, ui: &mut Ui, _state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        ui.label(
            RichText::new(t("Formatter_Title"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(t("Formatter_KeywordCase"));
            for (value, key) in [
                ("upper", "Formatter_Upper"),
                ("lower", "Formatter_Lower"),
                ("preserve", "Formatter_Preserve"),
            ] {
                if widgets::radio(ui, self.prefs.keyword_case == value, t(key)).clicked() {
                    self.prefs.keyword_case = value.into();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label(t("Formatter_Indent"));
            crate::widgets::name_field(
                ui.add(egui::DragValue::new(&mut self.prefs.indent).range(1..=12)),
                t("Formatter_Indent"),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t("Formatter_Commas"));
            for (value, key) in [
                ("inline", "Formatter_CommasInline"),
                ("trailing", "Formatter_CommasTrailing"),
                ("leading", "Formatter_CommasLeading"),
            ] {
                if widgets::radio(ui, self.prefs.commas == value, t(key)).clicked() {
                    self.prefs.commas = value.into();
                }
            }
        });
        ui.add_space(8.0);
        let fresh = self
            .after
            .as_ref()
            .is_some_and(|((revision, case, indent, commas), _)| {
                *revision == self.sample_revision
                    && *case == self.prefs.keyword_case
                    && *indent == self.prefs.indent
                    && *commas == self.prefs.commas
            });
        let (part, cut) = preview_part(&self.sample);
        if !fresh {
            let text = match &self.dialect {
                Some(d) => gogosql_sql::formatter::format_with(
                    part,
                    d.as_ref(),
                    &self.prefs.format_options(),
                ),
                None => part.to_string(),
            };
            let input = (
                self.sample_revision,
                self.prefs.keyword_case.clone(),
                self.prefs.indent,
                self.prefs.commas.clone(),
            );
            self.after = Some((input, text));
        }
        let after = self.after.as_ref().map_or("", |(_, text)| text.as_str());
        ui.columns(2, |cols| {
            cols[0].label(RichText::new(t("Formatter_Before")).color(p.muted));
            egui::ScrollArea::vertical()
                .id_salt("fmt_before")
                .max_height(300.0)
                .show(&mut cols[0], |ui| {
                    if crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(&mut self.sample)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(14),
                        ),
                        t("A11y_SqlText"),
                    )
                    .changed()
                    {
                        self.sample_revision += 1;
                    }
                });
            cols[1].label(RichText::new(t("Formatter_After")).color(p.muted));
            if cut {
                crate::widgets::hint(&mut cols[1], t("Formatter_PreviewCut"));
            }
            let mut shown: &str = after;
            egui::ScrollArea::vertical()
                .id_salt("fmt_after")
                .max_height(300.0)
                .show(&mut cols[1], |ui| {
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(&mut shown)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(14),
                        ),
                        t("A11y_Preview"),
                    );
                });
        });
        ui.add_space(12.0);
        let mut result = OverlayResult::Keep;
        ui.horizontal(|ui| {
            if ui.add(AccentButton::new(t("Common_Save"))).clicked() {
                // Only the three fields this dialog edits.
                let case = std::mem::take(&mut self.prefs.keyword_case);
                let commas = std::mem::take(&mut self.prefs.commas);
                let indent = self.prefs.indent;
                update(|p| {
                    p.keyword_case = case;
                    p.indent = indent;
                    p.commas = commas;
                });
                result = OverlayResult::Close;
            }
            if ui.button(t("Common_Cancel")).clicked() {
                result = OverlayResult::Close;
            }
        });
        result
    }
}

/// The plan options of Explain analyze: the statement is run, with the user's explain flags.
pub fn analyze_options() -> gogosql_abstractions::PlanOptions {
    read(|s| gogosql_abstractions::PlanOptions {
        analyze: true,
        buffers: s.explain_buffers,
        verbose: s.explain_verbose,
        settings: s.explain_settings,
        wal: s.explain_wal,
        timing: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preview_formats_a_bounded_part() {
        assert_eq!(preview_part("select 1"), ("select 1", false));
        let big = "é".repeat(PREVIEW_LIMIT);
        let (part, cut) = preview_part(&big);
        assert!(cut && part.len() <= PREVIEW_LIMIT && big.starts_with(part));
    }

    /// A file holding invalid UTF-8 is set aside before anything is written over it, so the
    /// user's templates and reports can still be recovered.
    #[test]
    fn invalid_bytes_are_set_aside_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.json");
        std::fs::write(&path, b"{\"indent\": 4, \"keywordCase\": \"\xff\"}").unwrap();
        init(dir.path());
        save();
        flush();
        let aside: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".unreadable-"))
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            std::fs::read(aside[0].path()).unwrap(),
            b"{\"indent\": 4, \"keywordCase\": \"\xff\"}"
        );

        // A file that cannot be read at all (here a folder in its place) is never replaced.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("workbench.json")).unwrap();
        init(dir.path());
        save();
        flush();
        assert!(dir.path().join("workbench.json").is_dir());
    }
}
