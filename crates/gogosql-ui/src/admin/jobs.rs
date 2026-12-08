//! Scheduled jobs of the server: the job editor (create or change a job: name, enabled,
//! schedule, the SQL it runs, a description) and the actions of the explorer's Jobs node
//! (enable or disable, run now, delete). Every statement comes from the scheduler's
//! [`JobFlavour`] strategy and is run through [`ApplySql`], which shows it first and asks for
//! the acknowledgement a Production connection needs; a scheduler that cannot do something
//! shows the action disabled with the reason.

use super::apply_sql::ApplySql;
use crate::commands::AppCommand;
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use gogosql_abstractions::MetadataNode;
use gogosql_data::Session;
use gogosql_data::jobs::{
    FLAVOUR_ATTRIBUTE, IntervalUnit, Job, JobFlavour, JobSpec, Schedule, ScheduleChange,
};
use std::sync::Arc;

/// How the editor sets the schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleMode {
    /// Leave the job's schedule as it is (changing a job only).
    Keep,
    /// No schedule: the job runs only when asked.
    None,
    /// Every n minutes, hours or days.
    Every,
    /// The scheduler's own schedule text.
    Native,
}

impl ScheduleMode {
    fn key(self) -> &'static str {
        match self {
            Self::Keep => "Jobs_Schedule_Keep",
            Self::None => "Jobs_Schedule_None",
            Self::Every => "Jobs_Schedule_Every",
            Self::Native => "Jobs_Schedule_Native",
        }
    }
}

/// The schedulers named by the explorer's Jobs folder.
pub fn folder_flavours(folder: &MetadataNode) -> Vec<JobFlavour> {
    let tokens: Vec<String> = folder
        .attributes
        .get(FLAVOUR_ATTRIBUTE)
        .map(|s| s.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    gogosql_data::jobs::flavours_from(&tokens)
}

pub struct JobEditor {
    session: Arc<Session>,
    flavours: Vec<JobFlavour>,
    flavour: JobFlavour,
    /// The job being changed; `None` when creating one.
    original: Option<Job>,
    name: String,
    enabled: bool,
    description: String,
    body: String,
    /// Where SQL Server Agent runs the step: the session's database for a new job, the step's
    /// own one for a job being changed.
    database: String,
    mode: ScheduleMode,
    every: u32,
    unit: IntervalUnit,
    native: String,
    /// The statements and their shown text, built again only when a field changed.
    preview: Option<JobPreview>,
    /// A field changed since the preview was built (set by the widgets' `changed()`).
    dirty: bool,
}

struct JobPreview {
    statements: Result<Vec<String>, &'static str>,
    shown: String,
}

impl JobEditor {
    /// A new job on one of the schedulers the server has (the first is preselected).
    pub fn create(session: Arc<Session>, flavours: Vec<JobFlavour>) -> Option<Self> {
        let flavour = *flavours.first()?;
        Some(Self {
            flavours,
            flavour,
            original: None,
            name: "new_job".into(),
            enabled: true,
            description: String::new(),
            body: String::new(),
            database: session
                .server_info()
                .map(|i| i.database_name)
                .unwrap_or_default(),
            mode: ScheduleMode::Every,
            every: 1,
            unit: IntervalUnit::Day,
            native: String::new(),
            preview: None,
            dirty: true,
            session,
        })
    }

    /// Changes a job listed under the Jobs folder.
    pub fn edit(session: Arc<Session>, flavour: JobFlavour, job: Job) -> Self {
        Self {
            session,
            flavours: vec![flavour],
            flavour,
            name: job.name.clone(),
            enabled: job.enabled,
            description: job.description.trim().to_string(),
            body: job.body.trim().to_string(),
            database: job.database.trim().to_string(),
            mode: ScheduleMode::Keep,
            every: 1,
            unit: IntervalUnit::Day,
            native: job.schedule.trim().to_string(),
            original: Some(job),
            preview: None,
            dirty: true,
        }
    }

    /// The schedule choices the scheduler accepts.
    fn modes(&self) -> Vec<ScheduleMode> {
        let mut out = Vec::new();
        if self.original.is_some() {
            out.push(ScheduleMode::Keep);
        }
        if self.flavour.supports_unscheduled() {
            out.push(ScheduleMode::None);
        }
        out.push(ScheduleMode::Every);
        if self.flavour.supports_native() {
            out.push(ScheduleMode::Native);
        }
        out
    }

    pub fn spec(&self) -> JobSpec {
        JobSpec {
            name: self.name.trim().to_string(),
            enabled: self.enabled,
            schedule: match self.mode {
                ScheduleMode::Keep => ScheduleChange::Keep,
                ScheduleMode::None => ScheduleChange::Remove,
                ScheduleMode::Every => ScheduleChange::Set(Schedule::Every(self.every, self.unit)),
                ScheduleMode::Native => ScheduleChange::Set(Schedule::Native(self.native.clone())),
            },
            body: self.body.clone(),
            description: self.description.clone(),
            database: self.database.trim().to_string(),
        }
    }

    /// Rebuilds the preview when a field changed: nothing is cloned on an idle frame.
    fn refresh_preview(&mut self) {
        if !self.dirty && self.preview.is_some() {
            return;
        }
        self.dirty = false;
        let statements = self.statements();
        let shown = statements
            .as_ref()
            .map(|l| l.join(";\n\n"))
            .unwrap_or_default();
        self.preview = Some(JobPreview { statements, shown });
    }

    /// The statements to run, or the localization key of what is wrong.
    pub fn statements(&self) -> Result<Vec<String>, &'static str> {
        let dialect = self.session.dialect();
        let spec = self.spec();
        if spec.name.is_empty() {
            return Err("Jobs_NameRequired");
        }
        if spec.body.trim().is_empty() {
            return Err("Jobs_BodyRequired");
        }
        if gogosql_data::jobs::name_taken(
            self.flavour,
            &self.session.listed_jobs(),
            self.original.as_ref(),
            &spec.name,
        ) {
            return Err("Jobs_NameTaken");
        }
        match &self.original {
            None if self.mode == ScheduleMode::None && !self.flavour.supports_unscheduled() => {
                Err("Jobs_ScheduleRequired")
            }
            None => self.flavour.create(dialect.as_ref(), &spec),
            Some(job) => self.flavour.alter(dialect.as_ref(), job, &spec),
        }
    }
}

