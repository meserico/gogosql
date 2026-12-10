//! The administration entries of the explorer's context menus:
//! "Script as", rename/truncate/drop, maintenance, statistics and dependencies, schema and
//! database management, server views, backup, users, transfer and compare. Every entry asks the
//! engine's [`gogosql_data::admin::ObjectAdmin`] strategy; where the engine cannot do a thing
//! the entry is shown disabled with the reason on hover.

use super::apply_sql::ApplySql;
use super::loader::LoadThen;
use crate::commands::{AppCommand, EditorRequest};
use crate::i18n::{t, tf};
use crate::icons;
use egui::Ui;
use gogosql_abstractions::{GgsError, MetadataNode, MetadataNodeKind, ScriptKind};
use gogosql_data::Session;
use gogosql_data::admin::{
    AdminView, CheckRoute, DataScript, DropBehaviour, MaintenanceOp, ObjectAdmin,
    ddl_with_commented_drop,
};
use std::sync::Arc;

/// A menu entry; disabled (with `reason` on hover) when `enabled` is false.
fn entry(ui: &mut Ui, icon: &str, text: &str, enabled: bool, reason: &str) -> bool {
    let r = ui.add_enabled(enabled, egui::Button::new(format!("{icon}  {text}")));
    let r = if enabled {
        r
    } else {
        r.on_disabled_hover_text(reason)
    };
    if r.clicked() {
        ui.close();
        true
    } else {
        false
    }
}

fn unsupported() -> String {
    t("Admin_NotSupported").to_string()
}

/// Opens SQL in a new editor; `run` only for read-only queries.
pub fn open_query(session: &Arc<Session>, title: String, sql: String, run: bool) -> AppCommand {
    EditorRequest {
        session: Some(session.clone()),
        sql: Some(sql),
        title: Some(title),
        run,
        path: None,
    }
    .into_command()
}

/// Opens one of the engine's administration views (server log, variables, sizes…) in a new
/// editor and runs it; a view over server setup (an extension, a grant) checks it first and
/// offers to fix what is missing. `None` where the engine has no such view.
pub fn admin_view_command(session: &Arc<Session>, view: AdminView) -> Option<AppCommand> {
    let admin = session.provider().admin();
    let sql = admin.view_query(view)?;
    Some(match admin.view_prerequisites(view) {
        Some(prerequisites) => {
            AppCommand::ShowOverlay(Box::new(super::prerequisites::PrerequisitesDialog::new(
                session.clone(),
                view,
                prerequisites,
                sql,
            )))
        }
        None => open_query(session, t(view.label_key()).to_string(), sql, true),
    })
}

