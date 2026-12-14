//! The table designer's screen: a header with the table's name, Script and Apply; one tab per
//! part of the design (columns, keys and indexes, foreign keys, constraints, options), each a
//! list beside the selected item's form; and the collapsible Changes panel with the script.
//!
//! The lists are read-only rows with the item's change mark (a "new" badge, an accent bar for
//! a modified item, struck-through text and Undo for one marked for dropping); everything is
//! edited in the form beside them. Up and Down move through a list, Alt+Up and Alt+Down move a
//! column, Delete removes the selected item.

use super::{
    ColumnId, ColumnRef, DesignItem, DesignLabels, DesignerTab, IndexPart, ListLabels, Mark,
    TableDesign,
};
use crate::i18n::{t, tf};
use crate::icons;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton, IconButton};
use egui::{Align, Id, Key, Layout, Margin, RichText, Sense, Ui, Vec2};
use gogosql_abstractions::{ForeignKeyAction, ForeignKeyDeferral, IndexKind, InferredColumnType};
use gogosql_data::Session;
use gogosql_data::admin::TableOptionKind;
use gogosql_sql::Dialect;
use std::sync::Arc;

/// The table a foreign key points at: (schema, or "" for the default one; table).
pub type ReferencedTable = (String, String);

/// Below this width the form goes under its list instead of beside it.
const STACK_BELOW: f32 = 720.0;
/// The height of a list row.
const ROW_HEIGHT: f32 = 26.0;
/// The most referenced tables whose columns are kept.
const REFERENCED_KEPT: usize = 32;

/// What the engine offers the designer: its dialect, column types, the type of a new column and
/// its table options. Fixed for a session, so read once.
pub struct DesignerContext {
    dialect: Arc<dyn Dialect>,
    types: Vec<String>,
    text_type: String,
    option_kinds: Vec<TableOptionKind>,
}

impl DesignerContext {
    pub fn new(dialect: Arc<dyn Dialect>, option_kinds: Vec<TableOptionKind>) -> Self {
        let ddl = dialect.ddl();
        let types = ddl.column_types().iter().map(|s| s.to_string()).collect();
        let text_type = ddl.suggest_type_name(dialect.as_ref(), InferredColumnType::Text);
        Self {
            dialect,
            types,
            text_type,
            option_kinds,
        }
    }

    pub(super) fn of(session: &Session) -> Self {
        Self::new(
            session.dialect(),
            session.provider().admin().table_option_kinds(),
        )
    }
}

/// What the user asked for in a frame of the designer.
#[derive(Debug, Default, Clone, Copy)]
pub struct Outcome {
    /// The design changed (its script is already written again).
    pub changed: bool,
    pub apply: bool,
    pub open_script: bool,
}

/// The captions the fields of the selected column are named after ("Type, column id").
const FIELD_KEYS: [&str; 15] = [
    "Query_Grid_Column",
    "Designer_Type",
    "Designer_Length",
    "Designer_Precision",
    "Designer_Scale",
    "Designer_AllowNull",
    "Designer_PrimaryKey",
    "Designer_Default",
    "Designer_Computed",
    "Designer_Stored",
    "Designer_AutoIncrement",
    "Designer_Seed",
    "Designer_Step",
    "Designer_Comment",
    "Designer_Collation",
];

/// The accessible names of the selected column's fields, built when the column's name (or the
/// language) changes rather than every frame.
#[derive(Debug, Default)]
struct FieldNames {
    column: Option<String>,
    names: [String; FIELD_KEYS.len()],
}

impl FieldNames {
    fn sync(&mut self, name: &str) {
        if self.column.as_deref() != Some(name) {
            self.column = Some(name.to_string());
            self.names = FIELD_KEYS.map(|key| tf("Designer_ColumnField", &[&t(key), &name]));
        }
    }

    fn get(&self, key: &str) -> &str {
        let at = FIELD_KEYS.iter().position(|k| *k == key).unwrap_or(0);
        self.names[at].as_str()
    }
}

/// Which size a type takes in parentheses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeShape {
    Plain,
    /// `varchar(60)`
    Length,
    /// `float(24)`, `datetime2(3)`
    Precision,
    /// `decimal(10, 2)`
    PrecisionScale,
}

impl TypeShape {
    const LENGTH: &[&str] = &[
        "char",
        "character",
        "varchar",
        "character varying",
        "nchar",
        "nvarchar",
        "national char",
        "national character",
        "national character varying",
        "varchar2",
        "nvarchar2",
        "binary",
        "varbinary",
        "bit",
        "bit varying",
        "varbit",
        "raw",
    ];
    const PRECISION: &[&str] = &[
        "float",
        "datetime2",
        "datetimeoffset",
        "time",
        "timestamp",
        "timestamptz",
        "timetz",
    ];
    const PRECISION_SCALE: &[&str] = &["decimal", "numeric", "number", "dec"];

    fn of(base: &str) -> Self {
        let is = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(base.trim()));
        if is(Self::LENGTH) {
            Self::Length
        } else if is(Self::PRECISION) {
            Self::Precision
        } else if is(Self::PRECISION_SCALE) {
            Self::PrecisionScale
        } else {
            Self::Plain
        }
    }

    /// `type_name` as (base, first size, second size); a type that takes no size, or one
    /// written some other way (`timestamp(3) with time zone`), is all base.
    fn split(type_name: &str) -> (&str, &str, &str) {
        let text = type_name.trim();
        if let Some(open) = text.find('(')
            && text.ends_with(')')
        {
            let base = text[..open].trim();
            if Self::of(base) != Self::Plain {
                let args = &text[open + 1..text.len() - 1];
                let (a, b) = args.split_once(',').unwrap_or((args, ""));
                return (base, a.trim(), b.trim());
            }
        }
        (text, "", "")
    }

    fn compose(self, base: &str, a: &str, b: &str) -> String {
        let (base, a, b) = (base.trim(), a.trim(), b.trim());
        match self {
            Self::Plain => base.to_string(),
            _ if a.is_empty() => base.to_string(),
            Self::PrecisionScale if !b.is_empty() => format!("{base}({a}, {b})"),
            _ => format!("{base}({a})"),
        }
    }
}

/// The type of the selected column, split into the fields of the form. Parsed again only when
/// another column is selected or its type changes elsewhere.
#[derive(Debug, Default)]
struct TypeForm {
    column: Option<ColumnId>,
    /// The type name the fields were parsed from.
    source: String,
    base: String,
    size: String,
    scale: String,
}

impl TypeForm {
    fn sync(&mut self, id: ColumnId, type_name: &str) {
        if self.column != Some(id) || self.source != type_name {
            let (base, a, b) = TypeShape::split(type_name);
            self.column = Some(id);
            self.source = type_name.to_string();
            self.base = base.to_string();
            self.size = a.to_string();
            self.scale = b.to_string();
        }
    }
}

/// What a list reported for this frame.
enum RowEvent {
    Undo(usize),
    Delete(usize),
    Move(usize, usize),
}

/// A pane of a tab: the list or the form.
type Pane =
    fn(&mut DesignerView, &mut TableDesign, &DesignLabels, &DesignerContext, &mut Ui) -> bool;

