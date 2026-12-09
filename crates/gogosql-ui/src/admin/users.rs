//! Users, roles and privileges and the grant wizard:
//! pick an action, the account, the privileges and objects; the statements are previewed and
//! applied through [`super::apply_sql::ApplySql`]. The account list is read from the engine's
//! users view so the grantee can be chosen rather than typed. Grant and Revoke can be narrowed
//! to chosen columns of one table (`GRANT SELECT (a, b) ON t`) where the engine has column
//! privileges; started on a table, its columns are read and offered as check boxes.
//! When the objects name one table, the column grants it already has are read in the
//! background and listed (grantee, privilege, columns), each with a Revoke button; choosing a
//! grantee pre-ticks the privileges and columns it holds.

use super::apply_sql::ApplySql;
use crate::i18n::{t, tf};
use crate::overlays::{Overlay, OverlayResult};
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::{self, Palette};
use crate::widgets::AccentButton;
use egui::{RichText, Ui};
use gogosql_abstractions::{BackgroundTaskCategory, BackgroundTaskDescriptor, MetadataNode};
use gogosql_data::Session;
use gogosql_data::admin::written_account;
use gogosql_data::admin::{AdminView, ColumnGrant};
use std::collections::BTreeSet;
use std::sync::Arc;

/// The accessible name of a text field.
fn named(name: String) -> egui::WidgetInfo {
    egui::WidgetInfo::labeled(egui::Role::TextInput, true, name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    CreateUser,
    CreateRole,
    ChangePassword,
    DropUser,
    Grant,
    Revoke,
    GrantRole,
    CopyUser,
}

impl Action {
    const ALL: [Action; 8] = [
        Self::CreateUser,
        Self::CreateRole,
        Self::ChangePassword,
        Self::DropUser,
        Self::Grant,
        Self::Revoke,
        Self::GrantRole,
        Self::CopyUser,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::CreateUser => "Admin_User_Create",
            Self::CreateRole => "Admin_User_CreateRole",
            Self::ChangePassword => "Admin_User_Password",
            Self::DropUser => "Admin_User_Drop",
            Self::Grant => "Admin_User_Grant",
            Self::Revoke => "Admin_User_Revoke",
            Self::GrantRole => "Admin_User_GrantRole",
            Self::CopyUser => "Admin_User_Copy",
        }
    }
}

