//! Server properties, in three tabs. General: what the server said about itself when the
//! session opened, how the connection is tagged, and the facts GoGoSql holds about the engine —
//! what it supports, and how its SQL is spelled. Variables: the server's settings (the engine's
//! server-variables view), filterable, with the selected one changeable where the engine allows
//! it (through the same preview-and-confirm dialog as every administration statement). Sizes:
//! the engine's database-sizes and table-sizes views.
//!
//! **State** (GoF): the tab in view decides what is read; each tab's rows are read once, on a
//! background task, the first time the tab is opened, and again on Refresh.

use super::{Overlay, OverlayResult};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use gogosql_abstractions::ProviderCapabilities;
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor};
use gogosql_data::Session;
use gogosql_data::admin::AdminView;
use std::sync::Arc;

/// Every capability with the key that names it, in the order they are listed.
pub const CAPABILITIES: [(ProviderCapabilities, &str); 19] = [
    (ProviderCapabilities::SCHEMAS, "Capability_Schemas"),
    (
        ProviderCapabilities::MULTIPLE_DATABASES,
        "Capability_MultipleDatabases",
    ),
    (ProviderCapabilities::VIEWS, "Capability_Views"),
    (
        ProviderCapabilities::MATERIALIZED_VIEWS,
        "Capability_MaterializedViews",
    ),
    (
        ProviderCapabilities::STORED_PROCEDURES,
        "Capability_StoredProcedures",
    ),
    (ProviderCapabilities::FUNCTIONS, "Capability_Functions"),
    (ProviderCapabilities::PACKAGES, "Capability_Packages"),
    (ProviderCapabilities::TRIGGERS, "Capability_Triggers"),
    (ProviderCapabilities::SEQUENCES, "Capability_Sequences"),
    (ProviderCapabilities::USERS, "Capability_Users"),
    (ProviderCapabilities::ROLES, "Capability_Roles"),
    (ProviderCapabilities::FOREIGN_KEYS, "Capability_ForeignKeys"),
    (
        ProviderCapabilities::TRANSACTIONS,
        "Capability_Transactions",
    ),
    (
        ProviderCapabilities::TRANSACTIONAL_DDL,
        "Capability_TransactionalDdl",
    ),
    (
        ProviderCapabilities::MULTIPLE_RESULT_SETS,
        "Capability_MultipleResultSets",
    ),
    (ProviderCapabilities::CANCEL_QUERY, "Capability_CancelQuery"),
    (
        ProviderCapabilities::EXECUTION_PLAN,
        "Capability_ExecutionPlan",
    ),
    (ProviderCapabilities::BULK_COPY, "Capability_BulkCopy"),
    (
        ProviderCapabilities::SERVER_MESSAGES,
        "Capability_ServerMessages",
    ),
];

/// The rows of the dialog: (label key, value), already in the user's language.
pub fn facts(session: &Session) -> Vec<(String, String)> {
    let descriptor = session.descriptor();
    let dialect = session.dialect();
    let unknown = || t("Server_Unknown").to_string();
    let info = session.server_info();
    let ddl = dialect.ddl();
    let limit = dialect.row_limit_placement().syntax();
    let yes_no = |b: bool| if b { t("Common_Yes") } else { t("Common_No") };
    vec![
        (
            t("Server_Product").to_string(),
            info.as_ref()
                .map(|i| i.product_name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(unknown),
        ),
        (
            t("Server_Version").to_string(),
            info.as_ref()
                .map(|i| i.server_version.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(unknown),
        ),
        (
            t("Server_Database").to_string(),
            info.as_ref()
                .map(|i| crate::workspace::redact(descriptor, &i.database_name))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(unknown),
        ),
        (
            t("Server_Engine").to_string(),
            t(session.provider().display_name_key()).to_string(),
        ),
        (
            t("Server_Connection").to_string(),
            crate::workspace::connection_name(descriptor),
        ),
        (
            t("Server_Environment").to_string(),
            t(descriptor.environment.key()).to_string(),
        ),
        (
            t("Connection_ReadOnlyBadge").to_string(),
            yes_no(descriptor.is_read_only).to_string(),
        ),
        (t("Server_RowLimit").to_string(), limit.to_string()),
        (
            t("Server_Quoting").to_string(),
            dialect.quote_identifier("name"),
        ),
        (
            t("Server_Terminator").to_string(),
            dialect.statement_terminator().to_string(),
        ),
        (
            t("Server_AutoIncrement").to_string(),
            yes_no(ddl.supports_auto_increment()).to_string(),
        ),
        (
            t("Server_ColumnTypes").to_string(),
            ddl.column_types().len().to_string(),
        ),
    ]
}

/// The tabs of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerTab {
    General,
    Variables,
    Sizes,
}

impl ServerTab {
    const ALL: [ServerTab; 3] = [Self::General, Self::Variables, Self::Sizes];

    fn key(self) -> &'static str {
        match self {
            Self::General => "Server_Tab_General",
            Self::Variables => "Server_Tab_Variables",
            Self::Sizes => "Server_Tab_Sizes",
        }
    }
}

