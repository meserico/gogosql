//! The deployment cart ("Carrello"): objects
//! collected from several connections, each with its DDL and/or data (data limited by a WHERE
//! filter), plus a script run before and one after. The cart is kept between launches and can be
//! saved to (and opened from) a file. Its actions: write one deployment script, copy everything
//! to a connection, or compare the tables with a connection's.
//!
//! The cart is edited in place; every file it touches is read and written off the UI thread
//! (the kept cart through the stores' background writer, after typing pauses).

use crate::commands::{AppCommand, EditorRequest};
use crate::file_dialogs::{self, DialogPurpose, PendingDialog};
use crate::i18n::{t, tf};
use crate::icons;
use crate::results::file_io::error_text;
use crate::state::AppState;
use crate::tasks::{Pending, take_finished};
use crate::theme::Palette;
use crate::widgets::{self, IconButton};
use crate::workspace::safety::{self, Operation};
use crate::workspace::{WorkbenchCommand as W, wb};
use egui::{RichText, Ui};
use gogosql_abstractions::{
    BackgroundTaskCategory, BackgroundTaskDescriptor, CancellationToken, ErrorDetail, GgsError,
    GgsResult, MetadataNode, MetadataNodeKind, ScriptKind,
};
use gogosql_data::Session;
use gogosql_data::admin::Engine;
use gogosql_persistence::scheduler::{Cart, CartItem};
use gogosql_transfer::db_copy::CopyTarget;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the cart waits after the last change before it is written.
const SAVE_PAUSE: Duration = Duration::from_millis(800);

/// The rows read per batch while a deployment script is written.
const SCRIPT_BATCH: usize = 1000;

/// The cart kept between launches, shared by the explorer ("Add to cart") and the panel: held
/// by the application state (`AppState::cart`).
#[derive(Default)]
pub struct Slot {
    cart: Cart,
    /// The kept cart was read (or found missing).
    loaded: bool,
    loader: Option<Pending<Option<Cart>>>,
    /// The kept cart's file, opened once: it carries the stores' rule that a file which could
    /// not be read is never saved over, and that a damaged one is set aside first.
    file: Option<Arc<gogosql_persistence::JsonFile>>,
    /// When the cart last changed without being written yet.
    dirty_since: Option<Instant>,
}

impl Slot {
    /// Starts reading the kept cart in the background (once), and takes it in when read; items
    /// added meanwhile are kept.
    fn poll_load(&mut self, state: &AppState) {
        if self.loaded {
            return;
        }
        if self.loader.is_none() {
            let file = self.file(state);
            let task = BackgroundTaskDescriptor::new("Cart_Loading")
                .category(BackgroundTaskCategory::General)
                .not_cancellable();
            // Missing or damaged (then set aside by the file): `None`.
            self.loader = Some(state.spawn(task, move |_, _| file.try_load::<Cart>()));
        }
        if let Some(outcome) = take_finished(&mut self.loader) {
            self.loaded = true;
            match outcome {
                Ok(Some(mut kept)) => {
                    for item in self.cart.items.drain(..) {
                        if !contains(&kept, &item) {
                            kept.items.push(item);
                        }
                    }
                    self.cart = kept;
                }
                Ok(None) => {}
                // Unreadable: the file refuses to be saved over until it reads again.
                Err(error) => {
                    state.report(&error, "Cart_LoadFailed");
                }
            }
        }
    }

    fn file(&mut self, state: &AppState) -> Arc<gogosql_persistence::JsonFile> {
        self.file
            .get_or_insert_with(|| {
                Arc::new(gogosql_persistence::JsonFile::new(Cart::default_path(
                    &state.paths,
                )))
            })
            .clone()
    }

    fn changed(&mut self) {
        self.dirty_since.get_or_insert_with(Instant::now);
    }

    /// Writes the cart through the background writer once typing paused.
    fn flush(&mut self, state: &AppState, force: bool) {
        // Never over the kept cart before it was read.
        if !self.loaded {
            return;
        }
        let Some(since) = self.dirty_since else {
            return;
        };
        if !force && since.elapsed() < SAVE_PAUSE {
            return;
        }
        self.dirty_since = None;
        let cart = self.cart.clone();
        let file = self.file(state);
        state.stores.write_file("deployment cart", move || {
            let bytes = serde_json::to_vec_pretty(&cart)
                .map_err(|e| GgsError::other(format!("deployment cart: {e}")))?;
            file.write(&bytes)
        });
    }
}

