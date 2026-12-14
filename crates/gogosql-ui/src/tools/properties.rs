//! The Properties tool: what the catalogue says about the selected object — its
//! properties, its detail tables (columns, indexes, foreign keys…) and its definition script.

use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::t;
use crate::icons;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, IconButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode, ObjectDetail,
};
use gogosql_data::Session;
use std::sync::Arc;

/// Which tab of the panel is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    General,
    Statistics,
    Dependencies,
    Ddl,
    References,
}

/// A small grid read from the engine: column names and rows as text.
type Grid = (Vec<String>, Vec<Vec<String>>);

/// The foreign keys around a table, each `(constraint, columns, other table, other columns)`.
#[derive(Default)]
struct References {
    outgoing: Vec<[String; 4]>,
    incoming: Vec<[String; 4]>,
    /// The schema held more tables than were searched for incoming keys.
    truncated: bool,
}

/// How many tables of the schema are searched for keys pointing at the table.
const REFERENCES_SCAN: usize = 500;

/// Whether foreign key `f` of a table in schema `from_schema` points at table `name` of schema
/// `schema`: the name matches and so does the schema (a key naming none stays in its own).
fn points_at(
    f: &gogosql_abstractions::ForeignKeyDefinition,
    from_schema: Option<&str>,
    schema: Option<&str>,
    name: &str,
) -> bool {
    let target_schema = f.referenced_schema.as_deref().or(from_schema);
    f.referenced_table.eq_ignore_ascii_case(name)
        && match (target_schema, schema) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        }
}

#[derive(Default)]
pub struct PropertiesTool {
    /// The object shown, shared so a frame takes it without cloning the node.
    target: Option<Arc<(Arc<Session>, MetadataNode)>>,
    loading: Option<Pending<Option<ObjectDetail>>>,
    detail: Option<ObjectDetail>,
    failed: bool,
    tab: Tab,
    statistics: Option<Pending<Grid>>,
    statistics_grid: Option<Result<Grid, String>>,
    dependencies: Option<Pending<Grid>>,
    dependencies_grid: Option<Result<Grid, String>>,
    ddl: Option<Pending<String>>,
    ddl_text: Option<Result<String, String>>,
    references: Option<Pending<References>>,
    references_found: Option<Result<References, String>>,
}

fn run_grid(session: &Session, sql: &str) -> gogosql_abstractions::GgsResult<Grid> {
    let (columns, rows) = session.with_connection(|c| c.query(sql, &[]))?;
    Ok((
        columns.into_iter().map(|c| c.name).collect(),
        rows.into_iter()
            .map(|r| {
                r.into_iter()
                    .map(|v| v.to_invariant_string().unwrap_or_else(|| "NULL".into()))
                    .collect()
            })
            .collect(),
    ))
}

fn show_grid(ui: &mut Ui, id: &str, grid: &Grid) {
    let p = Palette::of(ui.ctx());
    if grid.1.is_empty() {
        ui.label(RichText::new(t("Detail_None")).color(p.ink_muted));
        return;
    }
    egui::Grid::new(id)
        .num_columns(grid.0.len())
        .spacing([16.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            for c in &grid.0 {
                ui.label(RichText::new(c).family(theme::semibold_family()).size(12.5));
            }
            ui.end_row();
            for row in &grid.1 {
                for cell in row {
                    ui.add(egui::Label::new(RichText::new(cell).size(12.5)).selectable(true));
                }
                ui.end_row();
            }
        });
}