/// The tables below a node (itself when it is one), walking folders and schemas.
pub fn collect_tables(
    session: &Session,
    node: &MetadataNode,
    cancel: &gogosql_abstractions::CancellationToken,
) -> Result<Vec<MetadataNode>, GgsError> {
    fn walk(
        session: &Session,
        node: &MetadataNode,
        depth: usize,
        out: &mut Vec<MetadataNode>,
        cancel: &gogosql_abstractions::CancellationToken,
    ) -> Result<(), GgsError> {
        cancel.check()?;
        if node.kind == MetadataNodeKind::Table {
            out.push(node.clone());
            return Ok(());
        }
        if depth > 3 || !node.has_children || node.is_relation() {
            return Ok(());
        }
        // Only folders that hold tables (or schemas/databases that hold such folders) are read.
        if node.kind == MetadataNodeKind::Folder {
            let key = node.display_name_key.as_deref().unwrap_or("");
            if !key.is_empty() && !key.contains("Table") && depth > 0 {
                return Ok(());
            }
        } else if !matches!(
            node.kind,
            MetadataNodeKind::Schema | MetadataNodeKind::Database
        ) {
            return Ok(());
        }
        for child in session.children(node)? {
            walk(session, &child, depth + 1, out, cancel)?;
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(session, node, 0, &mut out, cancel)?;
    Ok(out)
}

fn schema_of(node: &MetadataNode) -> Option<String> {
    match node.kind {
        MetadataNodeKind::Schema => Some(node.name.clone()),
        _ => node.schema_name.clone(),
    }
}

/// Opens a trigger in the trigger editor or a sequence in the sequence editor; `None` where the
/// engine cannot change one in place (the entry is then disabled with the reason).
pub fn edit_command(session: &Arc<Session>, node: &MetadataNode) -> Option<AppCommand> {
    let admin = session.provider().admin();
    match node.kind {
        MetadataNodeKind::Trigger => admin
            .trigger_replace("CREATE TRIGGER x", "x", Some("DROP TRIGGER x"), None)
            .map(|_| AppCommand::OpenTriggerEditor {
                session: session.clone(),
                node: node.clone(),
            }),
        MetadataNodeKind::Sequence => {
            admin
                .sequence_query(session.dialect().as_ref(), node)
                .map(|_| {
                    AppCommand::ShowOverlay(Box::new(super::sequence::SequenceEditor::edit(
                        session.clone(),
                        node.clone(),
                    )))
                })
        }
        _ => None,
    }
}

/// The administration entries for one object.
pub fn object_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    out: &mut Vec<AppCommand>,
) {
    let admin = session.provider().admin();
    let dialect = session.dialect();
    let d = dialect.as_ref();
    let kind = node.kind;

    if matches!(kind, MetadataNodeKind::Trigger | MetadataNodeKind::Sequence) {
        let (label, reason) = if kind == MetadataNodeKind::Trigger {
            ("Explorer_EditTrigger", "Trigger_NotSupported")
        } else {
            ("Explorer_EditSequence", "Sequence_NotSupported")
        };
        let command = edit_command(session, node);
        if entry(ui, icons::EDIT, t(label), command.is_some(), t(reason))
            && let Some(command) = command
        {
            out.push(command);
        }
        ui.separator();
    }

    if kind == MetadataNodeKind::Table {
        ui.menu_button(
            format!("{}  {}", icons::SCRIPT, t("Admin_ScriptAs")),
            |ui| {
                for script in DataScript::ALL {
                    let supported = script != DataScript::Merge
                        || !matches!(admin.engine(), gogosql_data::admin::Engine::Generic);
                    if entry(
                        ui,
                        icons::SCRIPT,
                        t(script.label_key()),
                        supported,
                        &unsupported(),
                    ) {
                        out.push(data_script_command(session, node, script));
                    }
                }
                ui.separator();
                if entry(
                    ui,
                    icons::SCRIPT,
                    t("Admin_Script_CreateWithDrop"),
                    session.can_script(node, ScriptKind::Create),
                    &unsupported(),
                ) {
                    out.push(create_with_drop_command(session, node));
                }
                if entry(ui, icons::SCRIPT, t("Admin_Script_Alter"), true, "") {
                    out.push(alter_template_command(session, node));
                }
                if entry(ui, icons::DESIGN, t("Admin_Script_OpenDesigner"), true, "") {
                    out.push(AppCommand::OpenTableDesigner {
                        session: session.clone(),
                        node: node.clone(),
                        tab: crate::documents::table_designer::DesignerTab::Columns,
                    });
                }
            },
        );
    }

    if node.is_relation()
        || matches!(
            kind,
            MetadataNodeKind::Sequence
                | MetadataNodeKind::Procedure
                | MetadataNodeKind::Function
                | MetadataNodeKind::Trigger
                | MetadataNodeKind::Index
        )
    {
        // ---- rename / truncate / drop ----------------------------------------------------
        let can_rename = admin.rename(d, node, "x").is_some();
        if entry(
            ui,
            icons::EDIT,
            t("Admin_Rename"),
            can_rename,
            &unsupported(),
        ) {
            let s = session.clone();
            let n = node.clone();
            let admin2 = admin.clone();
            out.push(
                ApplySql::new(session.clone(), tf("Admin_RenameTitle", &[&node.name]), "")
                    .input(
                        t("Admin_NewName"),
                        node.name.clone(),
                        Box::new(move |name| admin2.rename(s.dialect().as_ref(), &n, name)),
                    )
                    .boxed(),
            );
        }
        if kind == MetadataNodeKind::Table {
            let sql = admin.truncate(d, node);
            if entry(
                ui,
                icons::CLEAR,
                t("Admin_Truncate"),
                sql.is_some(),
                &unsupported(),
            ) {
                out.push(
                    ApplySql::new(
                        session.clone(),
                        tf("Admin_TruncateTitle", &[&node.name]),
                        sql.unwrap_or_default(),
                    )
                    .message(t("Admin_TruncateWarning"))
                    .destructive()
                    .boxed(),
                );
            }
        }
        let drop = admin.drop_object(d, node, DropBehaviour::Restrict);
        if entry(
            ui,
            icons::DELETE,
            t("Admin_Drop"),
            drop.is_some(),
            &unsupported(),
        ) {
            out.push(drop_command(
                session,
                admin.as_ref(),
                std::slice::from_ref(node),
            ));
        }
    }

    if kind == MetadataNodeKind::MaterializedView {
        let sql = admin.refresh_materialized_view(d, node);
        if entry(
            ui,
            icons::REFRESH,
            t("Admin_RefreshMatView"),
            sql.is_some(),
            &unsupported(),
        ) {
            out.push(
                ApplySql::new(
                    session.clone(),
                    t("Admin_RefreshMatView"),
                    sql.unwrap_or_default(),
                )
                .boxed(),
            );
        }
    }

    if kind == MetadataNodeKind::Table {
        maintenance_menu(ui, session, admin.as_ref(), std::slice::from_ref(node), out);
        ui.menu_button(
            format!("{}  {}", icons::KEY, t("Admin_Constraints")),
            |ui| {
                constraint_entries(ui, session, admin.clone(), node, out);
            },
        );
        if entry(
            ui,
            icons::TRIGGER,
            t("Admin_NewTrigger"),
            admin.trigger_template(d, node, "trg").is_some(),
            &unsupported(),
        ) {
            let name = format!("trg_{}", node.name);
            let sql = admin.trigger_template(d, node, &name).unwrap_or_default();
            out.push(open_query(
                session,
                tf("Admin_NewTriggerTitle", &[&node.name]),
                sql,
                false,
            ));
        }
    }

    if node.is_relation() {
        ui.separator();
        let stats = admin.table_statistics_query(d, node);
        if entry(
            ui,
            icons::MONITOR,
            t("Admin_Statistics"),
            stats.is_some(),
            &unsupported(),
        ) {
            out.push(open_query(
                session,
                tf("Admin_StatisticsTitle", &[&node.name]),
                stats.unwrap_or_default(),
                true,
            ));
        }
        let deps = admin.dependencies_query(d, node);
        if entry(
            ui,
            icons::LINK,
            t("Admin_Dependencies"),
            deps.is_some(),
            &unsupported(),
        ) {
            out.push(open_query(
                session,
                tf("Admin_DependenciesTitle", &[&node.name]),
                deps.unwrap_or_default(),
                true,
            ));
        }
    }

    if kind == MetadataNodeKind::Table {
        ui.separator();
        if entry(ui, icons::EXPORT, t("Admin_TransferData"), true, "") {
            out.push(AppCommand::ShowOverlay(Box::new(
                super::transfer::TransferData::new(session.clone(), vec![node.clone()]),
            )));
        }
        if entry(ui, icons::DIAGRAM, t("Admin_CompareData"), true, "") {
            out.push(AppCommand::ShowOverlay(Box::new(
                super::data_compare::DataCompare::new(session.clone(), node.clone()),
            )));
        }
        if entry(
            ui,
            icons::ROW_ADD,
            t("Admin_FakeData"),
            !session.descriptor().is_read_only,
            t("Admin_ReadOnlyBlocked"),
        ) {
            out.push(AppCommand::ShowOverlay(Box::new(
                super::fake_data::FakeData::new(session.clone(), node.clone()),
            )));
        }
    }
    if node.is_relation()
        || matches!(
            kind,
            MetadataNodeKind::Procedure | MetadataNodeKind::Function | MetadataNodeKind::Sequence
        )
    {
        let can_grant = !admin.privileges().is_empty();
        if entry(
            ui,
            icons::LOCK,
            t("Admin_GrantPermissions"),
            can_grant,
            &unsupported(),
        ) {
            out.push(AppCommand::ShowOverlay(Box::new(
                super::users::UsersAndRoles::grant_on(session.clone(), vec![node.clone()]),
            )));
        }
    }
}

/// Builds a statement from the text the user typed, or `None` while it is not valid.
type SqlFromInput = Box<dyn Fn(&str) -> Option<String>>;

fn constraint_entries(
    ui: &mut Ui,
    session: &Arc<Session>,
    admin: Arc<dyn ObjectAdmin>,
    node: &MetadataNode,
    out: &mut Vec<AppCommand>,
) {
    let d = session.dialect();
    let mk = |label: &str, initial: &str, f: SqlFromInput| {
        ApplySql::new(session.clone(), format!("{label} — {}", node.name), "")
            .input(label.to_string(), initial.to_string(), f)
            .boxed()
    };
    let route = admin.check_constraint_route();
    let (check_ok, check_reason) = match route {
        CheckRoute::Unavailable(key) => (false, t(key).to_string()),
        _ => (true, unsupported()),
    };
    let clicked = entry(
        ui,
        icons::CHECK,
        t("Admin_AddCheck"),
        check_ok,
        &check_reason,
    );
    if clicked && route == CheckRoute::TableRebuild {
        // Added in the table designer, whose Apply rebuilds the table.
        out.push(AppCommand::OpenTableDesigner {
            session: session.clone(),
            node: node.clone(),
            tab: crate::documents::table_designer::DesignerTab::Constraints,
        });
    } else if clicked {
        let (s, n, a) = (session.clone(), node.clone(), admin.clone());
        let name = format!("ck_{}", node.name);
        out.push(mk(
            t("Admin_CheckExpression"),
            "",
            Box::new(move |expr| a.add_check_constraint(s.dialect().as_ref(), &n, &name, expr)),
        ));
    }
    let unique_ok = admin
        .add_unique_constraint(d.as_ref(), node, "u", &["c".into()])
        .is_some();
    if entry(
        ui,
        icons::KEY,
        t("Admin_AddUnique"),
        unique_ok,
        &unsupported(),
    ) {
        let (s, n, a) = (session.clone(), node.clone(), admin.clone());
        let name = format!("uq_{}", node.name);
        out.push(mk(
            t("Admin_UniqueColumns"),
            "",
            Box::new(move |cols| {
                let cols: Vec<String> = cols
                    .split(',')
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect();
                a.add_unique_constraint(s.dialect().as_ref(), &n, &name, &cols)
            }),
        ));
    }
    let comment_ok = admin.set_table_comment(d.as_ref(), node, "").is_some();
    if entry(
        ui,
        icons::MESSAGES,
        t("Admin_TableComment"),
        comment_ok,
        &unsupported(),
    ) {
        let (s, n, a) = (session.clone(), node.clone(), admin.clone());
        out.push(mk(
            t("Designer_Comment"),
            "",
            Box::new(move |c| a.set_table_comment(s.dialect().as_ref(), &n, c)),
        ));
    }
    let options_ok = admin
        .alter_table_options(d.as_ref(), node, Some("x"), None)
        .is_some();
    if entry(
        ui,
        icons::SETTINGS,
        t("Admin_TableOptions"),
        options_ok,
        &unsupported(),
    ) {
        out.push(table_options_command(
            session,
            admin.clone(),
            vec![node.clone()],
            false,
        ));
    }
}

/// Engine (or tablespace) / collation for one or more tables: typed as `engine` or
/// `engine; collation` so one field serves both.
fn table_options_command(
    session: &Arc<Session>,
    admin: Arc<dyn ObjectAdmin>,
    nodes: Vec<MetadataNode>,
    collation_only: bool,
) -> AppCommand {
    let s = session.clone();
    let label = if collation_only {
        t("Admin_Collation")
    } else {
        t("Admin_EngineCollation")
    };
    ApplySql::new(session.clone(), t("Admin_TableOptions"), "")
        .input(
            label,
            "",
            Box::new(move |text| {
                let (engine, collation) = if collation_only {
                    (None, Some(text.trim()))
                } else {
                    match text.split_once(';') {
                        Some((e, c)) => (Some(e.trim()), Some(c.trim())),
                        None => (Some(text.trim()), None),
                    }
                };
                let d = s.dialect();
                let parts: Vec<String> = nodes
                    .iter()
                    .filter_map(|n| admin.alter_table_options(d.as_ref(), n, engine, collation))
                    .collect();
                (!parts.is_empty()).then(|| parts.join(";\n") + ";")
            }),
        )
        .boxed()
}

fn maintenance_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    admin: &dyn ObjectAdmin,
    nodes: &[MetadataNode],
    out: &mut Vec<AppCommand>,
) {
    let ops = admin.maintenance_ops();
    let enabled = !ops.is_empty();
    ui.add_enabled_ui(enabled, |ui| {
        ui.menu_button(
            format!("{}  {}", icons::SETTINGS, t("Admin_Maintenance")),
            |ui| {
                let d = session.dialect();
                for op in ops {
                    // Built while the menu is open only; an operation no selected object
                    // supports is shown disabled rather than run as an empty statement.
                    let mut sql: Vec<String> = nodes
                        .iter()
                        .filter_map(|n| admin.maintenance(d.as_ref(), n, op))
                        .collect();
                    if entry(
                        ui,
                        icons::SETTINGS,
                        t(op.label_key()),
                        !sql.is_empty(),
                        &unsupported(),
                    ) {
                        // SQLite's VACUUM is for the whole file: once is enough.
                        sql.dedup();
                        let mut dialog = ApplySql::new(
                            session.clone(),
                            t(op.label_key()),
                            sql.join(";\n") + ";",
                        );
                        if op.is_read_only() || matches!(op, MaintenanceOp::Analyze) {
                            dialog = dialog.read_only_ok();
                        }
                        out.push(dialog.continue_on_error(nodes.len() > 1).boxed());
                    }
                }
            },
        );
    })
    .response
    .on_disabled_hover_text(unsupported());
}

