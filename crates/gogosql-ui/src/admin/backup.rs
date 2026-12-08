//! Backup and restore and "Run SQL file".
//!
//! The engine's strategy says how: SQL on the connection (SQL Server BACKUP/RESTORE, SQLite
//! VACUUM INTO, DuckDB EXPORT/IMPORT DATABASE) or a native tool (pg_dump/pg_restore/psql,
//! mysqldump/mysql, sqlite3). The command is shown before it runs and its output streams into the
//! dialog's log as it arrives.

use super::apply_sql::ApplySql;
use super::run_log::RunLog;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, GgsError};
use gogosql_data::Session;
use gogosql_data::admin::{BackupOptions, BackupPlan, NativeCommand};
use parking_lot::Mutex;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

pub struct BackupDialog {
    session: Arc<Session>,
    restore: bool,
    options: BackupOptions,
    path_text: String,
    dialog: Option<PendingDialog>,
    log: Arc<Mutex<RunLog>>,
    running: Option<Pending<i32>>,
    finished: Option<Result<i32, String>>,
    acknowledged: bool,
    /// The safety rules' verdict on a restore, worked out once for the dialog.
    gate: Option<crate::workspace::safety::Gate>,
    /// The plan and its preview, rebuilt only when the options or the path change.
    plan: Option<CachedPlan>,
}

struct CachedPlan {
    options: BackupOptions,
    path_text: String,
    plan: Option<BackupPlan>,
    preview: String,
}

impl BackupDialog {
    pub fn new(session: Arc<Session>, database: String, restore: bool) -> Self {
        let database = if database.is_empty() {
            session.descriptor().parameter("Database", "")
        } else {
            database
        };
        Self {
            session,
            restore,
            options: BackupOptions {
                database,
                path: PathBuf::new(),
                schema_only: false,
                data_only: false,
                compressed: true,
                clean: false,
            },
            path_text: String::new(),
            dialog: None,
            log: Arc::new(Mutex::new(RunLog::default())),
            running: None,
            finished: None,
            acknowledged: false,
            gate: None,
            plan: None,
        }
    }

    /// The plan for the current options, built on first use after a change.
    fn refresh_plan(&mut self) {
        let stale = self
            .plan
            .as_ref()
            .is_none_or(|c| c.options != self.options || c.path_text != self.path_text);
        if stale {
            let plan = if self.path_text.trim().is_empty() {
                None
            } else {
                self.plan()
            };
            let preview = match &plan {
                Some(BackupPlan::Sql(sql)) => sql.clone(),
                Some(BackupPlan::Command(c)) => c.display(),
                None => t("Admin_ChooseFile").to_string(),
            };
            self.plan = Some(CachedPlan {
                options: self.options.clone(),
                path_text: self.path_text.clone(),
                plan,
                preview,
            });
        }
    }

    fn plan(&self) -> Option<BackupPlan> {
        let admin = self.session.provider().admin();
        let mut o = self.options.clone();
        o.path = PathBuf::from(self.path_text.trim());
        if self.restore {
            admin.restore(&self.session.connected_descriptor(), &o)
        } else {
            admin.backup(&self.session.connected_descriptor(), &o)
        }
    }

    fn start(&mut self, state: &AppState, plan: BackupPlan) {
        self.log.lock().clear();
        self.finished = None;
        let log = self.log.clone();
        let session = self.session.clone();
        let ctx = state.ctx.clone();
        let descriptor = BackgroundTaskDescriptor::new(if self.restore {
            "Admin_Restore"
        } else {
            "Admin_Backup"
        })
        .category(BackgroundTaskCategory::Export)
        .owner(session.id().to_string());
        self.running = Some(state.spawn(descriptor, move |_, cancel| match plan {
            BackupPlan::Sql(sql) => {
                log.lock().push(true, &sql);
                // Cancel interrupts the statement through the driver (a long BACKUP DATABASE).
                session.with_connection_cancellable(cancel, |c| c.execute(&sql, &[]))?;
                log.lock().push(true, "✓");
                Ok(0)
            }
            BackupPlan::Command(cmd) => run_native(&cmd, &log, &ctx, cancel),
        }));
    }
}