fn contains(cart: &Cart, item: &CartItem) -> bool {
    cart.items
        .iter()
        .any(|i| i.connection_id == item.connection_id && i.node.id == item.node.id)
}

/// Once per frame: takes in the kept cart when its read finished and writes the cart once
/// typing paused, whether or not the panel is shown (an object added from the explorer is kept
/// even if the panel never opens).
pub fn tick(state: &AppState) {
    let mut slot = state.cart.lock();
    if slot.loader.is_some() {
        slot.poll_load(state);
    }
    slot.flush(state, false);
}

/// At quit: a change still waiting for the typing pause is written now.
pub fn flush_now(state: &AppState) {
    state.cart.lock().flush(state, true);
}

/// Puts an object in the cart (once).
pub fn add(state: &AppState, session: &Session, node: &MetadataNode) {
    let mut slot = state.cart.lock();
    slot.poll_load(state);
    let item = CartItem {
        connection_id: session.descriptor().id,
        connection_name: session.descriptor().display_name.clone(),
        node: node.clone(),
        include_ddl: true,
        include_data: false,
        filter: String::new(),
    };
    if contains(&slot.cart, &item) {
        return;
    }
    slot.cart.items.push(item);
    slot.changed();
    slot.flush(state, true);
}

/// What an action of the cart produced.
enum Outcome {
    /// Lines for the result log.
    Log(String),
    /// A short script (the comparison), opened in an editor on request.
    Script(String),
    /// The deployment script, written to a temporary file (it may hold whole tables).
    ScriptFile { path: PathBuf, bytes: u64 },
    /// A cart file read: it replaces the cart.
    Opened(Box<Cart>, PathBuf),
}

#[derive(Default)]
pub struct CartTool {
    working: Option<Pending<Outcome>>,
    log: Vec<String>,
    /// The last comparison script, for "open in editor".
    script: Option<String>,
    /// The last deployment script file, removed when replaced or when the panel goes.
    script_file: Option<(PathBuf, u64)>,
    /// The deployment script being read back to open it in an editor.
    reading: Option<Pending<String>>,
    /// The deployment script being copied where the user chose.
    copying: Option<Pending<PathBuf>>,
    target: Option<uuid::Uuid>,
    dialog: Option<PendingDialog>,
}

impl Drop for CartTool {
    fn drop(&mut self) {
        if let Some((path, _)) = self.script_file.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn not_open(item: &CartItem) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Cart_ErrorNotOpen")
            .code("GGS-CART-0001")
            .arg(&item.node.name)
            .arg(crate::workspace::stored_connection_name(
                &item.connection_name,
                &item.connection_id,
            )),
    )
}

fn read_only(target: &Session) -> GgsError {
    GgsError::detailed(
        ErrorDetail::new("Cart_ErrorReadOnly")
            .code("GGS-CART-0002")
            .arg(crate::workspace::connection_name(target.descriptor())),
    )
}

fn session_for(sessions: &[Arc<Session>], item: &CartItem) -> GgsResult<Arc<Session>> {
    sessions
        .iter()
        .find(|s| s.descriptor().id == item.connection_id)
        // An object of a database added to the explorer is read on that database.
        .map(|s| s.for_node(&item.node))
        .ok_or_else(|| not_open(item))
}

fn qualified(session: &Session, node: &MetadataNode) -> String {
    node.qualified_name.clone().unwrap_or_else(|| {
        session
            .dialect()
            .qualified_name(node.schema_name.as_deref(), &node.name)
    })
}

/// Whether an item's rows travel with it: only tables carry data (a view's rows come from its
/// query). The one rule the panel, the deployment script, "Copy to" and its safety check share.
fn carries_data(item: &CartItem) -> bool {
    item.include_data && item.node.kind == MetadataNodeKind::Table
}

fn select_rows(session: &Session, item: &CartItem) -> String {
    let mut sql = format!("SELECT * FROM {}", qualified(session, &item.node));
    if !item.filter.trim().is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(item.filter.trim());
    }
    sql
}

