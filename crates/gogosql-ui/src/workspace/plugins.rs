//! Sandboxed WebAssembly plugins (see `docs/features/plugins.md`): the manager in the
//! preferences, the Plugins menu and palette entries, and running a plugin off the UI thread.
//!
//! A plugin runs in the `wasmi` interpreter (crate `gogosql-plugins`) with only the capabilities
//! its manifest declares. What it can see is copied before it starts (the current grid, the
//! editor's text); what it does (text to insert, a file to save, notifications) comes back as
//! effects the UI applies when it finishes. Queries need the user's consent per connection.
//!
//! A query or a dialog suspends the plugin (see `gogosql_plugins::host`): its worker thread runs
//! the query, or hands the dialog to the UI thread, which draws it with [`dialog_ui`] and sends
//! the answer back. An export run from the Plugins menu first shows the format's settings, then
//! asks for the file, then streams the plugin's output into it on a worker.
//!
//! A dialog placed as a panel (`"placement": "panel"`) is a [`Panel`] instead: one per plugin,
//! drawn by a dock document (`documents::plugin_panel`, a **Proxy** onto the runtime's panel)
//! that stays open after answering and is redrawn in place by the plugin's next `ui_show`.

use crate::commands::AppCommand;
use crate::i18n::{t, tf_strings};
use crate::state::AppState;
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::RichText;
use gogosql_abstractions::{CancellationToken, NotificationSeverity};
use gogosql_data::Session;
use gogosql_plugins::ui::{Answer, Dialog, Item, Placement};
use gogosql_plugins::{
    Effects, Entry, Invocation, Limits, Manifest, Permission, PluginError, PluginStore,
};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Rows of a grid or a query handed to a plugin at most through the single-call ABI (streaming
/// exports have no cap).
const ROW_LIMIT: usize = 100_000;

/// **State** (GoF) of the plugin store: opened on a background thread on first use (it lists
/// the folder and reads every module), and taken out while a job swaps or removes files.
enum Slot {
    Idle,
    /// Being opened, or in the hands of a [`store_job`].
    Busy,
    Ready(PluginStore),
}

static STORE: Mutex<Slot> = Mutex::new(Slot::Idle);

/// A plugin run on its worker. Its token stops it (see [`stop`]).
struct Job {
    id: u64,
    /// The plugin's id, whose dialogs are closed when the run is stopped.
    plugin: String,
    name: String,
    /// The file an export is written to.
    file: Option<std::path::PathBuf>,
    receiver: Receiver<Result<Effects, PluginError>>,
    cancel: CancellationToken,
}

/// An export run from the Plugins menu, waiting for its settings and its file.
#[derive(Clone)]
struct ExportRequest {
    name: String,
    manifest: Manifest,
    /// The module file: read (or taken from [`modules`]) by the export worker.
    wasm: modules::ModuleFile,
    format: gogosql_plugins::ExportFormatSpec,
    columns: Vec<String>,
    rows: Vec<serde_json::Value>,
    settings: serde_json::Value,
    limit: Option<u64>,
}

/// Who waits for a dialog's answer.
enum Waiter {
    /// A plugin suspended in `ui_show`.
    Plugin(std::sync::mpsc::Sender<Option<Answer>>),
    /// The settings of an export run from the menu.
    ExportSettings(Box<ExportRequest>),
}

/// A dialog on screen.
pub struct OpenDialog {
    id: u64,
    pub dialog: Dialog,
    waiter: Waiter,
    /// The plugin that asked for the dialog, for a modal dialog of a running plugin.
    dialog_plugin: Option<String>,
}

/// A plugin's dialog shown as a document tab.
struct Panel {
    plugin: String,
    id: u64,
    dialog: Dialog,
    /// The plugin suspended in `ui_show`, until a button answers it.
    waiter: Option<std::sync::mpsc::Sender<Option<Answer>>>,
}

#[derive(Default)]
struct Runtime {
    panels: Vec<Panel>,
    /// Plugins whose panel was created and wants a document tab.
    new_panels: Vec<String>,
    jobs: Vec<Job>,
    /// Exports waiting for the user to choose their file.
    saving: Vec<(crate::file_dialogs::PendingDialog, Box<ExportRequest>)>,
    dialogs: Vec<OpenDialog>,
    next_dialog: u64,
    next_job: u64,
}

impl Runtime {
    fn job_id(&mut self) -> u64 {
        self.next_job += 1;
        self.next_job
    }

    fn open(&mut self, dialog: Dialog, waiter: Waiter, plugin: Option<String>) {
        self.next_dialog += 1;
        self.dialogs.push(OpenDialog {
            id: self.next_dialog,
            dialog,
            waiter,
            dialog_plugin: plugin,
        });
    }
}

static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);

/// The store, opened on first use in `<user data>/plugins` off the UI thread: `None` until it
/// is ready (the interface repaints then), or while a job holds it.
fn with_store<R>(state: &AppState, f: impl FnOnce(&mut PluginStore) -> R) -> Option<R> {
    let mut guard = STORE.lock();
    match &mut *guard {
        Slot::Ready(store) => return Some(f(store)),
        Slot::Busy => return None,
        Slot::Idle => *guard = Slot::Busy,
    }
    drop(guard);
    let dir = state.paths.user_data_dir().join("plugins");
    let ctx = state.ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("gogosql-plugin-store".into())
        .spawn(move || {
            let store = PluginStore::open(dir);
            *STORE.lock() = Slot::Ready(store);
            ctx.request_repaint();
        });
    if let Err(e) = spawned {
        tracing::warn!(target: "gogosql_ui", "The plugin store could not be opened: {e}");
        *STORE.lock() = Slot::Idle;
    }
    None
}

/// Puts the store back when a job ends, however it ends (a panic included).
struct StoreBack(Option<PluginStore>);

impl Drop for StoreBack {
    fn drop(&mut self) {
        if let Some(store) = self.0.take() {
            *STORE.lock() = Slot::Ready(store);
        }
    }
}

/// Runs `work` on the store off the UI thread (an install's swap, a removal: renames, deletes
/// and saves). The store is out of reach while it runs; `None` when it is not ready.
fn store_job<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce(&mut PluginStore) -> T + Send + 'static,
) -> Option<super::file_job::FileJob<T>> {
    let mut guard = STORE.lock();
    let Slot::Ready(_) = &*guard else {
        return None;
    };
    let Slot::Ready(store) = std::mem::replace(&mut *guard, Slot::Busy) else {
        return None;
    };
    drop(guard);
    let mut back = StoreBack(Some(store));
    Some(super::file_job::FileJob::spawn(ctx, move || {
        let store = back.0.as_mut().expect("the store is held by its job");
        work(store)
    }))
}

/// Saves the users' choices on the background writer; a failed write is reported with its
/// code (once per file, like every store write), never dropped.
fn save_store(state: &AppState, store: &PluginStore) {
    let snapshot = store.snapshot();
    state.stores.write_file("plugin store", move || {
        snapshot.write().map_err(|e| {
            gogosql_abstractions::GgsError::from(PluginError::SaveFailed(e.to_string()))
        })
    });
}

/// A command or export format of an enabled plugin, for menus and the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub plugin: String,
    pub plugin_name: String,
    pub entry: Entry,
    pub title: String,
}

