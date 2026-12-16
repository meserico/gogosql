//! Extensions without a native ABI. Two safe mechanisms:
//!
//! * **External tools**: programs the user declares in the preferences, started directly (never
//!   through a shell) with an argument list in which `${connection}`, `${provider}`, `${host}`,
//!   `${port}`, `${database}`, `${user}`, `${selection}`, `${text}` and `${file}` are replaced.
//!   The editor's selection can go to the program's standard input. The output opens in a new
//!   SQL editor, in a grid (read as CSV) or as a notification. Passwords are never offered as
//!   variables. Programs run off the UI thread and are killed after a time limit.
//! * **Packs**: a JSON file (`*.gogosql-pack.json`) carrying external tools, editor templates and
//!   user reports, exported and imported from the preferences; importing merges by name.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf_strings};
use crate::state::AppState;
use gogosql_abstractions::{ExternalTool, NotificationSeverity, ToolOutput};
use gogosql_data::Session;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// A program running longer than this is stopped.
const TIME_LIMIT: Duration = Duration::from_secs(300);
/// Output past this is cut.
const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

/// What the shell knows when a tool is started.
#[derive(Default, Clone)]
pub struct ToolContext {
    pub session: Option<Arc<Session>>,
    pub selection: Option<String>,
    pub text: String,
    pub file: Option<std::path::PathBuf>,
}

impl ToolContext {
    /// The variables offered to a tool's arguments.
    pub fn variables(&self) -> BTreeMap<&'static str, String> {
        let mut v = BTreeMap::new();
        if let Some(s) = &self.session {
            let d = s.descriptor();
            let get = |k: &str| d.parameters.get(k).cloned().unwrap_or_default();
            v.insert("connection", d.display_name.clone());
            v.insert("provider", d.provider_id.to_string());
            v.insert("host", get("Host"));
            v.insert("port", get("Port"));
            let db = get("Database");
            v.insert(
                "database",
                if db.is_empty() { get("DataSource") } else { db },
            );
            v.insert("user", get("Username"));
        }
        v.insert(
            "selection",
            self.selection.clone().unwrap_or_else(|| self.text.clone()),
        );
        v.insert("text", self.text.clone());
        v.insert(
            "file",
            self.file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        v
    }
}

/// `${name}` replaced by the variable's value; unknown names are left as written. The template
/// is scanned once, so a value that contains `${…}` is never expanded again.
pub fn substitute(template: &str, variables: &BTreeMap<&'static str, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        match after
            .find('}')
            .and_then(|end| variables.get(&after[..end]).map(|v| (end, v)))
        {
            Some((end, value)) => {
                out.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// How long the output pipes may stay open after the program exits (a child it left behind
/// holding them); what was read by then is reported.
const PIPE_GRACE: Duration = Duration::from_secs(2);

struct Job {
    name: String,
    output: ToolOutput,
    session: Option<Arc<Session>>,
    receiver: Receiver<Result<String, String>>,
}

/// A grid of tool output shown in its own window.
struct GridWindow {
    id: u64,
    title: String,
    rows: Vec<Vec<String>>,
    open: bool,
}

#[derive(Default)]
struct Runtime {
    jobs: Vec<Job>,
    grids: Vec<GridWindow>,
    next: u64,
}

static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);

/// Starts tool `index` of the preferences.
pub fn run(state: &AppState, index: usize, context: ToolContext) {
    let Some(tool) = state.settings.ext.external_tools.get(index).cloned() else {
        return;
    };
    let variables = context.variables();
    let arguments: Vec<String> = tool
        .arguments
        .lines()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| substitute(a, &variables))
        .collect();
    let program = substitute(tool.program.trim(), &variables);
    let directory = substitute(tool.working_directory.trim(), &variables);
    let stdin = tool
        .selection_to_stdin
        .then(|| variables.get("selection").cloned().unwrap_or_default());
    let (tx, rx) = channel();
    let ctx = state.ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(execute(&program, &arguments, &directory, stdin));
        ctx.request_repaint();
    });
    RUNTIME
        .lock()
        .get_or_insert_with(Runtime::default)
        .jobs
        .push(Job {
            name: tool.name.clone(),
            output: tool.output,
            session: context.session,
            receiver: rx,
        });
    state.notify_simple(
        NotificationSeverity::Information,
        "Tools_Started",
        Some("Tools_StartedText"),
        &[tool.name],
    );
}