impl PropertiesTool {
    /// Shows the detail of a node, read in the background.
    pub fn show_node(&mut self, state: &AppState, session: Arc<Session>, node: MetadataNode) {
        if self
            .target
            .as_ref()
            .is_some_and(|t| t.0.id() == session.id() && t.1.id == node.id)
            && self.loading.is_some()
        {
            return;
        }
        if let Some(pending) = self.loading.take() {
            pending.cancel();
        }
        let worker = session.clone();
        let target = node.clone();
        let descriptor = BackgroundTaskDescriptor::new("Detail_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(session.id().to_string());
        self.loading = Some(state.spawn(descriptor, move |_, _| worker.detail(&target)));
        self.target = Some(Arc::new((session, node)));
        self.detail = None;
        self.failed = false;
        for p in [self.statistics.take(), self.dependencies.take()]
            .into_iter()
            .flatten()
        {
            p.cancel();
        }
        if let Some(p) = self.ddl.take() {
            p.cancel();
        }
        if let Some(p) = self.references.take() {
            p.cancel();
        }
        self.statistics_grid = None;
        self.dependencies_grid = None;
        self.ddl_text = None;
        self.references_found = None;
    }

    /// Starts reading what the current tab shows, once.
    fn load_tab(&mut self, state: &AppState, session: &Arc<Session>, node: &MetadataNode) {
        let descriptor = || {
            BackgroundTaskDescriptor::new("Detail_Loading")
                .category(BackgroundTaskCategory::Metadata)
                .owner(session.id().to_string())
        };
        let admin = session.provider().admin();
        let dialect = session.dialect();
        match self.tab {
            Tab::General => {}
            Tab::Statistics if self.statistics.is_none() && self.statistics_grid.is_none() => {
                match admin.table_statistics_query(dialect.as_ref(), node) {
                    Some(sql) => {
                        let s = session.clone();
                        self.statistics =
                            Some(state.spawn(descriptor(), move |_, _| run_grid(&s, &sql)));
                    }
                    None => self.statistics_grid = Some(Err(t("Admin_NotSupported").to_string())),
                }
            }
            Tab::Dependencies
                if self.dependencies.is_none() && self.dependencies_grid.is_none() =>
            {
                match admin.dependencies_query(dialect.as_ref(), node) {
                    Some(sql) => {
                        let s = session.clone();
                        self.dependencies =
                            Some(state.spawn(descriptor(), move |_, _| run_grid(&s, &sql)));
                    }
                    None => self.dependencies_grid = Some(Err(t("Admin_NotSupported").to_string())),
                }
            }
            Tab::Ddl if self.ddl.is_none() && self.ddl_text.is_none() => {
                let (s, n) = (session.clone(), node.clone());
                self.ddl = Some(state.spawn(descriptor(), move |_, _| {
                    let create = s
                        .script(&n, gogosql_abstractions::ScriptKind::Create)?
                        .unwrap_or_default();
                    let drop = s.script(&n, gogosql_abstractions::ScriptKind::Drop)?;
                    Ok(gogosql_data::admin::ddl_with_commented_drop(
                        drop.as_deref(),
                        &create,
                    ))
                }));
            }
            Tab::References if self.references.is_none() && self.references_found.is_none() => {
                let (s, n) = (session.clone(), node.clone());
                self.references = Some(state.spawn(descriptor(), move |_, cancel| {
                    let own = s.table_definition(&n)?.unwrap_or_default();
                    let pairs = |a: &[String]| a.join(", ");
                    let outgoing = own
                        .foreign_keys
                        .iter()
                        .map(|f| {
                            [
                                f.name.clone(),
                                pairs(&f.columns),
                                f.referenced_table.clone(),
                                pairs(&f.referenced_columns),
                            ]
                        })
                        .collect();
                    // Incoming keys: every table of the same schema that points at this one.
                    let container = n.schema_name.clone().unwrap_or_default();
                    let mut incoming = Vec::new();
                    let mut truncated = false;
                    if let Some(root) =
                        crate::admin::schema_compare::find_container(&s, &container)?
                    {
                        let tables =
                            crate::admin::explorer_menu::collect_tables(&s, &root, cancel)?;
                        truncated = tables.len() > REFERENCES_SCAN;
                        for other in tables.iter().take(REFERENCES_SCAN) {
                            // Dropping the pending (panel closed, other object) stops the loop.
                            cancel.check()?;
                            let Some(def) = s.table_definition(other)? else {
                                continue;
                            };
                            for f in &def.foreign_keys {
                                if points_at(
                                    f,
                                    def.schema_name.as_deref().or(other.schema_name.as_deref()),
                                    n.schema_name.as_deref(),
                                    &n.name,
                                ) {
                                    incoming.push([
                                        f.name.clone(),
                                        pairs(&f.referenced_columns),
                                        def.name.clone(),
                                        pairs(&f.columns),
                                    ]);
                                }
                            }
                        }
                    }
                    Ok(References {
                        outgoing,
                        incoming,
                        truncated,
                    })
                }));
            }
            _ => {}
        }
    }

    fn poll_tabs(&mut self) {
        let finish = |p: &mut Option<Pending<Grid>>, out: &mut Option<Result<Grid, String>>| {
            if let Some(r) = p.as_ref().and_then(|x| x.poll()) {
                *p = None;
                *out = Some(r.map_err(|e| crate::results::file_io::error_text(&e)));
            }
        };
        finish(&mut self.statistics, &mut self.statistics_grid);
        finish(&mut self.dependencies, &mut self.dependencies_grid);
        if let Some(r) = self.ddl.as_ref().and_then(|x| x.poll()) {
            self.ddl = None;
            self.ddl_text = Some(r.map_err(|e| crate::results::file_io::error_text(&e)));
        }
        if let Some(r) = self.references.as_ref().and_then(|x| x.poll()) {
            self.references = None;
            self.references_found = Some(r.map_err(|e| crate::results::file_io::error_text(&e)));
        }
    }

    /// The tab other than General; true when it drew something.
    fn tab_ui(
        &self,
        ui: &mut Ui,
        state: &mut AppState,
        session: &Arc<Session>,
        node: &MetadataNode,
    ) {
        let p = Palette::of(ui.ctx());
        let busy = self.statistics.is_some()
            || self.dependencies.is_some()
            || self.ddl.is_some()
            || self.references.is_some();
        if busy {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let error = |ui: &mut Ui, e: &str| {
            ui.label(RichText::new(e).color(p.danger));
        };
        match self.tab {
            Tab::General => {}
            Tab::Statistics | Tab::Dependencies => {
                let found = if self.tab == Tab::Statistics {
                    &self.statistics_grid
                } else {
                    &self.dependencies_grid
                };
                match found {
                    None => {
                        ui.spinner();
                    }
                    Some(Err(e)) => error(ui, e),
                    Some(Ok(grid)) => show_grid(ui, "properties_tab_grid", grid),
                }
            }
            Tab::Ddl => match &self.ddl_text {
                None => {
                    ui.spinner();
                }
                Some(Err(e)) => error(ui, e),
                Some(Ok(sql)) => {
                    ui.horizontal(|ui| {
                        if ui
                            .add(IconButton::new(icons::COPY, t("Menu_Edit_Copy")))
                            .clicked()
                        {
                            ui.ctx().copy_text(sql.clone());
                        }
                        if ui
                            .add(IconButton::new(
                                icons::OPEN_EXTERNAL,
                                t("Query_OpenInEditor"),
                            ))
                            .clicked()
                        {
                            state.send(AppCommand::NewQuery(EditorRequest {
                                session: Some(session.clone()),
                                sql: Some(sql.clone()),
                                title: Some(crate::i18n::tf("Editor_ScriptTitle", &[&node.name])),
                                ..Default::default()
                            }));
                        }
                    });
                    ui.add(
                        egui::Label::new(RichText::new(sql).monospace().size(12.5))
                            .selectable(true),
                    );
                }
            },
            Tab::References => match &self.references_found {
                None => {
                    ui.spinner();
                }
                Some(Err(e)) => error(ui, e),
                Some(Ok(found)) => {
                    references_graph(ui, &node.name, &found.outgoing, &found.incoming);
                    if found.truncated {
                        ui.label(
                            RichText::new(crate::i18n::tf(
                                "Props_ReferencesTruncated",
                                &[&REFERENCES_SCAN],
                            ))
                            .color(p.ink_muted),
                        );
                    }
                }
            },
        }
    }

    pub fn forget(&mut self, session_id: uuid::Uuid) {
        if self.target.as_ref().is_some_and(|t| t.0.id() == session_id) {
            *self = Self::default();
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if let Some(pending) = &self.loading
            && let Some(outcome) = pending.poll()
        {
            self.loading = None;
            match outcome {
                Ok(detail) => self.detail = detail,
                Err(error) => self.failed = !error.is_cancelled(),
            }
        }
        let Some(target) = self.target.clone() else {
            widgets::placeholder(ui, t("Panel_Properties_Empty"));
            return;
        };
        let (session, node) = (&target.0, &target.1);
        if self.loading.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.spinner();
                ui.label(RichText::new(t("Detail_Loading")).color(p.ink_muted));
            });
            return;
        }
        self.poll_tabs();
        const RELATION_TABS: &[(Tab, &str)] = &[
            (Tab::General, "Props_Tab_General"),
            (Tab::Statistics, "Props_Tab_Statistics"),
            (Tab::Dependencies, "Props_Tab_Dependencies"),
            (Tab::Ddl, "Props_Tab_Ddl"),
            (Tab::References, "Props_Tab_References"),
        ];
        const OBJECT_TABS: &[(Tab, &str)] = &[
            (Tab::General, "Props_Tab_General"),
            (Tab::Ddl, "Props_Tab_Ddl"),
        ];
        let tabs = if node.is_relation() {
            RELATION_TABS
        } else {
            OBJECT_TABS
        };
        if !tabs.iter().any(|(tab, _)| *tab == self.tab) {
            self.tab = Tab::General;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add_space(8.0);
            for (tab, key) in tabs {
                if ui.selectable_label(self.tab == *tab, t(key)).clicked() {
                    self.tab = *tab;
                }
            }
        });
        if self.tab != Tab::General {
            self.load_tab(state, session, node);
            egui::ScrollArea::both()
                .id_salt("properties_tab")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| self.tab_ui(ui, state, session, node));
                });
            return;
        }
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(super::explorer::kind_icon(node.kind))
                                    .size(20.0)
                                    .color(p.accent),
                            );
                            ui.label(
                                RichText::new(super::explorer::node_caption(node))
                                    .font(crate::theme::font::title()),
                            );
                            if let Some(schema) = &node.schema_name {
                                widgets::soft_badge(ui, schema, p.ink_muted);
                            }
                        });
                        ui.add_space(8.0);
                        if self.failed {
                            ui.label(
                                RichText::new(format!(
                                    "{}  {}",
                                    icons::ERROR,
                                    t("Error_MetadataLoadFailed")
                                ))
                                .color(p.danger),
                            );
                            return;
                        }
                        let Some(detail) = &self.detail else {
                            ui.label(RichText::new(t("Detail_None")).color(p.ink_muted));
                            return;
                        };
                        if !detail.properties.is_empty() {
                            widgets::card_frame(p).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                egui::Grid::new("properties_grid")
                                    .num_columns(2)
                                    .spacing([18.0, 6.0])
                                    .striped(true)
                                    .show(ui, |ui| {
                                        for property in &detail.properties {
                                            ui.label(
                                                RichText::new(t(&property.name_key))
                                                    .color(p.ink_muted),
                                            );
                                            ui.add(
                                                egui::Label::new(&property.value).selectable(true),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                            ui.add_space(10.0);
                        }
                        for (i, table) in detail.tables.iter().enumerate() {
                            widgets::section_header(ui, t(&table.title_key));
                            ui.add_space(4.0);
                            widgets::card_frame(p)
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    egui::Grid::new(("detail_table", i))
                                        .num_columns(table.column_name_keys.len())
                                        .spacing([16.0, 4.0])
                                        .striped(true)
                                        .show(ui, |ui| {
                                            for key in &table.column_name_keys {
                                                ui.label(
                                                    RichText::new(t(key))
                                                        .family(theme::semibold_family())
                                                        .size(12.5),
                                                );
                                            }
                                            ui.end_row();
                                            for row in &table.rows {
                                                for cell in row {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(cell).size(12.5),
                                                        )
                                                        .selectable(true),
                                                    );
                                                }
                                                ui.end_row();
                                            }
                                        });
                                });
                            ui.add_space(10.0);
                        }
                        if let Some(source) = &detail.source {
                            ui.horizontal(|ui| {
                                widgets::section_header(ui, t("Detail_Source"));
                                if ui
                                    .add(IconButton::new(icons::COPY, t("Menu_Edit_Copy")))
                                    .clicked()
                                {
                                    ui.ctx().copy_text(source.clone());
                                }
                                if ui
                                    .add(IconButton::new(
                                        icons::OPEN_EXTERNAL,
                                        t("Query_OpenInEditor"),
                                    ))
                                    .clicked()
                                {
                                    state.send(AppCommand::NewQuery(EditorRequest {
                                        session: Some(session.clone()),
                                        sql: Some(source.clone()),
                                        title: Some(crate::i18n::tf(
                                            "Editor_ScriptTitle",
                                            &[&node.name],
                                        )),
                                        ..Default::default()
                                    }));
                                }
                            });
                            egui::Frame::new()
                                .fill(p.surface_raised)
                                .stroke(egui::Stroke::new(1.0, p.border))
                                .corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(source).monospace().size(12.5),
                                        )
                                        .selectable(true),
                                    );
                                });
                        }
                    });
            });
    }
}