fn data_script_command(
    session: &Arc<Session>,
    node: &MetadataNode,
    kind: DataScript,
) -> AppCommand {
    let s = session.clone();
    let n = node.clone();
    let s2 = session.clone();
    let name = node.name.clone();
    LoadThen::new(
        session,
        t(kind.label_key()),
        move |_| s.table_definition(&n),
        move |def, state| match def.and_then(|def| {
            let admin = s2.provider().admin();
            gogosql_data::admin::data_script(admin.as_ref(), s2.dialect().as_ref(), &def, kind)
        }) {
            Some(sql) => state.send(open_query(
                &s2,
                tf("Editor_ScriptTitle", &[&name]),
                sql,
                false,
            )),
            None => state.notify_simple(
                gogosql_abstractions::NotificationSeverity::Warning,
                "Admin_NotSupported",
                None,
                &[],
            ),
        },
    )
    .boxed()
}

fn alter_template_command(session: &Arc<Session>, node: &MetadataNode) -> AppCommand {
    let s = session.clone();
    let n = node.clone();
    let s2 = session.clone();
    let name = node.name.clone();
    let fallback = gogosql_abstractions::TableDefinition {
        name: node.name.clone(),
        schema_name: node.schema_name.clone(),
        ..Default::default()
    };
    LoadThen::new(
        session,
        t("Admin_Script_Alter"),
        move |_| s.table_definition(&n),
        move |def, state| {
            let def = def.unwrap_or(fallback);
            let admin = s2.provider().admin();
            let sql = admin.alter_template(s2.dialect().as_ref(), &def);
            state.send(open_query(
                &s2,
                tf("Editor_ScriptTitle", &[&name]),
                sql,
                false,
            ));
        },
    )
    .boxed()
}