/// One script for the whole cart, written in each object's own dialect to `out`. Rows are read
/// a batch at a time and written as they come, so no table is ever held in memory whole; the
/// token stops it between (and inside) batches.
fn deployment_script(
    sessions: &[Arc<Session>],
    cart: &Cart,
    out: &mut dyn std::io::Write,
    cancel: &CancellationToken,
) -> GgsResult<()> {
    let mut first = true;
    let mut part = |out: &mut dyn std::io::Write, text: &str| -> GgsResult<()> {
        if !first {
            out.write_all(b"\n\n")?;
        }
        first = false;
        out.write_all(text.as_bytes())?;
        Ok(())
    };
    if !cart.pre_script.trim().is_empty() {
        part(
            out,
            &format!("-- {}\n{}", t("Cart_ScriptPre"), cart.pre_script.trim()),
        )?;
    }
    for item in &cart.items {
        cancel.check()?;
        let session = session_for(sessions, item)?;
        let dialect = session.dialect();
        part(
            out,
            &format!(
                "-- {} ({})",
                comment_safe(&item.node.name),
                comment_safe(&item.connection_name)
            ),
        )?;
        if item.include_ddl
            && let Some(ddl) = session.script(&item.node, ScriptKind::Create)?
        {
            out.write_all(b"\n")?;
            out.write_all(ddl.trim().as_bytes())?;
        }
        if carries_data(item) {
            let table = qualified(&session, &item.node);
            let sql = select_rows(&session, item);
            let mut list: Option<String> = None;
            let mut line = String::new();
            session.with_connection_cancellable(cancel, |c| {
                c.stream_rows(
                    &sql,
                    &[],
                    &gogosql_data::CommandOptions::default(),
                    SCRIPT_BATCH,
                    cancel,
                    &mut |columns, rows| {
                        cancel.check()?;
                        let list = list.get_or_insert_with(|| {
                            columns
                                .iter()
                                .map(|c| dialect.quote_identifier(&c.name))
                                .collect::<Vec<_>>()
                                .join(", ")
                        });
                        for row in rows {
                            line.clear();
                            line.push_str("INSERT INTO ");
                            line.push_str(&table);
                            line.push_str(" (");
                            line.push_str(list);
                            line.push_str(") VALUES (");
                            for (i, v) in row.iter().enumerate() {
                                if i > 0 {
                                    line.push_str(", ");
                                }
                                line.push_str(&dialect.format_literal(v));
                            }
                            line.push(')');
                            let statement = dialect.finish_literal_statement(
                                std::mem::take(&mut line),
                                gogosql_sql::StatementEnd::Script(";"),
                            );
                            out.write_all(b"\n")?;
                            out.write_all(statement.as_bytes())?;
                            line = statement;
                        }
                        Ok(())
                    },
                )
            })?;
        }
    }
    if !cart.post_script.trim().is_empty() {
        part(
            out,
            &format!("-- {}\n{}", t("Cart_ScriptPost"), cart.post_script.trim()),
        )?;
    }
    out.write_all(b"\n")?;
    Ok(())
}

/// Writes the deployment script to a new temporary file.
fn script_file(
    sessions: &[Arc<Session>],
    cart: &Cart,
    cancel: &CancellationToken,
) -> GgsResult<Outcome> {
    let path = std::env::temp_dir().join(format!("gogosql-cart-{}.sql", uuid::Uuid::new_v4()));
    let written = (|| -> GgsResult<u64> {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&path)?);
        deployment_script(sessions, cart, &mut out, cancel)?;
        out.flush()?;
        Ok(std::fs::metadata(&path)?.len())
    })();
    match written {
        Ok(bytes) => Ok(Outcome::ScriptFile { path, bytes }),
        Err(error) => {
            let _ = std::fs::remove_file(&path);
            Err(error)
        }
    }
}

fn run_script(
    writer: &CopyTarget<'_>,
    sql: &str,
    cancel: &CancellationToken,
    log: &mut Vec<String>,
) -> GgsResult<()> {
    for statement in writer.session().dialect().split_script(sql).statements {
        writer.run(cancel, |c| c.execute(&statement.text, &[]))?;
        log.push(format!("✓ {}", statement.text.lines().next().unwrap_or("")));
    }
    Ok(())
}

