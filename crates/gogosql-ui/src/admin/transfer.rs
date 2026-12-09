//! "Transfer data": tables of one connection copied into another,
//! of the same engine or not. The dialog reads the source definitions, proposes a mapping (names
//! and translated types, editable), shows the DDL it will run on the target, then copies table by
//! table in the background with a live log. The work is [`gogosql_transfer::db_copy`].
//!
//! Tables dragged from the explorer onto another connection (a row of the Connections panel, a
//! connection or schema of the explorer) open the dialog with that target chosen: see
//! [`table_drop_target`].

use super::run_log::RunLog;
use crate::i18n::{t, tf};
use crate::icons;
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::safety::{self, Operation};
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode};
use gogosql_data::Session;
use gogosql_data::admin::Engine;
use gogosql_transfer::db_copy::{self, CopyOptions, TableMap, TargetMode};
use parking_lot::Mutex;
use std::sync::Arc;

/// The statements shown for the selected table, rebuilt only when the target, the table, its
/// mapping or the mode changes.
struct DdlPreview {
    target: uuid::Uuid,
    mode: TargetMode,
    map: TableMap,
    text: String,
}

pub struct TransferData {
    source: Arc<Session>,
    nodes: Vec<MetadataNode>,
    target: Option<uuid::Uuid>,
    target_schema: String,
    /// The trimmed schema the mapping was last read for: leaving the box reloads only when
    /// the schema really changed, so edits to names and types are kept.
    loaded_schema: String,
    options: CopyOptions,
    loading: Option<Pending<Vec<TableMap>>>,
    maps: Vec<TableMap>,
    selected: usize,
    log: Arc<Mutex<RunLog>>,
    /// The DDL preview of the selected table, with what it was generated from.
    ddl: Option<DdlPreview>,
    running: Option<Pending<u64>>,
    done: Option<Result<u64, String>>,
    /// The confirmation asked by the target's rules, given for `acknowledged_for` only: a
    /// new target asks again.
    acknowledged: bool,
    acknowledged_for: Option<uuid::Uuid>,
    error: Option<String>,
    /// A target dropped on while it was not connected yet: the saved connection's id, taken as
    /// the target as soon as its session is open.
    awaiting: Option<uuid::Uuid>,
    /// The mapping is read on the next frame (a target chosen before the dialog showed).
    needs_load: bool,
}

/// The tables dragged out of the explorer, with the session they come from. The drag payload
/// itself stays the plain node (a SQL editor takes it as a name); this travels beside it.
#[derive(Clone)]
pub struct DraggedTables {
    pub session: Arc<Session>,
    pub nodes: Vec<MetadataNode>,
}

fn dragged_id() -> egui::Id {
    egui::Id::unique("ggs_dragged_tables")
}

/// Remembers what an explorer drag carries (`nodes` holds only tables; empty clears it).
pub fn start_table_drag(ctx: &egui::Context, session: &Arc<Session>, nodes: Vec<MetadataNode>) {
    ctx.data_mut(|d| {
        if nodes.is_empty() {
            d.remove::<DraggedTables>(dragged_id());
        } else {
            d.insert_temp(
                dragged_id(),
                DraggedTables {
                    session: session.clone(),
                    nodes,
                },
            );
        }
    });
}

/// The tables being dragged now, when the drag is one of explorer tables.
pub fn dragged_tables(ctx: &egui::Context) -> Option<DraggedTables> {
    let node = egui::DragAndDrop::payload::<MetadataNode>(ctx)?;
    let dragged = ctx.data(|d| d.get_temp::<DraggedTables>(dragged_id()))?;
    dragged
        .nodes
        .iter()
        .any(|n| n.id == node.id)
        .then_some(dragged)
}

/// Where tables can be dropped: a connection (open or only saved), and on it a schema.
pub struct DropTarget<'a> {
    pub descriptor: &'a gogosql_abstractions::ConnectionDescriptor,
    pub session: Option<&'a Arc<Session>>,
    pub schema: Option<String>,
}