/// What the enabled plugins offer.
pub fn offers(state: &AppState) -> Vec<Offer> {
    with_store(state, |store| {
        let mut out = Vec::new();
        for p in store.plugins.iter().filter(|p| p.state.enabled) {
            let m = &p.manifest;
            if m.has(Permission::Commands) {
                for c in &m.commands {
                    out.push(Offer {
                        plugin: m.id.clone(),
                        plugin_name: m.name.clone(),
                        entry: Entry::Command(c.id.clone()),
                        title: c.title.clone(),
                    });
                }
            }
            if m.has(Permission::Export) {
                for f in &m.export_formats {
                    out.push(Offer {
                        plugin: m.id.clone(),
                        plugin_name: m.name.clone(),
                        entry: Entry::Export(f.id.clone()),
                        title: tf_strings("Plugins_ExportAs", std::slice::from_ref(&f.title)),
                    });
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

/// What the shell hands to a run: copied on the UI thread, before the plugin starts.
#[derive(Default)]
pub struct RunContext {
    pub session: Option<Arc<Session>>,
    pub grid: Option<String>,
    pub editor_text: Option<String>,
    pub editor_selection: Option<String>,
}

/// A result set as the JSON plugins read: `{"columns":[..],"rows":[[..]]}`, values as text
/// (`null` for NULL).
pub fn table_json(columns: &[String], rows: &[Vec<gogosql_abstractions::Value>]) -> String {
    let rows = rows_json(&rows[..rows.len().min(ROW_LIMIT)]);
    serde_json::json!({ "columns": columns, "rows": rows }).to_string()
}

/// Rows as JSON arrays of text (`null` for NULL).
fn rows_json(rows: &[Vec<gogosql_abstractions::Value>]) -> serde_json::Value {
    rows.iter()
        .map(|r| {
            r.iter()
                .map(|v| match v.to_invariant_string() {
                    Some(s) if !v.is_null() => serde_json::Value::String(s),
                    _ => serde_json::Value::Null,
                })
                .collect::<serde_json::Value>()
        })
        .collect()
}

/// The settings of a plugin format as the plugin receives them: a JSON object keyed by id.
fn settings_json(
    specs: &[gogosql_plugins::SettingSpec],
    options: &gogosql_abstractions::FormatOptions,
) -> serde_json::Value {
    specs
        .iter()
        .map(|spec| {
            let text = options.get(&spec.id).unwrap_or(&spec.default);
            (spec.id.clone(), spec.json_value(text))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The wizard settings of a plugin format, from its manifest.
fn format_options(specs: &[gogosql_plugins::SettingSpec]) -> gogosql_abstractions::FormatOptions {
    use gogosql_abstractions::FormatSetting;
    use gogosql_plugins::SettingKind;
    let settings = specs
        .iter()
        .map(|spec| {
            let name = intern(&spec.id);
            let title = intern(if spec.title.is_empty() {
                &spec.id
            } else {
                &spec.title
            });
            match spec.kind {
                SettingKind::Text => FormatSetting::text(name, title, &spec.default),
                SettingKind::Bool => {
                    FormatSetting::flag(name, title, spec.default.eq_ignore_ascii_case("true"))
                }
                SettingKind::Choice => {
                    let allowed: Vec<&'static str> =
                        spec.choices.iter().map(|c| intern(c)).collect();
                    let value = if spec.default.is_empty() {
                        spec.choices.first().map(String::as_str).unwrap_or("")
                    } else {
                        &spec.default
                    };
                    FormatSetting::choice(name, title, value, &allowed)
                }
            }
        })
        .collect();
    gogosql_abstractions::FormatOptions { settings }
}

/// Whether a plugin may query this connection: `Some(true)` allowed, `Some(false)` refused,
/// `None` not asked yet.
pub fn consent(state: &AppState, plugin: &str, connection: &str) -> Option<bool> {
    with_store(state, |store| {
        let p = store.get(plugin)?;
        if p.state.query_consents.iter().any(|c| c == connection) {
            Some(true)
        } else if p.state.query_refusals.iter().any(|c| c == connection) {
            Some(false)
        } else {
            None
        }
    })
    .flatten()
}

/// Records the user's answer about a connection, saved on the background writer. An answer
/// that cannot be recorded (the store is busy with an install) is told, never dropped.
pub fn set_consent(state: &AppState, plugin: &str, connection: &str, allow: bool) {
    let recorded = with_store(state, |store| {
        if let Some(p) = store.get_mut(plugin) {
            p.state.query_consents.retain(|c| c != connection);
            p.state.query_refusals.retain(|c| c != connection);
            if allow {
                p.state.query_consents.push(connection.to_string());
            } else {
                p.state.query_refusals.push(connection.to_string());
            }
        }
        save_store(state, store);
    });
    if recorded.is_none() {
        state.notify_simple(
            NotificationSeverity::Error,
            "Plugins_SaveFailed",
            Some("Plugins_StoreBusy"),
            &[],
        );
    }
}

/// Starts an entry of a plugin. A plugin that may query and has not been answered about the
/// connection asks first; the run starts again once the user allowed it.
pub fn run(state: &mut AppState, plugin: &str, entry: Entry, context: RunContext) {
    let Some((manifest, path)) = with_store(state, |s| {
        s.get(plugin)
            .filter(|p| p.state.enabled)
            .map(|p| (p.manifest.clone(), modules::ModuleFile::of(p)))
    })
    .flatten() else {
        return;
    };
    let connection = context
        .session
        .as_ref()
        .map(|s| s.descriptor().id.to_string());
    let mut query = None;
    if manifest.has(Permission::Query)
        && let (Some(session), Some(connection)) = (&context.session, &connection)
    {
        match consent(state, plugin, connection) {
            Some(true) => {
                let rules = crate::workspace::safety::rules(state, session.descriptor());
                query = Some(Ok(query_fn(session.clone(), rules.block_scripts)));
            }
            Some(false) => query = Some(Err(())),
            None => {
                ask_consent(state, &manifest, session, entry);
                return;
            }
        }
    }
    // The module is read by the worker (or taken from the cache), never on the UI thread.
    if let Entry::Export(id) = &entry {
        start_export(state, &manifest, path, id, context.grid.as_deref());
        return;
    }
    let has = |p| manifest.has(p);
    let invocation = Invocation {
        grid: context.grid.filter(|_| has(Permission::GridRead)),
        editor_text: context.editor_text.filter(|_| has(Permission::EditorRead)),
        editor_selection: context
            .editor_selection
            .filter(|_| has(Permission::EditorRead)),
        export_settings: None,
        query,
        ui: has(Permission::Ui).then(|| ui_fn(state.ctx.clone(), manifest.id.clone())),
        cancel: CancellationToken::new(),
    };
    let cancel = invocation.cancel.clone();
    let (tx, rx) = channel();
    let ctx = state.ctx.clone();
    let run_entry = entry.clone();
    let run_manifest = manifest.clone();
    std::thread::Builder::new()
        .name(format!("plugin {}", manifest.id))
        .spawn(move || {
            let result = modules::load(&path, &run_manifest).and_then(|(wasm, _)| {
                gogosql_plugins::host::run(
                    &wasm,
                    &run_manifest,
                    &run_entry,
                    invocation,
                    Limits::default(),
                )
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        })
        .ok();
    let mut guard = RUNTIME.lock();
    let runtime = guard.get_or_insert_with(Runtime::default);
    let id = runtime.job_id();
    runtime.jobs.push(Job {
        id,
        plugin: manifest.id.clone(),
        name: manifest.name.clone(),
        file: None,
        receiver: rx,
        cancel,
    });
}

/// The dialogs of a plugin, shown by the UI thread: the plugin's worker waits for the answer.
fn ui_fn(ctx: egui::Context, plugin: String) -> gogosql_plugins::UiFn {
    Box::new(move |dialog: &Dialog| {
        let (tx, rx) = channel();
        {
            let mut guard = RUNTIME.lock();
            let runtime = guard.get_or_insert_with(Runtime::default);
            match dialog.placement {
                Placement::Modal => {
                    runtime.open(dialog.clone(), Waiter::Plugin(tx), Some(plugin.clone()))
                }
                Placement::Panel => {
                    if let Some(panel) = runtime.panels.iter_mut().find(|p| p.plugin == plugin) {
                        panel.dialog = dialog.clone();
                        panel.waiter = Some(tx);
                    } else {
                        runtime.next_dialog += 1;
                        let id = runtime.next_dialog;
                        runtime.panels.push(Panel {
                            plugin: plugin.clone(),
                            id,
                            dialog: dialog.clone(),
                            waiter: Some(tx),
                        });
                        runtime.new_panels.push(plugin.clone());
                    }
                }
            }
        }
        ctx.request_repaint();
        rx.recv().ok().flatten()
    })
}

/// An export from the Plugins menu: the grid in front, the format's settings asked first (when
/// it has any), then the file.
fn start_export(
    state: &mut AppState,
    manifest: &Manifest,
    wasm: modules::ModuleFile,
    format: &str,
    grid: Option<&str>,
) {
    let Some(spec) = manifest.export_formats.iter().find(|f| f.id == format) else {
        return;
    };
    let grid: Option<serde_json::Value> = grid.and_then(|g| serde_json::from_str(g).ok());
    let Some(mut grid) = grid.filter(|_| manifest.has(Permission::GridRead)) else {
        state.notify_simple(
            NotificationSeverity::Warning,
            "Plugins_Failed",
            Some("Tools_FailedText"),
            &[manifest.name.clone(), t("Plugins_NoGrid").to_string()],
        );
        return;
    };
    let columns = grid["columns"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|n| n.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let rows = match grid["rows"].take() {
        serde_json::Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    let limit = with_store(state, |s| {
        s.get(&manifest.id).and_then(|p| p.state.export_limit())
    })
    .flatten();
    let request = Box::new(ExportRequest {
        name: manifest.name.clone(),
        manifest: manifest.clone(),
        wasm,
        format: spec.clone(),
        columns,
        rows,
        settings: settings_json(&spec.settings, &format_options(&spec.settings)),
        limit,
    });
    let mut guard = RUNTIME.lock();
    let runtime = guard.get_or_insert_with(Runtime::default);
    if spec.settings.is_empty() {
        let dialog = save_dialog(&state.ctx, &request);
        runtime.saving.push((dialog, request));
    } else {
        let dialog = Dialog::for_settings(
            &spec.title,
            &spec.settings,
            t("Common_Ok"),
            t("Common_Cancel"),
        );
        runtime.open(dialog, Waiter::ExportSettings(request), None);
    }
}

fn save_dialog(ctx: &egui::Context, request: &ExportRequest) -> crate::file_dialogs::PendingDialog {
    let (title, extension) = (&request.format.title, &request.format.extension);
    crate::file_dialogs::save_file(
        ctx,
        crate::file_dialogs::DialogPurpose::Other("plugin_export".into()),
        title.clone(),
        format!("export.{extension}"),
        vec![(title.clone(), vec![extension.clone()])],
    )
}

/// Writes an export into `path` on a worker, as the plugin produces it.
fn spawn_export(
    ctx: &egui::Context,
    id: u64,
    request: Box<ExportRequest>,
    path: std::path::PathBuf,
) -> Job {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    let name = request.name.clone();
    let plugin = request.manifest.id.clone();
    let file = path.clone();
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    std::thread::Builder::new()
        .name(format!("plugin export {}", request.manifest.id))
        .spawn(move || {
            let result = write_export(&request, &path, &token);
            if result.is_err() {
                let _ = std::fs::remove_file(&path);
            }
            let _ = tx.send(result);
            ctx.request_repaint();
        })
        .ok();
    Job {
        id,
        plugin,
        name,
        file: Some(file),
        receiver: rx,
        cancel,
    }
}

/// A failure of the plugin `name`: the plugin error's own code, its localized message after
/// the plugin's name, and the name in front of the technical detail too.
fn named_error(name: &str, error: PluginError) -> gogosql_abstractions::GgsError {
    let inner = gogosql_abstractions::GgsError::from(error);
    let gogosql_abstractions::GgsError::Detailed(detail) = &inner else {
        return inner;
    };
    let mut named = gogosql_abstractions::ErrorDetail::new("Error_PluginNamed")
        .arg(name)
        .arg(crate::results::cards::error_text(detail));
    named.code = detail.code.clone();
    named.technical_message = detail
        .technical_message
        .as_ref()
        .map(|technical| format!("{name}: {technical}"));
    gogosql_abstractions::GgsError::detailed(named)
}

/// A plugin failure as the coded, localized text a view shows inline.
fn plugin_error_text(error: PluginError) -> String {
    crate::results::file_io::error_text(&gogosql_abstractions::GgsError::from(error))
}

fn write_export(
    request: &ExportRequest,
    path: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<Effects, PluginError> {
    use std::io::Write;
    let (wasm, _) = modules::load(&request.wasm, &request.manifest)?;
    let file = std::fs::File::create(path)?;
    let mut out = gogosql_plugins::LimitedWriter::new(std::io::BufWriter::new(file), request.limit);
    let effects = gogosql_plugins::export_grid(
        &wasm,
        &request.manifest,
        &request.format.id,
        &request.columns,
        &request.rows,
        &request.settings,
        Limits::default(),
        cancel,
        &mut out,
    )?;
    out.into_inner().flush()?;
    Ok(effects)
}

/// The runs still going, as (job id, plugin name), for the Plugins menu's Stop entries.
pub fn running() -> Vec<(u64, String)> {
    RUNTIME
        .lock()
        .as_ref()
        .map(|r| r.jobs.iter().map(|j| (j.id, j.name.clone())).collect())
        .unwrap_or_default()
}

/// Stops a run: its token ends the plugin at its next host call or fuel slice and cancels the
/// query it is running; a dialog it waits on is closed, which wakes its worker.
pub fn stop_run(job: u64) {
    let mut guard = RUNTIME.lock();
    let Some(runtime) = guard.as_mut() else {
        return;
    };
    let Some(found) = runtime.jobs.iter().find(|j| j.id == job) else {
        return;
    };
    found.cancel.cancel();
    let plugin = found.plugin.clone();
    let others_running = runtime
        .jobs
        .iter()
        .any(|j| j.id != job && j.plugin == plugin);
    if !others_running {
        runtime.dialogs.retain(|d| match &d.waiter {
            // A dialog owned by another plugin stays.
            Waiter::Plugin(_) => d.dialog_plugin.as_deref() != Some(plugin.as_str()),
            Waiter::ExportSettings(_) => true,
        });
        for panel in runtime.panels.iter_mut().filter(|p| p.plugin == plugin) {
            panel.waiter = None;
        }
    }
}

/// Plugins whose panel was just created: the shell opens a document tab for each
/// (`documents::plugin_panel::PluginPanelDocument`).
pub fn take_new_panels() -> Vec<String> {
    RUNTIME
        .lock()
        .as_mut()
        .map(|r| std::mem::take(&mut r.new_panels))
        .unwrap_or_default()
}

/// The title of `plugin`'s panel, while it has one.
pub fn panel_title(plugin: &str) -> Option<String> {
    let guard = RUNTIME.lock();
    let panel = guard.as_ref()?.panels.iter().find(|p| p.plugin == plugin)?;
    Some(if panel.dialog.title.is_empty() {
        t("Plugins_Title").to_string()
    } else {
        panel.dialog.title.clone()
    })
}

/// Draws `plugin`'s panel; a button answers the waiting plugin (and is disabled while none
/// waits). `false` when the plugin has no panel.
pub fn panel_ui(ui: &mut egui::Ui, plugin: &str) -> bool {
    let mut guard = RUNTIME.lock();
    let Some(panel) = guard
        .as_mut()
        .and_then(|r| r.panels.iter_mut().find(|p| p.plugin == plugin))
    else {
        return false;
    };
    let waiting = panel.waiter.is_some();
    if let Some(button) = dialog_ui(ui, &mut panel.dialog, panel.id, waiting)
        && let Some(tx) = panel.waiter.take()
    {
        let _ = tx.send(Some(panel.dialog.answer(&button)));
    }
    true
}

/// Closes `plugin`'s panel: a plugin waiting on it is answered "closed" (`-2`).
pub fn close_panel(plugin: &str) {
    let mut guard = RUNTIME.lock();
    let Some(runtime) = guard.as_mut() else {
        return;
    };
    runtime.new_panels.retain(|p| p != plugin);
    if let Some(i) = runtime.panels.iter().position(|p| p.plugin == plugin) {
        let panel = runtime.panels.remove(i);
        if let Some(tx) = panel.waiter {
            let _ = tx.send(None);
        }
    }
}

/// Draws a plugin dialog's items; answers the id of the button pressed. The buttons are
/// disabled unless `buttons_enabled` (a panel no plugin waits on).
pub fn dialog_ui(
    ui: &mut egui::Ui,
    dialog: &mut Dialog,
    salt: u64,
    buttons_enabled: bool,
) -> Option<String> {
    for (i, item) in dialog.items.iter_mut().enumerate() {
        match item {
            Item::Label { text } => {
                ui.label(text.as_str());
            }
            Item::Text {
                label,
                value,
                multiline,
                ..
            } => {
                ui.horizontal(|ui| {
                    let name = ui.label(label.as_str());
                    if *multiline {
                        ui.add(egui::TextEdit::multiline(value).desired_rows(4))
                            .labelled_by(name.id);
                    } else {
                        ui.text_edit_singleline(value).labelled_by(name.id);
                    }
                });
            }
            Item::Checkbox { label, value, .. } => {
                ui.checkbox(value, label.as_str());
            }
            Item::Choice {
                label,
                choices,
                value,
                ..
            } => {
                ui.horizontal(|ui| {
                    let name = ui.label(label.as_str());
                    egui::ComboBox::from_id_salt(("plugin_choice", salt, i))
                        .selected_text(value.as_str())
                        .show_ui(ui, |ui| {
                            for c in choices.iter() {
                                ui.selectable_value(value, c.clone(), c.as_str());
                            }
                        })
                        .response
                        .labelled_by(name.id);
                });
            }
            Item::Table { columns, rows } => {
                // Virtualized: only the visible rows are laid out, whatever the plugin sends.
                let width = columns
                    .len()
                    .max(rows.iter().map(Vec::len).max().unwrap_or(0));
                if width == 0 {
                    continue;
                }
                let height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
                ui.push_id(("plugin_table", salt, i), |ui| {
                    egui::ScrollArea::horizontal().show(ui, |ui| {
                        egui_extras::TableBuilder::new(ui)
                            .striped(true)
                            .max_scroll_height(240.0)
                            .columns(
                                egui_extras::Column::auto().at_least(40.0).resizable(true),
                                width,
                            )
                            .header(height, |mut row| {
                                for c in 0..width {
                                    row.col(|ui| {
                                        crate::widgets::header_band(ui);
                                        ui.strong(columns.get(c).map_or("", String::as_str));
                                    });
                                }
                            })
                            .body(|body| {
                                body.rows(height, rows.len(), |mut row| {
                                    let cells = &rows[row.index()];
                                    for c in 0..width {
                                        row.col(|ui| match cells.get(c) {
                                            Some(serde_json::Value::String(s)) => {
                                                ui.label(s.as_str());
                                            }
                                            Some(serde_json::Value::Null) => {
                                                ui.weak("NULL");
                                            }
                                            Some(other) => {
                                                ui.label(other.to_string());
                                            }
                                            None => {}
                                        });
                                    }
                                });
                            });
                    });
                });
            }
            Item::Separator => {
                ui.separator();
            }
        }
    }
    ui.separator();
    let mut pressed = None;
    ui.horizontal(|ui| {
        for b in &dialog.buttons {
            let label = match b.label.as_str() {
                "" if b.id == gogosql_plugins::ui::DEFAULT_BUTTON_ID => t("Common_Ok").to_string(),
                "" => b.id.clone(),
                label => label.to_string(),
            };
            if ui
                .add_enabled(buttons_enabled, egui::Button::new(label))
                .clicked()
            {
                pressed = Some(b.id.clone());
            }
        }
    });
    pressed
}

/// Shows the open dialogs; answers what was pressed or closed.
fn show_dialogs(state: &mut AppState, ctx: &egui::Context, runtime: &mut Runtime) {
    let mut answered: Vec<(u64, Option<String>)> = Vec::new();
    for d in &mut runtime.dialogs {
        let mut open = true;
        let mut pressed = None;
        let title = if d.dialog.title.is_empty() {
            t("Plugins_Title").to_string()
        } else {
            d.dialog.title.clone()
        };
        egui::Window::new(title)
            .id(egui::Id::unique(("plugin_dialog", d.id)))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| pressed = dialog_ui(ui, &mut d.dialog, d.id, true));
        if pressed.is_some() || !open {
            answered.push((d.id, pressed));
        }
    }
    for (id, button) in answered {
        let Some(i) = runtime.dialogs.iter().position(|d| d.id == id) else {
            continue;
        };
        let d = runtime.dialogs.remove(i);
        let answer = button.map(|b| d.dialog.answer(&b));
        match d.waiter {
            Waiter::Plugin(tx) => {
                let _ = tx.send(answer);
            }
            Waiter::ExportSettings(mut request) => {
                let Some(answer) = answer.filter(|a| a.button == "ok") else {
                    continue;
                };
                request.settings =
                    gogosql_plugins::ui::settings_from_answer(&request.format.settings, &answer);
                let dialog = save_dialog(&state.ctx, &request);
                runtime.saving.push((dialog, request));
            }
        }
    }
}

/// What a plugin may run: reads only, whatever the connection allows, so a read-only connection
/// or a buggy or hostile plugin update can never write.
fn plugin_grant() -> gogosql_data::mcp_exec::McpGrant {
    gogosql_data::mcp_exec::McpGrant {
        powers: gogosql_abstractions::McpMode::ReadOnly.preset(),
        allow_procedures: false,
    }
}

/// Runs one query of a plugin through the guarded path the MCP server uses: the SQL is
/// classified with the session's dialect, anything but a read is refused, and the read runs in a
/// read-only transaction that is rolled back, at most [`ROW_LIMIT`] rows fetched. The user's
/// open result cursors are left alone. `block_scripts` is the connection's safety rule: a
/// script of several statements is refused. A **Proxy** (GoF) in front of the session.
pub(crate) fn run_plugin_query(
    session: &Session,
    sql: &str,
    block_scripts: bool,
    cancel: &CancellationToken,
) -> Result<String, String> {
    if block_scripts && session.dialect().split(sql).len() > 1 {
        return Err(tf_strings(
            "Safety_BlockedScripts",
            &[crate::workspace::connection_name(session.descriptor())],
        ));
    }
    let results = gogosql_data::mcp_exec::run_checked(
        session,
        sql,
        plugin_grant(),
        ROW_LIMIT,
        cancel,
        crate::workspace::mcp_tools::power_name,
    )?;
    let (columns, rows) = results
        .into_iter()
        .rev()
        .find_map(|r| match r {
            gogosql_data::DriverResult::Rows { columns, rows, .. } => Some((columns, rows)),
            gogosql_data::DriverResult::Affected(_) => None,
        })
        .unwrap_or_default();
    let names: Vec<String> = columns.into_iter().map(|c| c.name).collect();
    Ok(table_json(&names, &rows))
}

fn query_fn(session: Arc<Session>, block_scripts: bool) -> gogosql_plugins::QueryFn {
    // The run's token goes to the driver: stopping the plugin stops its query on the server.
    Box::new(move |sql: &str, cancel: &CancellationToken| {
        run_plugin_query(&session, sql, block_scripts, cancel)
    })
}

fn ask_consent(state: &mut AppState, manifest: &Manifest, session: &Arc<Session>, entry: Entry) {
    let d = session.descriptor();
    let connection = d.id.to_string();
    let production = d.environment == gogosql_abstractions::ConnectionEnvironment::Production;
    let mut message = tf_strings(
        "Plugins_ConsentMessage",
        &[manifest.name.clone(), crate::workspace::connection_name(d)],
    );
    if production {
        message.push_str("\n\n");
        message.push_str(t("Plugins_ConsentProduction"));
    }
    let consent = |allow: bool, entry: Option<Entry>| {
        wb(W::PluginConsent {
            plugin: manifest.id.clone(),
            connection: connection.clone(),
            allow,
            then: entry,
        })
    };
    let mut confirmation = crate::overlays::confirmation::Confirmation::new(
        t("Plugins_ConsentTitle"),
        message,
        t("Plugins_Allow"),
        vec![consent(true, Some(entry))],
    )
    .alternative(t("Plugins_Refuse"), vec![consent(false, None)]);
    if production {
        confirmation = confirmation.acknowledge(tf_strings(
            "QueryStore_ConfirmProduction",
            &[crate::workspace::connection_name(d)],
        ));
    }
    state.send(AppCommand::ShowConfirmation(Box::new(confirmation)));
}

/// Called every frame: takes finished runs and returns the editor text they insert; the rest
/// (notifications, export files) is handled here.
pub fn frame(state: &mut AppState, ctx: &egui::Context) -> Vec<String> {
    let mut guard = RUNTIME.lock();
    let Some(runtime) = guard.as_mut() else {
        return Vec::new();
    };
    show_dialogs(state, ctx, runtime);
    let mut inserts = Vec::new();
    let mut finished = Vec::new();
    runtime.jobs.retain(|job| match job.receiver.try_recv() {
        Ok(result) => {
            finished.push((job.name.clone(), job.file.clone(), result));
            false
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => true,
        Err(_) => false,
    });
    for (name, file, result) in finished {
        match result {
            Err(PluginError::Stopped) => state.notify_simple(
                NotificationSeverity::Information,
                "Plugins_Message",
                Some("Plugins_Stopped"),
                &[name],
            ),
            Err(error) => state.notify_simple(
                NotificationSeverity::Error,
                "Plugins_Failed",
                Some("Tools_FailedText"),
                &[name, plugin_error_text(error).chars().take(500).collect()],
            ),
            Ok(effects) => {
                for n in effects.notifications {
                    state.notify_simple(
                        NotificationSeverity::Information,
                        "Plugins_Message",
                        Some("Tools_FinishedText"),
                        &[name.clone(), n],
                    );
                }
                inserts.extend(effects.editor_inserts);
                if let Some(path) = file {
                    state.notify_simple(
                        NotificationSeverity::Information,
                        "Plugins_Message",
                        Some("Plugins_Saved"),
                        &[path.display().to_string()],
                    );
                }
            }
        }
    }
    let mut saved = Vec::new();
    for (i, (dialog, _)) in runtime.saving.iter().enumerate() {
        if let Some(answer) = dialog.poll() {
            saved.push((i, answer));
        }
    }
    for (i, answer) in saved.into_iter().rev() {
        let (_, request) = runtime.saving.remove(i);
        if let Some(path) = answer {
            let id = runtime.job_id();
            let job = spawn_export(ctx, id, request, path);
            runtime.jobs.push(job);
        }
    }
    if !runtime.jobs.is_empty() || !runtime.saving.is_empty() {
        ctx.request_repaint_after(Duration::from_millis(200));
    }
    inserts
}

/// The Plugins menu: every command and export format of the enabled plugins.
pub fn menu(ui: &mut egui::Ui, state: &mut AppState) {
    let offers = offers(state);
    ui.menu_button(
        format!(
            "{}  {}",
            egui_phosphor::regular::PUZZLE_PIECE,
            t("Plugins_Title")
        ),
        |ui| {
            if offers.is_empty() {
                ui.label(RichText::new(t("Plugins_None")).weak());
            }
            for o in offers {
                if ui
                    .button(format!("{}  {}", o.title, o.plugin_name))
                    .clicked()
                {
                    state.send(wb(W::RunPlugin {
                        plugin: o.plugin,
                        entry: o.entry,
                    }));
                    ui.close();
                }
            }
            let running = running();
            if !running.is_empty() {
                ui.separator();
                ui.label(RichText::new(t("Plugins_Running")).weak());
                for (id, name) in running {
                    let label = format!("{}  {}", egui_phosphor::regular::STOP, name);
                    let stop = crate::widgets::name_field(
                        ui.button(label),
                        &tf_strings("Plugins_StopRun", std::slice::from_ref(&name)),
                    );
                    if stop.clicked() {
                        state.send(AppCommand::StopPluginRun(id));
                        ui.close();
                    }
                }
            }
            ui.separator();
            if ui.button(t("Plugins_Manage")).clicked() {
                state.send(AppCommand::ShowPreferences);
                ui.close();
            }
        },
    );
}

/// View state of the manager.
#[derive(Default)]
pub struct PluginsView {
    dialog: Option<crate::file_dialogs::PendingDialog>,
    /// The module being read, validated and copied off the UI thread.
    install:
        Option<super::file_job::FileJob<Result<gogosql_plugins::PreparedInstall, PluginError>>>,
    /// The store's own file work (an install's swap, a removal), with the message it ends with.
    store_job: Option<super::file_job::FileJob<String>>,
    message: Option<String>,
    /// The shown name of each saved connection by id, rebuilt only when the saved connections
    /// or privacy mode change (never per frame).
    names: Option<(u64, bool, std::collections::HashMap<String, String>)>,
    /// The line shown for each plugin that failed to load, built only when the store's list of
    /// broken plugins or the language changes (never per frame).
    broken: Option<BrokenLines>,
}

/// The lines shown for the plugins that failed to load, and what they were built from.
struct BrokenLines {
    source: Vec<(String, PluginError)>,
    culture: &'static str,
    lines: Vec<String>,
}

impl BrokenLines {
    /// The lines for `broken` in the current language: the cached ones when nothing changed.
    fn of<'a>(cache: &'a mut Option<Self>, broken: &[(String, PluginError)]) -> &'a [String] {
        let culture = gogosql_localization::current_culture();
        if cache
            .as_ref()
            .is_none_or(|c| c.source != broken || c.culture != culture)
        {
            *cache = Some(Self {
                source: broken.to_vec(),
                culture,
                lines: broken
                    .iter()
                    .map(|(id, error)| format!("{id}: {}", plugin_error_text(error.clone())))
                    .collect(),
            });
        }
        cache.as_ref().map_or(&[], |c| &c.lines)
    }
}

/// The manager in the preferences: install from a file, enable / disable, the permissions
/// each plugin asked for, the connections it may query, remove.
pub fn preferences_ui(ui: &mut egui::Ui, state: &AppState, view: &mut PluginsView) {
    use crate::file_dialogs::{self, DialogPurpose};
    crate::widgets::hint(ui, t("Plugins_Hint"));
    let key = (state.saved_connections_rev, super::prefs::privacy());
    if view
        .names
        .as_ref()
        .is_none_or(|(rev, p, _)| (*rev, *p) != key)
    {
        let map = state
            .saved_connections
            .iter()
            .map(|d| (d.id.to_string(), crate::workspace::connection_name(d)))
            .collect();
        view.names = Some((key.0, key.1, map));
    }
    let names = view.names.as_ref().map(|(_, _, m)| m);
    let mut changed = false;
    let mut remove = None;
    let loaded = with_store(state, |store| {
        for line in BrokenLines::of(&mut view.broken, &store.broken) {
            ui.colored_label(ui.visuals().error_fg_color, line.as_str());
        }
        let accordion = crate::accordion::Accordion::new("plugins");
        for p in &mut store.plugins {
            let m = &p.manifest;
            accordion.section(ui, &m.id, &m.name, Some(&m.version), |ui| {
                ui.label(RichText::new(&m.id).monospace().weak());
                if !m.description.is_empty() {
                    ui.label(&m.description);
                }
                if !m.author.is_empty() {
                    ui.label(tf_strings(
                        "Plugins_Author",
                        std::slice::from_ref(&m.author),
                    ));
                }
                changed |= ui
                    .checkbox(&mut p.state.enabled, t("Plugins_Enabled"))
                    .changed();
                ui.label(RichText::new(t("Plugins_Permissions")).strong());
                if m.permissions.is_empty() {
                    ui.label(t("Plugins_NoPermissions"));
                }
                for perm in &m.permissions {
                    ui.label(format!("•  {}", t(perm.key())));
                }
                if m.has(Permission::Query) {
                    ui.label(RichText::new(t("Plugins_Consents")).strong());
                    let mut revoke = None;
                    for c in p
                        .state
                        .query_consents
                        .iter()
                        .chain(p.state.query_refusals.iter())
                    {
                        let allowed = p.state.query_consents.contains(c);
                        ui.horizontal(|ui| {
                            ui.label(format!(
                                "{}  {}",
                                names
                                    .and_then(|n| n.get(c))
                                    .cloned()
                                    .unwrap_or_else(|| c.clone()),
                                if allowed {
                                    t("Plugins_Allowed")
                                } else {
                                    t("Plugins_Refused")
                                }
                            ));
                            if ui.small_button(t("Plugins_Revoke")).clicked() {
                                revoke = Some(c.clone());
                            }
                        });
                    }
                    if let Some(c) = revoke {
                        p.state.query_consents.retain(|x| *x != c);
                        p.state.query_refusals.retain(|x| *x != c);
                        changed = true;
                    }
                }
                if m.has(Permission::Export) {
                    ui.horizontal(|ui| {
                        ui.label(t("Plugins_ExportLimit"));
                        changed |= crate::widgets::name_field(
                            ui.add(
                                egui::DragValue::new(&mut p.state.export_limit_mib)
                                    .range(0..=1_048_576)
                                    .suffix(" MiB"),
                            ),
                            t("Plugins_ExportLimit"),
                        )
                        .changed();
                    });
                }
                if ui.button(t("Plugins_Remove")).clicked() {
                    remove = Some(m.id.clone());
                }
            });
        }
        if changed {
            save_store(state, store);
        }
    });
    if loaded.is_none() {
        ui.add(egui::Spinner::new());
    }
    if let Some(id) = remove {
        view.store_job = store_job(ui.ctx(), move |store| {
            if let Some(p) = store.get(&id) {
                modules::forget(&p.path);
            }
            store
                .remove(&id)
                .err()
                .map(plugin_error_text)
                .unwrap_or_default()
        });
    }
    if ui
        .add_enabled(
            view.dialog.is_none()
                && view.install.is_none()
                && view.store_job.is_none()
                && loaded.is_some(),
            egui::Button::new(t("Plugins_Install")),
        )
        .clicked()
    {
        view.dialog = Some(file_dialogs::open_file(
            ui.ctx(),
            DialogPurpose::Other("plugin_install".into()),
            t("Plugins_Install").to_string(),
            vec![(t("Plugins_File").to_string(), vec!["wasm".to_string()])],
        ));
    }
    let answer = view.dialog.as_ref().and_then(|d| d.poll());
    if let Some(answer) = answer {
        view.dialog = None;
        if let Some(path) = answer {
            let dir = state.paths.user_data_dir().join("plugins");
            view.install = Some(super::file_job::FileJob::spawn(ui.ctx(), move || {
                PluginStore::prepare_install(&dir, &path)
            }));
        }
    } else if view.dialog.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
    if let Some(done) = super::file_job::take_finished(&mut view.install) {
        match done.and_then(|done| done.map_err(plugin_error_text)) {
            Ok(prepared) => {
                // The swap renames files and saves the store: off the UI thread too.
                view.store_job = store_job(ui.ctx(), move |store| {
                    // The old module (an update) is dropped from the cache: the next run reads
                    // the copy.
                    modules::forget(&prepared.target);
                    match store.register(prepared) {
                        Ok(m) => tf_strings("Plugins_Installed", &[m.name]),
                        Err(e) => plugin_error_text(e),
                    }
                });
                if view.store_job.is_none() {
                    view.message = Some(t("Plugins_StoreBusy").to_string());
                }
            }
            Err(e) => view.message = Some(e),
        }
    }
    if let Some(done) = super::file_job::take_finished(&mut view.store_job) {
        view.message = Some(done.unwrap_or_else(|lost| lost)).filter(|m| !m.is_empty());
    }
    if let Some(m) = &view.message {
        crate::widgets::hint(ui, m.clone());
    }
}

// ---- export formats in the export wizard -------------------------------------------------

/// Interns a string for the `&'static` names a [`DataFormat`] answers with; each distinct
/// plugin title or extension is leaked once.
fn intern(text: &str) -> &'static str {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut names = NAMES.lock();
    if let Some(n) = names.iter().find(|n| **n == text) {
        return n;
    }
    let leaked: &'static str = Box::leak(text.to_string().into_boxed_str());
    names.push(leaked);
    leaked
}

/// The one-element extension list of a format, leaked once per distinct extension.
fn intern_extension(ext: &str) -> &'static [&'static str] {
    static LISTS: Mutex<Vec<&'static [&'static str]>> = Mutex::new(Vec::new());
    let mut lists = LISTS.lock();
    if let Some(l) = lists.iter().find(|l| l[0] == ext) {
        return l;
    }
    let leaked: &'static [&'static str] = Box::leak(Box::new([intern(ext)]));
    lists.push(leaked);
    leaked
}

/// **Proxy** (GoF) over the plugin modules on disk: each is read once, off the UI thread, and
/// kept with whether it streams until an install replaces the file ([`forget`]).
mod modules {
    use gogosql_plugins::{Installed, Manifest, PluginError};
    use parking_lot::Mutex;
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    type Module = (Arc<Vec<u8>>, bool);

    /// Where a plugin's module is and which build it must be: a run reads it only when its
    /// bytes still have the fingerprint the store recorded.
    #[derive(Clone, Debug)]
    pub struct ModuleFile {
        pub path: PathBuf,
        pub hash: String,
    }

    impl ModuleFile {
        pub fn of(installed: &Installed) -> Self {
            Self {
                path: installed.path.clone(),
                hash: installed.state.module_hash.clone(),
            }
        }
    }

    #[derive(Default)]
    struct Cache {
        /// Each module with the fingerprint it was verified against.
        loaded: HashMap<PathBuf, (Module, String)>,
        loading: HashSet<PathBuf>,
        /// Modules whose read failed, with the fingerprint asked for: not read again every
        /// frame, only once [`forget`] says the file changed or another build is asked for.
        failed: HashMap<PathBuf, String>,
        /// Bumped by [`forget`]: a read that began before an install replaced the file does
        /// not cache the old bytes.
        generations: HashMap<PathBuf, u64>,
    }

    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    fn with<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
        f(CACHE.lock().get_or_insert_with(Cache::default))
    }

    /// The cached module of `path`, when it was verified against `hash`.
    fn hit(c: &Cache, path: &Path, hash: &str) -> Option<Module> {
        c.loaded
            .get(path)
            .filter(|(_, verified)| verified == hash)
            .map(|(m, _)| m.clone())
    }

    /// The module, read and verified now if it is not cached. Called only off the UI thread.
    pub fn load(file: &ModuleFile, manifest: &Manifest) -> Result<Module, PluginError> {
        read(&file.path, &file.hash, manifest)
    }

    fn read(path: &Path, hash: &str, manifest: &Manifest) -> Result<Module, PluginError> {
        let generation = match with(|c| {
            hit(c, path, hash).ok_or_else(|| c.generations.get(path).copied().unwrap_or(0))
        }) {
            Ok(m) => return Ok(m),
            Err(generation) => generation,
        };
        let module = gogosql_plugins::read_verified(path, manifest, hash).map(|w| {
            let streaming = gogosql_plugins::host::supports_streaming(&w);
            (Arc::new(w), streaming)
        });
        with(|c| {
            c.loading.remove(path);
            let current = c.generations.get(path).copied().unwrap_or(0);
            if current == generation {
                match &module {
                    Ok(m) => {
                        c.failed.remove(path);
                        c.loaded
                            .insert(path.to_path_buf(), (m.clone(), hash.to_string()));
                    }
                    Err(_) => {
                        c.failed.insert(path.to_path_buf(), hash.to_string());
                    }
                }
            }
        });
        module
    }

    /// The module if it is cached; otherwise a background read starts and `None` comes back
    /// (the interface repaints when it is ready). For the UI thread.
    pub fn cached(
        ctx: &egui::Context,
        path: &Path,
        hash: &str,
        manifest: &Manifest,
    ) -> Option<Module> {
        let start = with(|c| {
            if let Some(m) = hit(c, path, hash) {
                return Err(m);
            }
            if c.failed.get(path).is_some_and(|failed| failed == hash) {
                return Ok(false);
            }
            Ok(c.loading.insert(path.to_path_buf()))
        });
        match start {
            Err(m) => Some(m),
            Ok(false) => None,
            Ok(true) => {
                let (ctx, path, hash, manifest) = (
                    ctx.clone(),
                    path.to_path_buf(),
                    hash.to_string(),
                    manifest.clone(),
                );
                let spawned = std::thread::Builder::new()
                    .name("plugin module".into())
                    .spawn(move || {
                        if let Err(e) = read(&path, &hash, &manifest) {
                            tracing::warn!(target: "gogosql_ui", "Plugin module: {e}");
                        }
                        ctx.request_repaint();
                    });
                if spawned.is_err() {
                    with(|c| c.loading.clear());
                }
                None
            }
        }
    }

    /// Drops a module whose file was replaced or removed.
    pub fn forget(path: &Path) {
        with(|c| {
            c.loaded.remove(path);
            c.failed.remove(path);
            *c.generations.entry(path.to_path_buf()).or_default() += 1;
        });
    }
}

/// The id an export format of a plugin has in the export wizard.
pub fn format_id(plugin: &str, format: &str) -> String {
    format!("plugin:{plugin}:{format}")
}

/// An export format of an enabled plugin, offered by the export wizard next to the built-in
/// ones. A plugin implementing the streaming ABI receives the rows batch by batch as they come
/// and its output is written as it goes; otherwise the rows are gathered (at most
/// [`ROW_LIMIT`]) and handed to the plugin as its grid when the sink completes. What the plugin
/// writes with `output_write` becomes the file.
pub struct PluginFormat {
    id: String,
    title: &'static str,
    extensions: &'static [&'static str],
    format: String,
    settings: Vec<gogosql_plugins::SettingSpec>,
    streaming: bool,
    manifest: Manifest,
    wasm: Arc<Vec<u8>>,
    /// The plugin's export size limit (bytes), `None` for none.
    limit: Option<u64>,
}

/// The export formats of the enabled plugins with the `export` permission.
pub fn export_formats(state: &AppState) -> Vec<Arc<dyn gogosql_transfer::format::DataFormat>> {
    with_store(state, |store| {
        let mut out: Vec<Arc<dyn gogosql_transfer::format::DataFormat>> = Vec::new();
        for p in store.plugins.iter().filter(|p| p.state.enabled) {
            let m = &p.manifest;
            if !m.has(Permission::Export) || m.export_formats.is_empty() {
                continue;
            }
            let Some((wasm, streaming)) =
                modules::cached(&state.ctx, &p.path, &p.state.module_hash, m)
            else {
                continue;
            };
            for f in &m.export_formats {
                let ext = format!(".{}", f.extension.trim_start_matches('.'));
                let extensions = intern_extension(&ext);
                out.push(Arc::new(PluginFormat {
                    id: format_id(&m.id, &f.id),
                    title: intern(&format!("{} ({})", f.title, m.name)),
                    extensions,
                    format: f.id.clone(),
                    settings: f.settings.clone(),
                    streaming,
                    manifest: m.clone(),
                    wasm: wasm.clone(),
                    limit: p.state.export_limit(),
                }));
            }
        }
        out
    })
    .unwrap_or_default()
}

struct PluginSink {
    output: gogosql_transfer::format::Output,
    columns: Vec<String>,
    rows: Vec<Vec<gogosql_abstractions::Value>>,
    format: String,
    settings: serde_json::Value,
    manifest: Manifest,
    wasm: Arc<Vec<u8>>,
    /// `Some` once a streaming export began; `None` for the single-call ABI.
    stream: Option<gogosql_plugins::ExportStream>,
    streaming: bool,
    written: u64,
    limit: Option<u64>,
}

impl PluginSink {
    /// A failure of this plugin, named: an export of several formats says which one failed.
    fn fail(&self, e: PluginError) -> gogosql_abstractions::GgsError {
        named_error(&self.manifest.name, e)
    }
    fn emit(&mut self, bytes: &[u8]) -> gogosql_abstractions::GgsResult<()> {
        use std::io::Write;
        self.written += bytes.len() as u64;
        if let Some(limit) = self.limit
            && self.written > limit
        {
            return Err(self.fail(PluginError::ExportTooLarge(limit.div_ceil(1024 * 1024))));
        }
        self.output
            .write_all(bytes)
            .map_err(gogosql_abstractions::GgsError::from)
    }
}

impl gogosql_transfer::format::DataSink for PluginSink {
    fn start(
        &mut self,
        schema: &gogosql_abstractions::DataSchema,
        _cancel: &gogosql_abstractions::CancellationToken,
    ) -> gogosql_abstractions::GgsResult<()> {
        self.columns = schema.columns.iter().map(|c| c.name.clone()).collect();
        if self.streaming {
            let stream = gogosql_plugins::ExportStream::begin(
                &self.wasm,
                &self.manifest,
                &self.format,
                &self.columns,
                &self.settings,
                Limits::default(),
                _cancel.clone(),
            )
            .map_err(|e| self.fail(e))?;
            self.stream = Some(stream);
        }
        Ok(())
    }
    fn write(
        &mut self,
        rows: &[gogosql_abstractions::DataRow],
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> gogosql_abstractions::GgsResult<()> {
        cancel.check()?;
        if let Some(stream) = self.stream.as_mut() {
            let out = stream
                .rows(&rows_json(rows).to_string())
                .map_err(|e| self.fail(e))?;
            return self.emit(&out);
        }
        let room = ROW_LIMIT.saturating_sub(self.rows.len());
        self.rows.extend(rows.iter().take(room).cloned());
        Ok(())
    }
    fn complete(
        &mut self,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> gogosql_abstractions::GgsResult<()> {
        cancel.check()?;
        let output = if let Some(stream) = self.stream.take() {
            stream.end().map_err(|e| self.fail(e))?.output
        } else {
            let invocation = Invocation {
                grid: Some(table_json(&self.columns, &self.rows)),
                export_settings: Some(self.settings.to_string()),
                cancel: cancel.clone(),
                ..Default::default()
            };
            gogosql_plugins::host::run(
                &self.wasm,
                &self.manifest,
                &Entry::Export(self.format.clone()),
                invocation,
                Limits::default(),
            )
            .map_err(|e| self.fail(e))?
            .output
        };
        self.emit(&output)?;
        use std::io::Write;
        self.output
            .flush()
            .map_err(gogosql_abstractions::GgsError::from)
    }
}

impl gogosql_transfer::format::DataFormat for PluginFormat {
    fn id(&self) -> gogosql_abstractions::FormatId {
        gogosql_abstractions::FormatId(self.id.clone())
    }
    fn display_name_key(&self) -> &'static str {
        self.title
    }
    fn extensions(&self) -> &'static [&'static str] {
        self.extensions
    }
    fn can_read(&self) -> bool {
        false
    }
    fn can_write(&self) -> bool {
        true
    }
    fn create_options(&self) -> gogosql_abstractions::FormatOptions {
        format_options(&self.settings)
    }
    fn open_source(
        &self,
        _input: gogosql_transfer::format::Input,
        _options: &gogosql_abstractions::FormatOptions,
        _context: &gogosql_transfer::format::TransferContext,
    ) -> gogosql_abstractions::GgsResult<Box<dyn gogosql_transfer::format::DataSource>> {
        Err(gogosql_transfer::format::not_supported(
            "plugin formats only export",
        ))
    }
    fn create_sink(
        &self,
        output: gogosql_transfer::format::Output,
        options: &gogosql_abstractions::FormatOptions,
        _context: &gogosql_transfer::format::TransferContext,
    ) -> gogosql_abstractions::GgsResult<Box<dyn gogosql_transfer::format::DataSink>> {
        Ok(Box::new(PluginSink {
            output,
            columns: Vec::new(),
            rows: Vec::new(),
            format: self.format.clone(),
            settings: settings_json(&self.settings, options),
            stream: None,
            streaming: self.streaming,
            manifest: self.manifest.clone(),
            wasm: self.wasm.clone(),
            written: 0,
            limit: self.limit,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::Value;

    #[test]
    fn a_plugin_error_names_its_plugin_and_keeps_its_code() {
        let error = named_error("Sheets", PluginError::ExportTooLarge(4));
        let text = crate::results::file_io::error_text(&error);
        assert!(text.starts_with("GGS-PLG-0039"), "{text}");
        assert!(text.contains("Sheets"), "{text}");
        assert!(text.contains('4'), "{text}");
    }

    #[test]
    fn broken_plugin_lines_are_built_once_until_the_list_changes() {
        let mut cache = None;
        let broken = vec![("a".to_string(), PluginError::ManifestMissing)];
        let first = BrokenLines::of(&mut cache, &broken).as_ptr();
        assert_eq!(BrokenLines::of(&mut cache, &broken).as_ptr(), first);
        let more = vec![
            ("a".to_string(), PluginError::ManifestMissing),
            ("b".to_string(), PluginError::NameMissing),
        ];
        let lines = BrokenLines::of(&mut cache, &more);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].starts_with("b: GGS-PLG-0005"), "{}", lines[1]);
    }

    #[test]
    fn a_forgotten_module_is_read_again_and_only_as_the_build_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.wasm");
        let manifest = Manifest {
            id: "demo.m".into(),
            ..Default::default()
        };
        let file = |wasm: &[u8]| modules::ModuleFile {
            path: path.clone(),
            hash: gogosql_plugins::store::fingerprint(wasm, &manifest),
        };
        let (one, two) = (file(b"one"), file(b"two"));
        std::fs::write(&path, b"one").unwrap();
        assert_eq!(modules::load(&one, &manifest).unwrap().0.as_slice(), b"one");
        std::fs::write(&path, b"two").unwrap();
        assert_eq!(
            modules::load(&one, &manifest).unwrap().0.as_slice(),
            b"one",
            "cached"
        );
        modules::forget(&path);
        // The file is another build now: the one enabled is not run on its bytes.
        assert!(matches!(
            modules::load(&one, &manifest),
            Err(PluginError::ModuleChanged(_))
        ));
        assert_eq!(modules::load(&two, &manifest).unwrap().0.as_slice(), b"two");
    }

    #[test]
    fn plugin_formats_have_their_own_ids_and_interned_names() {
        assert_eq!(format_id("a.b", "md"), "plugin:a.b:md");
        assert!(std::ptr::eq(intern("x.md"), intern("x.md")));
    }

    #[test]
    fn tables_reach_plugins_as_json_with_nulls() {
        let json = table_json(
            &["a".into(), "b".into()],
            &[vec![Value::Int(1), Value::Null]],
        );
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["columns"][1], "b");
        assert_eq!(v["rows"][0][0], "1");
        assert!(v["rows"][0][1].is_null());
    }

    fn sqlite(dir: &std::path::Path, read_only: bool) -> Arc<Session> {
        use gogosql_abstractions::{CancellationToken, ConnectionDescriptor, ProviderId};
        let provider = gogosql_providers::all()
            .into_iter()
            .find(|p| p.id() == ProviderId::new("sqlite"))
            .expect("sqlite provider");
        let descriptor = ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "ro".into(),
            provider_id: provider.id(),
            parameters: [(
                "DataSource".to_string(),
                dir.join("p.db").display().to_string(),
            )]
            .into(),
            environment: Default::default(),
            is_read_only: read_only,
        };
        let s = Arc::new(Session::new(provider, descriptor));
        s.open(&CancellationToken::none()).expect("open");
        s
    }

    #[test]
    fn plugin_queries_only_read_and_respect_the_script_block() {
        let dir = tempfile::tempdir().unwrap();
        let setup = sqlite(dir.path(), false);
        setup
            .with_connection(|c| {
                c.execute("CREATE TABLE orders (id INTEGER)", &[])?;
                c.execute("INSERT INTO orders VALUES (1), (2)", &[])
            })
            .unwrap();
        drop(setup);
        let s = sqlite(dir.path(), true);
        assert!(
            run_plugin_query(&s, "DROP TABLE orders", false, &CancellationToken::new()).is_err()
        );
        assert!(
            run_plugin_query(&s, "DELETE FROM orders", false, &CancellationToken::new()).is_err()
        );
        let json = run_plugin_query(
            &s,
            "SELECT count(*) AS n FROM orders",
            false,
            &CancellationToken::new(),
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["rows"][0][0], "2");
        assert!(
            run_plugin_query(&s, "SELECT 1; SELECT 2", true, &CancellationToken::new()).is_err()
        );
    }

    #[test]
    fn manifest_settings_become_wizard_options_and_plugin_json() {
        let specs: Vec<gogosql_plugins::SettingSpec> = serde_json::from_str(
            r#"[{"id":"t","title":"Title","type":"text","default":"x"},
                {"id":"b","type":"bool","default":"true"},
                {"id":"c","type":"choice","choices":["l","r"]}]"#,
        )
        .unwrap();
        let mut options = format_options(&specs);
        assert_eq!(options.settings.len(), 3);
        assert_eq!(options.settings[0].display_name_key, "Title");
        assert_eq!(options.settings[1].display_name_key, "b");
        assert_eq!(options.get("c"), Some("l"));
        options.set("b", "False");
        options.set("c", "r");
        assert_eq!(
            settings_json(&specs, &options),
            serde_json::json!({"t": "x", "b": false, "c": "r"})
        );
    }
}
