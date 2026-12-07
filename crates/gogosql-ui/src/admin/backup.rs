//! Backup and restore and "Run SQL file".
//!
//! The engine's strategy says how: SQL on the connection (SQL Server BACKUP/RESTORE, SQLite
//! VACUUM INTO, DuckDB EXPORT/IMPORT DATABASE) or a native tool (pg_dump/pg_restore/psql,
//! mysqldump/mysql, sqlite3). The command is shown before it runs and its output streams into the
//! dialog's log as it arrives.

use super::apply_sql::ApplySql;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionEnvironment, GgsError,
};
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
    log: Arc<Mutex<Vec<String>>>,
    running: Option<Pending<i32>>,
    finished: Option<Result<i32, String>>,
    acknowledged: bool,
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
            log: Arc::new(Mutex::new(Vec::new())),
            running: None,
            finished: None,
            acknowledged: false,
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
                log.lock().push(sql.clone());
                session.with_connection(|c| c.execute(&sql, &[]))?;
                log.lock().push("✓".into());
                Ok(0)
            }
            BackupPlan::Command(cmd) => run_native(&cmd, &log, &ctx, cancel),
        }));
    }
}

/// Runs a native tool, streaming stdout and stderr into `log`. Returns the exit code.
pub(crate) fn run_native(
    cmd: &NativeCommand,
    log: &Arc<Mutex<Vec<String>>>,
    ctx: &egui::Context,
    cancel: &gogosql_abstractions::CancellationToken,
) -> Result<i32, GgsError> {
    log.lock().push(format!("$ {}", cmd.display()));
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &cmd.env {
        c.env(k, v);
    }
    if let Some(file) = &cmd.stdin_file {
        let f = std::fs::File::open(file).map_err(|e| GgsError::other(e.to_string()))?;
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
            Err(e) => return Err(GgsError::other(e.to_string())),
        }
    }
}

fn pipe(
    stream: impl std::io::Read + Send + 'static,
    log: Arc<Mutex<Vec<String>>>,
    ctx: egui::Context,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let mut l = log.lock();
            l.push(line);
            if l.len() > 5000 {
                l.drain(..1000);
            }
            ctx.request_repaint();
        }
    })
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
            self.finished = Some(done.map_err(|e| e.to_string()));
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
                    &t("Connection_Database"),
                );
                ui.end_row();
                ui.label(t("Admin_BackupFile"));
                ui.horizontal(|ui| {
                    crate::widgets::name_field(
                        ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(&mut self.path_text).desired_width(420.0),
                        ),
                        &t("Admin_BackupFile"),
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
                                t("Admin_BackupFile"),
                            )
                        } else if self.restore {
                            file_dialogs::open_file(
                                ui.ctx(),
                                DialogPurpose::Other("backup".into()),
                                t("Admin_BackupFile"),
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
                                t("Admin_BackupFile"),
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
                ui.checkbox(&mut self.options.schema_only, t("Admin_BackupSchemaOnly"));
                ui.checkbox(&mut self.options.data_only, t("Admin_BackupDataOnly"));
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
        if self.options.schema_only && self.options.data_only {
            self.options.data_only = false;
        }
        let plan = if self.path_text.trim().is_empty() {
            None
        } else {
            self.plan()
        };
        ui.add_space(8.0);
        ui.label(
            RichText::new(t("Admin_CommandPreview"))
                .color(p.muted)
                .size(12.0),
        );
        let preview = match &plan {
            Some(BackupPlan::Sql(sql)) => sql.clone(),
            Some(BackupPlan::Command(c)) => c.display(),
            None => t("Admin_ChooseFile"),
        };
        let mut shown: &str = &preview;
        crate::widgets::name_field(
            ui.add(
                egui::TextEdit::multiline(&mut shown)
                    .code_editor()
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            ),
            &t("A11y_Preview"),
        );
        let production = self.session.descriptor().environment == ConnectionEnvironment::Production;
        let read_only = self.session.descriptor().is_read_only;
        if self.restore && production {
            ui.checkbox(&mut self.acknowledged, t("Admin_ProductionAck"));
        }
        if self.restore && read_only {
            ui.label(RichText::new(t("Admin_ReadOnlyBlocked")).color(p.warning));
        }
        ui.add_space(6.0);
        {
            let log = self.log.lock();
            if !log.is_empty() {
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for line in log.iter() {
                            ui.label(RichText::new(line).monospace().size(11.5));
                        }
                    });
            }
        }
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
                let allowed = !self.restore || (!read_only && (!production || self.acknowledged));
                let label = if self.restore {
                    t("Admin_Restore")
                } else {
                    t("Admin_Backup")
                };
                if ui
                    .add(
                        AccentButton::new(label)
                            .icon(icons::PLAY)
                            .enabled(!busy && plan.is_some() && allowed),
                    )
                    .clicked()
                    && let Some(plan) = plan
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

/// "Run SQL file": a dump read from disk and applied with "continue after errors" on, so a
/// dump with a few failing statements still loads and the summary lists what failed.
pub struct RunSqlFile {
    session: Arc<Session>,
    dialog: Option<PendingDialog>,
    opened: bool,
    /// The chosen file, read on a background task, with its name.
    reading: Option<(Pending<Vec<u8>>, String)>,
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
                t("Admin_RunSqlFile"),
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
                    let pending = crate::results::file_io::spawn_read(
                        state,
                        path,
                        crate::results::file_io::MAX_LOAD_BYTES,
                    );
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
                Ok(bytes) => {
                    let text = match String::from_utf8(bytes) {
                        Ok(text) => text,
                        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
                    };
                    state.send(
                        ApplySql::new(
                            self.session.clone(),
                            tf("Admin_RunSqlFileTitle", &[&name]),
                            text,
                        )
                        .continue_on_error(true)
                        .boxed(),
                    );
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