/// Makes `response` take explorer tables dropped on it: highlighted while hovered, and on
/// release the "Transfer data" dialog opens with the tables as source and this connection (and
/// schema) as target; a connection not open yet is connected first. The tables' own connection
/// and a read-only one take nothing.
pub fn table_drop_target(
    ui: &egui::Ui,
    response: &egui::Response,
    state: &mut AppState,
    target: DropTarget<'_>,
) {
    if !response.contains_pointer() {
        return;
    }
    let Some(dragged) = dragged_tables(ui.ctx()) else {
        return;
    };
    let same = target
        .session
        .is_some_and(|s| s.id() == dragged.session.id());
    if same || target.descriptor.is_read_only {
        return;
    }
    let p = Palette::of(ui.ctx());
    ui.painter().rect_stroke(
        response.rect.shrink(1.0),
        6.0,
        egui::Stroke::new(2.0, p.accent),
        egui::StrokeKind::Inside,
    );
    if response.dnd_release_payload::<MetadataNode>().is_none() {
        return;
    }
    start_table_drag(ui.ctx(), &dragged.session, Vec::new());
    let mut dialog = TransferData::new(dragged.session.clone(), dragged.nodes);
    dialog.target_schema = target.schema.unwrap_or_default();
    match target.session {
        Some(session) => {
            dialog.target = Some(session.id());
            dialog.needs_load = true;
        }
        None => {
            dialog.awaiting = Some(target.descriptor.id);
            state.send(crate::commands::AppCommand::Connect(
                target.descriptor.clone(),
            ));
        }
    }
    state.send(crate::commands::AppCommand::ShowOverlay(Box::new(dialog)));
}

impl TransferData {
    pub fn new(source: Arc<Session>, nodes: Vec<MetadataNode>) -> Self {
        Self {
            source,
            nodes,
            target: None,
            target_schema: String::new(),
            loaded_schema: String::new(),
            options: CopyOptions::default(),
            loading: None,
            maps: Vec::new(),
            selected: 0,
            log: Arc::new(Mutex::new(RunLog::default())),
            ddl: None,
            running: None,
            done: None,
            acknowledged: false,
            acknowledged_for: None,
            error: None,
            awaiting: None,
            needs_load: false,
        }
    }

    /// The target chosen when the dialog opens (tables dropped on a connection).
    pub fn target(&self) -> Option<uuid::Uuid> {
        self.target
    }

    /// What the copy does to the target, for its safety rules: it always loads rows, and every
    /// mode but Append creates (or drops) tables.
    fn operation(&self) -> Operation {
        Operation {
            structure: self.options.mode != TargetMode::Append,
            import: true,
            ..Operation::default()
        }
    }

    /// Why the copy cannot run because an included table would be written into itself (the
    /// target is the source's own connection and names the same table), by the copy's own rule
    /// ([`db_copy::copies_into_source`]), which also refuses it when the copy runs.
    fn writes_into_source(&self, target: &Session) -> Option<String> {
        self.maps
            .iter()
            .filter(|m| m.include)
            .find(|m| db_copy::copies_into_source(&self.source, target, m))
            .map(|m| tf("Error_CopyIntoSource", &[&m.source_definition.name]))
    }

    /// The target schema typed or prefilled.
    pub fn target_schema(&self) -> &str {
        &self.target_schema
    }

    fn load(&mut self, state: &AppState, target: Arc<Session>) {
        let source = self.source.clone();
        let nodes = self.nodes.clone();
        self.loaded_schema = self.target_schema.trim().to_string();
        let schema = Some(self.loaded_schema.clone()).filter(|s| !s.is_empty());
        let se = Engine::of(&source.provider().id());
        let te = Engine::of(&target.provider().id());
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(source.id().to_string());
        self.maps.clear();
        self.loading = Some(state.spawn(descriptor, move |_, cancel| {
            let mut maps = Vec::new();
            for n in &nodes {
                if cancel.is_cancelled() {
                    return Err(gogosql_abstractions::GgsError::Cancelled);
                }
                if let Some(def) = source.table_definition(n)? {
                    maps.push(db_copy::plan_table(n, def, se, te, schema.clone()));
                }
            }
            Ok(maps)
        }));
    }

