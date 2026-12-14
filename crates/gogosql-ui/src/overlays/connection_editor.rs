//! The connection editor. The
//! form is generated from the engine's `connection_parameters`, so a new engine brings its own
//! fields without UI code.
//!
//! Flow: Test opens and closes a connection in the background and reports inline and in
//! a notification; Connect opens the session (Escape or Cancel abandons it, and a session that
//! opens anyway is closed); the connection is saved only once it opened, and only when
//! "Remember" is ticked.

use super::panes;
use super::{Overlay, OverlayResult};
use crate::commands::AppCommand;
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::Pending;
use crate::theme::{self, Palette};
use crate::widgets::{self, AccentButton};
use crate::workspace::connection_form::{self, Tab};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, ConnectionDescriptor, ConnectionEnvironment,
    ConnectionParameter, ConnectionParameterKind, ImportedConnection, NotificationSeverity,
    ProviderId, ServerInfo,
};
use gogosql_data::Session;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
enum Status {
    None,
    Working(String),
    Succeeded(String, String),
    Failed(String, String),
}

pub struct ConnectionEditor {
    id: uuid::Uuid,
    is_edit: bool,
    provider: Option<ProviderId>,
    name: String,
    values: BTreeMap<String, String>,
    environment: ConnectionEnvironment,
    read_only: bool,
    remember: bool,
    errors: HashMap<String, String>,
    status: Status,
    /// The connection test, with the connection's name for its warnings.
    test: Option<Pending<(String, ServerInfo)>>,
    connect: Option<Pending<Arc<Session>>>,
    browse: Option<(String, PendingDialog)>,
    /// The "Import connection string…" dialog, while open.
    import: Option<ImportDialog>,
    /// The engine's fields, read once per engine rather than every frame.
    params: Vec<ConnectionParameter>,
    /// What the General tab derives from the values: the indices of the fields shown and the
    /// name used when none is typed, with the fingerprint of the values they were built for.
    derived: Option<(u64, Vec<usize>, String)>,
    /// Bumped by every change to `values`: the derived fields are keyed on it, so no frame
    /// hashes the whole map.
    values_rev: u64,
    tab: Tab,
    size: egui::Vec2,
}

impl ConnectionEditor {
    /// A blank form for a new connection, on the first installed engine.
    pub fn new_connection(state: &AppState) -> Self {
        let provider = state.registry.providers().first().map(|p| p.id());
        let mut editor = Self {
            id: uuid::Uuid::new_v4(),
            is_edit: false,
            provider: None,
            name: String::new(),
            values: BTreeMap::new(),
            environment: ConnectionEnvironment::Development,
            read_only: false,
            remember: true,
            errors: HashMap::new(),
            status: Status::None,
            test: None,
            connect: None,
            browse: None,
            import: None,
            params: Vec::new(),
            derived: None,
            values_rev: 0,
            tab: Tab::General,
            size: egui::vec2(900.0, 620.0),
        };
        if let Some(provider) = provider {
            editor.select_provider(state, provider);
        }
        editor
    }

    /// The form filled from a saved connection (`is_edit`), or a copy of it under a new id.
    pub fn from_descriptor(
        state: &AppState,
        descriptor: &ConnectionDescriptor,
        is_edit: bool,
    ) -> Self {
        let mut editor = Self::new_connection(state);
        editor.provider = Some(descriptor.provider_id.clone());
        editor.params = editor.read_parameters(state);
        editor.values = descriptor.parameters.clone();
        editor.values_rev += 1;
        editor.environment = descriptor.environment;
        editor.read_only = descriptor.is_read_only;
        if is_edit {
            editor.id = descriptor.id;
            editor.is_edit = true;
            editor.name = descriptor.display_name.clone();
        } else {
            editor.name = tf("Connection_CopyName", &[&descriptor.display_name]);
        }
        editor
    }

    fn read_parameters(&self, state: &AppState) -> Vec<ConnectionParameter> {
        self.provider
            .as_ref()
            .and_then(|id| state.registry.find(id))
            .map(|p| p.connection_parameters())
            .unwrap_or_default()
    }

    fn select_provider(&mut self, state: &AppState, provider: ProviderId) {
        self.provider = Some(provider);
        self.values.clear();
        self.values_rev += 1;
        self.errors.clear();
        let parameters = self.read_parameters(state);
        for parameter in &parameters {
            if !self.is_shown(&parameters, parameter) {
                continue;
            }
            if let Some(default) = parameter.default_value {
                self.values
                    .insert(parameter.name.to_string(), default.to_string());
            }
        }
        self.params = parameters;
    }