/// What "Copy to" does to the target: the safety rules of the target decide on it.
fn copy_operation(cart: &Cart) -> Operation {
    Operation {
        structure: cart.items.iter().any(|i| i.include_ddl),
        import: cart.items.iter().any(carries_data),
        scripts: !cart.pre_script.trim().is_empty() || !cart.post_script.trim().is_empty(),
        data: false,
    }
}

/// Copies every object of the cart to `target`: tables through the cross-engine copier (types
/// translated), other objects through their own DDL.
fn copy_to(
    sessions: &[Arc<Session>],
    cart: &Cart,
    target: &Session,
    cancel: &CancellationToken,
) -> GgsResult<Outcome> {
    if target.descriptor().is_read_only {
        return Err(read_only(target));
    }
    let mut log = Vec::new();
    // Scripts, DDL and copies all write through one connection of their own, opened once for
    // the whole cart and closed at its end: they see each other's work, and none of it lands in
    // a transaction the user has pending on the target.
    let writer = CopyTarget::open(target, cancel)?;
    if !cart.pre_script.trim().is_empty() {
        run_script(&writer, &cart.pre_script, cancel, &mut log)?;
    }
    let te = Engine::of(&target.provider().id());
    for item in &cart.items {
        cancel.check()?;
        let source = session_for(sessions, item)?;
        if item.node.kind == MetadataNodeKind::Table {
            let Some(def) = source.table_definition(&item.node)? else {
                log.push(tf("Cart_LogNoDefinition", &[&item.node.name]));
                continue;
            };
            let se = Engine::of(&source.provider().id());
            let map = gogosql_transfer::db_copy::plan_table(&item.node, def, se, te, None);
            let mode = if item.include_ddl {
                gogosql_transfer::db_copy::TargetMode::Create
            } else {
                gogosql_transfer::db_copy::TargetMode::Append
            };
            if carries_data(item) {
                let options = gogosql_transfer::db_copy::CopyOptions {
                    mode,
                    source_filter: item.filter.clone(),
                    ..Default::default()
                };
                let rows = gogosql_transfer::db_copy::copy_table(
                    &source,
                    &writer,
                    &map,
                    &options,
                    cancel,
                    &mut |_| {},
                )?;
                log.push(tf("Cart_LogRows", &[&item.node.name, &rows]));
            } else if item.include_ddl {
                gogosql_transfer::db_copy::run_prepare_statements(&writer, &map, mode, cancel)?;
                log.push(tf("Cart_LogCreated", &[&item.node.name]));
            }
        } else if item.include_ddl {
            if source.provider().id() != target.provider().id() {
                log.push(tf("Cart_LogCrossEngine", &[&item.node.name]));
                continue;
            }
            if let Some(ddl) = source.script(&item.node, ScriptKind::Create)? {
                // Routines are sent whole: their bodies hold semicolons.
                writer.run(cancel, |c| c.execute(&ddl, &[]))?;
                log.push(format!("✓ {}", item.node.name));
            }
        }
    }
    if !cart.post_script.trim().is_empty() {
        run_script(&writer, &cart.post_script, cancel, &mut log)?;
    }
    Ok(Outcome::Log(log.join("\n")))
}