pub struct UsersAndRoles {
    session: Arc<Session>,
    action: Action,
    name: String,
    password: String,
    role: String,
    privileges: BTreeSet<String>,
    objects: String,
    with_grant: bool,
    accounts: Vec<String>,
    loading: Option<Pending<Vec<String>>>,
    started: bool,
    /// The table the wizard was started on, whose columns are offered.
    table: Option<MetadataNode>,
    table_columns: Vec<String>,
    columns_loading: Option<Pending<Vec<String>>>,
    /// The columns ticked (from `table_columns`), or typed when the columns are not known.
    columns: BTreeSet<String>,
    columns_text: String,
    /// The table (`schema`, `name`) whose column grants are shown, read or being read.
    grants_table: Option<(Option<String>, String)>,
    grants: Result<Vec<ColumnGrant>, String>,
    grants_loading: Option<Pending<Vec<ColumnGrant>>>,
    /// The account the grants were last pre-ticked for (lower case).
    prefilled_for: Option<String>,
    /// Whether the objects field had the focus last frame (no reading while typing).
    objects_editing: bool,
    /// The problem and the preview's readiness, with a hash of the inputs they were built from.
    checked: Option<(u64, Option<&'static str>, bool)>,
    /// Why the account list or the table's columns could not be read.
    read_failure: Option<String>,
    /// "Copy user": the source account (trimmed) and the roles it is a member of, once read.
    source_roles: Option<(String, Result<Vec<String>, String>)>,
    /// The source account whose roles are being read.
    roles_loading: Option<(String, Pending<Vec<String>>)>,
}

/// What the preview shows in place of a password.
const PASSWORD_MASK: &str = "********";

/// Splits `a.b."c.d"` into its parts with the quotes removed: the import wizard's reader, the
/// one place that owns the rule (a doubled closing quote inside quotes stands for one).
use crate::overlays::import_wizard::split_name as split_qualified;

/// The objects of a comma-separated list, trimmed, empty ones left out. A comma inside a quoted
/// name (`"a,b"`, `[a,b]`, `` `a,b` ``) belongs to the name, so a table called `a,b` stays one
/// object.
fn object_list(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut close: Option<char> = None;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match close {
            // A doubled closing quote closes and reopens at once: no special case needed.
            Some(q) if c == q => close = None,
            Some(_) => {}
            None => match c {
                '"' => close = Some('"'),
                '`' => close = Some('`'),
                '[' => close = Some(']'),
                ',' => {
                    out.push(text[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    out.push(text[start..].trim());
    out.retain(|o| !o.is_empty());
    out
}

impl UsersAndRoles {
    pub fn new(session: Arc<Session>) -> Self {
        Self {
            session,
            action: Action::CreateUser,
            name: String::new(),
            password: String::new(),
            role: String::new(),
            privileges: BTreeSet::new(),
            objects: String::new(),
            with_grant: false,
            accounts: Vec::new(),
            loading: None,
            started: false,
            table: None,
            table_columns: Vec::new(),
            columns_loading: None,
            columns: BTreeSet::new(),
            columns_text: String::new(),
            grants_table: None,
            grants: Ok(Vec::new()),
            grants_loading: None,
            prefilled_for: None,
            objects_editing: false,
            checked: None,
            read_failure: None,
            source_roles: None,
            roles_loading: None,
        }
    }

    /// The one table the objects name (`schema`, `table`), when they name exactly one and the
    /// engine has column privileges.
    fn grants_target(&self) -> Option<(Option<String>, String)> {
        if self
            .session
            .provider()
            .admin()
            .column_privileges()
            .is_empty()
        {
            return None;
        }
        let objects = object_list(&self.objects);
        let [object] = objects.as_slice() else {
            return None;
        };
        let mut parts = split_qualified(object);
        let table = parts.pop().filter(|t| !t.is_empty())?;
        Some((parts.pop().filter(|s| !s.is_empty()), table))
    }

    /// Reads the column grants of the objects' table in the background when it changed.
    fn load_grants(&mut self, state: &AppState) {
        if !matches!(self.action, Action::Grant | Action::Revoke)
            || self.objects_editing
            || self.grants_loading.is_some()
        {
            return;
        }
        let target = self.grants_target();
        if target == self.grants_table {
            return;
        }
        self.grants_table = target.clone();
        self.grants = Ok(Vec::new());
        self.prefilled_for = None;
        let Some((schema, table)) = target else {
            return;
        };
        let s = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(s.id().to_string());
        self.grants_loading = Some(state.spawn(descriptor, move |_, cancel| {
            ColumnGrant::read(&s, schema.as_deref(), &table, cancel)
        }));
    }

    /// Ticks the privileges and columns the chosen account already holds on the table, once
    /// per account.
    fn prefill(&mut self) {
        let name = self.name.trim().to_ascii_lowercase();
        if self.prefilled_for.as_deref() == Some(name.as_str()) {
            return;
        }
        let Ok(grants) = &self.grants else { return };
        let held: Vec<&ColumnGrant> = grants.iter().filter(|g| g.is_for(&name)).collect();
        self.prefilled_for = Some(name);
        if held.is_empty() {
            return;
        }
        self.privileges = held.iter().map(|g| g.privilege.clone()).collect();
        let columns: BTreeSet<String> = held
            .iter()
            .flat_map(|g| g.columns.iter().cloned())
            .collect();
        self.columns_text = columns.iter().cloned().collect::<Vec<_>>().join(", ");
        self.columns = columns;
    }

    /// The statement revoking one listed grant: column by column where the engine can, the
    /// privilege on the whole table otherwise.
    fn revoke_sql(&self, grant: &ColumnGrant) -> Option<String> {
        let admin = self.session.provider().admin();
        let d = self.session.dialect();
        // The table the listed grants were read for, not the objects text as it is now: the
        // text may have been edited since, and the Revoke must hit the table shown.
        let (schema, table) = self.grants_table.as_ref()?;
        let object = d.qualified_name(schema.as_deref(), table);
        let object = object.as_str();
        let columns: Vec<&str> = if admin.revokes_columns() {
            grant.columns.iter().map(String::as_str).collect()
        } else {
            Vec::new()
        };
        let privileges = gogosql_data::admin::on_columns(
            d.as_ref(),
            std::slice::from_ref(&grant.privilege),
            &columns,
        );
        admin
            .revoke(d.as_ref(), &privileges, Some(object), &grant.grantee)
            .map(|sql| sql + ";")
    }

    /// The table's existing column grants, each with its Revoke button.
    fn grants_ui(&mut self, ui: &mut Ui, state: &mut AppState, p: &Palette) {
        if self.grants_table.is_none() {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Admin_User_ColumnGrants")).color(p.muted));
            if self.grants_loading.is_none()
                && ui.button(t("Admin_User_ColumnGrantsRefresh")).clicked()
            {
                self.grants_table = None;
            }
        });
        if self.grants_loading.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(t("Admin_User_ColumnGrantsLoading")).color(p.muted));
            });
            return;
        }
        let grants = match &self.grants {
            Err(e) => {
                ui.label(RichText::new(tf("Admin_User_ColumnGrantsFailed", &[e])).color(p.danger));
                return;
            }
            Ok(g) if g.is_empty() => {
                ui.label(RichText::new(t("Admin_User_ColumnGrantsNone")).color(p.muted));
                return;
            }
            Ok(g) => g,
        };
        let whole_table = !self.session.provider().admin().revokes_columns();
        let mut revoke = None;
        egui::ScrollArea::vertical()
            .id_salt("users_column_grants")
            .max_height(130.0)
            .show(ui, |ui| {
                egui::Grid::new("users_column_grants_grid")
                    .num_columns(4)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        for grant in grants {
                            ui.label(&grant.grantee);
                            ui.label(&grant.privilege);
                            ui.label(grant.columns.join(", "));
                            let name = tf(
                                "Admin_User_ColumnGrantRevokeName",
                                &[&grant.privilege, &grant.grantee],
                            );
                            let mut r = ui.button(t("Admin_User_ColumnGrantRevoke"));
                            r = r.on_hover_text(if whole_table {
                                t("Admin_User_NoColumnRevoke").to_string()
                            } else {
                                name.clone()
                            });
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, &name)
                            });
                            if r.clicked() {
                                revoke = Some(grant.clone());
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(grant) = revoke
            && let Some(sql) = self.revoke_sql(&grant)
        {
            // The list is read again once the dialog has been shown: Refresh after applying.
            let title = tf(
                "Admin_User_ColumnGrantRevokeName",
                &[&grant.privilege, &grant.grantee],
            );
            state.send(
                ApplySql::new(self.session.clone(), title, sql)
                    .destructive()
                    .boxed(),
            );
        }
    }

    /// The columns chosen for a column privilege (none: the privilege is on the whole object).
    fn chosen_columns(&self) -> Vec<String> {
        if self.table_columns.is_empty() {
            self.columns_text
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            self.columns.iter().cloned().collect()
        }
    }

    /// Why the statement cannot be built, as a localization key: a password the engine refuses,
    /// or columns that cannot be used. One place owns the rule, so the preview button and the
    /// warning shown under the form always agree.
    fn problem(&self) -> Option<&'static str> {
        if matches!(
            self.action,
            Action::CreateUser | Action::ChangePassword | Action::CopyUser
        ) && let Some(refusal) = self
            .session
            .provider()
            .admin()
            .password_refusal(&self.password)
        {
            return Some(refusal);
        }
        if !matches!(self.action, Action::Grant | Action::Revoke)
            || self.chosen_columns().is_empty()
        {
            return None;
        }
        let admin = self.session.provider().admin();
        let allowed = admin.column_privileges();
        if allowed.is_empty() {
            return Some("Admin_User_NoColumnPrivileges");
        }
        if self.action == Action::Revoke && !admin.revokes_columns() {
            return Some("Admin_User_NoColumnRevoke");
        }
        if object_list(&self.objects).len() != 1 {
            return Some("Admin_User_ColumnsOneTable");
        }
        if self
            .privileges
            .iter()
            .any(|p| !allowed.contains(&p.as_str()))
        {
            return Some("Admin_User_ColumnPrivilegeOnly");
        }
        None
    }

    /// The roles read for `source`, when they are (not while they are read, nor after a failure).
    fn roles_of(&self, source: &str) -> Option<&[String]> {
        match &self.source_roles {
            Some((of, Ok(roles))) if of == source => Some(roles),
            _ => None,
        }
    }

    /// Whether the engine can list an account's roles, which "Copy user" needs.
    fn can_copy(&self) -> bool {
        self.session.provider().admin().can_read_role_memberships()
    }

    /// Reads the roles of the "Copy user" source in the background when it changed.
    fn load_source_roles(&mut self, state: &AppState) {
        if let Some((of, pending)) = &self.roles_loading
            && let Some(read) = pending.poll()
        {
            let of = of.clone();
            self.roles_loading = None;
            match read {
                Err(e) if e.is_cancelled() => {}
                read => {
                    self.source_roles = Some((
                        of,
                        read.map_err(|e| crate::results::file_io::error_text(&e)),
                    ));
                }
            }
        }
        let source = self.role.trim();
        if self.action != Action::CopyUser
            || source.is_empty()
            || self.roles_loading.is_some()
            || self
                .source_roles
                .as_ref()
                .is_some_and(|(of, _)| of == source)
        {
            return;
        }
        if !self.can_copy() {
            return;
        }
        let account = source.to_string();
        let s = self.session.clone();
        let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
            .category(BackgroundTaskCategory::Metadata)
            .owner(s.id().to_string());
        let pending = state.spawn(descriptor, move |_, cancel| {
            let (admin, dialect) = (s.provider().admin(), s.dialect());
            s.with_connection_cancellable(cancel, |c| {
                admin.read_role_memberships(c, dialect.as_ref(), &account)
            })
        });
        self.roles_loading = Some((source.to_string(), pending));
    }

    /// What "Copy user" will grant: the source's roles, or why they are not known yet.
    fn copy_roles_ui(&self, ui: &mut Ui, p: &Palette) {
        let source = self.role.trim();
        if source.is_empty() {
            return;
        }
        let (text, color) = match &self.source_roles {
            Some((of, Ok(roles))) if of == source && roles.is_empty() => {
                (t("Admin_User_CopyNoRoles").to_string(), p.muted)
            }
            Some((of, Ok(roles))) if of == source => {
                (tf("Admin_User_CopyRoles", &[&roles.join(", ")]), p.muted)
            }
            Some((of, Err(e))) if of == source => {
                (tf("Admin_User_CopyRolesFailed", &[e]), p.danger)
            }
            _ => (t("Admin_User_CopyRolesLoading").to_string(), p.muted),
        };
        ui.label(RichText::new(text).size(12.0).color(color));
    }

    /// The grant wizard on objects chosen in the explorer.
    pub fn grant_on(session: Arc<Session>, nodes: Vec<MetadataNode>) -> Self {
        let mut me = Self::new(session);
        me.action = Action::Grant;
        me.objects = nodes
            .iter()
            .map(|n| n.qualified_name.clone().unwrap_or_else(|| n.name.clone()))
            .collect::<Vec<_>>()
            .join(", ");
        me.privileges.insert("SELECT".into());
        if let [node] = nodes.as_slice()
            && node.is_relation()
        {
            me.table = Some(node.clone());
        }
        me
    }

    /// A hash of every input the statement is built from.
    fn inputs_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            self.action.key(),
            &self.name,
            &self.password,
            &self.role,
            &self.privileges,
            &self.objects,
            self.with_grant,
            &self.columns,
            &self.columns_text,
            self.table_columns.len(),
            &self.source_roles,
        )
            .hash(&mut h);
        h.finish()
    }

    /// The problem with the form and whether a statement can be built, recomputed only when an
    /// input changed.
    fn check(&mut self) -> (Option<&'static str>, bool) {
        let hash = self.inputs_hash();
        if let Some((at, problem, ready)) = self.checked
            && at == hash
        {
            return (problem, ready);
        }
        let problem = self.problem();
        let ready = problem.is_none() && self.sql_with(&self.password).is_some();
        self.checked = Some((hash, problem, ready));
        (problem, ready)
    }

    /// Whether the action carries the password typed.
    fn has_password(&self) -> bool {
        matches!(
            self.action,
            Action::CreateUser | Action::ChangePassword | Action::CopyUser
        ) && !self.password.is_empty()
    }

    /// The preview dialog: a statement holding a password is shown with the password masked and
    /// runs as prepared, never copied or opened in an editor.
    fn preview(&self) -> Option<ApplySql> {
        if self.problem().is_some() {
            return None;
        }
        let real = self.sql_with(&self.password)?;
        let title = t(self.action.key());
        let mut dialog = if self.has_password() {
            let masked = self.sql_with(PASSWORD_MASK)?;
            let dialect = self.session.dialect();
            let split = |sql: &str| -> Vec<String> {
                dialect.split(sql).into_iter().map(|s| s.text).collect()
            };
            let (statements, masked_statements) = (split(&real), split(&masked));
            ApplySql::new(self.session.clone(), title, String::new()).secret_statements(
                masked,
                statements,
                masked_statements,
                &self.password,
            )
        } else {
            ApplySql::new(self.session.clone(), title, real)
        };
        if matches!(self.action, Action::DropUser | Action::Revoke) {
            dialog = dialog.destructive();
        }
        Some(dialog)
    }

    /// The statement for the form, with `password` as the password.
    fn sql_with(&self, password: &str) -> Option<String> {
        let admin = self.session.provider().admin();
        let d = self.session.dialect();
        let d = d.as_ref();
        let name = self.name.trim();
        if name.is_empty() {
            return None;
        }
        let privileges: Vec<String> = self.privileges.iter().cloned().collect();
        let columns = self.chosen_columns();
        let column_refs: Vec<&str> = columns.iter().map(String::as_str).collect();
        let privileges = gogosql_data::admin::on_columns(d, &privileges, &column_refs);
        let objects = object_list(&self.objects);
        let per_object = |f: &dyn Fn(Option<&str>) -> Option<String>| -> Option<String> {
            let parts: Vec<String> = if objects.is_empty() {
                f(None).into_iter().collect()
            } else {
                objects.iter().filter_map(|o| f(Some(o))).collect()
            };
            (!parts.is_empty()).then(|| parts.join(";\n") + ";")
        };
        match self.action {
            Action::CreateUser => admin.create_user(d, name, password),
            Action::CreateRole => admin.create_role(d, name),
            Action::ChangePassword => admin.change_password(d, name, password),
            Action::DropUser => admin.drop_user(d, name),
            Action::Grant => per_object(&|o| admin.grant(d, &privileges, o, name, self.with_grant)),
            Action::Revoke => per_object(&|o| admin.revoke(d, &privileges, o, name)),
            Action::GrantRole => admin.grant_role(d, self.role.trim(), name),
            Action::CopyUser => {
                // A copy is a new login granted the roles the source account is a member of
                // (read in the background): never the source account itself.
                let create = admin.create_user(d, name, password)?;
                let source = self.role.trim();
                if source.is_empty() {
                    return Some(create);
                }
                let roles = self.roles_of(source)?;
                let mut sql = create + ";";
                for role in roles {
                    sql.push('\n');
                    sql.push_str(&admin.grant_role(d, role, name)?);
                    sql.push(';');
                }
                Some(sql)
            }
        }
    }
}