/// The preview-and-run dialog for a job's statements; read-only connections refuse them there.
/// `editor` is the scheduler whose job editor made the statements: its changes run in one
/// transaction where it allows it, and are refused while the user has a transaction open where
/// they bracket themselves in one (SQL Server Agent). Single actions pass `None`.
fn apply(
    session: &Arc<Session>,
    title: String,
    statements: Vec<String>,
    drop: bool,
    editor: Option<JobFlavour>,
) -> AppCommand {
    let shown = statements.join(";\n\n");
    let mut dialog = ApplySql::new(session.clone(), title, shown.clone())
        .statements(shown, statements)
        .atomic(editor.is_some_and(JobFlavour::atomic))
        .own_transaction(editor.is_some_and(JobFlavour::own_transaction));
    if drop {
        dialog = dialog.destructive();
    }
    dialog.boxed()
}

/// The entries of a job's context menu: edit, enable or disable, run now, delete.
pub fn job_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    out: &mut Vec<AppCommand>,
) {
    let Some((flavour, job)) = gogosql_data::session::job_of(node) else {
        return;
    };
    let d = session.dialect();
    let read_only = session.descriptor().is_read_only;
    let entry = |ui: &mut Ui, icon: &str, key: &str, reason: Option<String>| {
        let response = ui.add_enabled(
            reason.is_none() && !read_only,
            egui::Button::new(format!("{icon}  {}", t(key))),
        );
        let response = match (&reason, read_only) {
            (Some(r), _) => response.on_disabled_hover_text(r),
            (None, true) => response.on_disabled_hover_text(t("Admin_ReadOnlyBlocked")),
            _ => response,
        };
        let clicked = response.clicked();
        if clicked {
            ui.close();
        }
        clicked
    };
    if entry(ui, icons::EDIT, "Jobs_Edit", None) {
        out.push(AppCommand::ShowOverlay(Box::new(JobEditor::edit(
            session.clone(),
            flavour,
            job.clone(),
        ))));
    }
    let (key, on) = if job.enabled {
        ("Jobs_Disable", false)
    } else {
        ("Jobs_Enable", true)
    };
    if entry(ui, icons::SETTINGS, key, None) {
        out.push(apply(
            session,
            t(key).to_string(),
            vec![flavour.set_enabled(d.as_ref(), &job, on)],
            false,
            None,
        ));
    }
    let run = flavour.run_now(d.as_ref(), &job);
    if entry(
        ui,
        icons::PLAY,
        "Jobs_RunNow",
        run.as_ref().err().map(|k| t(k).to_string()),
    ) && let Ok(sql) = run
    {
        out.push(apply(
            session,
            tf("Jobs_RunTitle", &[&job.name]),
            vec![sql],
            false,
            None,
        ));
    }
    if entry(ui, icons::DELETE, "Jobs_Delete", None) {
        out.push(apply(
            session,
            tf("Jobs_DeleteTitle", &[&job.name]),
            vec![flavour.drop(d.as_ref(), &job)],
            true,
            None,
        ));
    }
}

