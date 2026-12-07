//! The deployment cart ("Carrello"): objects
//! collected from several connections, each with its DDL and/or data (data limited by a WHERE
//! filter), plus a script run before and one after. The cart is kept between launches and can be
//! saved to (and opened from) a file. Its actions: write one deployment script, copy everything
//! to a connection, or compare the tables with a connection's.

use crate::commands::{AppCommand, EditorRequest};
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, GgsError, GgsResult,
    MetadataNode, MetadataNodeKind, ScriptKind,
};
use gogosql_data::Session;
use gogosql_data::admin::Engine;
use gogosql_persistence::scheduler::{Cart, CartItem};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};

static CART: LazyLock<Mutex<Option<Cart>>> = LazyLock::new(Default::default);

fn with_cart<R>(state: &AppState, f: impl FnOnce(&mut Cart) -> R) -> R {
    let mut guard = CART.lock();
    let cart = guard.get_or_insert_with(|| {
        Cart::load_from(&Cart::default_path(&state.paths)).unwrap_or_default()
    });
    f(cart)
}

fn persist(state: &AppState, cart: &Cart) {
    if let Err(error) = cart.save_to(&Cart::default_path(&state.paths)) {
        tracing::warn!(target: "gogosql_ui", "The deployment cart could not be kept: {error}");
    }
}

/// Puts an object in the cart (once).
pub fn add(state: &AppState, session: &Session, node: &MetadataNode) {
    with_cart(state, |cart| {
        let connection_id = session.descriptor().id;
        if cart
            .items
            .iter()
            .any(|i| i.connection_id == connection_id && i.node.id == node.id)
        {
            return;
        }
        cart.items.push(CartItem {
            connection_id,
            connection_name: session.descriptor().display_name.clone(),
            node: node.clone(),
            include_ddl: true,
            include_data: false,
            filter: String::new(),
        });
        persist(state, cart);
    });
}

#[derive(Default)]
pub struct CartTool {
    working: Option<Pending<String>>,
    log: Vec<String>,
    /// The last script written (deployment or migration), for "open in editor".
    script: Option<String>,
    target: Option<uuid::Uuid>,
    dialog: Option<PendingDialog>,
}

fn session_for(sessions: &[Arc<Session>], item: &CartItem) -> GgsResult<Arc<Session>> {
    sessions
        .iter()
        .find(|s| s.descriptor().id == item.connection_id)
        .cloned()
        .ok_or_else(|| {
            GgsError::other(format!(
                "{}: the connection {} is not open.",
                item.node.name, item.connection_name
            ))
        })
}

fn qualified(session: &Session, node: &MetadataNode) -> String {
    node.qualified_name.clone().unwrap_or_else(|| {
        session
            .dialect()
            .qualified_name(node.schema_name.as_deref(), &node.name)
    })
}

fn select_rows(session: &Session, item: &CartItem) -> String {
    let mut sql = format!("SELECT * FROM {}", qualified(session, &item.node));
    if !item.filter.trim().is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(item.filter.trim());
    }
    sql
}

/// One script for the whole cart, written in each object's own dialect.
fn deployment_script(sessions: &[Arc<Session>], cart: &Cart) -> GgsResult<String> {
    let mut out = Vec::new();
    if !cart.pre_script.trim().is_empty() {
        out.push(format!("-- Pre-deployment\n{}", cart.pre_script.trim()));
    }
    for item in &cart.items {
        let session = session_for(sessions, item)?;
        let dialect = session.dialect();
        let mut part = format!("-- {} ({})", item.node.name, item.connection_name);
        if item.include_ddl
            && let Some(ddl) = session.script(&item.node, ScriptKind::Create)?
        {
            part.push('\n');
            part.push_str(ddl.trim());
        }
        if item.include_data && item.node.is_relation() {
            let (columns, rows) =
                session.with_connection(|c| c.query(&select_rows(&session, item), &[]))?;
            let list = columns
                .iter()
                .map(|c| dialect.quote_identifier(&c.name))
                .collect::<Vec<_>>()
                .join(", ");
            let table = qualified(&session, &item.node);
            for row in rows {
                let values = row
                    .iter()
                    .map(|v| dialect.format_literal(v))
                    .collect::<Vec<_>>()
                    .join(", ");
                part.push_str(&format!(
                    "\nINSERT INTO {table} ({list}) VALUES ({values});"
                ));
            }
        }
        out.push(part);
    }
    if !cart.post_script.trim().is_empty() {
        out.push(format!("-- Post-deployment\n{}", cart.post_script.trim()));
    }
    Ok(out.join("\n\n") + "\n")
}

