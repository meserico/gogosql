//! The Oracle package editor: the specification and the
//! body side by side, read from `ALL_SOURCE`, compiled one after the other through the
//! [`ApplySql`] preview and confirmation every admin change uses, with the compiler's errors
//! from `ALL_ERRORS` listed under them once the run ends. "Sync" adds to the body a stub for every
//! procedure or function the specification declares and the body does not implement yet.

use super::apply_sql::{ApplySql, RunSignal, RunState};
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, GgsResult};
use gogosql_data::Session;
use std::sync::Arc;

/// `(spec, body)` as read.
type Source = (String, String);

pub struct PackageEditor {
    session: Arc<Session>,
    schema: Option<String>,
    name: String,
    spec: String,
    body: String,
    loading: Option<Pending<Source>>,
    /// The compiler's errors, read once the compile run has ended.
    compiling: Option<Pending<Vec<String>>>,
    /// Raised by the apply dialog when the compile run ends.
    compiled: Option<RunSignal>,
    /// Compiler errors (or the outcome) of the last compilation.
    log: Vec<String>,
    error: Option<String>,
    /// Read the package's source on the first frame (opened on an existing package).
    autoload: bool,
    /// How many declared routines the body lacks; recounted only after spec or body changed.
    missing: Option<usize>,
}

impl PackageEditor {
    pub fn new(session: Arc<Session>, schema: Option<String>, name: String) -> Self {
        let admin = session.provider().admin();
        let template = admin
            .package_template(session.dialect().as_ref(), schema.as_deref(), &name)
            .unwrap_or_default();
        // The template holds both parts, separated by the first "/" line.
        let (spec, body) = match template.split_once("\n/\n") {
            Some((s, b)) => (
                s.trim().to_string(),
                b.trim().trim_end_matches('/').trim().to_string(),
            ),
            None => (template, String::new()),
        };
        Self {
            session,
            schema,
            name,
            spec,
            body,
            loading: None,
            compiling: None,
            compiled: None,
            log: Vec::new(),
            error: None,
            autoload: false,
            missing: None,
        }
    }

    /// The editor on an existing package: its source is read as soon as it shows.
    pub fn open(session: Arc<Session>, schema: Option<String>, name: String) -> Self {
        let mut editor = Self::new(session, schema, name);
        editor.spec.clear();
        editor.body.clear();
        editor.autoload = true;
        editor
    }

    fn load(&mut self, state: &AppState) {
        let admin = self.session.provider().admin();
        let Some(sql) = admin.package_source_query(self.schema.as_deref(), self.name.trim()) else {
            self.error = Some(t("Admin_NotSupported").to_string());
            return;
        };
        let session = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.error = None;
        self.loading = Some(
            state.spawn(descriptor, move |_, cancel| -> GgsResult<Source> {
                let (_, rows) =
                    session.with_connection_cancellable(cancel, |c| c.query(&sql, &[]))?;
                let mut spec = String::new();
                let mut body = String::new();
                for row in rows {
                    let kind = row
                        .first()
                        .and_then(|v| v.to_invariant_string())
                        .unwrap_or_default();
                    let text = row
                        .get(1)
                        .and_then(|v| v.to_invariant_string())
                        .unwrap_or_default();
                    if kind.eq_ignore_ascii_case("PACKAGE") {
                        spec.push_str(&text);
                    } else {
                        body.push_str(&text);
                    }
                }
                // ALL_SOURCE starts at "PACKAGE name": the CREATE OR REPLACE is the editor's.
                let wrap = |text: String| {
                    if text.trim().is_empty() {
                        String::new()
                    } else {
                        format!("CREATE OR REPLACE {}", text.trim_end())
                    }
                };
                Ok((wrap(spec), wrap(body)))
            }),
        );
    }

    /// Sends the specification and the body to the apply dialog, which shows them, asks on
    /// Production, refuses on a read-only connection and runs them in order (PL/SQL whole, a
    /// failed specification stops the body). The compiler's errors are read when it ends.
    fn compile(&mut self, state: &mut AppState) {
        let parts: Vec<String> = [&self.spec, &self.body]
            .into_iter()
            .map(|p| p.trim().trim_end_matches('/').trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return;
        }
        let shown = parts.join("\n/\n");
        let signal = RunSignal::default();
        self.compiled = Some(signal.clone());
        self.log.clear();
        state.send(
            ApplySql::new(self.session.clone(), t("Package_Compile"), String::new())
                .statements(shown, parts)
                .report_to(signal)
                .boxed(),
        );
    }