/// The entry of the Jobs folder's context menu: a new job.
pub fn folder_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    out: &mut Vec<AppCommand>,
) {
    let read_only = session.descriptor().is_read_only;
    let response = ui.add_enabled(
        !read_only,
        egui::Button::new(format!("{}  {}", icons::JOB, t("Jobs_New"))),
    );
    let response = response.on_disabled_hover_text(t("Admin_ReadOnlyBlocked"));
    if response.clicked() {
        ui.close();
        if let Some(editor) = JobEditor::create(session.clone(), folder_flavours(node)) {
            out.push(AppCommand::ShowOverlay(Box::new(editor)));
        }
    }
}

impl Overlay for JobEditor {
    fn width(&self) -> f32 {
        680.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(icons::JOB).size(22.0).color(p.accent));
            ui.label(
                RichText::new(if self.original.is_some() {
                    t("Jobs_EditTitle")
                } else {
                    t("Jobs_NewTitle")
                })
                .size(18.0)
                .family(theme::semibold_family()),
            );
        });
        ui.label(
            RichText::new(crate::workspace::connection_name(self.session.descriptor()))
                .color(p.muted),
        );
        ui.add_space(8.0);
        egui::Grid::new("job_form")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(t("Jobs_Scheduler"));
                if self.original.is_none() && self.flavours.len() > 1 {
                    let flavours = self.flavours.clone();
                    if widgets::combo(
                        ui,
                        "job_flavour",
                        t("Jobs_Scheduler"),
                        &mut self.flavour,
                        &flavours,
                        220.0,
                        |f| t(f.label_key()).to_string(),
                    ) {
                        changed = true;
                        if !self.modes().contains(&self.mode) {
                            self.mode = ScheduleMode::Every;
                        }
                    }
                } else {
                    ui.label(
                        RichText::new(t(self.flavour.label_key())).family(theme::semibold_family()),
                    );
                }
                ui.end_row();

                ui.label(t("Jobs_Name"));
                let r = ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(300.0));
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::TextInput, true, t("Jobs_Name"))
                });
                changed |= r.changed();
                ui.end_row();

                ui.label("");
                changed |= ui.checkbox(&mut self.enabled, t("Jobs_Enabled")).changed();
                ui.end_row();

                ui.label(t("Jobs_Schedule"));
                ui.horizontal(|ui| {
                    let modes = self.modes();
                    changed |= widgets::combo(
                        ui,
                        "job_schedule_mode",
                        t("Jobs_Schedule"),
                        &mut self.mode,
                        &modes,
                        180.0,
                        |m| t(m.key()).to_string(),
                    );
                    match self.mode {
                        ScheduleMode::Every => {
                            let r = ui.add(egui::DragValue::new(&mut self.every).range(1..=59));
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::SpinButton,
                                    true,
                                    t("Jobs_Interval"),
                                )
                            });
                            changed |= r.changed();
                            changed |= widgets::combo(
                                ui,
                                "job_schedule_unit",
                                t("Jobs_Unit"),
                                &mut self.unit,
                                &IntervalUnit::ALL,
                                110.0,
                                |u| t(u.label_key()).to_string(),
                            );
                        }
                        ScheduleMode::Native => {
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.native)
                                    .hint_text(t(match self.flavour {
                                        JobFlavour::PgCron => "Jobs_NativeHint_Cron",
                                        JobFlavour::MySqlEvents => "Jobs_NativeHint_Events",
                                        _ => "Jobs_NativeHint_Scheduler",
                                    }))
                                    .desired_width(260.0),
                            );
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::TextInput,
                                    true,
                                    t("Jobs_Schedule"),
                                )
                            });
                            changed |= r.changed();
                        }
                        ScheduleMode::Keep => {
                            if let Some(job) = &self.original {
                                ui.label(RichText::new(job.schedule.trim()).color(p.muted));
                            }
                        }
                        ScheduleMode::None => {}
                    }
                });
                ui.end_row();

                if self.flavour == JobFlavour::SqlServerAgent {
                    ui.label(t("Jobs_StepDatabase"));
                    let r =
                        ui.add(egui::TextEdit::singleline(&mut self.database).desired_width(300.0));
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::TextInput,
                            true,
                            t("Jobs_StepDatabase"),
                        )
                    });
                    changed |= r.changed();
                    ui.end_row();
                }

                if self.flavour.supports_description() {
                    ui.label(t("Jobs_Description"));
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.description).desired_width(420.0),
                    );
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::TextInput,
                            true,
                            t("Jobs_Description"),
                        )
                    });
                    changed |= r.changed();
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        ui.label(RichText::new(t("Jobs_Body")).color(p.muted));
        let r = ui.add(
            egui::TextEdit::multiline(&mut self.body)
                .code_editor()
                .desired_rows(6)
                .desired_width(f32::INFINITY),
        );
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::MultilineTextInput, true, t("Jobs_Body"))
        });
        changed |= r.changed();
        ui.add_space(6.0);
        self.dirty |= changed;
        self.refresh_preview();
        let Some(preview) = &self.preview else {
            return OverlayResult::Keep;
        };
        let statements = &preview.statements;
        ui.label(RichText::new(t("Admin_Preview")).color(p.muted));
        match statements {
            Ok(_) => {
                let mut shown: &str = &preview.shown;
                egui::ScrollArea::vertical()
                    .id_salt("job_preview")
                    .max_height(160.0)
                    .show(ui, |ui| {
                        let r = ui.add(
                            egui::TextEdit::multiline(&mut shown)
                                .code_editor()
                                .interactive(false)
                                .desired_width(f32::INFINITY),
                        );
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::MultilineTextInput,
                                false,
                                t("Admin_Preview"),
                            )
                        });
                    });
            }
            Err(key) => {
                ui.label(RichText::new(t(key)).color(p.warning));
            }
        }
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let read_only = self.session.descriptor().is_read_only;
                let response = ui.add(
                    AccentButton::new(t("Jobs_Apply"))
                        .icon(icons::PLAY)
                        .enabled(statements.is_ok() && !read_only),
                );
                let response = if read_only {
                    response.on_disabled_hover_text(t("Admin_ReadOnlyBlocked"))
                } else {
                    response
                };
                if response.clicked()
                    && let Ok(list) = statements.clone()
                {
                    let title = if self.original.is_some() {
                        t("Jobs_EditTitle")
                    } else {
                        t("Jobs_NewTitle")
                    };
                    state.send(apply(
                        &self.session,
                        title.to_string(),
                        list,
                        false,
                        Some(self.flavour),
                    ));
                    result = OverlayResult::Close;
                }
                if ui.button(t("Common_Cancel")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