/// Runs a native tool, streaming stdout and stderr into `log`. Returns the exit code.
pub(crate) fn run_native(
    cmd: &NativeCommand,
    log: &Arc<Mutex<RunLog>>,
    ctx: &egui::Context,
    cancel: &gogosql_abstractions::CancellationToken,
) -> Result<i32, GgsError> {
    log.lock().push(true, &format!("$ {}", cmd.display()));
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &cmd.env {
        c.env(k, v);
    }
    if let Some(file) = &cmd.stdin_file {
        let f = std::fs::File::open(file).map_err(GgsError::from)?;
        c.stdin(Stdio::from(f));
    } else {
        c.stdin(Stdio::null());
    }
    let mut child = c
        .spawn()
        .map_err(|e| GgsError::other(format!("{}: {e}", cmd.program)))?;
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(pipe(out, log.clone(), ctx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(pipe(err, log.clone(), ctx.clone()));
    }
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(GgsError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                for r in readers {
                    let _ = r.join();
                }
                return Ok(status.code().unwrap_or(-1));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => {
                // The tool is not left running behind a reported failure (a restore would go
                // on writing): it is stopped and reaped, and its pipes drained, as on cancel.
                let _ = child.kill();
                let _ = child.wait();
                for r in readers {
                    let _ = r.join();
                }
                return Err(GgsError::from(e));
            }
        }
    }
}

fn pipe(
    stream: impl std::io::Read + Send + 'static,
    log: Arc<Mutex<RunLog>>,
    ctx: egui::Context,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        read_bounded_lines(BufReader::new(stream), MAX_LOG_LINE, |line| {
            log.lock().push(true, &line);
            ctx.request_repaint();
        });
    })
}

/// The longest line kept in a tool's log, in bytes; the rest of a longer line is dropped.
const MAX_LOG_LINE: usize = 4096;

