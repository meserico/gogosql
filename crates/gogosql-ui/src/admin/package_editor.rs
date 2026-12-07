//! The Oracle package editor: the specification and the
//! body side by side, read from `ALL_SOURCE`, compiled one after the other, with the compiler's
//! errors from `ALL_ERRORS` listed under them. "Sync" adds to the body a stub for every
//! procedure or function the specification declares and the body does not implement yet.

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
    compiling: Option<Pending<Vec<String>>>,
    /// Compiler errors (or the outcome) of the last compilation.
    log: Vec<String>,
    error: Option<String>,
    /// Read the package's source on the first frame (opened on an existing package).
    autoload: bool,
    /// How many declared routines the body lacks; recounted only after spec or body changed.
    missing: Option<usize>,
    /// The user confirmed compiling on a Production connection.
    acknowledged: bool,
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
            log: Vec::new(),
            error: None,
            autoload: false,
            missing: None,
            acknowledged: false,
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

    fn compile(&mut self, state: &AppState) {
        let session = self.session.clone();
        let admin = session.provider().admin();
        let errors_sql = admin.package_errors_query(self.schema.as_deref(), self.name.trim());
        let parts: Vec<String> = [self.spec.clone(), self.body.clone()]
            .into_iter()
            .map(|p| p.trim().trim_end_matches('/').trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        let descriptor = BackgroundTaskDescriptor::new("Admin_Running")
            .category(BackgroundTaskCategory::Ddl)
            .owner(session.id().to_string());
        let body_skipped = t("Package_BodySkipped");
        let errors_header = t("Package_CompileErrors");
        self.log.clear();
        self.compiling = Some(state.spawn(descriptor, move |_, cancel| {
            let mut log = Vec::new();
            session.with_connection_cancellable(cancel, |c| {
                for (index, part) in parts.iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(gogosql_abstractions::GgsError::Cancelled);
                    }
                    // PL/SQL is sent whole: the trailing semicolon belongs to the unit.
                    match c.execute(part, &[]) {
                        Ok(_) => log.push(format!("✓ {}", part.lines().next().unwrap_or(""))),
                        Err(e) => {
                            log.push(format!("✗ {}", crate::results::file_io::error_text(&e)));
                            // The body depends on the specification: compiling it after a
                            // failure only adds a confusing dependent error.
                            if index + 1 < parts.len() {
                                log.push(format!("✗ {body_skipped}"));
                            }
                            break;
                        }
                    }
                }
                if let Some(sql) = &errors_sql {
                    let (_, rows) = c.query(sql, &[])?;
                    if !rows.is_empty() {
                        log.push(errors_header.to_string());
                    }
                    for row in rows {
                        let cells: Vec<String> = row
                            .iter()
                            .map(|v| v.to_invariant_string().unwrap_or_default())
                            .collect();
                        log.push(format!(
                            "✗ {} {}:{} {}",
                            cells.first().cloned().unwrap_or_default(),
                            cells.get(1).cloned().unwrap_or_default(),
                            cells.get(2).cloned().unwrap_or_default(),
                            cells.get(3).cloned().unwrap_or_default().trim()
                        ));
                    }
                }
                Ok(())
            })?;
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
        match take_finished(&mut self.compiling) {
            Some(Ok(log)) => self.log = log,
            Some(Err(e)) => {
                self.log = vec![format!("✗ {}", crate::results::file_io::error_text(&e))]
            }
            None => {}
        }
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
        // Compiling replaces the package: on Production it asks first, as every change does.
        let production = self.session.descriptor().environment
            == gogosql_abstractions::ConnectionEnvironment::Production;
        if production {
            ui.checkbox(&mut self.acknowledged, t("Admin_ProductionAck"));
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
                let read_only = self.session.descriptor().is_read_only;
                let can =
                    self.compiling.is_none() && !read_only && (!production || self.acknowledged);
                let compile = ui.add(
                    AccentButton::new(t("Package_Compile"))
                        .icon(icons::PLAY)
                        .enabled(can),
                );
                let compile = if read_only {
                    compile.on_disabled_hover_text(t("Admin_ReadOnlyBlocked"))
                } else if production && !self.acknowledged {
                    compile.on_disabled_hover_text(t("Admin_ProductionAck"))
                } else {
                    compile
                };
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