/// The rows of one administration view, read on a background task.
struct ViewRows {
    view: AdminView,
    loading: Option<Pending<gogosql_data::RowSet>>,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    /// Each row's cells lower-cased and joined, built once per read for the filter.
    haystacks: Vec<String>,
    /// The rows shown for `shown_for` (the filter they were matched against): matched again
    /// only when the filter or the rows change, never per frame.
    shown: Vec<usize>,
    shown_for: Option<String>,
    /// The filter as typed when `shown` was last matched (compared before lowering it).
    shown_typed: Option<String>,
    started: bool,
    failed: Option<String>,
    /// Whether the engine has this view, asked once when the dialog opens.
    supported: bool,
}

impl ViewRows {
    fn new(view: AdminView, session: &Session) -> Self {
        Self {
            supported: session.provider().admin().view_query(view).is_some(),
            view,
            loading: None,
            columns: Vec::new(),
            rows: Vec::new(),
            haystacks: Vec::new(),
            shown: Vec::new(),
            shown_for: None,
            shown_typed: None,
            started: false,
            failed: None,
        }
    }

    fn sql(&self, session: &Session) -> Option<String> {
        session.provider().admin().view_query(self.view)
    }

    fn read(&mut self, session: &Arc<Session>, state: &AppState) {
        self.started = true;
        let Some(sql) = self.sql(session) else {
            return;
        };
        if let Some(stale) = self.loading.take() {
            stale.cancel();
        }
        let s = session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(s.id().to_string());
        self.loading = Some(state.spawn(descriptor, move |_, cancel| {
            s.with_connection_cancellable(cancel, |c| c.query(&sql, &[]))
        }));
    }

    fn cancel(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.cancel();
        }
    }

    fn poll(&mut self, state: &AppState) {
        match take_finished(&mut self.loading) {
            Some(Ok((columns, rows))) => {
                self.failed = None;
                self.columns = columns.into_iter().map(|c| c.name).collect();
                self.rows = rows
                    .iter()
                    .map(|r| r.iter().map(crate::results::copy::display).collect())
                    .collect();
                self.haystacks = self
                    .rows
                    .iter()
                    .map(|r| r.join("\u{1f}").to_lowercase())
                    .collect();
                self.shown_for = None;
                self.shown_typed = None;
            }
            Some(Err(e)) if !e.is_cancelled() => {
                self.failed = Some(super::error_message(state, &e, "Error_MetadataLoadFailed"))
            }
            _ => {}
        }
    }

    /// The rows whose text contains `filter`, matched again only when it changed.
    fn refilter(&mut self, filter: &str) {
        // Compared as typed first: an unchanged filter is not lowered again every frame.
        if self.shown_typed.as_deref() == Some(filter) {
            return;
        }
        self.shown_typed = Some(filter.to_string());
        let needle = filter.trim().to_lowercase();
        if self.shown_for.as_deref() == Some(needle.as_str()) {
            return;
        }
        self.shown = (0..self.rows.len())
            .filter(|&i| needle.is_empty() || self.haystacks[i].contains(&needle))
            .collect();
        self.shown_for = Some(needle);
    }

    /// Draws the rows whose text contains `filter`; answers the index of a clicked row.
    fn table(
        &mut self,
        ui: &mut Ui,
        id: &str,
        filter: &str,
        selected: Option<usize>,
        height: f32,
    ) -> Option<usize> {
        let p = Palette::of(ui.ctx());
        if !self.supported {
            widgets::placeholder(ui, t("Admin_NotSupported"));
            return None;
        }
        if let Some(e) = &self.failed {
            ui.label(RichText::new(e).color(p.danger));
            return None;
        }
        if self.columns.is_empty() {
            widgets::placeholder(ui, t("Metadata_Loading"));
            return None;
        }
        self.refilter(filter);
        let shown = &self.shown;
        let mut clicked = None;
        ui.push_id(id, |ui| {
            let mut table = TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .max_scroll_height(height)
                .min_scrolled_height(height.min(120.0))
                .auto_shrink([false, true]);
            for _ in &self.columns {
                table = table.column(Column::auto().at_least(60.0).clip(true));
            }
            table
                .header(22.0, |mut header| {
                    for name in &self.columns {
                        header.col(|ui| {
                            ui.label(
                                RichText::new(name)
                                    .family(theme::semibold_family())
                                    .size(12.0),
                            );
                        });
                    }
                })
                .body(|body| {
                    body.rows(20.0, shown.len(), |mut row| {
                        let index = shown[row.index()];
                        row.set_selected(selected == Some(index));
                        for value in &self.rows[index] {
                            row.col(|ui| {
                                ui.label(RichText::new(value).size(12.0));
                            });
                        }
                        if row.response().clicked() {
                            clicked = Some(index);
                        }
                    });
                });
        });
        clicked
    }
}