fn execute(
    program: &str,
    arguments: &[String],
    directory: &str,
    stdin: Option<String>,
) -> Result<String, String> {
    if program.is_empty() {
        return Err(tool_error("Tools_NoProgram", "GGS-EXT-0001", &[], None));
    }
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !directory.is_empty() {
        command.current_dir(directory);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| tool_error("Tools_SpawnFailed", "GGS-EXT-0002", &[program], Some(&e)))?;
    if let (Some(text), Some(mut input)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = input.write_all(text.as_bytes());
        });
    }
    // Each pipe keeps its first OUTPUT_LIMIT bytes and drains the rest, so a program with more
    // to say never blocks on a full pipe: its output is cut, not its run.
    // Each reader answers on a channel, so a pipe a grandchild keeps open (a daemon, a pager)
    // cannot hold the job past the program's exit: see PIPE_GRACE.
    let read = |mut pipe: Box<dyn Read + Send>| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = pipe
                .by_ref()
                .take(OUTPUT_LIMIT as u64)
                .read_to_end(&mut buffer);
            let cut = std::io::copy(&mut pipe, &mut std::io::sink()).unwrap_or(0) > 0;
            let mut text = String::from_utf8_lossy(&buffer).into_owned();
            if cut {
                text.push('\n');
                text.push_str(&tf_strings(
                    "Tools_OutputCut",
                    &[(OUTPUT_LIMIT / (1024 * 1024)).to_string()],
                ));
            }
            let _ = tx.send(text);
        });
        rx
    };
    let stdout = child.stdout.take().map(|p| read(Box::new(p)));
    let stderr = child.stderr.take().map(|p| read(Box::new(p)));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > TIME_LIMIT => {
                stop(&mut child);
                return Err(tool_error(
                    "Tools_TimedOut",
                    "GGS-EXT-0003",
                    &[program, &TIME_LIMIT.as_secs().to_string()],
                    None,
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                // The process started: it is stopped and reaped, never left running.
                stop(&mut child);
                return Err(wait_error(program, &e));
            }
        }
    };
    let deadline = Instant::now() + PIPE_GRACE;
    let collect = |rx: Option<std::sync::mpsc::Receiver<String>>| {
        rx.and_then(|rx| {
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
        })
        .unwrap_or_default()
    };
    let out = collect(stdout);
    let err = collect(stderr);
    if status.success() {
        Ok(out)
    } else {
        Err(format!(
            "{status}\n{}",
            if err.trim().is_empty() { out } else { err }
        ))
    }
}