    fn start(&mut self, state: &AppState, target: Arc<Session>) {
        let source = self.source.clone();
        let maps: Vec<TableMap> = self.maps.iter().filter(|m| m.include).cloned().collect();
        let options = self.options.clone();
        let log = self.log.clone();
        let ctx = state.ctx.clone();
        log.lock().clear();
        self.done = None;
        let descriptor = BackgroundTaskDescriptor::new("Admin_TransferData")
            .category(BackgroundTaskCategory::Import)
            .owner(target.id().to_string());
        self.running = Some(state.spawn(descriptor, move |_, cancel| {
            let mut total = 0u64;
            // One connection of the copy's own for the whole run, closed at its end.
            let copy_target = db_copy::CopyTarget::open(&target, cancel).inspect_err(|e| {
                log.lock().push(
                    false,
                    &format!("× {}", crate::results::file_io::error_text(e)),
                );
            })?;
            for map in &maps {
                log.lock().push(
                    true,
                    &format!("→ {} → {}", map.source.name, map.target_name),
                );
                ctx.request_repaint();
                let log2 = log.clone();
                let ctx2 = ctx.clone();
                let name = map.target_name.clone();
                let n =
                    db_copy::copy_table(&source, &copy_target, map, &options, cancel, &mut |w| {
                        log2.lock()
                            .push_progress(&format!("   {name}: "), format!("   {name}: {w}"));
                        ctx2.request_repaint();
                    });
                match n {
                    Ok(n) => {
                        total += n;
                        log.lock()
                            .push(true, &format!("✓ {} ({n})", map.target_name));
                    }
                    Err(e) => {
                        log.lock().push(
                            false,
                            &format!(
                                "× {}: {}",
                                map.target_name,
                                crate::results::file_io::error_text(&e)
                            ),
                        );
                        return Err(e);
                    }
                }
            }
            Ok(total)
        }));
    }
}