    /// Whether a field applies to the values chosen so far (e.g. the Entra ID fields only for
    /// Entra sign-in); an unset controlling field counts as its default.
    fn is_shown(
        &self,
        parameters: &[ConnectionParameter],
        parameter: &ConnectionParameter,
    ) -> bool {
        parameter.is_shown(|name| {
            self.values.get(name).cloned().or_else(|| {
                parameters
                    .iter()
                    .find(|p| p.name == name)
                    .and_then(|p| p.default_value.map(str::to_string))
            })
        })
    }

    fn busy(&self) -> bool {
        self.test.is_some() || self.connect.is_some()
    }

    /// Checks required fields and numbers; the error shows under each field.
    fn validate(&mut self) -> bool {
        self.errors.clear();
        for parameter in &self.params {
            let value = self
                .values
                .get(parameter.name)
                .map(|v| v.trim())
                .unwrap_or("");
            if parameter.is_required
                && value.is_empty()
                && parameter.kind != ConnectionParameterKind::Boolean
            {
                self.errors.insert(
                    parameter.name.to_string(),
                    tf(
                        "Connection_RequiredField",
                        &[&t(parameter.display_name_key)],
                    ),
                );
            } else if parameter.kind == ConnectionParameterKind::Number
                && !value.is_empty()
                && value.parse::<u64>().is_err()
            {
                self.errors.insert(
                    parameter.name.to_string(),
                    tf("Connection_NumberField", &[&t(parameter.display_name_key)]),
                );
            }
        }
        self.errors.is_empty()
    }