fn create_with_drop_command(session: &Arc<Session>, node: &MetadataNode) -> AppCommand {
    let s = session.clone();
    let n = node.clone();
    let s2 = session.clone();
    let name = node.name.clone();
    LoadThen::new(
        session,
        t("Admin_Script_CreateWithDrop"),
        move |_| {
            let create = s.script(&n, ScriptKind::Create)?.unwrap_or_default();
            let drop = s.script(&n, ScriptKind::Drop)?;
            Ok(ddl_with_commented_drop(drop.as_deref(), &create))
        },
        move |sql, state| {
            state.send(open_query(
                &s2,
                tf("Editor_ScriptTitle", &[&name]),
                sql,
                false,
            ))
        },
    )
    .boxed()
}

fn drop_command(
    session: &Arc<Session>,
    admin: &dyn ObjectAdmin,
    nodes: &[MetadataNode],
) -> AppCommand {
    drop_dialog(session, admin, nodes).boxed()
}

/// The dialog dropping `nodes` on `session`: what [`drop_command`] opens, for a caller that
/// adds to it (a database added to the explorer keeps its session closed while it runs).
pub(crate) fn drop_dialog(
    session: &Arc<Session>,
    admin: &dyn ObjectAdmin,
    nodes: &[MetadataNode],
) -> ApplySql {
    let d = session.dialect();
    // Only the objects the engine can drop are named in the title and run; the others are
    // listed in the message as skipped.
    let mut dropped: Vec<&MetadataNode> = Vec::new();
    let mut skipped: Vec<&MetadataNode> = Vec::new();
    let mut statements: Vec<String> = Vec::new();
    for n in nodes {
        match admin.drop_object(d.as_ref(), n, DropBehaviour::Restrict) {
            Some(sql) => {
                dropped.push(n);
                statements.push(sql);
            }
            None => skipped.push(n),
        }
    }
    let names: Vec<&str> = dropped.iter().map(|n| n.name.as_str()).collect();
    let mut message = t("Admin_DropWarning").to_string();
    if !skipped.is_empty() {
        let skipped: Vec<&str> = skipped.iter().map(|n| n.name.as_str()).collect();
        message.push('\n');
        message.push_str(&tf("Admin_DropSkipped", &[&skipped.join(", ")]));
    }
    let mut dialog = ApplySql::new(
        session.clone(),
        tf("Admin_DropTitle", &[&names.join(", ")]),
        statements.join(";\n") + ";",
    )
    .message(message)
    .destructive()
    .continue_on_error(dropped.len() > 1);
    if admin.supports_cascade() {
        let s = session.clone();
        let list: Vec<MetadataNode> = dropped.into_iter().cloned().collect();
        let a = session.provider().admin();
        dialog = dialog.input(
            t("Admin_CascadeHint"),
            "",
            Box::new(move |text| {
                let cascade = matches!(text.trim().to_ascii_uppercase().as_str(), "CASCADE");
                let behaviour = if cascade {
                    DropBehaviour::Cascade
                } else {
                    DropBehaviour::Restrict
                };
                let d = s.dialect();
                let v: Vec<String> = list
                    .iter()
                    .filter_map(|n| a.drop_object(d.as_ref(), n, behaviour))
                    .collect();
                Some(v.join(";\n") + ";")
            }),
        );
    }
    dialog
}