impl Overlay for UsersAndRoles {
    fn width(&self) -> f32 {
        640.0
    }

    fn ui(&mut self, ui: &mut Ui, state: &mut AppState) -> OverlayResult {
        let p = Palette::of(ui.ctx());
        let mut result = OverlayResult::Keep;
        if !self.started {
            self.started = true;
            if let Some(sql) = self
                .session
                .provider()
                .admin()
                .view_query(AdminView::UsersAndRoles)
            {
                let s = self.session.clone();
                let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                    .category(BackgroundTaskCategory::Metadata)
                    .owner(s.id().to_string());
                self.loading = Some(state.spawn(descriptor, move |_, cancel| {
                    s.with_connection_cancellable(cancel, |c| c.query_strings(&sql, &[]))
                }));
            }
        }
        match take_finished(&mut self.loading) {
            Some(Ok(accounts)) => self.accounts = accounts,
            Some(Err(e)) if !e.is_cancelled() => {
                self.read_failure = Some(crate::results::file_io::error_text(&e));
            }
            _ => {}
        }
        if let Some(node) = self.table.take() {
            let s = self.session.clone();
            let descriptor = BackgroundTaskDescriptor::new("Metadata_Loading")
                .category(BackgroundTaskCategory::Metadata)
                .owner(s.id().to_string());
            self.columns_loading = Some(state.spawn(descriptor, move |_, cancel| {
                if cancel.is_cancelled() {
                    return Err(gogosql_abstractions::GgsError::Cancelled);
                }
                Ok(s.table_definition(&node)?
                    .map(|t| t.columns.into_iter().map(|c| c.name).collect())
                    .unwrap_or_default())
            }));
        }
        match take_finished(&mut self.columns_loading) {
            Some(Ok(columns)) => self.table_columns = columns,
            Some(Err(e)) if !e.is_cancelled() => {
                self.read_failure = Some(crate::results::file_io::error_text(&e));
            }
            _ => {}
        }
        if let Some(read) = take_finished(&mut self.grants_loading) {
            self.grants = read.map_err(|e| crate::results::file_io::error_text(&e));
            self.prefilled_for = None;
        }
        self.load_grants(state);
        self.load_source_roles(state);
        if self.grants_loading.is_none() {
            self.prefill();
        }
        ui.label(
            RichText::new(t("Admin_UsersRoles"))
                .size(18.0)
                .family(theme::semibold_family()),
        );
        // The accounts or the table's columns could not be read: typing them still works.
        if let Some(failure) = &self.read_failure {
            ui.label(RichText::new(failure).size(12.0).color(p.danger));
        }
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let can_copy = self.can_copy();
            for a in Action::ALL {
                let enabled = a != Action::CopyUser || can_copy;
                let r = ui.add_enabled(
                    enabled,
                    egui::Button::selectable(self.action == a, t(a.key())),
                );
                if r.on_disabled_hover_text(t("Admin_User_CopyUnsupported"))
                    .clicked()
                {
                    self.action = a;
                }
            }
        });
        ui.add_space(8.0);
        egui::Grid::new("users_form")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(t("Admin_User_Name"));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(240.0))
                        .widget_info(|| named(t("Admin_User_Name").to_string()));
                    if !self.accounts.is_empty() {
                        let named = egui::ComboBox::from_id_salt("users_pick")
                            .selected_text("…")
                            .show_ui(ui, |ui| {
                                for a in &self.accounts {
                                    if ui.selectable_label(false, a).clicked() {
                                        // Catalogue names are exact: written so they never fold.
                                        self.name =
                                            written_account(self.session.dialect().as_ref(), a);
                                    }
                                }
                            });
                        crate::widgets::name_combo(&named.response, t("Admin_User_Name"));
                    }
                });
                ui.end_row();
                if matches!(
                    self.action,
                    Action::CreateUser | Action::ChangePassword | Action::CopyUser
                ) {
                    ui.label(t("Connection_Password"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.password)
                            .password(true)
                            .desired_width(240.0),
                    )
                    .widget_info(|| named(t("Connection_Password").to_string()));
                    ui.end_row();
                }
                if matches!(self.action, Action::GrantRole | Action::CopyUser) {
                    ui.label(if self.action == Action::CopyUser {
                        t("Admin_User_Source")
                    } else {
                        t("Admin_User_Role")
                    });
                    ui.horizontal(|ui| {
                        let caption = if self.action == Action::CopyUser {
                            t("Admin_User_Source")
                        } else {
                            t("Admin_User_Role")
                        };
                        ui.add(egui::TextEdit::singleline(&mut self.role).desired_width(240.0))
                            .widget_info(|| named(caption.to_string()));
                        if !self.accounts.is_empty() {
                            let named = egui::ComboBox::from_id_salt("roles_pick")
                                .selected_text("…")
                                .show_ui(ui, |ui| {
                                    for a in &self.accounts {
                                        if ui.selectable_label(false, a).clicked() {
                                            self.role =
                                                written_account(self.session.dialect().as_ref(), a);
                                        }
                                    }
                                });
                            crate::widgets::name_combo(&named.response, caption);
                        }
                    });
                    ui.end_row();
                }
                if matches!(self.action, Action::Grant | Action::Revoke) {
                    ui.label(t("Admin_User_Objects"));
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.objects)
                            .hint_text(t("Admin_User_ObjectsHint"))
                            .desired_width(360.0),
                    );
                    r.widget_info(|| named(t("Admin_User_Objects").to_string()));
                    self.objects_editing = r.has_focus();
                    ui.end_row();
                }
            });
        if matches!(self.action, Action::Grant | Action::Revoke) {
            ui.add_space(6.0);
            ui.label(RichText::new(t("Admin_User_Privileges")).color(p.muted));
            egui::ScrollArea::vertical()
                .max_height(160.0)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for privilege in self.session.provider().admin().privileges() {
                            let mut on = self.privileges.contains(privilege);
                            if ui.checkbox(&mut on, privilege).changed() {
                                if on {
                                    self.privileges.insert(privilege.to_string());
                                } else {
                                    self.privileges.remove(privilege);
                                }
                            }
                        }
                    });
                });
            if self.action == Action::Grant {
                ui.checkbox(&mut self.with_grant, t("Admin_User_WithGrant"));
            }
            let column_privileges = self.session.provider().admin().column_privileges();
            ui.add_space(6.0);
            ui.label(RichText::new(t("Admin_User_Columns")).color(p.muted));
            if column_privileges.is_empty() {
                ui.label(RichText::new(t("Admin_User_NoColumnPrivileges")).color(p.muted));
            } else if self.table_columns.is_empty() {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.columns_text)
                        .hint_text(t("Admin_User_ColumnsHint"))
                        .desired_width(360.0),
                );
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::TextInput, true, t("Admin_User_Columns"))
                });
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("users_columns")
                    .max_height(110.0)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for column in &self.table_columns {
                                let mut on = self.columns.contains(column);
                                if ui.checkbox(&mut on, column).changed() {
                                    if on {
                                        self.columns.insert(column.clone());
                                    } else {
                                        self.columns.remove(column);
                                    }
                                }
                            }
                        });
                    });
            }
            self.grants_ui(ui, state, p);
        }
        if self.action == Action::CopyUser {
            self.copy_roles_ui(ui, p);
        }
        let (problem, ready) = self.check();
        if let Some(problem) = problem {
            ui.label(RichText::new(t(problem)).color(p.warning));
        }
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), crate::overlays::FOOTER_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(AccentButton::new(t("Admin_Preview")).enabled(ready))
                    .clicked()
                    && let Some(dialog) = self.preview()
                {
                    state.send(dialog.boxed());
                }
                if ui.button(t("Common_Close")).clicked() {
                    result = OverlayResult::Close;
                }
            },
        );
        result
    }
}