    /// The name shown when none was typed: `"{engine} · {file name of the host or file}"`.
    fn fallback_name(&self, state: &AppState) -> String {
        let engine = self
            .provider
            .as_ref()
            .and_then(|id| state.registry.find(id))
            .map(|p| t(p.display_name_key()))
            .unwrap_or_default();
        let target = ["Host", "DataSource", "Database", "Dsn", "ServiceName"]
            .iter()
            .filter_map(|k| self.values.get(*k))
            .find(|v| !v.trim().is_empty())
            .map(|v| {
                std::path::Path::new(v.trim())
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| v.trim().to_string())
            });
        match target {
            Some(target) => format!("{engine} · {target}"),
            None => engine.to_string(),
        }
    }

    /// The connection as typed, the password included whatever its source: Test and Connect
    /// use it as is, and the store drops a password that is not to be kept when it is saved
    /// ([`crate::stores::kept_descriptor`]).
    fn descriptor(&self, state: &AppState) -> Option<ConnectionDescriptor> {
        let provider_id = self.provider.clone()?;
        let name = if self.name.trim().is_empty() {
            self.fallback_name(state)
        } else {
            self.name.trim().to_string()
        };
        Some(ConnectionDescriptor {
            id: self.id,
            display_name: name,
            provider_id,
            // A field hidden by the values chosen (the Entra ID fields after switching back
            // to a SQL login) is not part of the connection.
            parameters: self
                .values
                .iter()
                .filter(|(k, v)| {
                    !v.is_empty()
                        && self
                            .params
                            .iter()
                            .find(|p| p.name == k.as_str())
                            .is_none_or(|p| self.is_shown(&self.params, p))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            environment: self.environment,
            is_read_only: self.read_only,
        })
    }

    fn start_test(&mut self, state: &mut AppState) {
        if !self.validate() {
            return;
        }
        let Some(descriptor) = self.descriptor(state) else {
            return;
        };
        let manager = state.connections.clone();
        let task = BackgroundTaskDescriptor::new("Connection_Testing")
            .category(BackgroundTaskCategory::Connection)
            .args(&[&crate::workspace::connection_name(&descriptor)]);
        self.status = Status::Working(tf(
            "Connection_Testing",
            &[&crate::workspace::connection_name(&descriptor)],
        ));
        self.test = Some(state.spawn(task, move |_, cancel| {
            let name = crate::workspace::connection_name(&descriptor);
            manager.test(&descriptor, cancel).map(|info| (name, info))
        }));
    }

    /// Starts opening the connection; true when the overlay is done (the session was open already).
    fn start_connect(&mut self, state: &mut AppState) -> bool {
        if !self.validate() {
            return false;
        }
        let Some(descriptor) = self.descriptor(state) else {
            return false;
        };
        // An edited connection that is already open (or opening) keeps its one session: the
        // changes are saved and the shell shows the open session instead of opening a twin.
        if self.is_edit && state.is_open_or_opening(descriptor.id) {
            if self.remember {
                state.send(AppCommand::SaveConnection(Box::new(descriptor.clone())));
            }
            state.notify_simple(
                NotificationSeverity::Information,
                "Connection_AlreadyOpen",
                None,
                &[],
            );
            state.send(AppCommand::Connect(descriptor));
            return true;
        }
        // "Ask every time" with no password typed here: the shell's connect asks for it.
        if self.asks_password(state, &descriptor) {
            if self.remember {
                state.send(AppCommand::SaveConnection(Box::new(descriptor.clone())));
            }
            state.send(AppCommand::Connect(descriptor));
            return true;
        }
        self.status = Status::Working(tf(
            "Connection_Opening",
            &[&crate::workspace::connection_name(&descriptor)],
        ));
        self.connect = Some(state.open_connection(descriptor));
        false
    }

    /// Whether the connection asks for its password each time and none was typed in the form.
    fn asks_password(&self, state: &AppState, descriptor: &ConnectionDescriptor) -> bool {
        use gogosql_abstractions::connection_options::PasswordSource;
        PasswordSource::of(descriptor) == PasswordSource::Ask
            && state
                .registry
                .find(&descriptor.provider_id)
                .and_then(|p| gogosql_data::connection_setup::password_parameter(p.as_ref()))
                .is_some_and(|name| !descriptor.parameters.contains_key(name))
    }

    fn poll(&mut self, state: &mut AppState) -> OverlayResult {
        if let Some(pending) = &self.test
            && let Some(outcome) = pending.poll()
        {
            self.test = None;
            match outcome {
                Ok((name, info)) => {
                    let message = tf(
                        "Connection_TestSucceeded",
                        &[&info.product_name, &info.server_version],
                    );
                    self.status =
                        Status::Succeeded(t("Connection_TestSucceededTitle").to_string(), message);
                    state.notify(
                        gogosql_abstractions::Notification::new(
                            "Connection_TestSucceededTitle",
                            NotificationSeverity::Success,
                        )
                        .message(
                            "Connection_TestSucceeded",
                            &[&info.product_name, &info.server_version],
                        )
                        .dismiss_after(std::time::Duration::from_secs(6)),
                    );
                    state.report_connection_notices(&name, &info);
                }
                Err(error) if error.is_cancelled() => self.status = Status::None,
                Err(error) => {
                    let detail = state.reporter.translate(
                        &error,
                        "Connection_OpenFailed",
                        gogosql_abstractions::CorrelationId::new(),
                    );
                    self.status = Status::Failed(
                        t("Connection_Failed").to_string(),
                        crate::results::cards::error_text(&detail),
                    );
                }
            }
        }
        if let Some(pending) = &self.connect
            && let Some(outcome) = pending.poll()
        {
            self.connect = None;
            match outcome {
                Ok(session) => {
                    if self.remember {
                        let descriptor = session.descriptor().clone();
                        state.send(AppCommand::SaveConnection(Box::new(descriptor.clone())));
                    }
                    state.send(AppCommand::Connected {
                        session,
                        open_editor: !self.is_edit,
                    });
                    return OverlayResult::Close;
                }
                Err(error) if error.is_cancelled() => self.status = Status::None,
                Err(error) => {
                    let detail = state.reporter.translate(
                        &error,
                        "Connection_OpenFailed",
                        gogosql_abstractions::CorrelationId::new(),
                    );
                    self.status = Status::Failed(
                        t("Connection_Failed").to_string(),
                        crate::results::cards::error_text(&detail),
                    );
                }
            }
        }
        if let Some((name, dialog)) = &self.browse
            && let Some(answer) = dialog.poll()
        {
            if let Some(path) = answer {
                self.values
                    .insert(name.clone(), path.to_string_lossy().into_owned());
                self.values_rev += 1;
            }
            self.browse = None;
        }
        OverlayResult::Keep
    }

    fn field(&mut self, ui: &mut Ui, parameter: &ConnectionParameter) {
        let label = if parameter.is_required {
            format!("{} *", t(parameter.display_name_key))
        } else {
            t(parameter.display_name_key).to_string()
        };
        let value = self.values.entry(parameter.name.to_string()).or_default();
        // Any change made by the widgets bumps the values' revision.
        let mut changed = false;
        match parameter.kind {
            ConnectionParameterKind::Boolean => {
                let mut checked = ["true", "1", "yes"]
                    .iter()
                    .any(|t| value.eq_ignore_ascii_case(t));
                if ui.checkbox(&mut checked, label).changed() {
                    *value = checked.to_string();
                    changed = true;
                }
            }
            kind => {
                ui.label(
                    RichText::new(label.as_str())
                        .family(theme::semibold_family())
                        .size(13.0),
                );
                match kind {
                    ConnectionParameterKind::Choice => {
                        let caption = |v: &str| {
                            parameter
                                .allowed_values
                                .iter()
                                .position(|a| *a == v)
                                .and_then(|i| parameter.allowed_value_keys.get(i))
                                .map(|k| t(k).to_string())
                                .unwrap_or_else(|| v.to_string())
                        };
                        let current = caption(value);
                        let named = egui::ComboBox::from_id_salt(("param", parameter.name))
                            .selected_text(current)
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for v in &parameter.allowed_values {
                                    if ui.selectable_label(value == v, caption(v)).clicked() {
                                        *value = v.to_string();
                                        changed = true;
                                    }
                                }
                            });
                        crate::widgets::name_combo(&named.response, &label);
                    }
                    ConnectionParameterKind::FilePath => {
                        let mut browse = false;
                        ui.horizontal(|ui| {
                            let width = ui.available_width() - 100.0;
                            changed |= crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::singleline(value)
                                        .password(
                                            crate::workspace::prefs::privacy()
                                                && crate::workspace::PRIVATE_PARAMETERS
                                                    .contains(&parameter.name),
                                        )
                                        .desired_width(width)
                                        .margin(egui::Margin::symmetric(8, 5)),
                                ),
                                &label,
                            )
                            .changed();
                            browse = widgets::button(ui, Some(icons::OPEN), t("Connection_Browse"))
                                .clicked();
                        });
                        if browse && self.browse.is_none() {
                            let dialog = file_dialogs::open_file(
                                ui.ctx(),
                                DialogPurpose::Other(parameter.name.to_string()),
                                t(parameter.display_name_key).to_string(),
                                Vec::new(),
                            );
                            self.browse = Some((parameter.name.to_string(), dialog));
                        }
                    }
                    ConnectionParameterKind::Password => {
                        changed |= crate::widgets::name_field(
                            ui.add(
                                egui::TextEdit::singleline(value)
                                    .password(true)
                                    .desired_width(f32::INFINITY)
                                    .margin(egui::Margin::symmetric(8, 5)),
                            ),
                            &label,
                        )
                        .changed();
                    }
                    _ => {
                        // Privacy mode masks where the server is and who logs in.
                        let hidden = crate::workspace::prefs::privacy()
                            && crate::workspace::PRIVATE_PARAMETERS.contains(&parameter.name);
                        changed |= crate::widgets::name_field(
                            ui.add(
                                egui::TextEdit::singleline(value)
                                    .password(hidden)
                                    .desired_width(f32::INFINITY)
                                    .margin(egui::Margin::symmetric(8, 5)),
                            ),
                            &label,
                        )
                        .changed();
                    }
                }
            }
        }
        if changed {
            self.values_rev += 1;
        }
        if let Some(error) = self.errors.get(parameter.name) {
            widgets::field_error(ui, error.clone());
        } else if let Some(key) = parameter.description_key {
            widgets::hint(ui, t(key));
        }
        ui.add_space(8.0);
    }

    /// A hash of the engine and the values' revision: the derived fields are built again only when it
    /// moves.
    fn values_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.provider.as_ref().map(|p| p.0.as_str()).hash(&mut h);
        self.values_rev.hash(&mut h);
        self.params.len().hash(&mut h);
        h.finish()
    }

    /// The General tab: name and the engine's own fields, related ones side by side (host and
    /// port, user and password).
    fn general_tab(&mut self, ui: &mut Ui, state: &AppState) {
        panes::card(ui, None, |ui| {
            ui.label(
                RichText::new(t("Connection_Name"))
                    .family(theme::semibold_family())
                    .size(13.0),
            );
            let privacy = crate::workspace::prefs::privacy();
            let key = self.values_key();
            if self.derived.as_ref().is_none_or(|(k, ..)| *k != key) {
                let shown = (0..self.params.len())
                    .filter(|&i| self.is_shown(&self.params, &self.params[i]))
                    .collect();
                self.derived = Some((key, shown, self.fallback_name(state)));
            }
            let placeholder = if privacy {
                crate::workspace::PRIVACY_MASK
            } else {
                self.derived.as_ref().map_or("", |(.., name)| name.as_str())
            };
            crate::widgets::name_field(
                ui.add(
                    egui::TextEdit::singleline(&mut self.name)
                        .password(privacy)
                        .hint_text(placeholder)
                        .desired_width(f32::INFINITY)
                        .margin(egui::Margin::symmetric(8, 5)),
                ),
                t("Connection_Name"),
            );
            widgets::hint(ui, t("Hint_Connection_Name"));
        });
        let parameters = std::mem::take(&mut self.params);
        let shown = self
            .derived
            .as_mut()
            .map(|(_, shown, _)| std::mem::take(shown))
            .unwrap_or_default();
        panes::card(ui, None, |ui| {
            let mut i = 0;
            while i < shown.len() {
                let a = &parameters[shown[i]];
                let pair = shown
                    .get(i + 1)
                    .map(|&k| &parameters[k])
                    .and_then(|b| paired(a.display_name_key, b.display_name_key).map(|r| (b, r)));
                match pair {
                    Some((b, ratio)) => {
                        ui.horizontal_top(|ui| {
                            // The gap is the only space between the two fields: no item
                            // spacing and nothing after the second, so the row fits the card.
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gap = 14.0;
                            let width = (ui.available_width() - gap).max(0.0);
                            let halves = [(a, width * ratio), (b, width * (1.0 - ratio))];
                            for (n, (param, w)) in halves.into_iter().enumerate() {
                                if n > 0 {
                                    ui.add_space(gap);
                                }
                                ui.allocate_ui_with_layout(
                                    egui::vec2(w, 0.0),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        ui.set_width(w);
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        self.field(ui, param);
                                    },
                                );
                            }
                        });
                        i += 2;
                    }
                    None => {
                        self.field(ui, a);
                        i += 1;
                    }
                }
            }
            self.show_all_databases(ui, state);
            ui.checkbox(&mut self.remember, t("Connection_Remember"));
        });
        // The values may have changed this frame: the next frame compares the fingerprint.
        if let Some((_, slot, _)) = self.derived.as_mut() {
            *slot = shown;
        }
        self.params = parameters;
    }

    /// "Show all databases", where the engine lists the server's databases under one
    /// connection: off by default, so the explorer shows the connection's own database (and
    /// those added from its menu) only.
    fn show_all_databases(&mut self, ui: &mut Ui, state: &AppState) {
        use gogosql_abstractions::connection_options as o;
        let offered = self
            .provider
            .as_ref()
            .and_then(|id| state.registry.find(id))
            .is_some_and(|p| p.can_show_all_databases());
        if !offered {
            return;
        }
        let mut on = self
            .values
            .get(o::SHOW_ALL_DATABASES)
            .and_then(|v| o::parse_bool(v))
            .unwrap_or(false);
        if ui
            .checkbox(&mut on, t("Explorer_ShowAllDatabases"))
            .on_hover_text(t("Explorer_ShowAllDatabasesHint"))
            .changed()
        {
            if on {
                self.values
                    .insert(o::SHOW_ALL_DATABASES.to_string(), "true".to_string());
            } else {
                self.values.remove(o::SHOW_ALL_DATABASES);
            }
        }
    }

    /// The Safety & environment tab's own part: the environment and read-only.
    fn environment_card(&mut self, ui: &mut Ui) {
        panes::card(ui, None, |ui| {
            ui.label(
                RichText::new(t("Connection_Environment"))
                    .family(theme::semibold_family())
                    .size(13.0),
            );
            environment_picker(ui, &mut self.environment);
            widgets::hint(ui, t("Info_Connection_Environment"));
            ui.add_space(4.0);
            ui.checkbox(&mut self.read_only, t("Connection_ReadOnly"));
        });
    }

    /// The sidebar: the engine picker on top, the tabs below.
    fn sidebar(&mut self, ui: &mut Ui, state: &AppState) {
        let p = Palette::of(ui.ctx());
        ui.label(
            RichText::new(t("Connection_Engine"))
                .size(12.0)
                .family(theme::semibold_family())
                .color(p.ink_muted),
        );
        let current = self
            .provider
            .as_ref()
            .and_then(|id| state.registry.find(id))
            .map(|p| t(p.display_name_key()))
            .unwrap_or_default();
        let mut chosen = None;
        ui.add_enabled_ui(!self.busy(), |ui| {
            let named = egui::ComboBox::from_id_salt("connection_engine")
                .selected_text(
                    RichText::new(format!("{}  {current}", icons::DATABASE))
                        .family(theme::semibold_family()),
                )
                .width(ui.available_width())
                .height(420.0)
                .show_ui(ui, |ui| {
                    for provider in state.registry.providers() {
                        let selected = self.provider.as_ref() == Some(&provider.id());
                        let text =
                            format!("{}  {}", icons::DATABASE, t(provider.display_name_key()));
                        if ui.selectable_label(selected, text).clicked() {
                            chosen = Some(provider.id());
                        }
                    }
                });
            crate::widgets::name_combo(&named.response, t("Connection_Engine"));
        })
        .response
        .on_hover_text(t("Info_Connection_Engine"));
        if let Some(id) = chosen
            && self.provider.as_ref() != Some(&id)
        {
            self.select_provider(state, id);
        }
        ui.add_space(6.0);
        if widgets::button_enabled(
            ui,
            !self.busy(),
            Some(icons::IMPORT),
            t("ConnectionImport_Open"),
        )
        .clicked()
        {
            self.import = Some(ImportDialog::default());
        }
        ui.add_space(14.0);
        for tab in Tab::ALL {
            let dot = match tab {
                Tab::Safety => {
                    self.environment != ConnectionEnvironment::Development
                        || self.read_only
                        || tab.modified(&self.values)
                }
                _ => tab.modified(&self.values),
            };
            let response = panes::sidebar_item(
                ui,
                self.tab == tab,
                tab.icon(),
                t(tab.title_key()),
                dot,
                false,
            );
            let response = if dot {
                response.on_hover_text(t("ConnectionForm_Modified"))
            } else {
                response
            };
            if response.clicked() {
                self.tab = tab;
            }
        }
        // A required field left empty sends the user back to where it is.
        if !self.errors.is_empty() && self.tab != Tab::General {
            ui.add_space(8.0);
            if ui
                .link(
                    RichText::new(format!("{}  {}", icons::ERROR, t("Settings_General")))
                        .color(p.danger),
                )
                .clicked()
            {
                self.tab = Tab::General;
            }
        }
    }

    /// Fills the form from an imported connection string: the engine it names (its defaults
    /// first, when it changes), then every value read, the password included.
    fn apply_import(
        &mut self,
        state: &AppState,
        provider: ProviderId,
        imported: ImportedConnection,
    ) {
        if self.provider.as_ref() != Some(&provider) {
            self.select_provider(state, provider);
        }
        self.values.extend(imported.values);
        if let Some(read_only) = imported.read_only {
            self.read_only = read_only;
        }
        self.values_rev += 1;
        self.errors.clear();
        self.status = Status::None;
        self.tab = Tab::General;
    }

    /// The "Import connection string…" dialog: the pasted text, and what it reads to, read
    /// again whenever the text changes (reading is pure string work, done on the UI thread).
    fn import_dialog(&mut self, ui: &mut Ui, state: &mut AppState) {
        let Some(dialog) = self.import.as_mut() else {
            return;
        };
        let p = Palette::of(ui.ctx());
        let mut done: Option<bool> = None;
        let modal = egui::Modal::new(egui::Id::unique(("connection_import", self.id))).show(
            ui.ctx(),
            |ui| {
                ui.set_width(620.0);
                ui.label(
                    RichText::new(t("ConnectionImport_Title"))
                        .family(theme::semibold_family())
                        .size(15.0),
                );
                widgets::hint(ui, t("ConnectionImport_Hint"));
                ui.add_space(6.0);
                let field = widgets::name_field(
                    ui.add(
                        egui::TextEdit::multiline(&mut dialog.text)
                            .code_editor()
                            .desired_rows(4)
                            .desired_width(f32::INFINITY)
                            .hint_text(
                                "Server=myserver\\SQLEXPRESS;Database=app;User Id=sa;Password=…",
                            ),
                    ),
                    t("ConnectionImport_Text"),
                );
                if dialog.reading.is_none() {
                    field.request_focus();
                }
                if dialog.read_text.as_deref() != Some(dialog.text.as_str()) {
                    dialog.read_text = Some(dialog.text.clone());
                    dialog.reading = Some(if dialog.text.trim().is_empty() {
                        Err(String::new())
                    } else {
                        state
                            .registry
                            .import_connection_string(self.provider.as_ref(), &dialog.text)
                            .map_err(|error| {
                                let detail = state.reporter.translate(
                                    &error,
                                    "DataError_ImportNothingRecognised",
                                    gogosql_abstractions::CorrelationId::new(),
                                );
                                crate::results::cards::error_text(&detail)
                            })
                    });
                }
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| match &dialog.reading {
                        Some(Ok((provider, imported))) => {
                            import_summary(ui, state, p, self.provider.as_ref(), provider, imported)
                        }
                        Some(Err(message)) if !message.is_empty() => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{}  {message}", icons::ERROR))
                                        .color(p.danger),
                                )
                                .wrap(),
                            );
                        }
                        _ => {}
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let ready = matches!(dialog.reading, Some(Ok(_)));
                    if ui
                        .add(
                            AccentButton::new(t("ConnectionImport_Apply"))
                                .icon(icons::IMPORT)
                                .enabled(ready),
                        )
                        .clicked()
                    {
                        done = Some(true);
                    }
                    if widgets::button(ui, None, t("Common_Cancel")).clicked() {
                        done = Some(false);
                    }
                });
            },
        );
        if modal.should_close() {
            done = done.or(Some(false));
        }
        match done {
            Some(true) => {
                if let Some(ImportDialog {
                    reading: Some(Ok((provider, imported))),
                    ..
                }) = self.import.take()
                {
                    self.apply_import(state, provider, imported);
                }
            }
            Some(false) => self.import = None,
            None => {}
        }
    }

    /// Test, the inline result, Cancel, Save (when editing) and Connect.
    fn footer(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if widgets::button_enabled(ui, !self.busy(), Some(icons::CONNECT), t("Connection_Test"))
            .clicked()
        {
            self.start_test(state);
        }
        let (color, icon, title, message) = match &self.status {
            Status::Working(m) => (p.accent, icons::TASKS, m.as_str(), ""),
            Status::Succeeded(title, m) => (p.success, icons::SUCCESS, title.as_str(), m.as_str()),
            Status::Failed(title, m) => (p.danger, icons::ERROR, title.as_str(), m.as_str()),
            Status::None => (p.ink_muted, "", "", ""),
        };
        let right = 340.0;
        let room = (ui.available_width() - right).max(60.0);
        ui.allocate_ui_with_layout(
            egui::vec2(room, ui.available_height()),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_width(room);
                if !title.is_empty() {
                    ui.label(RichText::new(icon).color(color).size(15.0));
                    if self.busy() {
                        widgets::indeterminate_bar(ui, 48.0, 4.0);
                    }
                    let text = if message.is_empty() {
                        title.to_string()
                    } else {
                        format!("{title} · {message}")
                    };
                    let label = ui.add(
                        egui::Label::new(RichText::new(text).color(color).size(12.5)).truncate(),
                    );
                    if !message.is_empty() {
                        label.on_hover_text(message);
                    }
                }
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    AccentButton::new(t("Connection_Connect"))
                        .icon(icons::CONNECT)
                        .enabled(!self.busy())
                        .min_width(110.0),
                )
                .clicked()
            {
                if self.start_connect(state) {
                    result = OverlayResult::Close;
                } else if !self.errors.is_empty() {
                    self.tab = Tab::General;
                }
            }
            if widgets::button(ui, None, t("Common_Cancel")).clicked() && self.cancel(state) {
                result = OverlayResult::Close;
            }
            if self.is_edit
                && widgets::button_enabled(ui, !self.busy(), Some(icons::SAVE), t("Common_Save"))
                    .clicked()
            {
                if self.validate()
                    && let Some(descriptor) = self.descriptor(state)
                {
                    // Editing a saved connection can be kept without opening it.
                    state.send(AppCommand::SaveConnection(Box::new(descriptor.clone())));
                    result = OverlayResult::Close;
                } else {
                    self.tab = Tab::General;
                }
            }
        });
        result
    }
}