/// The state of the designer's screen.
pub struct DesignerView {
    id: super::DocumentId,
    pub tab: DesignerTab,
    /// The selected item of each list tab.
    selected: [usize; 4],
    /// The row to focus next frame (after a move or a key).
    focus_row: Option<usize>,
    /// The column row being dragged.
    drag: Option<usize>,
    fields: FieldNames,
    type_form: TypeForm,
    /// The title is being edited in place, and whether to focus it.
    editing_title: bool,
    title_focus: bool,
    /// The Rename dialog's schema and name.
    rename: Option<(String, String)>,
    changes_open: bool,
    /// The highlighted script, laid out once per script revision, theme and wrap width.
    script_galley: Option<((u64, bool, u32), Arc<egui::Galley>)>,
    /// The columns of referenced tables, `None` while being read; bounded.
    referenced: Vec<(ReferencedTable, Option<Arc<Vec<String>>>)>,
    /// A referenced table whose columns the document should read.
    wanted: Option<ReferencedTable>,
    /// The engine's collations, offered by the Collation field once the document has read
    /// them (shared with the session's cache).
    collations: Arc<Vec<String>>,
    /// The collations the field lists for what is typed in it, and that text: SQL Server
    /// knows thousands, so the list is filtered once per edit rather than drawn whole.
    collation_choices: (Option<String>, Arc<Vec<String>>),
}

impl DesignerView {
    pub fn new(id: super::DocumentId, tab: DesignerTab) -> Self {
        Self {
            id,
            tab,
            selected: [0; 4],
            focus_row: None,
            drag: None,
            fields: FieldNames::default(),
            type_form: TypeForm::default(),
            editing_title: false,
            title_focus: false,
            rename: None,
            changes_open: true,
            script_galley: None,
            referenced: Vec::new(),
            wanted: None,
            collations: Arc::default(),
            collation_choices: (None, Arc::default()),
        }
    }

    /// The engine's collations, read in the background.
    pub fn set_collations(&mut self, collations: Arc<Vec<String>>) {
        self.collations = collations;
        self.collation_choices.0 = None;
    }

    /// At most this many collations are listed under the field; typing narrows them.
    const COLLATION_CHOICES: usize = 200;

    /// The collations listed for `typed`: those containing it (case ignored), built again
    /// only when the text or the list changes.
    fn collation_choices(&mut self, typed: &str) -> Arc<Vec<String>> {
        let typed = typed.trim();
        if self.collation_choices.0.as_deref() != Some(typed) {
            let needle = typed.to_lowercase();
            // A name picked from the list shows the whole list again, not only itself.
            let exact = self.collations.iter().any(|c| c == typed);
            self.collation_choices.1 = Arc::new(
                self.collations
                    .iter()
                    .filter(|c| exact || c.to_lowercase().contains(&needle))
                    .take(Self::COLLATION_CHOICES)
                    .cloned()
                    .collect(),
            );
            self.collation_choices.0 = Some(typed.to_string());
        }
        self.collation_choices.1.clone()
    }

    /// The names built in the user's language are built again.
    pub fn relocalize(&mut self) {
        self.fields = FieldNames::default();
    }

    /// Selects item `index` of the list of `tab` (the primary key is item 0 of Keys).
    pub fn select(&mut self, tab: DesignerTab, index: usize) {
        self.tab = tab;
        if let Some(slot) = Self::slot_of(tab) {
            self.selected[slot] = index;
        }
    }

    /// The referenced table whose columns are wanted, once.
    pub fn take_wanted_referenced(&mut self) -> Option<ReferencedTable> {
        self.wanted.take()
    }

    /// The columns of `table`, read in the background.
    pub fn set_referenced_columns(&mut self, table: ReferencedTable, columns: Vec<String>) {
        let columns = Some(Arc::new(columns));
        match self.referenced.iter_mut().find(|(t, _)| *t == table) {
            Some(entry) => entry.1 = columns,
            None => self.referenced.push((table, columns)),
        }
    }

    /// Forgets a read that was cancelled, so it is asked for again when needed.
    pub fn forget_referenced(&mut self, table: &ReferencedTable) {
        self.referenced.retain(|(t, c)| t != table || c.is_some());
    }

    /// The columns of `schema.table` when read; asks for them (once) when `ask`.
    fn referenced_columns(
        &mut self,
        schema: &str,
        table: &str,
        ask: bool,
    ) -> Option<Arc<Vec<String>>> {
        if let Some((_, columns)) = self
            .referenced
            .iter()
            .find(|((s, t), _)| s == schema && t == table)
        {
            return columns.clone();
        }
        if ask && !table.is_empty() {
            if self.referenced.len() >= REFERENCED_KEPT {
                self.referenced.remove(0);
            }
            let key = (schema.to_string(), table.to_string());
            self.referenced.push((key.clone(), None));
            self.wanted = Some(key);
        }
        None
    }

    fn slot_of(tab: DesignerTab) -> Option<usize> {
        match tab {
            DesignerTab::Columns => Some(0),
            DesignerTab::Keys => Some(1),
            DesignerTab::ForeignKeys => Some(2),
            DesignerTab::Constraints => Some(3),
            DesignerTab::Options => None,
        }
    }

    fn slot(&self) -> usize {
        Self::slot_of(self.tab).unwrap_or(0)
    }

    /// Keeps the selection of the current list inside its `count` items.
    fn clamp(&mut self, count: usize) -> usize {
        let slot = self.slot();
        if self.selected[slot] >= count {
            self.selected[slot] = count.saturating_sub(1);
        }
        self.selected[slot]
    }

    /// Draws the whole designer over `design`; an edit writes the script again.
    pub fn show(
        &mut self,
        design: &mut TableDesign,
        context: &DesignerContext,
        ui: &mut Ui,
        applying: bool,
        message: Option<&str>,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        let labels = design.take_labels();
        // Every id below comes from this scope, so two designers docked side by side never
        // share popups, panels or scroll state.
        ui.push_id(self.id, |ui| {
            self.header(design, &labels, ui, applying, &mut outcome);
            self.tabs(ui);
            self.changes_panel(design, &labels, context, ui, message);
            // A scope of its own, so the ids of the fields keep still when the Changes panel
            // comes and goes (a field being typed in keeps its focus).
            let tab = self.tab;
            let body = egui::UiBuilder::new().scope_id(Id::unique(("designer_body", self.id, tab)));
            outcome.changed |= ui
                .scope_builder(body, |ui| match tab {
                    DesignerTab::Columns => self.split(
                        design,
                        &labels,
                        context,
                        ui,
                        Self::columns_list,
                        Self::column_form,
                    ),
                    DesignerTab::Keys => self.split(
                        design,
                        &labels,
                        context,
                        ui,
                        Self::keys_list,
                        Self::key_form,
                    ),
                    DesignerTab::ForeignKeys => self.split(
                        design,
                        &labels,
                        context,
                        ui,
                        Self::foreign_keys_list,
                        Self::foreign_key_form,
                    ),
                    DesignerTab::Constraints => self.split(
                        design,
                        &labels,
                        context,
                        ui,
                        Self::constraints_list,
                        Self::constraint_form,
                    ),
                    DesignerTab::Options => Self::options(design, context, ui),
                })
                .inner;
            outcome.changed |= self.rename_dialog(design, ui);
        });
        design.put_labels(labels);
        if outcome.changed {
            design.edited = true;
            design.sync_key_order();
            design.refresh(context.dialect.as_ref());
        }
        outcome
    }