/// Splits a stream into lines at `\n` or `\r` (a redrawn progress bar gives one line per
/// redraw), handing each to `on_line`. A line never holds more than `max` bytes in memory: past
/// that its bytes are skipped up to the end of the line and it is marked cut with `…`. Stops at
/// the end of the stream or at a read error.
fn read_bounded_lines(mut reader: impl BufRead, max: usize, mut on_line: impl FnMut(String)) {
    let mut line: Vec<u8> = Vec::new();
    let mut cut = false;
    let mut emit = |line: &mut Vec<u8>, cut: &mut bool| {
        if !line.is_empty() || *cut {
            let mut text = String::from_utf8_lossy(line).into_owned();
            if *cut {
                text.push('…');
            }
            on_line(text);
        }
        line.clear();
        *cut = false;
    };
    loop {
        let buf = match reader.fill_buf() {
            Ok([]) => break,
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (taken, ended) = match buf.iter().position(|b| *b == b'\n' || *b == b'\r') {
            Some(i) => (i, true),
            None => (buf.len(), false),
        };
        let room = max.saturating_sub(line.len());
        line.extend_from_slice(&buf[..taken.min(room)]);
        cut |= taken > room;
        reader.consume(if ended { taken + 1 } else { taken });
        if ended {
            emit(&mut line, &mut cut);
        }
    }
    emit(&mut line, &mut cut);
}

impl Overlay for BackupDialog {
    fn width(&self) -> f32 {
        700.0
    }

    fn cancel(&mut self, _state: &mut AppState) -> bool {
        if let Some(p) = &self.running {
            p.cancel();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if let Some(done) = take_finished(&mut self.running) {
            self.finished = Some(done.map_err(|e| crate::results::file_io::error_text(&e)));
            if self.restore {
                state.send(crate::commands::AppCommand::InvalidateExplorer {
                    session_id: self.session.id(),
                });
            }
        }
        if let Some(d) = &self.dialog
            && let Some(answer) = d.poll()
        {
            self.dialog = None;
            if let Some(path) = answer {
                self.path_text = path.display().to_string();
            }
        }
        let busy = self.running.is_some();
        let admin = self.session.provider().admin();
        ui.label(
            RichText::new(if self.restore {
                t("Admin_Restore")
            } else {
                t("Admin_Backup")
            })
            .size(18.0)
            .family(theme::semibold_family()),
        );
        ui.add_space(8.0);
        egui::Grid::new("backup_form")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(t("Connection_Database"));
                crate::widgets::name_field(
                    ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.options.database).desired_width(300.0),
                    ),
                    t("Connection_Database"),
                );
                ui.end_row();
                ui.label(t("Admin_BackupFile"));
                ui.horizontal(|ui| {
                    crate::widgets::name_field(
                        ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(&mut self.path_text).desired_width(420.0),
                        ),
                        t("Admin_BackupFile"),
                    );
                    if ui
                        .add_enabled(
                            !busy && self.dialog.is_none(),
                            egui::Button::new(icons::OPEN),
                        )
                        .clicked()
                    {
                        let ext = admin.backup_extension(self.options.compressed).to_string();
                        let filters = if ext.is_empty() {
                            Vec::new()
                        } else {
                            vec![(ext.clone(), vec![ext.clone()])]
                        };
                        self.dialog = Some(if ext.is_empty() {
                            file_dialogs::pick_folder(
                                ui.ctx(),
                                DialogPurpose::Other("backup".into()),
                                t("Admin_BackupFile").to_string(),
                            )
                        } else if self.restore {
                            file_dialogs::open_file(
                                ui.ctx(),
                                DialogPurpose::Other("backup".into()),
                                t("Admin_BackupFile").to_string(),
                                filters,
                            )
                        } else {
                            let suggested = gogosql_data::admin::default_backup_path(
                                std::path::Path::new(""),
                                &self.options.database,
                                &ext,
                            );
                            file_dialogs::save_file(
                                ui.ctx(),
                                DialogPurpose::Other("backup".into()),
                                t("Admin_BackupFile").to_string(),
                                suggested.display().to_string(),
                                filters,
                            )
                        });
                    }
                });
                ui.end_row();
            });
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!busy, |ui| {
                ui.checkbox(&mut self.options.compressed, t("Admin_BackupCompressed"));
                // The two exclude each other: ticking one unticks the other.
                if ui
                    .checkbox(&mut self.options.schema_only, t("Admin_BackupSchemaOnly"))
                    .changed()
                    && self.options.schema_only
                {
                    self.options.data_only = false;
                }
                if ui
                    .checkbox(&mut self.options.data_only, t("Admin_BackupDataOnly"))
                    .changed()
                    && self.options.data_only
                {
                    self.options.schema_only = false;
                }
                ui.checkbox(
                    &mut self.options.clean,
                    if self.restore {
                        t("Admin_RestoreClean")
                    } else {
                        t("Admin_BackupClean")
                    },
                );
            });
        });
        self.refresh_plan();
        let has_plan = self.plan.as_ref().is_some_and(|c| c.plan.is_some());
        ui.add_space(8.0);
        ui.label(
            RichText::new(t("Admin_CommandPreview"))
                .color(p.muted)
                .size(12.0),
        );
        let mut shown: &str = self.plan.as_ref().map_or("", |c| c.preview.as_str());
        crate::widgets::name_field(
            ui.add(
                egui::TextEdit::multiline(&mut shown)
                    .code_editor()
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            ),
            t("A11y_Preview"),
        );
        let read_only = self.session.descriptor().is_read_only;
        // A restore creates objects and loads rows: the safety rules decide on it.
        let restore = self.restore;
        let gate = *self.gate.get_or_insert_with(|| {
            if restore {
                crate::workspace::safety::gate(
                    state,
                    self.session.descriptor(),
                    crate::workspace::safety::Operation {
                        structure: true,
                        import: true,
                        ..Default::default()
                    },
                )
            } else {
                crate::workspace::safety::Gate::default()
            }
        });
        if gate.confirm {
            ui.checkbox(
                &mut self.acknowledged,
                crate::workspace::safety::acknowledgement(self.session.descriptor()),
            );
        }
        if self.restore && read_only {
            ui.label(RichText::new(t("Admin_ReadOnlyBlocked")).color(p.warning));
        } else if let Some(reason) = gate.refusal_text(self.session.descriptor()) {
            ui.label(RichText::new(reason).color(p.warning));
        }
        ui.add_space(6.0);
        RunLog::show_shared(&self.log, ui, "backup_log", 220.0);
        if busy {
            widgets::indeterminate_bar(ui, ui.available_width(), 4.0);
        }
        match &self.finished {
            Some(Ok(0)) => {
                ui.label(RichText::new(t("Admin_BackupDone")).color(p.success));
            }
            Some(Ok(code)) => {
                ui.label(RichText::new(tf("Admin_ExitCode", &[code])).color(p.danger));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(p.danger));
            }
            None => {}
        }
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let allowed = !self.restore
                    || (!read_only
                        && gate.refusal.is_none()
                        && (!gate.confirm || self.acknowledged));
                let label = if self.restore {
                    t("Admin_Restore")
                } else {
                    t("Admin_Backup")
                };
                if ui
                    .add(
                        AccentButton::new(label)
                            .icon(icons::PLAY)
                            .enabled(!busy && has_plan && allowed),
                    )
                    .clicked()
                    && let Some(plan) = self.plan.as_ref().and_then(|c| c.plan.clone())
                {
                    self.start(state, plan);
                }
                if busy {
                    if ui.button(t("Common_Cancel")).clicked()
                        && let Some(p) = &self.running
                    {
                        p.cancel();
                    }
                } else if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        if busy {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        result
    }
}

/// A script file as the dialog takes it: whole when small enough to edit, else its size and
/// the start of it (the rest is streamed when run).
pub enum ReadScript {
    Whole(String),
    Large {
        path: PathBuf,
        size: u64,
        preview: String,
    },
}