impl Overlay for TransferData {
    fn width(&self) -> f32 {
        860.0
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
        match take_finished(&mut self.loading) {
            Some(Ok(maps)) => {
                self.maps = maps;
                self.selected = 0;
            }
            Some(Err(e)) => self.error = Some(crate::results::file_io::error_text(&e)),
            None => {}
        }
        if let Some(done) = take_finished(&mut self.running) {
            self.done = Some(done.map_err(|e| crate::results::file_io::error_text(&e)));
            if let Some(id) = self.target {
                state.send(crate::commands::AppCommand::InvalidateExplorer { session_id: id });
            }
        }
        let sessions = state.sessions();
        if self.target.is_none()
            && let Some(wanted) = self.awaiting
        {
            if let Some(session) = sessions
                .iter()
                .find(|s| s.descriptor().id == wanted && s.is_open())
            {
                self.target = Some(session.id());
                self.awaiting = None;
                self.needs_load = true;
            } else if !state.is_connecting(wanted) {
                // The connect failed or its password prompt was cancelled: stop waiting and
                // say so (the failure itself was reported where it happened).
                self.awaiting = None;
                self.error = Some(t("Transfer_TargetNotConnected").to_string());
            }
        }
        let target = self
            .target
            .and_then(|id| sessions.iter().find(|s| s.id() == id).cloned());
        if self.needs_load
            && let Some(target) = &target
        {
            self.needs_load = false;
            self.load(state, target.clone());
        }
        if self.awaiting.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        let busy = self.running.is_some() || self.loading.is_some();

        ui.label(
            RichText::new(t("Admin_TransferData"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        ui.label(
            RichText::new(tf(
                "Transfer_From",
                &[
                    &crate::workspace::connection_name(self.source.descriptor()),
                    &self.nodes.len(),
                ],
            ))
            .color(p.muted),
        );
        ui.add_space(8.0);
        egui::Grid::new("transfer_form")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(t("Transfer_Target"));
                let label = target
                    .as_ref()
                    .map(|s| crate::workspace::connection_name(s.descriptor()))
                    .unwrap_or_else(|| t("Transfer_ChooseTarget").to_string());
                let mut changed = false;
                ui.add_enabled_ui(!busy, |ui| {
                    let named = egui::ComboBox::from_id_salt("transfer_target")
                        .selected_text(label)
                        .width(300.0)
                        .show_ui(ui, |ui| {
                            for s in sessions.iter() {
                                let ro = s.descriptor().is_read_only;
                                let r = ui.add_enabled(
                                    !ro,
                                    egui::Button::selectable(
                                        Some(s.id()) == self.target,
                                        crate::workspace::connection_name(s.descriptor()),
                                    ),
                                );
                                if r.clicked() {
                                    self.target = Some(s.id());
                                    changed = true;
                                }
                            }
                        });
                    crate::widgets::name_combo(&named.response, t("Transfer_Target"));
                });
                ui.end_row();
                let label = ui.label(t("Admin_TargetSchema"));
                let r = ui
                    .add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.target_schema).desired_width(200.0),
                    )
                    .labelled_by(label.id);
                changed |= r.lost_focus() && self.target_schema.trim() != self.loaded_schema;
                ui.end_row();
                ui.label(t("Transfer_Mode"));
                ui.horizontal(|ui| {
                    for m in TargetMode::ALL {
                        ui.selectable_value(&mut self.options.mode, m, t(m.label_key()));
                    }
                });
                ui.end_row();
                let label = ui.label(t("Transfer_BatchSize"));
                ui.add(egui::DragValue::new(&mut self.options.batch_size).range(1..=1_000_000))
                    .labelled_by(label.id);
                ui.end_row();
                let label = ui.label(t("Transfer_Filter"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.source_filter)
                        .hint_text("WHERE …")
                        .desired_width(400.0),
                )
                .labelled_by(label.id);
                ui.end_row();
                if changed
                    && let Some(id) = self.target
                    && let Some(s) = sessions.iter().find(|s| s.id() == id).cloned()
                {
                    self.load(state, s);
                }
            });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.options.upsert, t("Transfer_Upsert"));
            ui.checkbox(
                &mut self.options.disable_constraints,
                t("Transfer_DisableConstraints"),
            );
        });
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(p.danger));
        }
        ui.add_space(6.0);

        if !self.maps.is_empty() {
            ui.columns(2, |cols| {
                egui::ScrollArea::vertical()
                    .id_salt("transfer_tables")
                    .max_height(240.0)
                    .show(&mut cols[0], |ui| {
                        for (i, m) in self.maps.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                let name = &m.source.name;
                                let r = ui.add(egui::Checkbox::without_text(&mut m.include));
                                crate::widgets::accessible_name(&r, || {
                                    tf("Transfer_IncludeTable", &[name])
                                });
                                if ui.selectable_label(i == self.selected, name).clicked() {
                                    self.selected = i;
                                }
                                ui.label("→");
                                let r = ui.add(
                                    egui::TextEdit::singleline(&mut m.target_name)
                                        .desired_width(140.0),
                                );
                                crate::widgets::accessible_name(&r, || {
                                    tf("Transfer_TargetNameOf", &[name])
                                });
                            });
                        }
                    });
                if let Some(m) = self.maps.get_mut(self.selected) {
                    egui::ScrollArea::vertical()
                        .id_salt("transfer_columns")
                        .max_height(240.0)
                        .show(&mut cols[1], |ui| {
                            egui::Grid::new("transfer_cols")
                                .num_columns(4)
                                .striped(true)
                                .show(ui, |ui| {
                                    for c in &mut m.columns {
                                        let name = &c.source;
                                        let r =
                                            ui.add(egui::Checkbox::without_text(&mut c.include));
                                        crate::widgets::accessible_name(&r, || {
                                            tf("Transfer_IncludeColumn", &[name])
                                        });
                                        ui.label(name);
                                        let r = ui.add(
                                            egui::TextEdit::singleline(&mut c.target)
                                                .desired_width(110.0),
                                        );
                                        crate::widgets::accessible_name(&r, || {
                                            tf("Transfer_TargetNameOf", &[name])
                                        });
                                        let r = ui.add(
                                            egui::TextEdit::singleline(&mut c.target_type)
                                                .desired_width(120.0),
                                        );
                                        crate::widgets::accessible_name(&r, || {
                                            tf("Transfer_TargetTypeOf", &[name])
                                        });
                                        ui.end_row();
                                    }
                                });
                        });
                }
            });
            if let (Some(target), Some(m)) = (&target, self.maps.get(self.selected)) {
                let mode = self.options.mode;
                let stale = self
                    .ddl
                    .as_ref()
                    .is_none_or(|d| d.target != target.id() || d.mode != mode || d.map != *m);
                if stale {
                    self.ddl = Some(DdlPreview {
                        target: target.id(),
                        mode,
                        map: m.clone(),
                        text: db_copy::prepare_statements(target, m, mode).join(";\n"),
                    });
                }
                let ddl = self.ddl.as_ref().map_or("", |d| d.text.as_str());
                if !ddl.is_empty() {
                    let mut shown: &str = ddl;
                    crate::widgets::name_field(
                        ui.add(
                            egui::TextEdit::multiline(&mut shown)
                                .code_editor()
                                .desired_rows(3)
                                .desired_width(f32::INFINITY),
                        ),
                        t("A11y_Preview"),
                    );
                }
            }
        } else if self.loading.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Metadata_Loading"));
            });
        }

        RunLog::show_shared(&self.log, ui, "transfer_log", 140.0);
        if self.running.is_some() {
            widgets::indeterminate_bar(ui, ui.available_width(), 4.0);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        if let Some(d) = &self.done {
            match d {
                Ok(n) => ui.label(RichText::new(tf("Transfer_Done", &[n])).color(p.success)),
                Err(e) => ui.label(RichText::new(e).color(p.danger)),
            };
        }
        // The one gate of every operation: the target's rules refuse the copy or ask for it.
        if self.acknowledged_for != self.target {
            self.acknowledged_for = self.target;
            self.acknowledged = false;
        }
        let gate = target
            .as_ref()
            .map(|s| safety::gate(state, s.descriptor(), self.operation()))
            .unwrap_or_default();
        let refusal = target.as_ref().and_then(|s| {
            gate.refusal_text(s.descriptor())
                .or_else(|| self.writes_into_source(s))
        });
        if let Some(reason) = &refusal {
            ui.label(RichText::new(reason).color(p.warning));
        } else if gate.confirm
            && let Some(s) = &target
        {
            ui.checkbox(
                &mut self.acknowledged,
                safety::acknowledgement(s.descriptor()),
            );
        }
        ui.add_space(8.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let ready = target.is_some()
                    && self.maps.iter().any(|m| m.include)
                    && !busy
                    && refusal.is_none()
                    && (!gate.confirm || self.acknowledged);
                if ui
                    .add(
                        AccentButton::new(t("Admin_Run"))
                            .icon(icons::PLAY)
                            .enabled(ready),
                    )
                    .clicked()
                    && let Some(target) = target.clone()
                {
                    self.start(state, target);
                }
                if self.running.is_some() {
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
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogosql_abstractions::{MetadataNodeKind, TableDefinition};

    use super::super::test_support::sqlite;

    #[test]
    fn a_copy_into_the_source_table_itself_is_refused_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (source, other) = (sqlite(dir.path(), "a"), sqlite(dir.path(), "b"));
        let node = MetadataNode::new("t", "t", MetadataNodeKind::Table);
        let definition = TableDefinition {
            name: "t".into(),
            ..TableDefinition::default()
        };
        let mut dialog = TransferData::new(source.clone(), vec![node.clone()]);
        dialog.maps = vec![db_copy::plan_table(
            &node,
            definition,
            Engine::Sqlite,
            Engine::Sqlite,
            None,
        )];
        assert!(dialog.writes_into_source(&source).is_some());
        assert!(dialog.writes_into_source(&other).is_none());
        // Renamed, the same connection is a real copy.
        dialog.maps[0].target_name = "t_copy".into();
        assert!(dialog.writes_into_source(&source).is_none());
        // Left out, the table no longer counts.
        dialog.maps[0].target_name = "t".into();
        dialog.maps[0].include = false;
        assert!(dialog.writes_into_source(&source).is_none());
    }
}