/// Fields shown side by side, with the share of the row the first one takes.
fn paired(a: &str, b: &str) -> Option<f32> {
    match (a, b) {
        ("Connection_Host", "Connection_Port") => Some(0.72),
        ("Connection_Username", "Connection_Password") => Some(0.5),
        _ => None,
    }
}

/// The "Import connection string…" dialog's state.
#[derive(Default)]
struct ImportDialog {
    text: String,
    /// The text `reading` was made from.
    read_text: Option<String>,
    /// The engine and the values read, or the error's text (empty for no text).
    reading: Option<Result<(ProviderId, ImportedConnection), String>>,
}

/// What an imported string reads to: the engine (and whether it changes), the fields filled,
/// and the keywords left out with why.
fn import_summary(
    ui: &mut Ui,
    state: &AppState,
    p: &Palette,
    current: Option<&ProviderId>,
    provider: &ProviderId,
    imported: &ImportedConnection,
) {
    let engine = state
        .registry
        .find(provider)
        .map(|e| t(e.display_name_key()).to_string())
        .unwrap_or_else(|| provider.as_str().to_string());
    let (key, color) = if current == Some(provider) {
        ("ConnectionImport_Engine", p.ink)
    } else {
        ("ConnectionImport_SwitchEngine", p.warning)
    };
    ui.label(RichText::new(tf(key, &[&engine])).color(color));
    ui.add_space(6.0);
    let heading = |ui: &mut Ui, text: String| {
        ui.label(
            RichText::new(text)
                .family(theme::semibold_family())
                .size(12.5)
                .color(p.ink_muted),
        );
    };
    heading(ui, t("ConnectionImport_Recognised").to_string());
    egui::Grid::new("connection_import_recognised")
        .num_columns(3)
        .spacing([14.0, 4.0])
        .show(ui, |ui| {
            for item in &imported.recognised {
                ui.label(
                    RichText::new(format!("{}  {}", icons::SUCCESS, item.key)).color(p.success),
                );
                ui.label(t(item.field_key));
                ui.add(egui::Label::new(item.shown_value.as_str()).truncate());
                ui.end_row();
            }
        });
    if !imported.ignored.is_empty() {
        ui.add_space(6.0);
        heading(ui, t("ConnectionImport_Ignored").to_string());
        egui::Grid::new("connection_import_ignored")
            .num_columns(2)
            .spacing([14.0, 4.0])
            .show(ui, |ui| {
                for item in &imported.ignored {
                    ui.label(
                        RichText::new(format!("{}  {}", icons::WARNING, item.key)).color(p.warning),
                    );
                    ui.label(RichText::new(t(item.reason.key())).color(p.ink_muted));
                    ui.end_row();
                }
            });
    }
}