/// The statements that would bring `target`'s tables in line with the cart's.
/// The target's tables are listed once per container, not once per item, and the loop stops as
/// soon as the work is cancelled.
fn compare_with(
    sessions: &[Arc<Session>],
    cart: &Cart,
    target: &Session,
    cancel: &CancellationToken,
) -> GgsResult<Outcome> {
    let td = target.dialect();
    let te = Engine::of(&target.provider().id());
    let mut out = Vec::new();
    let mut listed: std::collections::HashMap<String, Vec<MetadataNode>> =
        std::collections::HashMap::new();
    for item in cart
        .items
        .iter()
        .filter(|i| i.node.kind == MetadataNodeKind::Table)
    {
        cancel.check()?;
        let source = session_for(sessions, item)?;
        let Some(def) = source.table_definition(&item.node)? else {
            continue;
        };
        let se = Engine::of(&source.provider().id());
        let container = item.node.schema_name.clone().unwrap_or_default();
        let tables = match listed.entry(container) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let tables = match crate::admin::schema_compare::find_container(target, e.key())? {
                    Some(root) => {
                        crate::admin::explorer_menu::collect_tables(target, &root, cancel)?
                    }
                    None => Vec::new(),
                };
                e.insert(tables)
            }
        };
        let existing = tables
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(&item.node.name))
            .cloned();
        let mut wanted = def.clone();
        for c in &mut wanted.columns {
            c.type_name = gogosql_transfer::db_copy::map_type(&c.type_name, se, te);
        }
        // A table the target has but whose definition could not be read is reported as such,
        // never as missing (that would script a CREATE for a table that exists).
        let current = match existing {
            None => None,
            Some(n) => match target.table_definition(&n) {
                Ok(found) => found,
                Err(error) => {
                    cancel.check()?;
                    out.push(format!(
                        "-- {}",
                        tf(
                            "Cart_CompareReadFailed",
                            &[
                                &comment_safe(&item.node.name),
                                &comment_safe(&error_text(&error)),
                            ],
                        )
                    ));
                    continue;
                }
            },
        };
        match current {
            None => {
                wanted.foreign_keys.clear();
                out.push(comment_line("Cart_CompareOnlyInCart", &item.node.name));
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
                    out.push(comment_line("Cart_CompareIdentical", &item.node.name));
                } else {
                    out.push(comment_line("Cart_CompareDifferent", &item.node.name));
                    out.extend(script);
                }
            }
        }
    }
    Ok(Outcome::Script(out.join("\n") + "\n"))
}

/// The approval key of a copy of the cart to a session: one confirmation lets that copy through
/// once, and only to that session.
fn copy_key(target: &Session) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "cart-copy".hash(&mut h);
    target.id().hash(&mut h);
    h.finish()
}

impl CartTool {
    fn start(
        &mut self,
        state: &AppState,
        title: &str,
        work: impl FnOnce(&CancellationToken) -> GgsResult<Outcome> + Send + 'static,
    ) {
        let descriptor = BackgroundTaskDescriptor::new(title).category(BackgroundTaskCategory::Ddl);
        self.log.clear();
        self.script = None;
        if let Some((path, _)) = self.script_file.take() {
            let _ = std::fs::remove_file(path);
        }
        self.working = Some(state.spawn(descriptor, move |_, cancel| work(cancel)));
    }

    /// "Copy to" (the command the button and the confirmation send): the target's safety rules
    /// apply as to every other write, then the copy starts.
    pub fn copy_to_session(&mut self, state: &mut AppState, target: uuid::Uuid) {
        if self.working.is_some() {
            return;
        }
        let Some(target) = state.find_session(target) else {
            return;
        };
        let (cart, operation) = {
            let mut slot = state.cart.lock();
            slot.poll_load(state);
            if slot.cart.items.is_empty() {
                return;
            }
            let operation = copy_operation(&slot.cart);
            (slot.cart.clone(), operation)
        };
        let descriptor = target.descriptor();
        let message = tf(
            "Cart_ConfirmCopy",
            &[
                &cart.items.len(),
                &crate::workspace::connection_name(descriptor),
                &t(descriptor.environment.key()),
            ],
        );
        if !safety::approve_operation(
            state,
            &target,
            operation,
            copy_key(&target),
            message,
            wb(W::CartCopyTo(target.id())),
        ) {
            return;
        }
        let sessions = state.sessions();
        self.start(state, "Cart_CopyTo", move |cancel| {
            copy_to(&sessions, &cart, &target, cancel)
        });
    }

    fn poll(&mut self, state: &mut AppState) {
        if let Some(outcome) = take_finished(&mut self.working) {
            match outcome {
                Ok(Outcome::Log(text)) => {
                    self.log = text.lines().map(str::to_string).take(400).collect();
                }
                Ok(Outcome::Script(text)) => {
                    self.log = text.lines().map(str::to_string).take(400).collect();
                    self.script = Some(text);
                }
                Ok(Outcome::Opened(cart, from)) => {
                    let mut slot = state.cart.lock();
                    slot.cart = *cart;
                    slot.loaded = true;
                    slot.loader = None;
                    slot.changed();
                    self.log = vec![format!("✓ {}", from.display())];
                }
                Ok(Outcome::ScriptFile { path, bytes }) => {
                    self.log = vec![tf("Cart_ScriptWritten", &[&format_bytes(bytes)])];
                    self.script_file = Some((path, bytes));
                }
                Err(error) => self.log = vec![format!("× {}", error_text(&error))],
            }
        }
        if let Some(outcome) = take_finished(&mut self.reading) {
            match outcome {
                Ok(sql) => state.send(AppCommand::NewQuery(EditorRequest {
                    sql: Some(sql),
                    title: Some(t("Panel_Cart").to_string()),
                    ..Default::default()
                })),
                Err(error) => self.log = vec![format!("× {}", error_text(&error))],
            }
        }
        if let Some(outcome) = take_finished(&mut self.copying) {
            self.log = vec![match outcome {
                Ok(path) => format!("✓ {}", path.display()),
                Err(error) => format!("× {}", error_text(&error)),
            }];
        }
        if let Some(dialog) = &self.dialog
            && let Some(answer) = dialog.poll()
        {
            let purpose = dialog.purpose.clone();
            self.dialog = None;
            if let Some(path) = answer {
                self.answer(state, purpose, path);
            }
        }
    }