/// What the export wizard gets for a selection: every relation in it, nothing else.
fn export_sources(nodes: &[MetadataNode]) -> Vec<gogosql_abstractions::ExportSource> {
    nodes
        .iter()
        .filter(|n| n.is_relation())
        .map(|n| gogosql_abstractions::ExportSource::Table {
            qualified_name: n.qualified_name.clone().unwrap_or_else(|| n.name.clone()),
            display_name: n.name.clone(),
        })
        .collect()
}

/// The entries for a selection of several objects.
pub fn bulk_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    nodes: &[MetadataNode],
    out: &mut Vec<AppCommand>,
) {
    let admin = session.provider().admin();
    ui.label(egui::RichText::new(tf("Admin_Selected", &[&nodes.len()])).strong());
    ui.separator();
    if entry(ui, icons::SCRIPT, t("Admin_BulkScriptCreate"), true, "") {
        let s = session.clone();
        let list = nodes.to_vec();
        let s2 = session.clone();
        out.push(
            LoadThen::new(
                session,
                t("Admin_BulkScriptCreate"),
                move |cancel| {
                    let sep = s.dialect().script_separator();
                    let mut parts = Vec::new();
                    for n in &list {
                        cancel.check()?;
                        if let Some(sql) = s.script(n, ScriptKind::Create)? {
                            parts.push(sql);
                        }
                    }
                    Ok(parts.join(&sep))
                },
                move |sql, state| {
                    state.send(open_query(
                        &s2,
                        t("Admin_BulkScriptCreate").to_string(),
                        sql,
                        false,
                    ))
                },
            )
            .boxed(),
        );
    }
    let tables: Vec<MetadataNode> = nodes
        .iter()
        .filter(|n| n.kind == MetadataNodeKind::Table)
        .cloned()
        .collect();
    // The export wizard reads any relation (tables, views, materialized views): one rule decides
    // both whether the entry is offered and what it exports.
    let exportable = nodes.iter().any(MetadataNode::is_relation);
    if entry(
        ui,
        icons::EXPORT,
        t("Menu_Tools_Export"),
        exportable,
        t("Validation_PickObjects"),
    ) {
        let sources = export_sources(nodes);
        out.push(AppCommand::ExportWizard {
            session: Some(session.clone()),
            sources,
        });
    }
    if entry(
        ui,
        icons::EXPORT,
        t("Admin_TransferData"),
        !tables.is_empty(),
        &unsupported(),
    ) {
        out.push(AppCommand::ShowOverlay(Box::new(
            super::transfer::TransferData::new(session.clone(), tables.clone()),
        )));
    }
    if entry(
        ui,
        icons::DIAGRAM,
        t("Menu_Database_ErDiagram"),
        !tables.is_empty(),
        &unsupported(),
    ) {
        out.push(AppCommand::OpenErDiagram {
            session: session.clone(),
            scope: crate::commands::ErScope::Tables(tables.clone()),
        });
    }
    ui.separator();
    if !tables.is_empty() {
        maintenance_menu(ui, session, admin.as_ref(), &tables, out);
        let d = session.dialect();
        let opts = admin
            .alter_table_options(d.as_ref(), &tables[0], Some("x"), Some("y_z"))
            .is_some();
        if entry(
            ui,
            icons::SETTINGS,
            t("Admin_EngineCollation"),
            opts,
            &unsupported(),
        ) {
            out.push(table_options_command(
                session,
                admin.clone(),
                tables.clone(),
                false,
            ));
        }
        let movable = admin.move_to_schema(d.as_ref(), &tables[0], "x").is_some();
        if entry(
            ui,
            icons::SCHEMA,
            t("Admin_MoveToSchema"),
            movable,
            &unsupported(),
        ) {
            let s = session.clone();
            let list = tables.clone();
            let a = admin.clone();
            out.push(
                ApplySql::new(session.clone(), t("Admin_MoveToSchema"), "")
                    .input(
                        t("Admin_TargetSchema"),
                        "",
                        Box::new(move |schema| {
                            if schema.trim().is_empty() {
                                return None;
                            }
                            let d = s.dialect();
                            let v: Vec<String> = list
                                .iter()
                                .filter_map(|n| a.move_to_schema(d.as_ref(), n, schema))
                                .collect();
                            Some(v.join(";\n") + ";")
                        }),
                    )
                    .boxed(),
            );
        }
        let trunc: Vec<String> = tables
            .iter()
            .filter_map(|n| admin.truncate(d.as_ref(), n))
            .collect();
        if entry(
            ui,
            icons::CLEAR,
            t("Admin_Truncate"),
            !trunc.is_empty(),
            &unsupported(),
        ) {
            out.push(
                ApplySql::new(
                    session.clone(),
                    t("Admin_Truncate"),
                    trunc.join(";\n") + ";",
                )
                .message(t("Admin_TruncateWarning"))
                .destructive()
                .continue_on_error(true)
                .boxed(),
            );
        }
    }
    // Offered when at least one selected object can be dropped (built while the menu is open).
    let d = session.dialect();
    let droppable = nodes.iter().any(|n| {
        admin
            .drop_object(d.as_ref(), n, DropBehaviour::Restrict)
            .is_some()
    });
    if entry(
        ui,
        icons::DELETE,
        t("Admin_Drop"),
        droppable,
        &unsupported(),
    ) {
        out.push(drop_command(session, admin.as_ref(), nodes));
    }
}