    /// The title (edited in place on a click), Rename…, Script and Apply.
    fn header(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        ui: &mut Ui,
        applying: bool,
        outcome: &mut Outcome,
    ) {
        widgets::toolbar(ui, |ui| {
            ui.add_space(4.0);
            if design.table_name.trim().is_empty() && self.rename.is_none() {
                self.editing_title = true;
            }
            if self.editing_title {
                let r = widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut design.table_name)
                            .hint_text(t("Designer_NewTable"))
                            .font(egui::TextStyle::Heading)
                            .desired_width(260.0),
                    ),
                    t("Designer_TableName"),
                );
                if std::mem::take(&mut self.title_focus) {
                    r.request_focus();
                }
                outcome.changed |= r.changed();
                if r.lost_focus() && !design.table_name.trim().is_empty() {
                    self.editing_title = false;
                }
            } else {
                let r = ui
                    .add(
                        egui::Button::new(
                            RichText::new(&labels.title).font(crate::theme::font::title()),
                        )
                        .frame(false),
                    )
                    .on_hover_text(&labels.rename);
                let r = widgets::name_field(r, &labels.rename);
                if r.clicked() {
                    self.editing_title = true;
                    self.title_focus = true;
                }
            }
            if widgets::button(ui, Some(icons::EDIT), t("Designer_Rename")).clicked() {
                self.editing_title = false;
                self.rename = Some((design.schema_name.clone(), design.table_name.clone()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Never twice at once; never with nothing to run.
                let blocked = if applying {
                    Some(t("Designer_ApplyOpen"))
                } else if design.script.trim().is_empty() {
                    Some(t("Designer_NothingToScript"))
                } else {
                    None
                };
                if ui
                    .add(
                        AccentButton::new(&labels.apply)
                            .icon(icons::PLAY)
                            .enabled(blocked.is_none()),
                    )
                    .on_disabled_hover_text(blocked.unwrap_or_default())
                    .clicked()
                {
                    outcome.apply = true;
                }
                if widgets::button(ui, Some(icons::SQL_FILE), t("Designer_ScriptButton"))
                    .on_hover_text(t("Designer_OpenScript"))
                    .clicked()
                {
                    outcome.open_script = true;
                }
            });
        });
    }

    /// The Rename dialog: the schema (of a table not created yet) and the name.
    fn rename_dialog(&mut self, design: &mut TableDesign, ui: &mut Ui) -> bool {
        let existing = design.is_existing();
        let Some((schema, name)) = &mut self.rename else {
            return false;
        };
        let mut done = None;
        let modal =
            egui::Modal::new(Id::unique(("designer_rename", self.id))).show(ui.ctx(), |ui| {
                ui.set_width(340.0);
                ui.label(RichText::new(t("Designer_Rename")).family(theme::semibold_family()));
                ui.add_space(6.0);
                widgets::field(ui, t("Designer_Schema"), None, |ui| {
                    widgets::name_field(
                        ui.add_enabled(
                            !existing,
                            egui::TextEdit::singleline(schema).desired_width(f32::INFINITY),
                        ),
                        t("Designer_Schema"),
                    );
                });
                let valid = !name.trim().is_empty();
                widgets::field(
                    ui,
                    t("Designer_NewName"),
                    (!valid).then(|| t("Validation_TableNameRequired")),
                    |ui| {
                        let r = widgets::name_field(
                            ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY)),
                            t("Designer_NewName"),
                        );
                        if valid && r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            done = Some(true);
                        }
                    },
                );
                ui.horizontal(|ui| {
                    if widgets::button_enabled(ui, valid, None, t("Common_Ok")).clicked() {
                        done = Some(true);
                    }
                    if ui.button(t("Common_Cancel")).clicked() {
                        done = Some(false);
                    }
                });
            });
        if modal.should_close() {
            done = done.or(Some(false));
        }
        let Some(ok) = done else { return false };
        let (schema, name) = self.rename.take().unwrap_or_default();
        if !ok || (design.schema_name == schema && design.table_name == name) {
            return false;
        }
        if !existing {
            design.schema_name = schema;
        }
        design.table_name = name;
        true
    }

    fn tabs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            for (tab, key) in [
                (DesignerTab::Columns, "Designer_Tab_Columns"),
                (DesignerTab::Keys, "Designer_Tab_Keys"),
                (DesignerTab::ForeignKeys, "Designer_ForeignKeys"),
                (DesignerTab::Constraints, "Designer_Tab_Constraints"),
                (DesignerTab::Options, "Designer_Tab_Options"),
            ] {
                if ui.selectable_label(self.tab == tab, t(key)).clicked() {
                    self.tab = tab;
                }
            }
        });
        widgets::hairline(ui);
    }

    /// The Changes panel: hidden while the design changes nothing, collapsible otherwise, with
    /// what the engine cannot do and the highlighted script.
    fn changes_panel(
        &mut self,
        design: &TableDesign,
        labels: &DesignLabels,
        context: &DesignerContext,
        ui: &mut Ui,
        message: Option<&str>,
    ) {
        let p = Palette::of(ui.ctx());
        if design.script.trim().is_empty() && design.limitations.is_empty() && message.is_none() {
            return;
        }
        let frame = egui::Frame::new()
            .fill(p.surface_raised)
            .inner_margin(Margin::symmetric(10, 6));
        let header = |ui: &mut Ui, open: &mut bool| {
            ui.horizontal(|ui| {
                let caret = if *open {
                    icons::CARET_DOWN
                } else {
                    icons::CARET_RIGHT
                };
                let r = ui.add(
                    egui::Button::new(
                        RichText::new(format!("{caret}  {}", labels.changes_caption))
                            .family(theme::semibold_family()),
                    )
                    .frame(false),
                );
                if r.clicked() {
                    *open = !*open;
                }
                if !design.limitations.is_empty() {
                    ui.label(RichText::new(icons::WARNING).color(p.warning))
                        .on_hover_text(t("Designer_Limitations"));
                }
                if let Some(message) = message {
                    ui.label(RichText::new(message).color(p.warning));
                }
            });
        };
        if !self.changes_open {
            egui::Panel::bottom(Id::unique(("designer_changes_bar", self.id)))
                .resizable(false)
                .frame(frame)
                .show(ui, |ui| header(ui, &mut self.changes_open));
            return;
        }
        let available = ui.available_height();
        let dialect = &context.dialect;
        egui::Panel::bottom(Id::unique(("designer_changes", self.id)))
            .resizable(true)
            .default_size(available * 0.3)
            .frame(frame)
            .show(ui, |ui| {
                header(ui, &mut self.changes_open);
                if !design.limitations.is_empty() {
                    egui::Frame::new()
                        .fill(p.warning_soft)
                        .corner_radius(6)
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(t("Designer_Limitations")).color(p.warning));
                            for limitation in &design.limitations {
                                ui.horizontal_top(|ui| {
                                    ui.label("•");
                                    ui.add(egui::Label::new(limitation.as_str()).wrap());
                                });
                            }
                        });
                }
                if design.script.trim().is_empty() {
                    return;
                }
                egui::ScrollArea::both()
                    .id_salt("designer_script_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Read-only: the script is generated from the design.
                        let mut script: &str = &design.script;
                        let galley_slot = &mut self.script_galley;
                        let revision = design.revision;
                        let response = ui.add(
                            egui::TextEdit::multiline(&mut script)
                                .code_editor()
                                .interactive(true)
                                .desired_width(f32::INFINITY)
                                .layouter(
                                    &mut |ui: &Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                                        let key =
                                            (revision, ui.visuals().dark_mode, wrap.to_bits());
                                        match galley_slot {
                                            Some((k, galley)) if *k == key => galley.clone(),
                                            _ => {
                                                let keywords =
                                                    crate::editor::highlight::Keywords::new(
                                                        dialect.keywords().iter().copied(),
                                                    );
                                                let mut job = crate::editor::highlight::layout_job(
                                                    text.as_str(),
                                                    &keywords,
                                                    None,
                                                    Palette::of(ui.ctx()),
                                                    egui::FontId::monospace(13.0),
                                                    &[],
                                                    None,
                                                );
                                                job.wrap.max_width = wrap;
                                                let galley = ui.fonts_mut(|f| f.layout_job(job));
                                                *galley_slot = Some((key, galley.clone()));
                                                galley
                                            }
                                        }
                                    },
                                ),
                        );
                        widgets::name_field(response, t("Designer_Script"));
                    });
            });
    }

    /// The list beside the form, or above it on a narrow window.
    fn split(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        context: &DesignerContext,
        ui: &mut Ui,
        list: Pane,
        form: Pane,
    ) -> bool {
        let mut changed = false;
        let width = ui.available_width();
        if width < STACK_BELOW {
            egui::ScrollArea::vertical()
                .id_salt(("designer_stacked", self.tab))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            changed |= list(self, design, labels, context, ui);
                            ui.add_space(8.0);
                            widgets::hairline(ui);
                            ui.add_space(8.0);
                            changed |= form(self, design, labels, context, ui);
                        });
                });
            return changed;
        }
        egui::Panel::left(Id::unique(("designer_list", self.id, self.tab)))
            .resizable(true)
            .default_size((width * 0.5).clamp(320.0, 620.0))
            .frame(egui::Frame::new().inner_margin(Margin::same(10)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("designer_list_scroll", self.tab))
                    .auto_shrink([false, false])
                    .show(ui, |ui| changed |= list(self, design, labels, context, ui));
            });
        egui::Frame::new()
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("designer_form_scroll", self.tab))
                    .auto_shrink([false, false])
                    .show(ui, |ui| changed |= form(self, design, labels, context, ui));
            });
        changed
    }

    /// The rows of a list, with their marks; `cells` draws row `i` (struck through when it is
    /// marked for dropping). Clicking or focusing a row selects it; Alt+Up and Alt+Down move a
    /// `movable` row, as dragging it does; Delete removes it.
    fn rows(
        &mut self,
        ui: &mut Ui,
        list: &ListLabels,
        count: usize,
        movable: bool,
        mut cells: impl FnMut(&mut Ui, usize, bool),
    ) -> Option<RowEvent> {
        let p = Palette::of(ui.ctx());
        let slot = self.slot();
        let pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
        let mut top = None;
        let mut event = None;
        for i in 0..count {
            let mark = list.mark(i);
            let deleted = mark == Mark::Deleted;
            let sense = if movable {
                Sense::click_and_drag()
            } else {
                Sense::click()
            };
            let selected = self.selected[slot] == i;
            let r =
                widgets::list_row_sensing(ui, selected, ROW_HEIGHT, sense, list.name(i), |ui| {
                    cells(ui, i, deleted);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if deleted
                            && ui
                                .add(IconButton::new(icons::UNDO, t("Designer_Undo")))
                                .clicked()
                        {
                            event = Some(RowEvent::Undo(i));
                        }
                        if mark == Mark::New {
                            widgets::soft_badge(ui, t("Designer_NewBadge"), p.success);
                        }
                    });
                });
            let top = *top.get_or_insert(r.rect.top());
            if mark == Mark::Modified {
                let bar = egui::Rect::from_min_size(r.rect.min, Vec2::new(3.0, r.rect.height()));
                ui.painter()
                    .rect_filled(bar, egui::CornerRadius::same(2), p.accent);
            }
            if self.focus_row == Some(i) {
                r.request_focus();
                self.focus_row = None;
            }
            if r.clicked() || r.drag_started() {
                self.selected[slot] = i;
                r.request_focus();
            }
            if r.gained_focus() {
                self.selected[slot] = i;
            }
            if movable && r.drag_started() {
                self.drag = Some(i);
            }
            if movable
                && r.drag_stopped()
                && let Some(from) = self.drag.take()
                && let Some(at) = ui.ctx().pointer_interact_pos()
            {
                let to = ((at.y - top) / pitch)
                    .floor()
                    .clamp(0.0, (count - 1) as f32) as usize;
                event = Some(RowEvent::Move(from, to));
            }
            if r.has_focus() {
                let (alt, up, down, delete) = ui.input(|i| {
                    (
                        i.modifiers.alt,
                        i.key_pressed(Key::ArrowUp),
                        i.key_pressed(Key::ArrowDown),
                        i.key_pressed(Key::Delete),
                    )
                });
                if movable && alt && up && i > 0 {
                    event = Some(RowEvent::Move(i, i - 1));
                } else if movable && alt && down && i + 1 < count {
                    event = Some(RowEvent::Move(i, i + 1));
                } else if delete {
                    event = Some(RowEvent::Delete(i));
                }
            }
        }
        // Where a dragged row would land.
        if let (Some(_), Some(top), Some(at)) = (self.drag, top, ui.ctx().pointer_interact_pos())
            && count > 0
        {
            let to = ((at.y - top) / pitch)
                .floor()
                .clamp(0.0, (count - 1) as f32);
            let y = top + to * pitch - ui.spacing().item_spacing.y / 2.0;
            let x = ui.min_rect().x_range();
            ui.painter().hline(x, y, egui::Stroke::new(2.0, p.accent));
        }
        if let Some(RowEvent::Move(_, to)) = &event {
            self.selected[slot] = *to;
            self.focus_row = Some(*to);
        }
        event
    }

    /// The form of an item marked for dropping: what will happen, and Undo.
    fn dropped_form(ui: &mut Ui) -> bool {
        widgets::hint(ui, t("Designer_DeletedItem"));
        ui.add_space(6.0);
        widgets::button(ui, Some(icons::UNDO), t("Designer_Undo")).clicked()
    }

    /// The form shown when the list is empty.
    fn nothing_selected(ui: &mut Ui) -> bool {
        widgets::hint(ui, t("Designer_SelectItem"));
        false
    }

    // ----- Columns -----

    fn columns_list(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let count = design.columns.len();
        self.clamp(count);
        let widths = [18.0, 150.0, 130.0, 60.0];
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            for (width, key) in widths.iter().zip([
                "",
                "Designer_Constraint_Name",
                "Designer_Type",
                "Designer_Nullable",
            ]) {
                cell(
                    ui,
                    *width,
                    RichText::new(t(key)).size(11.0).color(p.ink_muted),
                );
            }
            ui.label(
                RichText::new(t("Designer_Default"))
                    .size(11.0)
                    .color(p.ink_muted),
            );
        });
        let (yes, no) = (t("Common_Yes"), t("Common_No"));
        let columns = &design.columns;
        let event = self.rows(ui, &labels.columns, count, true, |ui, i, deleted| {
            let Some(c) = columns.get(i) else { return };
            let style = |text: &str| {
                let text = RichText::new(text);
                if deleted {
                    text.strikethrough().color(p.ink_muted)
                } else {
                    text
                }
            };
            let key = if c.is_primary_key { icons::KEY } else { "" };
            cell(ui, widths[0], RichText::new(key).color(p.warning));
            cell(ui, widths[1], style(c.name.trim()).strong());
            cell(ui, widths[2], style(c.type_name.trim()).monospace());
            let null = if c.is_nullable && !c.is_primary_key {
                yes
            } else {
                no
            };
            cell(ui, widths[3], style(null));
            cell(ui, 120.0, style(c.default_expression.trim()).monospace());
        });
        let mut changed = match event {
            Some(RowEvent::Undo(i)) => {
                design.undo_delete(DesignItem::Column(i));
                true
            }
            Some(RowEvent::Delete(i)) => {
                design.delete(DesignItem::Column(i));
                true
            }
            Some(RowEvent::Move(from, to)) => {
                design.move_column_to(from, to);
                true
            }
            None => false,
        };
        if count == 0 {
            widgets::hint(ui, t("Designer_NoColumns"));
        }
        ui.add_space(6.0);
        if widgets::button(ui, Some(icons::PLUS), t("Designer_AddColumn")).clicked() {
            self.selected[0] = design.add_column(context.text_type.clone());
            changed = true;
        }
        changed
    }

    fn column_form(
        &mut self,
        design: &mut TableDesign,
        _labels: &DesignLabels,
        context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let ddl = context.dialect.ddl();
        let index = self.selected[0];
        let count = design.columns.len();
        let Some(column) = design.columns.get_mut(index) else {
            return Self::nothing_selected(ui);
        };
        if column.deleted {
            if Self::dropped_form(ui) {
                design.undo_delete(DesignItem::Column(index));
                return true;
            }
            return false;
        }
        self.fields.sync(column.name.trim());
        let names = &self.fields;
        let mut changed = false;
        widgets::field(ui, t("Query_Grid_Column"), None, |ui| {
            changed |= widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut column.name).desired_width(260.0)),
                names.get("Query_Grid_Column"),
            )
            .changed();
        });

        // Type, with the sizes it takes.
        widgets::section_header(ui, t("Designer_Type"));
        let form = &mut self.type_form;
        form.sync(column.id, &column.type_name);
        let mut retype = false;
        form_grid(ui, "designer_type_form", |ui| {
            form_label(ui, t("Designer_Type"));
            if widgets::editable_combo(
                ui,
                ("designer_type", column.id),
                names.get("Designer_Type"),
                &mut form.base,
                &context.types,
                200.0,
            ) {
                retype = true;
            }
            ui.end_row();
            let sizes: &[(&str, bool)] = match TypeShape::of(&form.base) {
                TypeShape::Plain => &[],
                TypeShape::Length => &[("Designer_Length", false)],
                TypeShape::Precision => &[("Designer_Precision", false)],
                TypeShape::PrecisionScale => {
                    &[("Designer_Precision", false), ("Designer_Scale", true)]
                }
            };
            for (key, second) in sizes {
                form_label(ui, t(key));
                let value = if *second {
                    &mut form.scale
                } else {
                    &mut form.size
                };
                retype |= widgets::name_field(
                    ui.add(egui::TextEdit::singleline(value).desired_width(80.0)),
                    names.get(key),
                )
                .changed();
                ui.end_row();
            }
        });
        if retype {
            if form.base.contains('(') {
                // A type chosen with its size ("nvarchar(255)"): taken whole, split again.
                column.type_name = form.base.trim().to_string();
            } else {
                column.type_name =
                    TypeShape::of(&form.base).compose(&form.base, &form.size, &form.scale);
            }
            form.source.clone_from(&column.type_name);
            form.column = None;
            changed = true;
        }

        // Values.
        widgets::section_header(ui, t("Designer_Group_Values"));
        form_grid(ui, "designer_values_form", |ui| {
            form_label(ui, t("Designer_PrimaryKey"));
            changed |= widgets::name_checkbox(
                ui,
                &mut column.is_primary_key,
                names.get("Designer_PrimaryKey"),
            )
            .changed();
            ui.end_row();
            form_label(ui, t("Designer_AllowNull"));
            ui.add_enabled_ui(!column.is_primary_key, |ui| {
                changed |= widgets::name_checkbox(
                    ui,
                    &mut column.is_nullable,
                    names.get("Designer_AllowNull"),
                )
                .changed();
            });
            ui.end_row();
            form_label(ui, t("Designer_Default"));
            changed |= widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut column.default_expression)
                        .code_editor()
                        .desired_width(260.0),
                ),
                names.get("Designer_Default"),
            )
            .changed();
            ui.end_row();
            form_label(ui, t("Designer_Computed"));
            changed |= widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut column.computed_expression)
                        .code_editor()
                        .hint_text(t("Designer_ComputedHint"))
                        .desired_width(260.0),
                ),
                names.get("Designer_Computed"),
            )
            .changed();
            ui.end_row();
            if ddl.supports_computed_storage_choice()
                && !column.computed_expression.trim().is_empty()
            {
                form_label(ui, t("Designer_Stored"));
                changed |= widgets::name_checkbox(
                    ui,
                    &mut column.is_computed_stored,
                    names.get("Designer_Stored"),
                )
                .changed();
                ui.end_row();
            }
        });

        // Numbering, where the engine numbers columns.
        if ddl.supports_auto_increment() {
            widgets::section_header(ui, t("Designer_Group_Identity"));
            form_grid(ui, "designer_identity_form", |ui| {
                form_label(ui, t("Designer_AutoIncrement"));
                ui.horizontal(|ui| {
                    changed |= widgets::name_checkbox(
                        ui,
                        &mut column.is_auto_increment,
                        names.get("Designer_AutoIncrement"),
                    )
                    .changed();
                    if let Some(problem) = column.auto_increment_problem(ddl) {
                        ui.label(RichText::new(icons::WARNING).color(p.warning))
                            .on_hover_text(problem);
                    }
                });
                ui.end_row();
                if column.is_auto_increment && ddl.supports_identity_options() {
                    for (key, value) in [
                        ("Designer_Seed", &mut column.identity_seed),
                        ("Designer_Step", &mut column.identity_step),
                    ] {
                        form_label(ui, t(key));
                        changed |= widgets::name_field(
                            ui.add(egui::TextEdit::singleline(value).desired_width(100.0)),
                            names.get(key),
                        )
                        .changed();
                        ui.end_row();
                    }
                }
            });
        }

        widgets::section_header(ui, t("Designer_Group_Other"));
        let collations = if ddl.supports_column_collation() {
            self.collation_choices(&column.collation)
        } else {
            Arc::default()
        };
        let names = &self.fields;
        form_grid(ui, "designer_other_form", |ui| {
            // Only where a column has a collation of its own the catalogue reads back.
            if ddl.supports_column_collation() {
                form_label(ui, t("Designer_Collation"));
                // Disabled, with the reason, where this server refuses one (Oracle without
                // extended strings).
                let refused = ddl.column_collation_unavailable();
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(refused.is_none(), |ui| {
                        changed |= widgets::editable_combo(
                            ui,
                            ("designer_collation", column.id),
                            names.get("Designer_Collation"),
                            &mut column.collation,
                            &collations,
                            260.0,
                        );
                    });
                    if let Some(reason) = refused {
                        ui.label(RichText::new(icons::WARNING).color(p.warning));
                        ui.label(RichText::new(t(reason)).small().color(p.ink_muted));
                    }
                });
                ui.end_row();
            }
            form_label(ui, t("Designer_Comment"));
            changed |= widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut column.comment)
                        .desired_rows(2)
                        .desired_width(260.0),
                ),
                names.get("Designer_Comment"),
            )
            .changed();
            ui.end_row();
        });

        ui.add_space(8.0);
        let mut moved = None;
        let mut remove = false;
        ui.horizontal(|ui| {
            if ui
                .add(IconButton::new(icons::ARROW_UP, t("Designer_MoveUp")).enabled(index > 0))
                .clicked()
            {
                moved = Some(index - 1);
            }
            if ui
                .add(
                    IconButton::new(icons::ARROW_DOWN, t("Designer_MoveDown"))
                        .enabled(index + 1 < count),
                )
                .clicked()
            {
                moved = Some(index + 1);
            }
            remove =
                widgets::button(ui, Some(icons::DELETE), t("Designer_RemoveThisColumn")).clicked();
        });
        if let Some(to) = moved {
            design.move_column_to(index, to);
            self.selected[0] = to;
            changed = true;
        }
        if remove {
            design.delete(DesignItem::Column(index));
            changed = true;
        }
        changed
    }

    // ----- Keys and indexes -----

    fn keys_list(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        _context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let count = design.indexes.len() + 1;
        self.clamp(count);
        let event = self.rows(ui, &labels.keys, count, false, |ui, i, deleted| {
            let icon = if i == 0 { icons::KEY } else { icons::INDEX };
            cell(ui, 18.0, RichText::new(icon).color(p.ink_muted));
            let text = RichText::new(labels.keys.text(i));
            let text = if deleted {
                text.strikethrough().color(p.ink_muted)
            } else {
                text
            };
            ui.add(egui::Label::new(text).truncate());
        });
        let mut changed = match event {
            Some(RowEvent::Undo(i)) if i > 0 => {
                design.undo_delete(DesignItem::Index(i - 1));
                true
            }
            Some(RowEvent::Delete(i)) if i > 0 => {
                design.delete(DesignItem::Index(i - 1));
                true
            }
            _ => false,
        };
        if design.indexes.is_empty() {
            ui.add_space(6.0);
            widgets::hint(ui, t("Designer_NoIndexes"));
        }
        ui.add_space(6.0);
        if widgets::button(ui, Some(icons::PLUS), t("Designer_AddIndex")).clicked() {
            design.add_index();
            self.selected[1] = design.indexes.len();
            changed = true;
        }
        changed
    }

    fn key_form(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        _context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        match self.selected[1] {
            0 => Self::primary_key_form(design, ui),
            i => Self::index_form(design, labels, ui, i - 1),
        }
    }

    /// The primary key: its columns in key order, moved, removed and added here.
    fn primary_key_form(design: &mut TableDesign, ui: &mut Ui) -> bool {
        let p = Palette::of(ui.ctx());
        widgets::section_header(ui, t("Designer_PrimaryKey"));
        widgets::hint(ui, t("Designer_KeyOrderHint"));
        ui.add_space(4.0);
        let count = design.key_order.len();
        let mut moved = None;
        let mut removed = None;
        for (index, id) in design.key_order.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new((index + 1).to_string()).color(p.ink_muted));
                ui.label(RichText::new(icons::KEY).color(p.warning));
                ui.label(design.column_name(*id));
                if ui
                    .add(IconButton::new(icons::ARROW_UP, t("Designer_MoveUp")).enabled(index > 0))
                    .clicked()
                {
                    moved = Some((index, true));
                }
                if ui
                    .add(
                        IconButton::new(icons::ARROW_DOWN, t("Designer_MoveDown"))
                            .enabled(index + 1 < count),
                    )
                    .clicked()
                {
                    moved = Some((index, false));
                }
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Designer_RemoveColumn")))
                    .clicked()
                {
                    removed = Some(*id);
                }
            });
        }
        let mut added = None;
        let r = egui::ComboBox::from_id_salt("designer_key_add")
            .selected_text(format!("{}  {}", icons::PLUS, t("Designer_AddIndexColumn")))
            .show_ui(ui, |ui| {
                for c in design
                    .columns
                    .iter()
                    .filter(|c| !c.deleted && !c.is_primary_key && !c.name.trim().is_empty())
                {
                    if ui.selectable_label(false, c.name.trim()).clicked() {
                        added = Some(c.id);
                    }
                }
            });
        widgets::name_combo(&r.response, t("Designer_AddIndexColumn"));
        let mut changed = false;
        if let Some((index, up)) = moved {
            design.move_key(index, up);
            changed = true;
        }
        for (id, key) in removed
            .map(|i| (i, false))
            .into_iter()
            .chain(added.map(|i| (i, true)))
        {
            if let Some(c) = design.columns.iter_mut().find(|c| c.id == id) {
                c.is_primary_key = key;
                if key {
                    c.is_nullable = false;
                }
                changed = true;
            }
        }
        changed
    }

    fn index_form(
        design: &mut TableDesign,
        labels: &DesignLabels,
        ui: &mut Ui,
        index: usize,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let first = design.first_column();
        let Some(row) = design.indexes.get_mut(index) else {
            return Self::nothing_selected(ui);
        };
        if row.deleted {
            if Self::dropped_form(ui) {
                design.undo_delete(DesignItem::Index(index));
                return true;
            }
            return false;
        }
        // An index that cannot be written back is shown as read, with the reason; only
        // removing it stays possible.
        if let Some(reason) = &row.read_only_reason {
            ui.add(
                egui::Label::new(RichText::new(tf(reason, &[&row.name])).color(p.warning)).wrap(),
            );
            ui.add_space(4.0);
        }
        let locked = row.read_only_reason.is_some();
        let names = labels.names.clone();
        let label = move |c: &ColumnRef| DesignLabels::label(&names, c);
        let mut changed = false;
        form_grid(ui, "designer_index_form", |ui| {
            form_label(ui, t("Designer_IndexName"));
            changed |= widgets::name_field(
                ui.add_enabled(
                    !locked,
                    egui::TextEdit::singleline(&mut row.name).desired_width(240.0),
                ),
                t("Designer_IndexName"),
            )
            .changed();
            ui.end_row();
            form_label(ui, t("Designer_Constraint_Kind"));
            if row.kind == IndexKind::Plain {
                ui.add_enabled_ui(!locked, |ui| {
                    changed |= widgets::combo(
                        ui,
                        ("designer_index_kind", index),
                        t("Designer_Constraint_Kind"),
                        &mut row.is_unique,
                        &[false, true],
                        180.0,
                        |unique| {
                            t(if *unique {
                                "Designer_KindUnique"
                            } else {
                                "Designer_KindIndex"
                            })
                            .to_string()
                        },
                    );
                });
            } else {
                // FULLTEXT / SPATIAL: SQL keywords, kept as read.
                ui.label(RichText::new(row.kind.keyword()).strong());
            }
            ui.end_row();
        });
        widgets::section_header(ui, t("Designer_KeyColumns"));
        let order_name = t("Designer_SortOrder");
        let column_name = t("Detail_Column");
        let mut remove_part = None;
        let mut moved = None;
        let count = row.columns.len();
        for (pi, part) in row.columns.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!locked, |ui| {
                    match &part.expression {
                        Some(expression) => {
                            ui.label(RichText::new(format!("({expression})")).monospace());
                        }
                        None => {
                            changed |= widgets::combo(
                                ui,
                                ("ix_col", index, pi),
                                DesignLabels::part(&labels.index_parts, index, pi, 0, column_name),
                                &mut part.column,
                                &labels.choices,
                                180.0,
                                &label,
                            );
                        }
                    }
                    if let Some(length) = part.prefix_length {
                        ui.label(format!("({length})"));
                    }
                    changed |= widgets::combo(
                        ui,
                        ("ix_order", index, pi),
                        DesignLabels::part(&labels.index_parts, index, pi, 1, order_name),
                        &mut part.descending,
                        &[false, true],
                        70.0,
                        |d| if *d { "DESC" } else { "ASC" }.to_string(),
                    );
                    if ui
                        .add(IconButton::new(icons::ARROW_UP, t("Designer_MoveUp")).enabled(pi > 0))
                        .clicked()
                    {
                        moved = Some((pi, pi - 1));
                    }
                    if ui
                        .add(
                            IconButton::new(icons::ARROW_DOWN, t("Designer_MoveDown"))
                                .enabled(pi + 1 < count),
                        )
                        .clicked()
                    {
                        moved = Some((pi, pi + 1));
                    }
                    if ui
                        .add(IconButton::new(icons::CLOSE, t("Designer_RemoveColumn")))
                        .clicked()
                    {
                        remove_part = Some(pi);
                    }
                });
            });
        }
        // The order of an index is part of it: (a, b) and (b, a) serve different queries.
        if let Some((a, b)) = moved {
            row.columns.swap(a, b);
            changed = true;
        }
        if let Some(pi) = remove_part {
            row.columns.remove(pi);
            changed = true;
        }
        if !locked && widgets::button(ui, Some(icons::PLUS), t("Designer_AddIndexColumn")).clicked()
        {
            row.columns.push(IndexPart::column(first));
            changed = true;
        }
        if let Some(include) = labels.includes.get(index).filter(|i| !i.is_empty()) {
            ui.add_space(6.0);
            widgets::section_header(ui, t("Designer_Include"));
            ui.label(RichText::new(include).monospace());
        }
        ui.add_space(10.0);
        if widgets::button(ui, Some(icons::DELETE), t("Designer_RemoveIndex")).clicked() {
            design.delete(DesignItem::Index(index));
            changed = true;
        }
        changed
    }

    // ----- Foreign keys -----

    fn foreign_keys_list(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        _context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        let count = design.foreign_keys.len();
        self.clamp(count);
        let event = self.rows(ui, &labels.foreign_keys, count, false, |ui, i, deleted| {
            cell(ui, 18.0, RichText::new(icons::LINK).color(p.ink_muted));
            let text = RichText::new(labels.foreign_keys.text(i));
            let text = if deleted {
                text.strikethrough().color(p.ink_muted)
            } else {
                text
            };
            ui.add(egui::Label::new(text).truncate());
        });
        let mut changed = match event {
            Some(RowEvent::Undo(i)) => {
                design.undo_delete(DesignItem::ForeignKey(i));
                true
            }
            Some(RowEvent::Delete(i)) => {
                design.delete(DesignItem::ForeignKey(i));
                true
            }
            _ => false,
        };
        if count == 0 {
            widgets::hint(ui, t("Designer_NoForeignKeys"));
        }
        ui.add_space(6.0);
        if widgets::button(ui, Some(icons::PLUS), t("Designer_AddForeignKey")).clicked() {
            design.add_foreign_key();
            self.selected[2] = design.foreign_keys.len() - 1;
            changed = true;
        }
        changed
    }

    fn foreign_key_form(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let ddl = context.dialect.ddl();
        let index = self.selected[2];
        let first = design.first_column();
        let own_schema = design.schema_name.trim().to_string();
        let Some(key) = design.foreign_keys.get_mut(index) else {
            return Self::nothing_selected(ui);
        };
        if key.deleted {
            if Self::dropped_form(ui) {
                design.undo_delete(DesignItem::ForeignKey(index));
                return true;
            }
            return false;
        }
        let names = labels.names.clone();
        let label = move |c: &ColumnRef| DesignLabels::label(&names, c);
        let mut changed = false;
        let mut table_focused = false;
        form_grid(ui, "designer_fk_form", |ui| {
            form_label(ui, t("Designer_ForeignKeyName"));
            changed |= widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut key.name).desired_width(240.0)),
                t("Designer_ForeignKeyName"),
            )
            .changed();
            ui.end_row();
            form_label(ui, t("Designer_ReferencedTable"));
            ui.horizontal(|ui| {
                let schema = widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut key.referenced_schema)
                            .hint_text(t("Designer_Schema"))
                            .desired_width(90.0),
                    ),
                    t("Designer_Schema"),
                );
                ui.label(".");
                let table = widgets::name_field(
                    ui.add(
                        egui::TextEdit::singleline(&mut key.referenced_table).desired_width(160.0),
                    ),
                    t("Designer_ReferencedTable"),
                );
                changed |= schema.changed() || table.changed();
                table_focused = schema.has_focus() || table.has_focus();
            });
            ui.end_row();
        });
        // The referenced table's columns, read in the background once its name is typed.
        let schema = match key.referenced_schema.trim() {
            "" => own_schema.as_str(),
            s => s,
        };
        let columns = self.referenced_columns(schema, key.referenced_table.trim(), !table_focused);
        let reading = columns.is_none() && !key.referenced_table.trim().is_empty();
        let choices: &[String] = columns.as_deref().map_or(&[], Vec::as_slice);

        widgets::section_header(ui, t("Designer_KeyColumns"));
        if reading {
            widgets::hint(ui, t("Designer_ReadingColumns"));
        }
        let column_name = t("Detail_Column");
        let referenced_name = t("Designer_ReferencedColumn");
        let mut remove_pair = None;
        for (pi, (column, referenced)) in key.pairs.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                changed |= widgets::combo(
                    ui,
                    ("fk_col", index, pi),
                    DesignLabels::part(&labels.key_pairs, index, pi, 0, column_name),
                    column,
                    &labels.choices,
                    160.0,
                    &label,
                );
                ui.label("→");
                changed |= widgets::editable_combo(
                    ui,
                    ("fk_ref", index, pi),
                    DesignLabels::part(&labels.key_pairs, index, pi, 1, referenced_name),
                    referenced,
                    choices,
                    170.0,
                );
                if ui
                    .add(IconButton::new(icons::CLOSE, t("Designer_RemoveColumn")))
                    .clicked()
                {
                    remove_pair = Some(pi);
                }
            });
        }
        if let Some(pi) = remove_pair {
            key.pairs.remove(pi);
            changed = true;
        }
        if widgets::button(ui, Some(icons::PLUS), t("Designer_AddForeignKeyPair")).clicked() {
            key.pairs.push((first, String::new()));
            changed = true;
        }

        widgets::section_header(ui, t("Designer_Group_Actions"));
        let deferrable = ddl.foreign_key_deferral_unsupported().is_none();
        let matches = ddl.foreign_key_matches();
        form_grid(ui, "designer_fk_actions", |ui| {
            for (key_name, id, value) in [
                ("Designer_OnDelete", "fk_del", &mut key.on_delete),
                ("Designer_OnUpdate", "fk_upd", &mut key.on_update),
            ] {
                form_label(ui, t(key_name));
                changed |= widgets::combo(
                    ui,
                    (id, index),
                    t(key_name),
                    value,
                    &ForeignKeyAction::ALL,
                    170.0,
                    |a| t(a.key()).to_string(),
                );
                ui.end_row();
            }
            // Deferral and MATCH only where the engine has them.
            if deferrable {
                form_label(ui, t("Designer_Deferral"));
                changed |= widgets::combo(
                    ui,
                    ("fk_defer", index),
                    t("Designer_Deferral"),
                    &mut key.deferral,
                    &ForeignKeyDeferral::ALL,
                    220.0,
                    |d| t(d.key()).to_string(),
                );
                ui.end_row();
            }
            if matches.len() > 1 {
                form_label(ui, t("Designer_Match"));
                changed |= widgets::combo(
                    ui,
                    ("fk_match", index),
                    t("Designer_Match"),
                    &mut key.match_kind,
                    matches,
                    120.0,
                    |m| t(m.key()).to_string(),
                );
                ui.end_row();
            }
        });
        ui.add_space(10.0);
        if widgets::button(ui, Some(icons::DELETE), t("Designer_RemoveForeignKey")).clicked() {
            design.delete(DesignItem::ForeignKey(index));
            changed = true;
        }
        changed
    }

    // ----- Constraints -----

    fn constraints_list(
        &mut self,
        design: &mut TableDesign,
        labels: &DesignLabels,
        context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let p = Palette::of(ui.ctx());
        widgets::hint(ui, t("Designer_Constraints_Hint"));
        // The engine's catalogue cannot report the CHECK constraints a table has.
        if let Some(reason) = context
            .dialect
            .ddl()
            .unread_constraints_reason()
            .filter(|_| design.is_existing())
        {
            ui.add(egui::Label::new(RichText::new(t(reason)).size(12.0).color(p.warning)).wrap());
        }
        ui.add_space(6.0);
        let count = design.constraints.len();
        self.clamp(count);
        let event = self.rows(ui, &labels.constraints, count, false, |ui, i, deleted| {
            cell(ui, 18.0, RichText::new(icons::CHECK).color(p.ink_muted));
            let text = RichText::new(labels.constraints.text(i));
            let text = if deleted {
                text.strikethrough().color(p.ink_muted)
            } else {
                text
            };
            ui.add(egui::Label::new(text).truncate());
        });
        let mut changed = match event {
            Some(RowEvent::Undo(i)) => {
                design.undo_delete(DesignItem::Constraint(i));
                true
            }
            Some(RowEvent::Delete(i)) => {
                design.delete(DesignItem::Constraint(i));
                true
            }
            _ => false,
        };
        if count == 0 {
            widgets::hint(ui, t("Designer_NoConstraints"));
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (unique, key) in [(false, "Designer_AddCheck"), (true, "Designer_AddUnique")] {
                if widgets::button(ui, Some(icons::PLUS), t(key)).clicked() {
                    design.add_constraint(unique);
                    self.selected[3] = design.constraints.len() - 1;
                    changed = true;
                }
            }
        });
        changed
    }

    fn constraint_form(
        &mut self,
        design: &mut TableDesign,
        _labels: &DesignLabels,
        _context: &DesignerContext,
        ui: &mut Ui,
    ) -> bool {
        let index = self.selected[3];
        let Some(row) = design.constraints.get_mut(index) else {
            return Self::nothing_selected(ui);
        };
        if row.deleted {
            if Self::dropped_form(ui) {
                design.undo_delete(DesignItem::Constraint(index));
                return true;
            }
            return false;
        }
        let mut changed = false;
        form_grid(ui, "designer_constraint_form", |ui| {
            form_label(ui, t("Designer_Constraint_Kind"));
            ui.label(RichText::new(if row.is_unique { "UNIQUE" } else { "CHECK" }).strong());
            ui.end_row();
            form_label(ui, t("Designer_Constraint_Name"));
            changed |= widgets::name_field(
                ui.add(egui::TextEdit::singleline(&mut row.name).desired_width(260.0)),
                t("Designer_Constraint_Name"),
            )
            .changed();
            ui.end_row();
            form_label(ui, t("Designer_Constraint_Body"));
            let hint = if row.is_unique {
                t("Designer_UniqueColumnsHint")
            } else {
                t("Designer_CheckHint")
            };
            changed |= widgets::name_field(
                ui.add(
                    egui::TextEdit::multiline(&mut row.body)
                        .code_editor()
                        .hint_text(hint)
                        .desired_rows(3)
                        .desired_width(320.0),
                ),
                t("Designer_Constraint_Body"),
            )
            .changed();
            ui.end_row();
        });
        ui.add_space(10.0);
        if widgets::button(ui, Some(icons::DELETE), t("Designer_RemoveConstraint")).clicked() {
            design.delete(DesignItem::Constraint(index));
            changed = true;
        }
        changed
    }

    // ----- Options -----

    /// The table's comment, storage (where the engine has it) and options.
    fn options(design: &mut TableDesign, context: &DesignerContext, ui: &mut Ui) -> bool {
        let mut changed = false;
        egui::ScrollArea::vertical()
            .id_salt("designer_options")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        widgets::field(ui, t("Designer_TableComment"), None, |ui| {
                            changed |= widgets::name_field(
                                ui.add(
                                    egui::TextEdit::multiline(&mut design.comment)
                                        .desired_rows(2)
                                        .desired_width(480.0),
                                ),
                                t("Designer_TableComment"),
                            )
                            .changed();
                        });
                        if context.dialect.ddl().table_storage_unsupported().is_none() {
                            widgets::section_header(ui, t("Designer_Group_Storage"));
                            changed |= ui
                                .checkbox(
                                    &mut design.storage.without_rowid,
                                    t("Designer_WithoutRowid"),
                                )
                                .changed();
                            changed |= ui
                                .checkbox(&mut design.storage.strict, t("Designer_Strict"))
                                .changed();
                            ui.add_space(6.0);
                        }
                        if context.option_kinds.is_empty() {
                            widgets::hint(ui, t("Designer_NoTableOptions"));
                        }
                        for kind in &context.option_kinds {
                            if !design.options.iter().any(|(k, _)| k == kind) {
                                design.options.push((*kind, String::new()));
                            }
                            if let Some((_, value)) =
                                design.options.iter_mut().find(|(k, _)| k == kind)
                            {
                                widgets::field(ui, t(kind.label_key()), None, |ui| {
                                    changed |= widgets::name_field(
                                        ui.add(
                                            egui::TextEdit::singleline(value)
                                                .hint_text(t("Designer_OptionUnchanged"))
                                                .desired_width(240.0),
                                        ),
                                        t(kind.label_key()),
                                    )
                                    .changed();
                                });
                            }
                        }
                    });
            });
        changed
    }
}