/// Kills a child process and reaps it.
fn stop(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Waiting for a started tool failed: the tool did start, so the message says so.
fn wait_error(program: &str, error: &std::io::Error) -> String {
    tool_error("Tools_WaitFailed", "GGS-EXT-0004", &[program], Some(error))
}

/// A failure to run an external tool: coded, localized, the system's own words as the detail.
fn tool_error(
    key: &str,
    code: &str,
    args: &[&str],
    technical: Option<&dyn std::fmt::Display>,
) -> String {
    let mut detail = gogosql_abstractions::ErrorDetail::new(key).code(code);
    for a in args {
        detail = detail.arg(a);
    }
    if let Some(t) = technical {
        detail = detail.technical(t.to_string());
    }
    crate::results::file_io::error_text(&gogosql_abstractions::GgsError::detailed(detail))
}

/// Minimal CSV reading (quotes, doubled quotes, commas, semicolons or tabs) for grid output.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let first = text.lines().next().unwrap_or_default();
    let separator = [',', ';', '\t']
        .into_iter()
        .max_by_key(|c| first.matches(*c).count())
        .unwrap_or(',');
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == separator && !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Called every frame: hands finished output to its destination and draws the grid windows.
pub fn frame(state: &mut AppState, ctx: &egui::Context) {
    let mut guard = RUNTIME.lock();
    let Some(runtime) = guard.as_mut() else {
        return;
    };
    let mut finished = Vec::new();
    runtime.jobs.retain(|job| match job.receiver.try_recv() {
        Ok(result) => {
            finished.push((job.name.clone(), job.output, job.session.clone(), result));
            false
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => true,
        Err(_) => false,
    });
    for (name, output, session, result) in finished {
        match result {
            Err(error) => state.notify_simple(
                NotificationSeverity::Error,
                "Tools_Failed",
                Some("Tools_FailedText"),
                &[name, error.chars().take(500).collect()],
            ),
            Ok(text) => match output {
                ToolOutput::Editor => state.send(AppCommand::NewQuery(EditorRequest {
                    session,
                    sql: Some(text),
                    title: Some(name),
                    ..Default::default()
                })),
                ToolOutput::Grid => {
                    runtime.next += 1;
                    runtime.grids.push(GridWindow {
                        id: runtime.next,
                        title: name,
                        rows: parse_csv(&text),
                        open: true,
                    });
                }
                ToolOutput::Notification => state.notify_simple(
                    NotificationSeverity::Success,
                    "Tools_Finished",
                    Some("Tools_FinishedText"),
                    &[name, text.chars().take(500).collect()],
                ),
            },
        }
    }
    if !runtime.jobs.is_empty() {
        ctx.request_repaint_after(Duration::from_millis(250));
    }
    for grid in &mut runtime.grids {
        let mut open = grid.open;
        egui::Window::new(format!("{}  {}", egui_phosphor::regular::TABLE, grid.title))
            .id(egui::Id::unique(format!("gogosql_tool_grid_{}", grid.id)))
            .open(&mut open)
            .default_size([640.0, 360.0])
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tf_strings(
                        "Tools_Rows",
                        &[grid.rows.len().saturating_sub(1).to_string()],
                    ));
                    if ui.button(t("Tools_CopyAll")).clicked() {
                        let text = grid
                            .rows
                            .iter()
                            .map(|r| r.join("\t"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.ctx().copy_text(text);
                    }
                });
                grid_table(ui, grid);
            });
        grid.open = open;
    }
    runtime.grids.retain(|g| g.open);
}

/// The rows of a tool's grid window: only the rows in view are laid out each frame.
fn grid_table(ui: &mut egui::Ui, grid: &GridWindow) {
    let Some((header, data)) = grid.rows.split_first() else {
        return;
    };
    let width = grid.rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return;
    }
    let height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
    egui::ScrollArea::horizontal()
        .id_salt(("tool_grid", grid.id))
        .show(ui, |ui| {
            egui_extras::TableBuilder::new(ui)
                .id_salt(("tool_grid_table", grid.id))
                .striped(true)
                .auto_shrink([false, false])
                .columns(
                    egui_extras::Column::auto().at_least(40.0).resizable(true),
                    width,
                )
                .header(height, |mut row| {
                    for i in 0..width {
                        row.col(|ui| {
                            crate::widgets::header_band(ui);
                            ui.strong(header.get(i).map_or("", String::as_str));
                        });
                    }
                })
                .body(|body| {
                    body.rows(height, data.len(), |mut row| {
                        let cells = &data[row.index()];
                        for i in 0..width {
                            row.col(|ui| {
                                ui.label(cells.get(i).map_or("", String::as_str));
                            });
                        }
                    });
                });
        });
}

// ---- packs -----------------------------------------------------------------------------------

const PACK_FORMAT: &str = "gogosql-pack";