/// The table in the middle, the tables it points at on the right, those pointing at it on the
/// left, one arrow per foreign key.
fn references_graph(ui: &mut Ui, table: &str, outgoing: &[[String; 4]], incoming: &[[String; 4]]) {
    let p = Palette::of(ui.ctx());
    let rows = outgoing.len().max(incoming.len()).max(1);
    let row_h = 34.0;
    let width = ui.available_width().max(420.0);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(width, rows as f32 * row_h + 20.0),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    let box_w = (width / 3.0 - 30.0).max(110.0);
    let centre = egui::Rect::from_center_size(rect.center(), egui::vec2(box_w, 30.0));
    let font = egui::FontId::proportional(12.0);
    let draw_box = |r: egui::Rect, text: &str, strong: bool| {
        painter.rect_filled(
            r,
            egui::CornerRadius::same(6),
            if strong {
                p.accent_soft
            } else {
                p.surface_raised
            },
        );
        painter.rect_stroke(
            r,
            egui::CornerRadius::same(6),
            egui::Stroke::new(1.0, p.border),
            egui::StrokeKind::Inside,
        );
        painter.text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            text,
            font.clone(),
            p.ink,
        );
    };
    let arrow = |from: egui::Pos2, to: egui::Pos2, label: &str| {
        painter.arrow(from, to - from, egui::Stroke::new(1.2, p.accent));
        painter.text(
            egui::pos2((from.x + to.x) / 2.0, (from.y + to.y) / 2.0 - 8.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(10.5),
            p.ink_muted,
        );
    };
    draw_box(centre, table, true);
    let y_of = |i: usize, n: usize| rect.center().y + (i as f32 - (n as f32 - 1.0) / 2.0) * row_h;
    for (i, fk) in outgoing.iter().enumerate() {
        let r = egui::Rect::from_center_size(
            egui::pos2(rect.right() - box_w / 2.0 - 4.0, y_of(i, outgoing.len())),
            egui::vec2(box_w, 26.0),
        );
        draw_box(r, &fk[2], false);
        arrow(
            centre.right_center(),
            r.left_center(),
            &format!("{} → {}", fk[1], fk[3]),
        );
    }
    for (i, fk) in incoming.iter().enumerate() {
        let r = egui::Rect::from_center_size(
            egui::pos2(rect.left() + box_w / 2.0 + 4.0, y_of(i, incoming.len())),
            egui::vec2(box_w, 26.0),
        );
        draw_box(r, &fk[2], false);
        arrow(
            r.right_center(),
            centre.left_center(),
            &format!("{} → {}", fk[3], fk[1]),
        );
    }
    if outgoing.is_empty() && incoming.is_empty() {
        ui.label(RichText::new(t("Props_NoReferences")).color(p.ink_muted));
    }
}

#[cfg(test)]
mod tests {
    use super::points_at;
    use gogosql_abstractions::ForeignKeyDefinition;

    fn fk(schema: Option<&str>, table: &str) -> ForeignKeyDefinition {
        ForeignKeyDefinition {
            referenced_schema: schema.map(str::to_string),
            referenced_table: table.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_incoming_key_must_name_the_tables_schema_too() {
        // A key to `other.t` does not point at `s.t`.
        assert!(!points_at(
            &fk(Some("other"), "t"),
            Some("s"),
            Some("s"),
            "t"
        ));
        assert!(points_at(&fk(Some("S"), "T"), Some("s"), Some("s"), "t"));
        // No schema named: the key stays in the referencing table's schema.
        assert!(points_at(&fk(None, "t"), Some("s"), Some("s"), "t"));
        assert!(!points_at(&fk(None, "t"), Some("x"), Some("s"), "t"));
        // Engines without schemas.
        assert!(points_at(&fk(None, "t"), None, None, "t"));
        assert!(!points_at(&fk(None, "u"), None, None, "t"));
    }
}