/// A cell of a list row, `width` wide, its text cut short to fit.
fn cell(ui: &mut Ui, width: f32, text: RichText) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, ROW_HEIGHT - 6.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(text).truncate());
        },
    );
}

/// A two-column form: captions on the left, fields on the right.
fn form_grid(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([12.0, 6.0])
        .min_col_width(110.0)
        .show(ui, add);
    ui.add_space(8.0);
}

fn form_label(ui: &mut Ui, text: &str) {
    let p = Palette::of(ui.ctx());
    ui.label(RichText::new(text).size(12.0).color(p.ink_muted));
}

#[cfg(test)]
mod tests {
    use super::TypeShape;

    #[test]
    fn types_split_into_their_sizes_and_back() {
        assert_eq!(TypeShape::split("nvarchar(60)"), ("nvarchar", "60", ""));
        assert_eq!(TypeShape::split("decimal(10, 2)"), ("decimal", "10", "2"));
        assert_eq!(TypeShape::split("int"), ("int", "", ""));
        // Written another way: kept whole.
        assert_eq!(
            TypeShape::split("timestamp(3) with time zone"),
            ("timestamp(3) with time zone", "", "")
        );
        assert_eq!(TypeShape::of("NVARCHAR"), TypeShape::Length);
        assert_eq!(
            TypeShape::PrecisionScale.compose("numeric", "12", "4"),
            "numeric(12, 4)"
        );
        assert_eq!(TypeShape::Length.compose("varchar", "", ""), "varchar");
        assert_eq!(TypeShape::Plain.compose("int", "4", ""), "int");
    }
}