/// An importable / exportable set of extensions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Pack {
    pub format: String,
    pub version: u32,
    pub name: String,
    pub tools: Vec<ExternalTool>,
    pub templates: Vec<crate::workbench::prefs::UserTemplate>,
    pub reports: Vec<crate::workbench::prefs::UserReport>,
}

/// Everything the user has defined, as a pack.
pub fn export_pack(tools: &[ExternalTool]) -> Pack {
    let prefs = crate::workbench::prefs::snapshot();
    Pack {
        format: PACK_FORMAT.into(),
        version: 1,
        name: "GoGoSql extensions".into(),
        tools: tools.to_vec(),
        templates: prefs.templates,
        reports: prefs.reports,
    }
}

/// Reads a pack; refuses files that are not packs.
pub fn read_pack(text: &str) -> Result<Pack, String> {
    let pack: Pack = serde_json::from_str(text)
        .map_err(|e| super::pref_sections::coded_error("Tools_PackInvalid", "GGS-SET-0002", &e))?;
    if pack.format != PACK_FORMAT {
        return Err(t("Tools_NotAPack").to_string());
    }
    Ok(pack)
}

fn merge<T: Clone>(into: &mut Vec<T>, from: &[T], name: impl Fn(&T) -> &str) -> usize {
    for item in from {
        match into.iter_mut().find(|i| name(i) == name(item)) {
            Some(existing) => *existing = item.clone(),
            None => into.push(item.clone()),
        }
    }
    from.len()
}

/// What a pack import did: the templates and reports it merged at once, and the external tools
/// it would add or change, held back like a settings import holds them (programs the app
/// starts never change without the user agreeing).
pub struct PackImport {
    pub applied: usize,
    /// The tool list with the pack merged in, when it differs from the current one.
    pub held_tools: Option<Vec<ExternalTool>>,
}

/// Merges a pack (same names are replaced): templates and reports at once, the tools held.
pub fn import_pack(pack: &Pack, tools: &[ExternalTool]) -> PackImport {
    let mut applied = 0;
    crate::workbench::prefs::update(|p| {
        applied += merge(&mut p.templates, &pack.templates, |t| t.name.as_str());
        applied += merge(&mut p.reports, &pack.reports, |r| r.name.as_str());
    });
    PackImport {
        applied,
        held_tools: merged_tools(tools, &pack.tools),
    }
}

/// `tools` with `incoming` merged by name, or `None` when that changes nothing.
fn merged_tools(tools: &[ExternalTool], incoming: &[ExternalTool]) -> Option<Vec<ExternalTool>> {
    let mut merged = tools.to_vec();
    merge(&mut merged, incoming, |t| t.name.as_str());
    (merged != tools).then_some(merged)
}

/// The preferences section: the tools' editor and the packs.
#[derive(Default)]
pub struct ExtensionsView {
    dialog: Option<crate::file_dialogs::PendingDialog>,
    /// The pack file being written or read off the UI thread.
    file_job: Option<super::file_job::FileJob<PackIo>>,
    message: Option<String>,
    /// The tool list a pack would bring, waiting for the user's answer, with the lines the
    /// card lists (each new or changed tool and its program).
    held: Option<(Vec<ExternalTool>, Vec<String>)>,
}

impl ExtensionsView {
    /// A pack just read: templates and reports merge at once, the tools wait for the user's
    /// answer. Returns the message the section shows (also kept for it).
    pub fn receive_pack(&mut self, pack: Pack, tools: &[ExternalTool]) -> String {
        let done = import_pack(&pack, tools);
        self.held = done.held_tools.map(|merged| {
            let lines = super::pref_sections::tool_changes(tools, &merged);
            (merged, lines)
        });
        let message = tf_strings("Tools_PackImported", &[done.applied.to_string()]);
        self.message = Some(message.clone());
        message
    }
}