/// Development / Staging / Production as one segmented control, each in its colour so the
/// choice reads at a glance.
fn environment_picker(ui: &mut Ui, current: &mut ConnectionEnvironment) {
    let p = Palette::of(ui.ctx());
    let height = 34.0;
    let width = ui.available_width().min(480.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let radius = egui::CornerRadius::same(theme::RADIUS_SM);
    ui.painter().rect(
        rect,
        radius,
        p.surface,
        egui::Stroke::new(1.0, p.border_strong),
        egui::StrokeKind::Inside,
    );
    let count = ConnectionEnvironment::ALL.len() as f32;
    let segment = rect.width() / count;
    for (i, env) in ConnectionEnvironment::ALL.into_iter().enumerate() {
        let r = egui::Rect::from_min_size(
            egui::pos2(rect.left() + segment * i as f32, rect.top()),
            egui::vec2(segment, height),
        )
        .shrink(3.0);
        let response = ui
            .interact(
                r,
                ui.scope_id().with(("env_segment", i)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let color = p.environment(env);
        let selected = *current == env;
        let label = t(env.key());
        // The segments are one radio group: each is named after its environment.
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, label)
        });
        let (fill, fg) = if selected {
            // Dark themes use light environment colours: dark text keeps the contrast.
            (color, if p.dark { p.surface } else { p.on_accent })
        } else if response.hovered() {
            (p.surface_hover, p.ink)
        } else {
            (egui::Color32::TRANSPARENT, p.ink)
        };
        ui.painter()
            .rect_filled(r, egui::CornerRadius::same(6), fill);
        let font = egui::FontId::new(13.0, theme::semibold_family());
        let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
        let dot = 8.0;
        let total = dot + 8.0 + galley.size().x;
        let x = r.center().x - total / 2.0;
        ui.painter().circle_filled(
            egui::pos2(x + dot / 2.0, r.center().y),
            dot / 2.0,
            if selected { fg } else { color },
        );
        ui.painter().galley(
            egui::pos2(x + dot + 8.0, r.center().y - galley.size().y / 2.0),
            galley,
            fg,
        );
        if response.clicked() {
            *current = env;
        }
    }
}