pub struct ServerProperties {
    session: Arc<Session>,
    tab: ServerTab,
    variables: ViewRows,
    databases: ViewRows,
    tables: ViewRows,
    filter: String,
    /// The selected variable (row index) and the value typed for it.
    selected: Option<usize>,
    value: String,
    /// The General tab's rows, built once when the dialog opens.
    facts: Vec<(String, String)>,
    /// The capability lines, each with whether the engine has it, written once when the dialog
    /// opens rather than formatted every frame.
    capabilities: Vec<(String, bool)>,
    /// Whether the engine can change a variable, asked once when the dialog opens.
    can_set: bool,
    /// The variable and value last checked, and whether the engine accepts them: checked again
    /// only when either changes, and the statement itself is built on click.
    checked: Option<(String, String, bool)>,
    /// Raised by the "Apply directly" dialog once a Set ran: the variables are read again.
    set_done: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl ServerProperties {
    pub fn new(session: Arc<Session>) -> Self {
        Self {
            facts: facts(&session),
            capabilities: {
                let have = session.capabilities();
                CAPABILITIES
                    .iter()
                    .map(|(flag, key)| {
                        let on = have.contains(*flag);
                        let glyph = if on { icons::CHECK } else { icons::CLOSE };
                        (format!("{glyph}  {}", t(key)), on)
                    })
                    .collect()
            },
            can_set: session.provider().admin().set_variable("x", "1").is_some(),
            checked: None,
            set_done: None,
            variables: ViewRows::new(AdminView::ServerVariables, &session),
            databases: ViewRows::new(AdminView::DatabaseSizes, &session),
            tables: ViewRows::new(AdminView::TableSizes, &session),
            session,
            tab: ServerTab::General,
            filter: String::new(),
            selected: None,
            value: String::new(),
        }
    }

    /// Opens the dialog on a tab.
    pub fn on_tab(mut self, tab: ServerTab) -> Self {
        self.tab = tab;
        self
    }

    /// The column holding a variable's current value: found by name, the second otherwise.
    fn value_column(columns: &[String]) -> usize {
        ["value_in_use", "setting", "value"]
            .iter()
            .find_map(|n| columns.iter().position(|c| c.eq_ignore_ascii_case(n)))
            .unwrap_or(1)
    }

    fn variables_tab(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        let admin = self.session.provider().admin();
        let mut refresh = false;
        ui.horizontal(|ui| {
            widgets::search_field(ui, &mut self.filter, t("Server_FilterVariables"), 240.0);
            if widgets::button_enabled(
                ui,
                self.variables.loading.is_none(),
                Some(icons::REFRESH),
                t("Activity_RefreshNow"),
            )
            .clicked()
            {
                refresh = true;
            }
            if self.variables.loading.is_some() {
                ui.spinner();
            }
        });
        if refresh {
            self.selected = None;
            self.variables.read(&self.session, state);
        }
        ui.add_space(4.0);
        if let Some(i) =
            self.variables
                .table(ui, "server_variables", &self.filter, self.selected, 300.0)
        {
            self.selected = Some(i);
            let column = Self::value_column(&self.variables.columns);
            self.value = self.variables.rows[i]
                .get(column)
                .cloned()
                .unwrap_or_default();
        }
        ui.add_space(6.0);
        let can_set = self.can_set;
        let name = self
            .selected
            .and_then(|i| self.variables.rows.get(i))
            .and_then(|r| r.first());
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Server_NewValue")).color(p.muted));
            let field = ui.add_enabled(
                can_set && name.is_some(),
                egui::TextEdit::singleline(&mut self.value).desired_width(220.0),
            );
            field.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::TextInput, true, t("Server_NewValue"))
            });
            let valid = name.is_some_and(|n| match &self.checked {
                Some((cn, cv, ok)) if cn == n && *cv == self.value => *ok,
                _ => {
                    let ok = admin.set_variable(n, &self.value).is_some();
                    self.checked = Some((n.clone(), self.value.clone(), ok));
                    ok
                }
            });
            let reason = if !can_set {
                Some(t("Admin_NotSupported"))
            } else if name.is_none() {
                Some(t("Server_SelectVariable"))
            } else if !valid {
                Some(t("Server_InvalidVariable"))
            } else {
                None
            };
            let response = ui.add(
                AccentButton::new(t("Server_SetVariable"))
                    .icon(icons::SETTINGS)
                    .enabled(reason.is_none()),
            );
            let response = match &reason {
                Some(r) => response.on_disabled_hover_text(*r),
                None => response,
            };
            if response.clicked()
                && let Some(name) = name
                && let Some(sql) = admin.set_variable(name, &self.value)
            {
                let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.set_done = Some(done.clone());
                state.send(
                    super::super::admin::apply_sql::ApplySql::new(
                        self.session.clone(),
                        tf("Server_SetVariableTitle", &[&name]),
                        sql,
                    )
                    .signal(done)
                    .boxed(),
                );
            }
        });
    }

    fn sizes_tab(&mut self, ui: &mut Ui, state: &mut AppState) {
        let mut refresh = false;
        ui.horizontal(|ui| {
            widgets::search_field(ui, &mut self.filter, t("Server_FilterSizes"), 240.0);
            let busy = self.databases.loading.is_some() || self.tables.loading.is_some();
            if widgets::button_enabled(ui, !busy, Some(icons::REFRESH), t("Activity_RefreshNow"))
                .clicked()
            {
                refresh = true;
            }
            if busy {
                ui.spinner();
            }
        });
        if refresh {
            self.databases.read(&self.session, state);
            self.tables.read(&self.session, state);
        }
        ui.add_space(4.0);
        ui.label(RichText::new(t("Admin_View_DatabaseSizes")).family(theme::semibold_family()));
        self.databases
            .table(ui, "server_db_sizes", &self.filter, None, 130.0);
        ui.add_space(8.0);
        ui.label(RichText::new(t("Admin_View_TableSizes")).family(theme::semibold_family()));
        self.tables
            .table(ui, "server_table_sizes", &self.filter, None, 200.0);
    }
}