pub fn preferences_ui(ui: &mut egui::Ui, tools: &mut Vec<ExternalTool>, view: &mut ExtensionsView) {
    use crate::file_dialogs::{self, DialogPurpose};
    crate::widgets::hint(ui, t("Tools_Hint"));
    let mut remove = None;
    let accordion = crate::accordion::Accordion::new("external_tools");
    for (i, tool) in tools.iter_mut().enumerate() {
        let title = if tool.name.is_empty() {
            t("Tools_Unnamed").to_string()
        } else {
            tool.name.clone()
        };
        accordion.section(ui, i, &title, None, |ui| {
            egui::Grid::new(("external_tool_grid", i))
                .num_columns(2)
                .show(ui, |ui| {
                    ui.label(t("Tools_Name"));
                    crate::widgets::name_field(
                        ui.add(egui::TextEdit::singleline(&mut tool.name).desired_width(260.0)),
                        t("Tools_Name"),
                    );
                    ui.end_row();
                    ui.label(t("Tools_Program"));
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut tool.program)
                                .hint_text("psql")
                                .desired_width(260.0),
                        ),
                        t("Tools_Program"),
                    );
                    ui.end_row();
                    ui.label(t("Tools_Arguments"));
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(&mut tool.arguments)
                                .hint_text("-h\n${host}\n-d\n${database}")
                                .desired_rows(3)
                                .desired_width(260.0),
                        ),
                        t("Tools_Arguments"),
                    );
                    ui.end_row();
                    ui.label(t("Tools_Directory"));
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::singleline(&mut tool.working_directory)
                                .desired_width(260.0),
                        ),
                        t("Tools_Directory"),
                    );
                    ui.end_row();
                    ui.label(t("Tools_Output"));
                    ui.horizontal(|ui| {
                        for o in ToolOutput::ALL {
                            if ui.selectable_label(tool.output == o, t(o.key())).clicked() {
                                tool.output = o;
                            }
                        }
                    });
                    ui.end_row();
                });
            ui.checkbox(&mut tool.selection_to_stdin, t("Tools_Stdin"));
            if ui.button(t("Tools_Remove")).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        tools.remove(i);
    }
    ui.horizontal(|ui| {
        if ui.button(t("Tools_Add")).clicked() {
            tools.push(ExternalTool {
                name: t("Tools_Unnamed").to_string(),
                ..Default::default()
            });
        }
        let idle = view.dialog.is_none() && view.file_job.is_none();
        let filter = || vec![(t("Tools_Pack").to_string(), vec!["json".to_string()])];
        if ui
            .add_enabled(idle, egui::Button::new(t("Tools_ExportPack")))
            .clicked()
        {
            view.dialog = Some(file_dialogs::save_file(
                ui.ctx(),
                DialogPurpose::Other("pack_export".into()),
                t("Tools_ExportPack").to_string(),
                "extensions.gogosql-pack.json".into(),
                filter(),
            ));
        }
        if ui
            .add_enabled(idle, egui::Button::new(t("Tools_ImportPack")))
            .clicked()
        {
            view.dialog = Some(file_dialogs::open_file(
                ui.ctx(),
                DialogPurpose::Other("pack_import".into()),
                t("Tools_ImportPack").to_string(),
                filter(),
            ));
        }
    });
    let answer = view
        .dialog
        .as_ref()
        .and_then(|d| d.poll().map(|a| (d.purpose.clone(), a)));
    if let Some((purpose, answer)) = answer {
        view.dialog = None;
        if let (DialogPurpose::Other(tag), Some(path)) = (purpose, answer) {
            view.file_job = Some(if tag == "pack_export" {
                // Serialized with the write, off the UI thread.
                let pack = export_pack(tools);
                super::file_job::FileJob::spawn(ui.ctx(), move || {
                    PackIo::Exported(
                        serde_json::to_vec_pretty(&pack)
                            .map_err(|e| e.to_string())
                            .and_then(|json| {
                                gogosql_persistence::write_atomic(&path, &json)
                                    .map_err(|e| e.to_string())
                            }),
                    )
                })
            } else {
                super::file_job::FileJob::spawn(ui.ctx(), move || {
                    PackIo::Read(
                        crate::results::file_io::read_limited(&path, PACK_FILE_LIMIT)
                            .map_err(|e| crate::results::file_io::error_text(&e))
                            .and_then(|bytes| read_pack(&String::from_utf8_lossy(&bytes))),
                    )
                })
            });
        }
    } else if view.dialog.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
    if let Some(done) = super::file_job::take_finished(&mut view.file_job) {
        view.message = Some(match done {
            Err(lost) => lost,
            Ok(done) => match done {
                PackIo::Exported(Ok(())) => t("Tools_PackExported").to_string(),
                PackIo::Read(Ok(pack)) => view.receive_pack(pack, tools),
                PackIo::Exported(Err(e)) | PackIo::Read(Err(e)) => e,
            },
        });
    }
    if let Some((merged, lines)) = &view.held
        && let Some(apply) = super::pref_sections::held_card(ui, t("Tools_PackHeldTitle"), lines)
    {
        if apply {
            *tools = merged.clone();
        }
        view.held = None;
    }
    if let Some(m) = &view.message {
        crate::widgets::hint(ui, m.clone());
    }
}