fn run_script(target: &Session, sql: &str, log: &mut Vec<String>) -> GgsResult<()> {
    for statement in target.dialect().split(sql) {
        target.with_connection(|c| c.execute(&statement.text, &[]))?;
        log.push(format!("✓ {}", statement.text.lines().next().unwrap_or("")));
    }
    Ok(())
}

/// Copies every object of the cart to `target`: tables through the cross-engine copier (types
/// translated), other objects through their own DDL.
fn copy_to(
    sessions: &[Arc<Session>],
    cart: &Cart,
    target: &Session,
    cancel: &CancellationToken,
) -> GgsResult<String> {
    if target.descriptor().is_read_only {
        return Err(GgsError::other("The target connection is read-only."));
    }
    let mut log = Vec::new();
    if !cart.pre_script.trim().is_empty() {
        run_script(target, &cart.pre_script, &mut log)?;
    }
    let te = Engine::of(&target.provider().id());
    for item in &cart.items {
        let source = session_for(sessions, item)?;
        if item.node.kind == MetadataNodeKind::Table {
            let Some(def) = source.table_definition(&item.node)? else {
                log.push(format!("✗ {}: no definition", item.node.name));
                continue;
            };
            let se = Engine::of(&source.provider().id());
            let map = gogosql_transfer::db_copy::plan_table(&item.node, def, se, te, None);
            let mode = if item.include_ddl {
                gogosql_transfer::db_copy::TargetMode::Create
            } else {
                gogosql_transfer::db_copy::TargetMode::Append
            };
            if item.include_data {
                let options = gogosql_transfer::db_copy::CopyOptions {
                    mode,
                    source_filter: item.filter.clone(),
                    ..Default::default()
                };
                let rows = gogosql_transfer::db_copy::copy_table(
                    &source,
                    target,
                    &map,
                    &options,
                    cancel,
                    &mut |_| {},
                )?;
                log.push(format!("✓ {}: {rows} row(s)", item.node.name));
            } else if item.include_ddl {
                for sql in gogosql_transfer::db_copy::prepare_statements(target, &map, mode) {
                    target.with_connection(|c| c.execute(&sql, &[]))?;
                }
                log.push(format!("✓ {}: created", item.node.name));
            }
        } else if item.include_ddl {
            if source.provider().id() != target.provider().id() {
                log.push(format!(
                    "✗ {}: only tables move between engines",
                    item.node.name
                ));
                continue;
            }
            if let Some(ddl) = source.script(&item.node, ScriptKind::Create)? {
                // Routines are sent whole: their bodies hold semicolons.
                target.with_connection(|c| c.execute(&ddl, &[]))?;
                log.push(format!("✓ {}", item.node.name));
            }
        }
    }
    if !cart.post_script.trim().is_empty() {
        run_script(target, &cart.post_script, &mut log)?;
    }
    Ok(log.join("\n"))
}