impl Overlay for ServerProperties {
    fn width(&self) -> f32 {
        if self.tab == ServerTab::General {
            560.0
        } else {
            820.0
        }
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        // A Set that ran shows its new value: the list is read again.
        if self
            .set_done
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst))
        {
            self.set_done = None;
            self.variables.read(&self.session, state);
        }
        self.variables.poll(state);
        self.databases.poll(state);
        self.tables.poll(state);
        match self.tab {
            ServerTab::Variables if !self.variables.started => {
                self.variables.read(&self.session, state)
            }
            ServerTab::Sizes if !self.databases.started => {
                self.databases.read(&self.session, state);
                self.tables.read(&self.session, state);
            }
            _ => {}
        }
        if self.variables.loading.is_some()
            || self.databases.loading.is_some()
            || self.tables.loading.is_some()
        {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(icons::SERVER).size(22.0).color(p.accent));
            ui.label(
                RichText::new(t("Server_Title"))
                    .size(18.0)
                    .family(theme::semibold_family()),
            );
        });
        ui.label(
            RichText::new(crate::workspace::connection_name(self.session.descriptor()))
                .color(p.muted),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            for tab in ServerTab::ALL {
                if ui
                    .add(egui::Button::selectable(self.tab == tab, t(tab.key())))
                    .clicked()
                    && self.tab != tab
                {
                    self.tab = tab;
                    self.filter.clear();
                }
            }
        });
        ui.add_space(8.0);
        if self.tab == ServerTab::Variables {
            self.variables_tab(ui, state);
        } else if self.tab == ServerTab::Sizes {
            self.sizes_tab(ui, state);
        } else {
            widgets::card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("server_facts")
                    .num_columns(2)
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        for (label, value) in &self.facts {
                            ui.label(RichText::new(label).color(p.muted));
                            ui.label(RichText::new(value).family(theme::semibold_family()));
                            ui.end_row();
                        }
                    });
            });
            ui.add_space(10.0);
            ui.label(RichText::new(t("Server_Capabilities")).family(theme::semibold_family()));
            egui::Grid::new("server_capabilities")
                .num_columns(2)
                .spacing([18.0, 4.0])
                .show(ui, |ui| {
                    for (i, (text, on)) in self.capabilities.iter().enumerate() {
                        ui.label(RichText::new(text).color(if *on {
                            p.foreground
                        } else {
                            p.muted
                        }));
                        if i % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
        }
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(t("Common_Close")).min_width(90.0))
                    .clicked()
                {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

/// The reads end with the dialog, however it is closed.
impl Drop for ServerProperties {
    fn drop(&mut self) {
        self.variables.cancel();
        self.databases.cancel();
        self.tables.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_value_column_is_found_by_name() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            ServerProperties::value_column(&names(&["name", "setting", "unit"])),
            1
        );
        assert_eq!(
            ServerProperties::value_column(&names(&["name", "value", "value_in_use"])),
            2
        );
        assert_eq!(ServerProperties::value_column(&names(&["a", "b"])), 1);
    }

    #[test]
    fn every_capability_is_listed_once() {
        let all = CAPABILITIES
            .iter()
            .fold(ProviderCapabilities::empty(), |acc, (f, _)| acc | *f);
        assert_eq!(all, ProviderCapabilities::all());
    }
}