/// The largest pack file an import reads.
const PACK_FILE_LIMIT: u64 = 16 * 1024 * 1024;

/// What a pack file job reports.
enum PackIo {
    Exported(Result<(), String>),
    Read(Result<Pack, String>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_replaced_without_a_shell() {
        let mut v = BTreeMap::new();
        v.insert("database", "sales; rm -rf /".to_string());
        assert_eq!(substitute("-d=${database}", &v), "-d=sales; rm -rf /");
        assert_eq!(substitute("${unknown}", &v), "${unknown}");
        // A value holding a variable is not expanded again.
        let mut v = BTreeMap::new();
        v.insert("database", "${text}".to_string());
        v.insert("text", "secret".to_string());
        assert_eq!(
            substitute("${database} ${text} ${", &v),
            "${text} secret ${"
        );
    }

    #[test]
    fn a_pack_never_replaces_a_tool_on_its_own() {
        let mine = ExternalTool {
            name: "psql".into(),
            program: "psql".into(),
            ..Default::default()
        };
        let other = ExternalTool {
            program: "powershell".into(),
            ..mine.clone()
        };
        let pack = Pack {
            format: PACK_FORMAT.into(),
            version: 1,
            name: "p".into(),
            tools: vec![other.clone()],
            templates: Vec::new(),
            reports: Vec::new(),
        };
        let current = vec![mine.clone()];
        let done = import_pack(&pack, &current);
        assert_eq!(current, vec![mine.clone()], "unchanged until confirmed");
        assert_eq!(done.held_tools, Some(vec![other.clone()]));
        let lines = crate::workspace::pref_sections::tool_changes(&current, &[other]);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("powershell"), "{lines:?}");
        assert!(merged_tools(&current, &current).is_none());
    }

    #[test]
    fn tool_failures_carry_a_code() {
        assert!(
            execute("", &[], "", None)
                .unwrap_err()
                .contains("GGS-EXT-0001")
        );
        let missing = execute("gogosql-no-such-program-xyz", &[], "", None).unwrap_err();
        assert!(missing.contains("GGS-EXT-0002"), "{missing}");
        let waited = wait_error("tool", &std::io::Error::other("lost"));
        assert!(waited.contains("GGS-EXT-0004"), "{waited}");
        assert!(!waited.contains("could not be started"), "{waited}");
    }

    #[test]
    fn csv_is_read() {
        assert_eq!(
            parse_csv("a,b\n1,\"x,\"\"y\"\"\"\n"),
            vec![vec!["a", "b"], vec!["1", "x,\"y\""]]
        );
    }
}