/// The statements that would bring `target`'s tables in line with the cart's.
fn compare_with(sessions: &[Arc<Session>], cart: &Cart, target: &Session) -> GgsResult<String> {
    let td = target.dialect();
    let te = Engine::of(&target.provider().id());
    let mut out = Vec::new();
    for item in cart
        .items
        .iter()
        .filter(|i| i.node.kind == MetadataNodeKind::Table)
    {
        let source = session_for(sessions, item)?;
        let Some(def) = source.table_definition(&item.node)? else {
            continue;
        };
        let se = Engine::of(&source.provider().id());
        let container = item.node.schema_name.clone().unwrap_or_default();
        let existing = match crate::admin::schema_compare::find_container(target, &container)? {
            Some(root) => crate::admin::explorer_menu::collect_tables(target, &root)?
                .into_iter()
                .find(|n| n.name.eq_ignore_ascii_case(&item.node.name)),
            None => None,
        };
        let mut wanted = def.clone();
        for c in &mut wanted.columns {
            c.type_name = gogosql_transfer::db_copy::map_type(&c.type_name, se, te);
        }
        match existing.and_then(|n| target.table_definition(&n).ok().flatten()) {
            None => {
                wanted.foreign_keys.clear();
                out.push(format!("-- {}: only in the cart", item.node.name));
                out.extend(td.ddl().generate_create(td.as_ref(), &wanted).statements);
            }
            Some(current) => {
                wanted.name = current.name.clone();
                wanted.schema_name = current.schema_name.clone();
                for c in &mut wanted.columns {
                    c.original_name = current
                        .columns
                        .iter()
                        .find(|x| x.name.eq_ignore_ascii_case(&c.name))
                        .map(|x| x.name.clone());
                }
                let mut original = current.clone();
                for c in &mut original.columns {
                    c.original_name = Some(c.name.clone());
                }
                let script = td
                    .ddl()
                    .generate_alter(td.as_ref(), &original, &wanted)
                    .statements;
                if script.is_empty() {
                    out.push(format!("-- {}: identical", item.node.name));
                } else {
                    out.push(format!("-- {}: different", item.node.name));
                    out.extend(script);
                }
            }
        }
    }
    Ok(out.join("\n") + "\n")
}