    /// A file dialog of the panel was answered: the file is read or written in the background.
    fn answer(&mut self, state: &AppState, purpose: DialogPurpose, path: PathBuf) {
        let DialogPurpose::Other(tag) = purpose else {
            return;
        };
        let task = |key: &str| {
            BackgroundTaskDescriptor::new(key)
                .category(BackgroundTaskCategory::General)
                .args(&[&path.display()])
        };
        match tag.as_str() {
            "cart-open" => {
                let from = path.clone();
                self.working = Some(state.spawn(task("Cart_Open"), move |_, _| {
                    Ok(Outcome::Opened(Box::new(Cart::load_from(&from)?), from))
                }));
            }
            "cart-save" => {
                let cart = state.cart.lock().cart.clone();
                let to = path.clone();
                self.working = Some(state.spawn(task("Cart_Save"), move |_, _| {
                    cart.save_to(&to)?;
                    Ok(Outcome::Log(format!("✓ {}", to.display())))
                }));
            }
            "cart-script" => {
                if let Some((from, _)) = self.script_file.clone() {
                    self.copying = Some(state.spawn(task("Cart_SaveScript"), move |_, _| {
                        std::fs::copy(&from, &path)?;
                        Ok(path)
                    }));
                }
            }
            _ => {}
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, state: &mut AppState) {
        let p = Palette::of(ui.ctx());
        self.poll(state);
        let busy = self.working.is_some() || self.reading.is_some() || self.copying.is_some();
        if busy {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        // Edited in place: the cart is neither cloned nor compared per frame.
        // Held through the frame; the handle is cloned so the state stays free for commands.
        let shared = state.cart.clone();
        let mut slot = shared.lock();
        slot.poll_load(state);
        if !slot.loaded {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
            ui.spinner();
            return;
        }
        let mut changed = false;
        let sessions = state.sessions();

        widgets::toolbar(ui, |ui| {
            if ui
                // Not while an action runs: its result would be dropped for this one's.
                .add(IconButton::new(icons::OPEN, t("Cart_Open")).enabled(!busy))
                .clicked()
                && self.dialog.is_none()
            {
                self.dialog = Some(file_dialogs::open_file(
                    ui.ctx(),
                    DialogPurpose::Other("cart-open".into()),
                    t("Cart_Open").to_string(),
                    vec![(
                        t("Cart_FileType").to_string(),
                        vec!["ggscart".into(), "json".into()],
                    )],
                ));
            }
            if ui
                // Not while an action runs: its result would be dropped for this one's.
                .add(IconButton::new(icons::SAVE, t("Cart_Save")).enabled(!busy))
                .clicked()
                && self.dialog.is_none()
            {
                self.dialog = Some(file_dialogs::save_file(
                    ui.ctx(),
                    DialogPurpose::Other("cart-save".into()),
                    t("Cart_Save").to_string(),
                    "deployment.ggscart".into(),
                    vec![(t("Cart_FileType").to_string(), vec!["ggscart".into()])],
                ));
            }
            if ui
                .add(IconButton::new(icons::CLEAR, t("Cart_Clear")))
                .clicked()
                && !slot.cart.items.is_empty()
            {
                slot.cart.items.clear();
                changed = true;
            }
            widgets::toolbar_separator(ui);
            let has = !slot.cart.items.is_empty() && !busy;
            if ui
                .add_enabled(
                    has,
                    egui::Button::new(format!("{}  {}", icons::SCRIPT, t("Cart_ExportScript"))),
                )
                .clicked()
            {
                let (s, c) = (sessions.clone(), slot.cart.clone());
                self.start(state, "Cart_ExportScript", move |cancel| {
                    script_file(&s, &c, cancel)
                });
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(RichText::new(t("Transfer_Target")).color(p.ink_muted));
            let selected = sessions
                .iter()
                .find(|s| Some(s.id()) == self.target)
                .map(|s| crate::workspace::connection_name(s.descriptor()))
                .unwrap_or_else(|| t("Transfer_ChooseTarget").to_string());
            let named = egui::ComboBox::from_id_salt("cart_target")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for s in sessions.iter() {
                        ui.selectable_value(
                            &mut self.target,
                            Some(s.id()),
                            // Masked in privacy mode, as the selected text is.
                            crate::workspace::connection_name(s.descriptor()),
                        );
                    }
                });
            crate::widgets::name_combo(&named.response, t("Transfer_Target"));
            let target = sessions
                .iter()
                .find(|s| Some(s.id()) == self.target)
                .cloned();
            let ok = target.is_some() && !slot.cart.items.is_empty() && !busy;
            if ui
                .add_enabled(ok, egui::Button::new(t("Cart_CopyTo")))
                .clicked()
                && let Some(target) = &target
            {
                // Through the command, so the safety rules of the target are checked first.
                state.send(wb(W::CartCopyTo(target.id())));
            }
            if ui
                .add_enabled(ok, egui::Button::new(t("Cart_Compare")))
                .clicked()
                && let Some(target) = target
            {
                let (s, c) = (sessions.clone(), slot.cart.clone());
                self.start(state, "Cart_Compare", move |cancel| {
                    compare_with(&s, &c, &target, cancel)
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
                        let cart = &mut slot.cart;
                        if cart.items.is_empty() {
                            ui.label(RichText::new(t("Cart_Empty")).color(p.ink_muted));
                        }
                        let mut removed = None;
                        for (index, item) in cart.items.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(crate::tools::explorer::kind_icon(item.node.kind));
                                ui.label(RichText::new(&item.node.name).strong());
                                ui.label(
                                    RichText::new(crate::workspace::stored_connection_name(
                                        &item.connection_name,
                                        &item.connection_id,
                                    ))
                                    .size(11.5)
                                    .color(p.ink_muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add(
                                                IconButton::new(icons::CLOSE, t("Query_RemoveRow"))
                                                    .color(p.ink_muted),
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
                                changed |=
                                    ui.checkbox(&mut item.include_ddl, t("Cart_Ddl")).changed();
                                if item.node.is_relation() {
                                    let table = item.node.kind == MetadataNodeKind::Table;
                                    changed |= ui
                                        .add_enabled(
                                            table,
                                            egui::Checkbox::new(
                                                &mut item.include_data,
                                                t("Cart_Data"),
                                            ),
                                        )
                                        .on_disabled_hover_text(t("Cart_DataTablesOnly"))
                                        .changed();
                                    changed |= crate::widgets::name_field(
                                        ui.add_enabled(
                                            carries_data(item),
                                            egui::TextEdit::singleline(&mut item.filter)
                                                .hint_text(t("Cart_FilterHint"))
                                                .desired_width(220.0),
                                        ),
                                        t("Cart_FilterHint"),
                                    )
                                    .changed();
                                }
                            });
                        }
                        if let Some(index) = removed {
                            cart.items.remove(index);
                            changed = true;
                        }
                        ui.add_space(6.0);
                        for (label, text) in [
                            (t("Cart_PreScript"), &mut cart.pre_script),
                            (t("Cart_PostScript"), &mut cart.post_script),
                        ] {
                            ui.label(RichText::new(label).color(p.ink_muted));
                            changed |= crate::widgets::name_field(
                                ui.add(
                                    egui::TextEdit::multiline(text)
                                        .code_editor()
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY),
                                ),
                                label,
                            )
                            .changed();
                        }
                        self.result_ui(ui, state, p, busy);
                    });
            });

        if changed {
            slot.changed();
        }
        if slot.dirty_since.is_some() {
            ui.ctx().request_repaint_after(SAVE_PAUSE);
        }
        slot.flush(state, false);
    }

    fn result_ui(&mut self, ui: &mut Ui, state: &mut AppState, p: &Palette, busy: bool) {
        if self.log.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Cart_Result")).strong());
            if let Some(script) = &self.script
                && ui.button(t("Query_OpenInEditor")).clicked()
            {
                state.send(AppCommand::NewQuery(EditorRequest {
                    sql: Some(script.clone()),
                    title: Some(t("Panel_Cart").to_string()),
                    ..Default::default()
                }));
            }
            if let Some((path, bytes)) = &self.script_file {
                // Within the editor's limit it opens in one; any size can be saved.
                let fits = *bytes <= crate::script_files::MAX_SCRIPT_BYTES;
                if ui
                    .add_enabled(fits && !busy, egui::Button::new(t("Query_OpenInEditor")))
                    .on_disabled_hover_text(t("Cart_ScriptTooLarge"))
                    .clicked()
                {
                    let from = path.clone();
                    let task = BackgroundTaskDescriptor::new("Cart_ReadingScript")
                        .category(BackgroundTaskCategory::General);
                    self.reading = Some(state.spawn(task, move |_, _| {
                        Ok(crate::script_files::read_script(&from)?)
                    }));
                }
                if ui
                    .add_enabled(!busy, egui::Button::new(t("Cart_SaveScript")))
                    .clicked()
                    && self.dialog.is_none()
                {
                    self.dialog = Some(file_dialogs::save_file(
                        ui.ctx(),
                        DialogPurpose::Other("cart-script".into()),
                        t("Cart_SaveScript").to_string(),
                        "deployment.sql".into(),
                        vec![("SQL".into(), vec!["sql".into()])],
                    ));
                }
            }
        });
        for line in &self.log {
            let color = if line.starts_with('×') {
                p.danger
            } else {
                p.ink
            };
            ui.label(RichText::new(line).monospace().size(11.5).color(color));
        }
    }
}