/// Reads `path` for [`ApplySql`]: files up to [`LARGE_SCRIPT_BYTES`] whole, larger ones only
/// their first [`PREVIEW_BYTES`].
pub fn read_script(path: &std::path::Path) -> std::io::Result<ReadScript> {
    use super::script_stream::{LARGE_SCRIPT_BYTES, PREVIEW_BYTES};
    use std::io::Read;
    let size = std::fs::metadata(path)?.len();
    let limit = if size > LARGE_SCRIPT_BYTES as u64 {
        PREVIEW_BYTES as u64
    } else {
        size
    };
    let mut bytes = Vec::with_capacity(limit as usize);
    std::fs::File::open(path)?
        .take(limit)
        .read_to_end(&mut bytes)?;
    // The editor's decoding rule; only a preview's cut last character may be dropped.
    let mut text = String::with_capacity(bytes.len());
    let mut decoder = crate::script_files::ScriptDecoder::default();
    decoder.push(&bytes, &mut text)?;
    decoder.finish(&mut text, size > limit)?;
    Ok(if size > LARGE_SCRIPT_BYTES as u64 {
        ReadScript::Large {
            path: path.to_path_buf(),
            size,
            preview: text,
        }
    } else {
        ReadScript::Whole(text)
    })
}

/// "Run SQL file": a dump read from disk and applied with "continue after errors" on, so a
/// dump with a few failing statements still loads and the summary lists what failed.
pub struct RunSqlFile {
    session: Arc<Session>,
    dialog: Option<PendingDialog>,
    opened: bool,
    /// The chosen file, read (or, when large, previewed) on a background task, with its name.
    reading: Option<(Pending<ReadScript>, String)>,
    error: Option<String>,
}

impl RunSqlFile {
    pub fn new(session: Arc<Session>) -> Self {
        Self {
            session,
            dialog: None,
            opened: false,
            reading: None,
            error: None,
        }
    }
}

impl Overlay for RunSqlFile {
    fn width(&self) -> f32 {
        420.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if !self.opened {
            self.opened = true;
            self.dialog = Some(file_dialogs::open_file(
                ui.ctx(),
                DialogPurpose::Other("sqlfile".into()),
                t("Admin_RunSqlFile").to_string(),
                vec![("SQL".into(), vec!["sql".into(), "txt".into()])],
            ));
        }
        ui.label(
            RichText::new(t("Admin_RunSqlFile"))
                .size(16.0)
                .family(theme::semibold_family()),
        );
        if let Some(d) = &self.dialog
            && let Some(answer) = d.poll()
        {
            self.dialog = None;
            match answer {
                None => return OverlayResult::Close,
                Some(path) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let descriptor = BackgroundTaskDescriptor::new("Task_ReadingFile")
                        .category(BackgroundTaskCategory::Import);
                    let pending = state.spawn(descriptor, move |_, _| {
                        read_script(&path).map_err(GgsError::from)
                    });
                    self.reading = Some((pending, name));
                }
            }
        }
        if let Some((pending, name)) = &self.reading
            && let Some(done) = pending.poll()
        {
            let name = name.clone();
            self.reading = None;
            match done {
                Ok(script) => {
                    let title = tf("Admin_RunSqlFileTitle", &[&name]);
                    let dialog = match script {
                        ReadScript::Whole(text) => ApplySql::new(self.session.clone(), title, text),
                        ReadScript::Large {
                            path,
                            size,
                            preview,
                        } => ApplySql::file(self.session.clone(), title, path, size, preview),
                    };
                    // A dump creates objects and loads rows: both rules apply to it.
                    let operation = crate::workspace::safety::Operation {
                        structure: true,
                        import: true,
                        ..Default::default()
                    };
                    state.send(dialog.continue_on_error(true).operation(operation).boxed());
                    return OverlayResult::Close;
                }
                Err(e) => self.error = Some(crate::results::file_io::error_text(&e)),
            }
        }
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(crate::theme::Palette::of(ui.ctx()).danger));
            if ui.button(t("Common_Close")).clicked() {
                return OverlayResult::Close;
            }
        } else {
            ui.spinner();
        }
        OverlayResult::Keep
    }
}

#[cfg(test)]
mod line_tests {
    use super::read_bounded_lines;

    fn lines(input: &[u8], max: usize) -> Vec<String> {
        let mut out = Vec::new();
        // A tiny buffer, so lines span many reads.
        let reader = std::io::BufReader::with_capacity(3, input);
        read_bounded_lines(reader, max, |l| out.push(l));
        out
    }

    #[test]
    fn splits_on_newlines_and_carriage_returns() {
        assert_eq!(
            lines(b"a\r\nbc\n10%\r20%\rdone", 100),
            ["a", "bc", "10%", "20%", "done"]
        );
    }

    #[test]
    fn a_long_line_is_cut_and_the_next_one_kept() {
        let mut input = vec![b'x'; 10_000];
        input.extend_from_slice(b"\nnext\n");
        let out = lines(&input, 8);
        assert_eq!(out, ["xxxxxxxx…", "next"]);
    }
}