impl Overlay for ConnectionEditor {
    fn width(&self) -> f32 {
        self.size.x
    }

    fn panes_size(&mut self) -> Option<&mut egui::Vec2> {
        Some(&mut self.size)
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        if self.poll(state) == OverlayResult::Close {
            return OverlayResult::Close;
        }
        if self.busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        let title = format!(
            "{} — {}",
            if self.is_edit {
                t("Connection_EditTitle")
            } else {
                t("Connection_Title")
            },
            t(self.tab.title_key())
        );
        let tab = self.tab;
        let mut data = (&mut *self, &mut *state);
        let result = panes::show(
            ui,
            (236.0, &title),
            tab,
            &mut data,
            |ui, (me, state)| me.sidebar(ui, state),
            |ui, (me, state)| {
                if let Status::Failed(title, message) = &me.status {
                    let p = Palette::of(ui.ctx());
                    egui::Frame::new()
                        .fill(p.danger_soft)
                        .stroke(egui::Stroke::new(1.0, p.danger.gamma_multiply(0.4)))
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(icons::ERROR).color(p.danger).size(16.0));
                                ui.label(RichText::new(title).family(theme::semibold_family()));
                            });
                            ui.add(
                                egui::Label::new(RichText::new(message).size(12.5))
                                    .wrap()
                                    .selectable(true),
                            );
                        });
                    ui.add_space(12.0);
                }
                ui.add_enabled_ui(!me.busy(), |ui| match tab {
                    Tab::General => me.general_tab(ui, state),
                    other => {
                        if other == Tab::Safety {
                            me.environment_card(ui);
                        }
                        let provider = me.provider.as_ref().map(|p| p.as_str().to_string());
                        connection_form::tab(ui, other, &mut me.values, provider.as_deref());
                    }
                });
            },
            |ui, (me, state)| me.footer(ui, state),
        );
        if self.import.is_some() {
            self.import_dialog(ui, state);
        }
        result
    }

    fn cancel(&mut self, state: &mut AppState) -> bool {
        // Escape closes the import dialog first, the editor only after.
        if self.import.take().is_some() {
            return false;
        }
        if let Some(test) = self.test.take() {
            test.cancel();
        }
        if let Some(connect) = self.connect.take() {
            // A connection that opens after all is closed by the shell.
            connect.cancel();
            state.abandoned_connects.push(connect);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_compare() {
        assert_ne!(Status::Working("a".into()), Status::None);
    }
}