    /// Reads the compiler's errors for the package after a compile run.
    fn read_errors(&mut self, state: &AppState) {
        let session = self.session.clone();
        let admin = session.provider().admin();
        let Some(sql) = admin.package_errors_query(self.schema.as_deref(), self.name.trim()) else {
            return;
        };
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        let errors_header = t("Package_CompileErrors");
        let clean = t("Package_Compiled");
        self.compiling = Some(state.spawn(descriptor, move |_, cancel| {
            let (_, rows) = session.with_connection_cancellable(cancel, |c| c.query(&sql, &[]))?;
            if rows.is_empty() {
                return Ok(vec![format!("✓ {clean}")]);
            }
            let mut log = vec![errors_header.to_string()];
            for row in rows {
                let cells: Vec<String> = row
                    .iter()
                    .map(|v| v.to_invariant_string().unwrap_or_default())
                    .collect();
                log.push(format!(
                    "× {} {}:{} {}",
                    cells.first().cloned().unwrap_or_default(),
                    cells.get(1).cloned().unwrap_or_default(),
                    cells.get(2).cloned().unwrap_or_default(),
                    cells.get(3).cloned().unwrap_or_default().trim()
                ));
            }
            Ok(log)
        }));
    }
}

impl Overlay for PackageEditor {
    fn width(&self) -> f32 {
        1100.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if std::mem::take(&mut self.autoload) {
            self.load(state);
        }
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        match take_finished(&mut self.loading) {
            Some(Ok((spec, body))) => {
                if spec.is_empty() && body.is_empty() {
                    self.error = Some(tf("Package_NotFound", &[&self.name]));
                } else {
                    self.spec = spec;
                    self.body = body;
                    self.missing = None;
                }
            }
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
        // The compiler's errors are read only after a run that reached the server; a dialog
        // closed without running gives Compile back, a failed run says so.
        match self.compiled.as_ref().map(RunSignal::get) {
            Some(RunState::Succeeded) => {
                self.compiled = None;
                self.read_errors(state);
            }
            Some(RunState::Failed) => {
                self.compiled = None;
                self.log = vec![format!("× {}", t("Package_CompileFailed"))];
            }
            Some(RunState::NotRun) => self.compiled = None,
            Some(RunState::Pending) | None => {}
        }
        match take_finished(&mut self.compiling) {
            Some(Ok(log)) => self.log = log,
            Some(Err(e)) => {
                self.log = vec![format!("× {}", crate::results::file_io::error_text(&e))]
            }
            None => {}
        }
        // The apply dialog above draws every frame while it is open; no timer is needed for it.
        if self.loading.is_some() || self.compiling.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }
        ui.label(
            RichText::new(t("Package_Editor"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.horizontal(|ui| {
            ui.label(t("Package_Name"));
            crate::widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(220.0)),
                t("Package_Name"),
            );
            if ui
                .add_enabled(
                    self.loading.is_none(),
                    egui::Button::new(format!("{}  {}", icons::REFRESH, t("Package_Load"))),
                )
                .clicked()
            {
                self.load(state);
            }
            let (spec, body) = (&self.spec, &self.body);
            let missing = *self
                .missing
                .get_or_insert_with(|| gogosql_sql::package_sync::missing(spec, body).len());
            if ui
                .add_enabled(
                    missing > 0 || self.body.trim().is_empty(),
                    egui::Button::new(tf("Package_Sync", &[&missing])),
                )
                .on_hover_text(t("Package_SyncHint"))
                .clicked()
            {
                let name = self
                    .session
                    .dialect()
                    .qualified_name(self.schema.as_deref(), self.name.trim());
                self.body = gogosql_sql::package_sync::sync_body(&name, &self.spec, &self.body);
                self.missing = None;
            }
            if self.loading.is_some() || self.compiling.is_some() {
                ui.spinner();
            }
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        let mut edited = false;
        ui.columns(2, |cols| {
            for (col, (title, text)) in cols.iter_mut().zip([
                (t("Package_Spec"), &mut self.spec),
                (t("Package_Body"), &mut self.body),
            ]) {
                col.label(RichText::new(title).color(p.muted));
                egui::ScrollArea::both()
                    .id_salt(format!("package_{title}"))
                    .max_height(420.0)
                    .show(col, |ui| {
                        edited |= crate::widgets::name_field(
                            ui.add(
                                egui::TextEdit::multiline(text)
                                    .code_editor()
                                    .desired_rows(24)
                                    .desired_width(f32::INFINITY),
                            ),
                            title,
                        )
                        .changed();
                    });
            }
        });
        if edited {
            self.missing = None;
        }
        if !self.log.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("package_log")
                .max_height(120.0)
                .show(ui, |ui| {
                    for line in &self.log {
                        let color = if line.starts_with('✓') {
                            p.success
                        } else {
                            p.danger
                        };
                        ui.label(RichText::new(line).monospace().size(12.0).color(color));
                    }
                });
        }
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                // The apply dialog owns the Production and read-only rules.
                let can = self.compiling.is_none() && self.compiled.is_none();
                let compile = ui.add(
                    AccentButton::new(t("Package_Compile"))
                        .icon(icons::PLAY)
                        .enabled(can),
                );
                if compile.clicked() {
                    self.compile(state);
                }
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}