/// The entries of a schema, database or server folder: schema/database management, server
/// views, backup, users, comparison, documentation.
pub fn container_menu(
    ui: &mut Ui,
    session: &Arc<Session>,
    node: &MetadataNode,
    out: &mut Vec<AppCommand>,
) {
    let admin = session.provider().admin();
    let dialect = session.dialect();
    let d = dialect.as_ref();
    let schema = schema_of(node);

    ui.menu_button(
        format!("{}  {}", icons::SCHEMA, t("Admin_SchemaAndDatabase")),
        |ui| {
            let can_schema = admin.create_schema(d, "x").is_some();
            if entry(
                ui,
                icons::SCHEMA,
                t("Admin_CreateSchema"),
                can_schema,
                &unsupported(),
            ) {
                let s = session.clone();
                let a = admin.clone();
                out.push(
                    ApplySql::new(session.clone(), t("Admin_CreateSchema"), "")
                        .input(
                            t("Admin_NewName"),
                            "",
                            Box::new(move |n| {
                                (!n.trim().is_empty())
                                    .then(|| a.create_schema(s.dialect().as_ref(), n))
                                    .flatten()
                            }),
                        )
                        .boxed(),
                );
            }
            if node.kind == MetadataNodeKind::Schema {
                let drop = admin.drop_schema(d, &node.name, DropBehaviour::Restrict);
                if entry(
                    ui,
                    icons::DELETE,
                    t("Admin_DropSchema"),
                    drop.is_some(),
                    &unsupported(),
                ) {
                    out.push(drop_command(
                        session,
                        admin.as_ref(),
                        std::slice::from_ref(node),
                    ));
                }
                let rename = admin.rename(d, node, "x").is_some();
                if entry(ui, icons::EDIT, t("Admin_Rename"), rename, &unsupported()) {
                    let (s, n, a) = (session.clone(), node.clone(), admin.clone());
                    out.push(
                        ApplySql::new(session.clone(), tf("Admin_RenameTitle", &[&node.name]), "")
                            .input(
                                t("Admin_NewName"),
                                node.name.clone(),
                                Box::new(move |x| a.rename(s.dialect().as_ref(), &n, x)),
                            )
                            .boxed(),
                    );
                }
            }
            ui.separator();
            let can_db = admin.create_database(d, "x").is_some();
            if entry(
                ui,
                icons::DATABASE,
                t("Admin_CreateDatabase"),
                can_db,
                &unsupported(),
            ) {
                let s = session.clone();
                let a = admin.clone();
                out.push(
                    ApplySql::new(session.clone(), t("Admin_CreateDatabase"), "")
                        .input(
                            t("Admin_NewName"),
                            "",
                            Box::new(move |n| {
                                (!n.trim().is_empty())
                                    .then(|| a.create_database(s.dialect().as_ref(), n))
                                    .flatten()
                            }),
                        )
                        .boxed(),
                );
            }
            if node.kind == MetadataNodeKind::Database {
                let drop = admin.drop_database(d, &node.name);
                // The database a connection opens cannot be dropped through that connection.
                let own = node.is_default_database();
                let reason = if own {
                    t("Admin_DropOwnDatabase").to_string()
                } else {
                    unsupported()
                };
                if entry(
                    ui,
                    icons::DELETE,
                    t("Admin_DropDatabase"),
                    drop.is_some() && !own,
                    &reason,
                ) {
                    out.push(if node.database_name().is_some() {
                        // A database added to the tree is dropped through the connection, not
                        // through the explorer's session positioned on it.
                        AppCommand::DropListedDatabase {
                            session: session.clone(),
                            node: node.clone(),
                        }
                    } else {
                        drop_command(session, admin.as_ref(), std::slice::from_ref(node))
                    });
                }
            }
            ui.separator();
            let seq = admin
                .create_sequence(
                    d,
                    None,
                    &gogosql_data::admin::SequenceSpec {
                        name: "x".into(),
                        ..Default::default()
                    },
                )
                .is_some();
            if entry(
                ui,
                icons::SEQUENCE,
                t("Admin_NewSequence"),
                seq,
                &unsupported(),
            ) {
                out.push(AppCommand::ShowOverlay(Box::new(
                    super::sequence::SequenceEditor::new(session.clone(), schema.clone()),
                )));
            }
            let pkg = admin.package_template(d, schema.as_deref(), "x").is_some();
            if entry(
                ui,
                icons::PROCEDURE,
                t("Admin_NewPackage"),
                pkg,
                &unsupported(),
            ) {
                out.push(AppCommand::ShowOverlay(Box::new(
                    super::package_editor::PackageEditor::new(
                        session.clone(),
                        schema.clone(),
                        "new_package".into(),
                    ),
                )));
            }
        },
    );

    ui.menu_button(format!("{}  {}", icons::SERVER, t("Admin_Server")), |ui| {
        for view in AdminView::ALL {
            let sql = admin.view_query(view);
            if entry(
                ui,
                icons::MONITOR,
                t(view.label_key()),
                sql.is_some(),
                &unsupported(),
            ) && let Some(command) = admin_view_command(session, view)
            {
                out.push(command);
            }
        }
        let can_set = admin.set_variable("x", "1").is_some();
        if entry(
            ui,
            icons::SETTINGS,
            t("Admin_SetVariable"),
            can_set,
            &unsupported(),
        ) {
            let a = admin.clone();
            out.push(
                ApplySql::new(session.clone(), t("Admin_SetVariable"), "")
                    .input(
                        t("Admin_VariableAssignment"),
                        "",
                        Box::new(move |text| {
                            let (name, value) = text.split_once('=')?;
                            a.set_variable(name, value)
                        }),
                    )
                    .boxed(),
            );
        }
        ui.separator();
        let counts = admin.table_counts_query(d, schema.as_deref());
        if entry(
            ui,
            icons::TABLE,
            t("Admin_TableCounts"),
            counts.is_some(),
            &unsupported(),
        ) {
            out.push(open_query(
                session,
                t("Admin_TableCounts").to_string(),
                counts.unwrap_or_default(),
                true,
            ));
        }
        ui.separator();
        let users = !admin.privileges().is_empty();
        if entry(
            ui,
            icons::ROLE,
            t("Admin_UsersRoles"),
            users,
            &unsupported(),
        ) {
            out.push(AppCommand::ShowOverlay(Box::new(
                super::users::UsersAndRoles::new(session.clone()),
            )));
        }
        if entry(ui, icons::MONITOR, t("Admin_MultiQuery"), true, "") {
            out.push(AppCommand::ShowOverlay(Box::new(
                super::multi_query::MultiQuery::new(Some(session.clone())),
            )));
        }
        let term = admin.terminal(&session.connected_descriptor()).is_some();
        if entry(
            ui,
            icons::PROCEDURE,
            t("Admin_OpenTerminal"),
            term,
            &unsupported(),
        ) && let Some(cmd) = admin.terminal(&session.connected_descriptor())
        {
            out.extend(super::terminal::open_command(cmd));
        }
    });

    ui.menu_button(
        format!("{}  {}", icons::SAVE, t("Admin_BackupRestore")),
        |ui| {
            let database = match node.kind {
                MetadataNodeKind::Database => node.name.clone(),
                _ => String::new(),
            };
            let probe = gogosql_data::admin::BackupOptions {
                database: database.clone(),
                path: "x".into(),
                schema_only: false,
                data_only: false,
                compressed: false,
                clean: false,
            };
            let can_backup = admin
                .backup(&session.connected_descriptor(), &probe)
                .is_some();
            if entry(
                ui,
                icons::SAVE,
                t("Admin_Backup"),
                can_backup,
                &unsupported(),
            ) {
                out.push(AppCommand::ShowOverlay(Box::new(
                    super::backup::BackupDialog::new(session.clone(), database.clone(), false),
                )));
            }
            let can_restore = admin
                .restore(&session.connected_descriptor(), &probe)
                .is_some();
            if entry(
                ui,
                icons::UNDO,
                t("Admin_Restore"),
                can_restore,
                &unsupported(),
            ) {
                out.push(AppCommand::ShowOverlay(Box::new(
                    super::backup::BackupDialog::new(session.clone(), database.clone(), true),
                )));
            }
            if entry(
                ui,
                icons::OPEN,
                t("Admin_RunSqlFile"),
                !session.descriptor().is_read_only,
                t("Admin_ReadOnlyBlocked"),
            ) {
                out.push(AppCommand::ShowOverlay(Box::new(
                    super::backup::RunSqlFile::new(session.clone()),
                )));
            }
        },
    );

    ui.menu_button(
        format!("{}  {}", icons::DIAGRAM, t("Admin_CompareAndDocs")),
        |ui| {
            if entry(ui, icons::DIAGRAM, t("Admin_CompareSchemas"), true, "") {
                out.push(AppCommand::ShowOverlay(Box::new(
                    super::schema_compare::SchemaCompare::new(session.clone(), node.clone()),
                )));
            }
            if entry(ui, icons::EXPORT, t("Admin_TransferData"), true, "") {
                let s = session.clone();
                let n = node.clone();
                let s2 = session.clone();
                out.push(
                    LoadThen::new(
                        session,
                        t("Admin_TransferData"),
                        move |cancel| collect_tables(&s, &n, cancel),
                        move |tables, state| {
                            state.send(AppCommand::ShowOverlay(Box::new(
                                super::transfer::TransferData::new(s2.clone(), tables),
                            )))
                        },
                    )
                    .boxed(),
                );
            }
            if entry(ui, icons::SCRIPT, t("Admin_HtmlDocs"), true, "") {
                out.push(super::docs::generate_command(session, node));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, kind: MetadataNodeKind) -> MetadataNode {
        MetadataNode::new(name, name, kind)
    }

    #[test]
    fn a_views_only_selection_is_exported() {
        let nodes = [
            node("v", MetadataNodeKind::View),
            node("p", MetadataNodeKind::Procedure),
        ];
        let sources = export_sources(&nodes);
        assert_eq!(sources.len(), 1, "the view, not the procedure");
        assert!(nodes.iter().any(MetadataNode::is_relation));
    }
}