/// A size for the log: KB below a megabyte, MB above (units localized).
fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        tf("Cart_SizeKb", &[&bytes.div_ceil(1024).to_string()])
    } else {
        tf(
            "Cart_SizeMb",
            &[&format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))],
        )
    }
}

/// A name made safe for a `--` comment: a quoted identifier may hold a line break, which would
/// end the comment and turn the rest of the name into SQL of a script the user then runs.
fn comment_safe(name: &str) -> std::borrow::Cow<'_, str> {
    if name.contains(['\r', '\n']) {
        std::borrow::Cow::Owned(name.replace(['\r', '\n'], " "))
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

/// A localized comment line about an object (`-- name: …`), its name made comment-safe.
fn comment_line(key: &str, name: &str) -> String {
    format!("-- {}", tf(key, &[&comment_safe(name)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_comments_cannot_end_the_comment() {
        assert_eq!(comment_safe("plain"), "plain");
        assert_eq!(comment_safe("a\nDROP TABLE x;\r--"), "a DROP TABLE x; --");
        let line = comment_line("Cart_CompareIdentical", "t\ndrop table users");
        assert!(!line.contains('\n'), "{line}");
        assert!(line.starts_with("-- "), "{line}");
    }

    fn item(ddl: bool, data: bool, kind: MetadataNodeKind) -> CartItem {
        CartItem {
            connection_id: uuid::Uuid::nil(),
            connection_name: "c".into(),
            node: MetadataNode::new("t", "t", kind),
            include_ddl: ddl,
            include_data: data,
            filter: String::new(),
        }
    }

    #[test]
    fn the_copy_declares_what_it_does_to_the_target() {
        let mut cart = Cart {
            items: vec![item(true, false, MetadataNodeKind::Table)],
            ..Default::default()
        };
        assert_eq!(
            copy_operation(&cart),
            Operation {
                structure: true,
                import: false,
                scripts: false,
                data: false,
            }
        );
        // A view's rows never travel: its Data flag declares no import.
        cart.items.push(item(false, true, MetadataNodeKind::View));
        assert!(!copy_operation(&cart).import);
        assert!(!carries_data(&cart.items[1]));
        cart.items.push(item(false, true, MetadataNodeKind::Table));
        cart.post_script = "UPDATE t SET a = 1;".into();
        let op = copy_operation(&cart);
        assert!(op.structure && op.import && op.scripts);
    }
}