impl CartTool {
    fn start(
        &mut self,
        state: &AppState,
        title: &str,
        work: impl FnOnce(&CancellationToken) -> GgsResult<String> + Send + 'static,
    ) {
        let descriptor = BackgroundTaskDescriptor::new(title).category(BackgroundTaskCategory::Ddl);
        self.log.clear();
        self.script = None;
        self.working = Some(state.spawn(descriptor, move |_, cancel| work(cancel)));
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        if let Some(outcome) = take_finished(&mut self.working) {
            match outcome {
                Ok(text) => {
                    if text.starts_with("--") {
                        self.script = Some(text.clone());
                    }
                    self.log = text.lines().map(str::to_string).take(400).collect();
                }
                Err(error) => self.log = vec![format!("✗ {error}")],
            }
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            let purpose = dialog.purpose.clone();
            self.dialog = None;
            if let Some(path) = answer {
                match purpose {
                    DialogPurpose::Other(tag) if tag == "cart-open" => match Cart::load_from(&path)
                    {
                        Ok(cart) => with_cart(state, |c| {
                            *c = cart;
                            persist(state, c);
                        }),
                        Err(e) => self.log = vec![format!("✗ {e}")],
                    },
                    DialogPurpose::Other(tag) if tag == "cart-save" => {
                        let cart = with_cart(state, |c| c.clone());
                        match cart.save_to(&path) {
                            Ok(()) => self.log = vec![format!("✓ {}", path.display())],
                            Err(e) => self.log = vec![format!("✗ {e}")],
                        }
                    }
                    _ => {}
                }
            }
        }
        if self.working.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        let sessions = state.sessions();
        let mut cart = with_cart(state, |c| c.clone());
        let before = cart.clone();
        let busy = self.working.is_some();

        widgets::toolbar(ui, |ui| {
            if ui
                .add(IconButton::new(icons::OPEN, t("Cart_Open")))
                .clicked()
                && self.dialog.is_none()
            {
                self.dialog = Some(file_dialogs::open_file(
                    ui.ctx(),
                    DialogPurpose::Other("cart-open".into()),
                    t("Cart_Open"),
                    vec![("GoGoSql cart".into(), vec!["ggscart".into(), "json".into()])],
                ));
            }
            if ui
                .add(IconButton::new(icons::SAVE, t("Cart_Save")))
                .clicked()
                && self.dialog.is_none()
            {
                self.dialog = Some(file_dialogs::save_file(
                    ui.ctx(),
                    DialogPurpose::Other("cart-save".into()),
                    t("Cart_Save"),
                    "deployment.ggscart".into(),
                    vec![("GoGoSql cart".into(), vec!["ggscart".into()])],
                ));
            }
            if ui
                .add(IconButton::new(icons::CLEAR, t("Cart_Clear")))
                .clicked()
            {
                cart.items.clear();
            }
            widgets::toolbar_separator(ui);
            let has = !cart.items.is_empty() && !busy;
            if ui
                .add_enabled(
                    has,
                    egui::Button::new(format!("{}  {}", icons::SCRIPT, t("Cart_ExportScript"))),
                )
                .clicked()
            {
                let (s, c) = (sessions.clone(), cart.clone());
                self.start(state, "Cart_ExportScript", move |_| {
                    deployment_script(&s, &c)
                });
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(RichText::new(t("Transfer_Target")).color(p.muted));
            let selected = sessions
                .iter()
                .find(|s| Some(s.id()) == self.target)
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| t("Transfer_ChooseTarget"));
            let named = egui::ComboBox::from_id_salt("cart_target")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for s in &sessions {
                        ui.selectable_value(
                            &mut self.target,
                            Some(s.id()),
                            &s.descriptor().display_name,
                        );
                    }
                });
            crate::widgets::name_combo(&named.response, &t("Transfer_Target"));
            let target = sessions
                .iter()
                .find(|s| Some(s.id()) == self.target)
                .cloned();
            let ok = target.is_some() && !cart.items.is_empty() && !busy;
            if ui
                .add_enabled(ok, egui::Button::new(t("Cart_CopyTo")))
                .clicked()
                && let Some(target) = target.clone()
            {
                let (s, c) = (sessions.clone(), cart.clone());
                self.start(state, "Cart_CopyTo", move |cancel| {
                    copy_to(&s, &c, &target, cancel)
                });
            }
            if ui
                .add_enabled(ok, egui::Button::new(t("Cart_Compare")))
                .clicked()
                && let Some(target) = target
            {
                let (s, c) = (sessions.clone(), cart.clone());
                self.start(state, "Cart_Compare", move |_| {
                    compare_with(&s, &c, &target)
                });
            }
            if busy {
                ui.spinner();
            }
        });

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        if cart.items.is_empty() {
                            ui.label(RichText::new(t("Cart_Empty")).color(p.muted));
                        }
                        let mut removed = None;
                        for (index, item) in cart.items.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(crate::tools::explorer::kind_icon(item.node.kind));
                                ui.label(RichText::new(&item.node.name).strong());
                                ui.label(
                                    RichText::new(&item.connection_name)
                                        .size(11.5)
                                        .color(p.muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add(
                                                IconButton::new(icons::CLOSE, t("Query_RemoveRow"))
                                                    .color(p.muted),
                                            )
                                            .clicked()
                                        {
                                            removed = Some(index);
                                        }
                                    },
                                );
                            });
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                ui.checkbox(&mut item.include_ddl, "DDL");
                                if item.node.is_relation() {
                                    ui.checkbox(&mut item.include_data, t("Cart_Data"));
                                    crate::widgets::name_field(
                                        ui.add_enabled(
                                            item.include_data,
                                            egui::TextEdit::singleline(&mut item.filter)
                                                .hint_text(t("Cart_FilterHint"))
                                                .desired_width(220.0),
                                        ),
                                        &t("Cart_FilterHint"),
                                    );
                                }
                            });
                        }
                        if let Some(index) = removed {
                            cart.items.remove(index);
                        }
                        ui.add_space(6.0);
                        for (label, text) in [
                            (t("Cart_PreScript"), &mut cart.pre_script),
                            (t("Cart_PostScript"), &mut cart.post_script),
                        ] {
                            ui.label(RichText::new(label.as_str()).color(p.muted));
                            crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::multiline(text)
                                        .code_editor()
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY),
                                ),
                                &label,
                            );
                        }
                        if !self.log.is_empty() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t("Cart_Result")).strong());
                                if let Some(script) = &self.script
                                    && ui.button(t("Query_OpenInEditor")).clicked()
                                {
                                    state.send(AppCommand::NewQuery(EditorRequest {
                                        sql: Some(script.clone()),
                                        title: Some(t("Panel_Cart")),
                                        ..Default::default()
                                    }));
                                }
                            });
                            for line in &self.log {
                                let color = if line.starts_with('✗') {
                                    p.danger
                                } else {
                                    p.foreground
                                };
                                ui.label(RichText::new(line).monospace().size(11.5).color(color));
                            }
                        }
                    });
            });

        if cart != before {
            with_cart(state, |c| {
                *c = cart;
                persist(state, c);
            });
        }
        let _ = tf;
    }
}