#[cfg(test)]
mod split_tests {
    use super::split_qualified;

    #[test]
    fn keeps_doubled_quotes_inside_a_quoted_part() {
        assert_eq!(split_qualified(r#"s."a""b""#), ["s", r#"a"b"#]);
        assert_eq!(split_qualified("[x]]y].`p``q`"), ["x]y", "p`q"]);
        assert_eq!(split_qualified(r#"a."c.d""#), ["a", "c.d"]);
    }
}

#[cfg(test)]
mod password_tests {
    use super::*;

    #[test]
    fn the_preview_masks_the_password_and_runs_the_real_one() {
        let provider = gogosql_providers::registry()
            .get_required(&gogosql_abstractions::ProviderId::new("postgresql"))
            .expect("postgresql provider");
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "pg".into(),
            provider_id: gogosql_abstractions::ProviderId::new("postgresql"),
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        let mut form = UsersAndRoles::new(Arc::new(Session::new(provider, descriptor)));
        form.name = "alice".into();
        form.password = "Sup3r-secret!".into();
        let dialog = form.preview().expect("a statement");
        let (shown, prepared, sensitive) = dialog.shown_and_prepared();
        assert!(sensitive);
        assert!(!shown.contains("Sup3r-secret!"), "{shown}");
        assert!(shown.contains(PASSWORD_MASK));
        let prepared = prepared.expect("prepared statements");
        assert!(prepared.iter().any(|s| s.contains("Sup3r-secret!")));

        // The run log, its errors included, shows only the masked statements.
        let info = |index: usize, text: &str| gogosql_abstractions::StatementInfo {
            index,
            text: text.trim().trim_end_matches(';').to_string(),
            start_offset: 0,
            length: text.len(),
            start_line: 1,
            kind: Default::default(),
        };
        let mut results = Vec::new();
        for (index, text) in prepared.iter().enumerate() {
            results.push(gogosql_abstractions::StatementResult::SchemaChange {
                statement: info(index, text),
                elapsed: Default::default(),
            });
            results.push(gogosql_abstractions::StatementResult::Error {
                statement: info(index, text),
                elapsed: Default::default(),
                error: gogosql_abstractions::ErrorDetail::new("Er_LinkRefusedReason")
                    .arg(format!("syntax error in {}", text.trim())),
            });
        }
        // A driver quoting only a fragment, in the SQL literal's spelling or as typed.
        results.push(gogosql_abstractions::StatementResult::Error {
            statement: info(0, &prepared[0]),
            elapsed: Default::default(),
            error: gogosql_abstractions::ErrorDetail::new("Er_LinkRefusedReason")
                .arg("near 'PASSWORD 'Sup3r-secret!'' at line 1"),
        });
        let failure = format!("failed: {} / near Sup3r-secret!", prepared[0]);
        let log = dialog.log_of(&results, Some(&failure));
        assert!(!log.contains("Sup3r-secret!"), "{log}");
        for line in log.lines() {
            assert!(!line.contains("Sup3r-secret!"), "{line}");
        }
        assert!(log.contains(PASSWORD_MASK), "{log}");
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    fn form(provider: &str) -> UsersAndRoles {
        let id = gogosql_abstractions::ProviderId::new(provider);
        let p = gogosql_providers::registry()
            .get_required(&id)
            .expect("provider");
        let descriptor = gogosql_abstractions::ConnectionDescriptor {
            id: uuid::Uuid::new_v4(),
            display_name: "db".into(),
            provider_id: id,
            parameters: Default::default(),
            environment: Default::default(),
            is_read_only: false,
        };
        UsersAndRoles::new(Arc::new(Session::new(p, descriptor)))
    }

    #[test]
    fn a_copy_grants_the_source_roles_never_the_source_itself() {
        let mut f = form("postgresql");
        f.action = Action::CopyUser;
        f.name = "bob".into();
        f.password = "Secret-123!".into();
        f.role = "alice".into();
        // Not read yet: no statement.
        assert!(f.sql_with("x").is_none());
        f.source_roles = Some(("alice".into(), Ok(vec!["reader".into(), "writer".into()])));
        let sql = f.sql_with("x").expect("a statement");
        assert!(sql.contains("GRANT \"reader\" TO \"bob\""), "{sql}");
        assert!(sql.contains("GRANT \"writer\" TO \"bob\""), "{sql}");
        assert!(!sql.contains("\"alice\""), "{sql}");
        // Roles read for another account do not count.
        f.role = "carol".into();
        assert!(f.sql_with("x").is_none());
        // A failed read builds nothing.
        f.source_roles = Some(("carol".into(), Err("denied".into())));
        assert!(f.sql_with("x").is_none());
    }

    #[test]
    fn an_engine_without_roles_cannot_copy() {
        assert!(form("postgresql").can_copy());
        assert!(!form("sqlite").can_copy());
    }

    #[test]
    fn quoted_names_keep_their_commas() {
        assert_eq!(
            object_list(r#" "s"."a,b" , [x,y].t,`p,q`, plain ,"#),
            [r#""s"."a,b""#, "[x,y].t", "`p,q`", "plain"]
        );
        assert_eq!(object_list(r#""a"",b", c"#), [r#""a"",b""#, "c"]);
        let mut f = form("postgresql");
        f.objects = r#""s"."a,b""#.into();
        assert_eq!(f.grants_target(), Some((Some("s".into()), "a,b".into())));
    }
}
