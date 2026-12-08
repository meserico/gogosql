//! Runs a plugin in the `wasmi` interpreter. The module sees only the functions of the
//! `gogosql` import module below; WASI is not offered, so there is no file system, network,
//! clock or environment. Every call starts a fresh instance with a fuel budget, a wall-clock
//! deadline checked at every host call, and a memory cap.
//!
//! Guest ABI (all pointers and lengths are `i32` into the exported `memory`):
//!
//! | export                                | meaning                                         |
//! |---------------------------------------|-------------------------------------------------|
//! | `gogosql_alloc(len) -> ptr`           | memory the host writes answers into             |
//! | `gogosql_command(id_ptr, id_len) -> i32` | runs a command of the manifest; 0 = success  |
//! | `gogosql_export(id_ptr, id_len) -> i32`  | writes an export format through `output_write` |
//! | `gogosql_export_begin(ptr, len) -> i32`  | optional, streaming export: header JSON        |
//! | `gogosql_export_rows(ptr, len) -> i32`   | one batch of rows (JSON array of arrays)       |
//! | `gogosql_export_end() -> i32`            | the last call of a streaming export            |
//!
//! A module exporting the three `gogosql_export_*` functions receives the rows in batches on
//! one instance (no row cap); the header is
//! `{"format":"<id>","columns":[..],"settings":{..}}`. Otherwise the whole grid is gathered and
//! `gogosql_export` reads it with `grid_json` (the single-call ABI). Either ABI can read the
//! format's settings with `export_settings`.
//!
//! `query` and `ui_show` suspend the plugin: the call yields to the host, which runs the query
//! or waits for the user's answer outside the interpreter and then resumes the plugin with the
//! answer. A query's time counts against the plugin's time limit (it is cancelled when the limit
//! passes, and a run makes at most [`Limits::queries`] of them); the plugin's clock stands still
//! only while the user answers a dialog.
//!
//! Every run carries the [`CancellationToken`] of [`Invocation::cancel`]: stopping it ends the
//! run at its next host call, at the next slice of its fuel (so a loop that never calls the host
//! stops too) or while one of its queries runs, which gets the same token.
//!
//! Host functions returning data answer with an `i64`: `(ptr << 32) | len` of a block the host
//! obtained from `gogosql_alloc` and filled, or a negative code: `-1` permission not declared,
//! `-2` nothing available (no grid, no editor, no connection), `-3` refused (no consent).

use crate::errors::PluginError;
use crate::manifest::{Manifest, Permission};
use gogosql_abstractions::CancellationToken;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use wasmi::{
    Caller, Config, Engine, Error, Extern, Instance, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TypedFunc, TypedResumableCall, Val, WasmParams,
};

pub const DENIED: i64 = -1;
pub const UNAVAILABLE: i64 = -2;
pub const REFUSED: i64 = -3;

/// The bounds of one plugin call.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Interpreter fuel (roughly one unit per instruction).
    pub fuel: u64,
    /// Wall-clock deadline, checked at each host call and after the call.
    pub time: Duration,
    /// Linear memory cap in bytes.
    pub memory: usize,
    /// Cap on what the plugin can hand back (inserted text, export output).
    pub output: usize,
    /// The most queries one call may run.
    pub queries: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fuel: 2_000_000_000,
            time: Duration::from_secs(10),
            memory: 64 * 1024 * 1024,
            output: 32 * 1024 * 1024,
            queries: 1000,
        }
    }
}

/// Runs a query for the plugin: SQL in, JSON (`{"columns":[..],"rows":[[..]]}`) out. The token is
/// cancelled when the run is stopped or its time limit passes: the query must pass it to the
/// driver so the server stops too.
pub type QueryFn = Box<dyn FnMut(&str, &CancellationToken) -> Result<String, String> + Send>;

/// Fuel handed to the interpreter at a time: between slices the run checks its token and its
/// deadline, so neither waits for the whole budget to burn.
const FUEL_SLICE: u64 = 20_000_000;

/// The message of a run stopped by the user.
pub const STOPPED: &str = "the plugin was stopped";

/// Shows a dialog (see [`crate::ui`]) and waits for the user: the answer as JSON, `None` when
/// the dialog was closed.
pub type UiFn = Box<dyn FnMut(&crate::ui::Dialog) -> Option<crate::ui::Answer> + Send>;

/// Why a host function suspended the plugin.
#[derive(Debug)]
enum Yield {
    Query(String),
    Ui(String),
}

impl std::fmt::Display for Yield {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the plugin waits for the host")
    }
}

impl wasmi::errors::HostError for Yield {}

/// A run ended by the host (stopped, past a limit) carries its reason through the interpreter.
impl wasmi::errors::HostError for PluginError {}

/// What the host hands to one call. A `None` is "not available"; it is only ever filled for
/// permissions the manifest declares (the caller decides consent for queries).
#[derive(Default)]
pub struct Invocation {
    /// The current grid as JSON (`{"columns":[...],"rows":[[...]]}`).
    pub grid: Option<String>,
    pub editor_text: Option<String>,
    pub editor_selection: Option<String>,
    /// The settings of an export format as a JSON object.
    pub export_settings: Option<String>,
    /// `None` without a connection; `Some(Err)` when the user refused consent.
    pub query: Option<Result<QueryFn, ()>>,
    /// Draws the plugin's dialogs; `None` where no dialog can be shown.
    pub ui: Option<UiFn>,
    /// Stops the run (and its running query) when cancelled.
    pub cancel: CancellationToken,
}

/// What a call produced, applied by the UI afterwards.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Effects {
    pub editor_inserts: Vec<String>,
    pub notifications: Vec<String>,
    pub log: Vec<String>,
    pub output: Vec<u8>,
}

/// Which entry point to call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Command(String),
    Export(String),
}

struct HostState {
    permissions: Vec<Permission>,
    invocation: Invocation,
    effects: Effects,
    deadline: Instant,
    limits: Limits,
    store_limits: StoreLimits,
    /// Bytes of `effects.output` and `effects.editor_inserts` so far, kept as they grow so
    /// checking the output limit costs nothing per host call.
    output_used: usize,
    /// Fuel of the call not yet handed to the interpreter (see [`FUEL_SLICE`]).
    fuel_left: u64,
    /// Queries run by the current call.
    queries: u32,
}

impl HostState {
    /// Starts a call's budgets: its deadline, its fuel (the first slice goes to `store`), its
    /// query count.
    fn begin_call(store: &mut Store<HostState>) -> Result<(), PluginError> {
        let limits = store.data().limits;
        let slice = limits.fuel.min(FUEL_SLICE);
        store.set_fuel(slice).map_err(|e| describe(&e))?;
        let state = store.data_mut();
        state.fuel_left = limits.fuel - slice;
        state.deadline = Instant::now() + limits.time;
        state.queries = 0;
        Ok(())
    }

    /// Why the call must end now, if it must: stopped by the user or past its deadline.
    fn interrupted(&self) -> Option<PluginError> {
        if self.invocation.cancel.is_cancelled() {
            Some(PluginError::Stopped)
        } else if Instant::now() > self.deadline {
            Some(PluginError::TimeLimit)
        } else {
            None
        }
    }
}

/// The one interpreter engine every module is compiled for, so a compiled module can be reused.
fn engine() -> &'static Engine {
    static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
        let mut config = Config::default();
        config.consume_fuel(true);
        Engine::new(&config)
    });
    &ENGINE
}

/// How many compiled modules [`compile`] keeps.
const MODULE_CACHE_SIZE: usize = 8;

/// The module of `wasm`, compiled once: **Proxy** (GoF) over `Module::new`, with a small cache
/// of the latest modules, most recent last. A hit is told by the bytes themselves, never by a
/// hash a crafted module could collide with.
fn compile(wasm: &[u8]) -> Result<Module, PluginError> {
    /// A module's bytes and what they compiled to.
    type Compiled = (Box<[u8]>, Module);
    static CACHE: LazyLock<Mutex<Vec<Compiled>>> = LazyLock::new(|| Mutex::new(Vec::new()));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = cache.iter().position(|(bytes, _)| **bytes == *wasm) {
        let hit = cache.remove(at);
        let module = hit.1.clone();
        cache.push(hit);
        return Ok(module);
    }
    let module =
        Module::new(engine(), wasm).map_err(|e| PluginError::ModuleInvalid(e.to_string()))?;
    if cache.len() >= MODULE_CACHE_SIZE {
        cache.remove(0);
    }
    cache.push((wasm.into(), module.clone()));
    Ok(module)
}

fn exports_all(module: &Module, names: &[&str]) -> bool {
    names
        .iter()
        .all(|n| module.exports().any(|e| e.name() == *n))
}

/// Checks a module before it is installed: it must compile, import nothing but the host
/// functions and export the ABI the manifest needs.
pub fn validate(wasm: &[u8], manifest: &Manifest) -> Result<(), PluginError> {
    let module = compile(wasm)?;
    for import in module.imports() {
        if import.module() != "gogosql" || !HOST_FUNCTIONS.contains(&import.name()) {
            return Err(PluginError::ForbiddenImport(format!(
                "{}::{}",
                import.module(),
                import.name()
            )));
        }
    }
    let exports: Vec<&str> = module.exports().map(|e| e.name()).collect();
    let mut needed = vec!["memory", "gogosql_alloc"];
    if !manifest.commands.is_empty() {
        needed.push("gogosql_command");
    }
    let streams = STREAM_EXPORTS.iter().all(|e| exports.contains(e));
    if !manifest.export_formats.is_empty() && !streams {
        needed.push("gogosql_export");
    }
    for n in needed {
        if !exports.contains(&n) {
            return Err(PluginError::MissingExport(n.to_string()));
        }
    }
    Ok(())
}

/// Every host function, by name.
pub const HOST_FUNCTIONS: &[&str] = &[
    "log",
    "notify",
    "grid_json",
    "editor_text",
    "editor_selection",
    "editor_insert",
    "query",
    "output_write",
    "export_settings",
    "ui_show",
];

/// The exports of the streaming export ABI.
pub const STREAM_EXPORTS: [&str; 3] = [
    "gogosql_export_begin",
    "gogosql_export_rows",
    "gogosql_export_end",
];

/// Whether the module implements the streaming export ABI.
pub fn supports_streaming(wasm: &[u8]) -> bool {
    compile(wasm).is_ok_and(|m| exports_all(&m, &STREAM_EXPORTS))
}

fn memory(caller: &Caller<'_, HostState>) -> Result<Memory, Error> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| Error::new("the plugin exports no memory"))
}

fn read(caller: &Caller<'_, HostState>, ptr: i32, len: i32) -> Result<Vec<u8>, Error> {
    let mem = memory(caller)?;
    let data = mem.data(caller);
    let (start, len) = (ptr as u32 as usize, len as u32 as usize);
    data.get(start..start.saturating_add(len))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| Error::new("out-of-bounds pointer"))
}

fn read_text(caller: &Caller<'_, HostState>, ptr: i32, len: i32) -> Result<String, Error> {
    Ok(String::from_utf8_lossy(&read(caller, ptr, len)?).into_owned())
}

/// At most `chars` characters of a text the host only keeps the start of: no more than the
/// bytes they can take are copied out of guest memory, however long the text says it is.
fn read_text_prefix(
    caller: &Caller<'_, HostState>,
    ptr: i32,
    len: i32,
    chars: usize,
) -> Result<String, Error> {
    let max = i32::try_from(chars.saturating_mul(4)).unwrap_or(i32::MAX);
    let len = (len as u32).min(max as u32) as i32;
    let text = read_text(caller, ptr, len)?;
    Ok(text.chars().take(chars).collect())
}

/// Counts `len` bytes against the output limit before they are copied out of guest memory.
fn reserve_output(caller: &mut Caller<'_, HostState>, len: i32) -> Result<(), Error> {
    add_output(caller.data_mut(), len as u32 as usize)
}

/// Copies `bytes` into memory the guest allocates, answering the packed pointer and length.
fn give(caller: &mut Caller<'_, HostState>, bytes: &[u8]) -> Result<i64, Error> {
    let len = i32::try_from(bytes.len()).map_err(|_| Error::new("answer too large"))?;
    let alloc = caller
        .get_export("gogosql_alloc")
        .and_then(Extern::into_func)
        .ok_or_else(|| Error::new("the plugin exports no gogosql_alloc"))?
        .typed::<i32, i32>(&*caller)?;
    let ptr = alloc.call(&mut *caller, len)?;
    let mem = memory(caller)?;
    let start = ptr as u32 as usize;
    mem.data_mut(&mut *caller)
        .get_mut(start..start.saturating_add(bytes.len()))
        .ok_or_else(|| Error::new("gogosql_alloc returned memory out of bounds"))?
        .copy_from_slice(bytes);
    Ok(((ptr as u32 as i64) << 32) | len as i64)
}

fn check(caller: &Caller<'_, HostState>, permission: Option<Permission>) -> Result<bool, Error> {
    let state = caller.data();
    if let Some(why) = state.interrupted() {
        return Err(Error::host(why));
    }
    Ok(permission.is_none_or(|p| state.permissions.contains(&p)))
}

/// Counts `more` bytes of output, failing when they would pass the limit.
fn add_output(state: &mut HostState, more: usize) -> Result<(), Error> {
    let used = state.output_used.saturating_add(more);
    if used > state.limits.output {
        return Err(Error::host(PluginError::OutputLimit));
    }
    state.output_used = used;
    Ok(())
}

fn linker(engine: &Engine) -> Result<Linker<HostState>, Error> {
    let mut l = Linker::<HostState>::new(engine);
    l.func_wrap(
        "gogosql",
        "log",
        |caller: Caller<'_, HostState>, ptr: i32, len: i32| -> Result<(), Error> {
            check(&caller, None)?;
            // Past the cap the line is dropped unread: no copy of guest memory for nothing.
            if caller.data().effects.log.len() >= 1000 {
                return Ok(());
            }
            let text = read_text_prefix(&caller, ptr, len, 4000)?;
            let mut caller = caller;
            caller.data_mut().effects.log.push(text);
            Ok(())
        },
    )?;
    l.func_wrap(
        "gogosql",
        "notify",
        |caller: Caller<'_, HostState>, ptr: i32, len: i32| -> Result<(), Error> {
            check(&caller, None)?;
            if caller.data().effects.notifications.len() >= 10 {
                return Ok(());
            }
            let text = read_text_prefix(&caller, ptr, len, 1000)?;
            let mut caller = caller;
            caller.data_mut().effects.notifications.push(text);
            Ok(())
        },
    )?;
    /// A host value handed to the plugin. The text is taken out of the invocation for the copy
    /// and put back after, so a grid of many megabytes is never cloned on the host.
    fn getter(
        l: &mut Linker<HostState>,
        name: &str,
        permission: Permission,
        field: fn(&mut Invocation) -> &mut Option<String>,
    ) -> Result<(), Error> {
        l.func_wrap(
            "gogosql",
            name,
            move |mut caller: Caller<'_, HostState>| -> Result<i64, Error> {
                if !check(&caller, Some(permission))? {
                    return Ok(DENIED);
                }
                let Some(text) = field(&mut caller.data_mut().invocation).take() else {
                    return Ok(UNAVAILABLE);
                };
                let given = give(&mut caller, text.as_bytes());
                *field(&mut caller.data_mut().invocation) = Some(text);
                given
            },
        )?;
        Ok(())
    }
    getter(&mut l, "grid_json", Permission::GridRead, |i| &mut i.grid)?;
    getter(&mut l, "editor_text", Permission::EditorRead, |i| {
        &mut i.editor_text
    })?;
    getter(&mut l, "editor_selection", Permission::EditorRead, |i| {
        &mut i.editor_selection
    })?;
    getter(&mut l, "export_settings", Permission::Export, |i| {
        &mut i.export_settings
    })?;
    l.func_wrap(
        "gogosql",
        "editor_insert",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> Result<i32, Error> {
            if !check(&caller, Some(Permission::EditorWrite))? {
                return Ok(DENIED as i32);
            }
            reserve_output(&mut caller, len)?;
            let text = read_text(&caller, ptr, len)?;
            caller.data_mut().effects.editor_inserts.push(text);
            Ok(0)
        },
    )?;
    l.func_wrap(
        "gogosql",
        "output_write",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> Result<i32, Error> {
            if !check(&caller, Some(Permission::Export))? {
                return Ok(DENIED as i32);
            }
            reserve_output(&mut caller, len)?;
            let bytes = read(&caller, ptr, len)?;
            caller.data_mut().effects.output.extend_from_slice(&bytes);
            Ok(0)
        },
    )?;
    l.func_wrap(
        "gogosql",
        "query",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> Result<i64, Error> {
            if !check(&caller, Some(Permission::Query))? {
                return Ok(DENIED);
            }
            let sql = read_text(&caller, ptr, len)?;
            match caller.data_mut().invocation.query.as_mut() {
                None => Ok(UNAVAILABLE),
                Some(Err(())) => Ok(REFUSED),
                // Run by the host once the plugin is suspended (see `drive`).
                Some(Ok(_)) => Err(Error::host(Yield::Query(sql))),
            }
        },
    )?;
    l.func_wrap(
        "gogosql",
        "ui_show",
        |caller: Caller<'_, HostState>, ptr: i32, len: i32| -> Result<i64, Error> {
            if !check(&caller, Some(Permission::Ui))? {
                return Ok(DENIED);
            }
            if caller.data().invocation.ui.is_none() {
                return Ok(UNAVAILABLE);
            }
            let json = read_text(&caller, ptr, len)?;
            Err(Error::host(Yield::Ui(json)))
        },
    )?;
    Ok(l)
}

/// The most entries of one table a module may declare: a table is allocated whole at
/// instantiation, outside the memory cap.
const MAX_TABLE_ELEMENTS: usize = 100_000;

/// Instantiates a module with a fresh store holding `invocation`.
fn instantiate(
    module: &Module,
    manifest: &Manifest,
    invocation: Invocation,
    limits: Limits,
) -> Result<(Store<HostState>, Instance), PluginError> {
    let engine = engine();
    let state = HostState {
        permissions: manifest.permissions.clone(),
        invocation,
        effects: Effects::default(),
        deadline: Instant::now() + limits.time,
        fuel_left: 0,
        queries: 0,
        limits,
        store_limits: StoreLimitsBuilder::new()
            .memory_size(limits.memory)
            .table_elements(MAX_TABLE_ELEMENTS)
            .instances(1)
            .tables(4)
            .memories(1)
            .build(),
        output_used: 0,
    };
    let mut store = Store::new(engine, state);
    store.limiter(|s| &mut s.store_limits);
    HostState::begin_call(&mut store)?;
    let linker = linker(engine).map_err(|e| describe(&e))?;
    let instance = linker
        .instantiate_and_start(&mut store, module)
        .map_err(|e| describe(&e))?;
    Ok((store, instance))
}

/// Copies `bytes` into memory the guest allocates; answers the pointer and length.
fn hand_over(
    store: &mut Store<HostState>,
    instance: &Instance,
    bytes: &[u8],
) -> Result<(i32, i32), PluginError> {
    let len = i32::try_from(bytes.len()).map_err(|_| PluginError::OutputLimit)?;
    let alloc = instance
        .get_typed_func::<i32, i32>(&*store, "gogosql_alloc")
        .map_err(|_| PluginError::MissingExport("gogosql_alloc".into()))?;
    let ptr = alloc.call(&mut *store, len).map_err(|e| describe(&e))?;
    let mem = instance
        .get_memory(&*store, "memory")
        .ok_or_else(|| PluginError::MissingExport("memory".into()))?;
    let start = ptr as u32 as usize;
    mem.data_mut(&mut *store)
        .get_mut(start..start.saturating_add(bytes.len()))
        .ok_or_else(|| PluginError::Trap("gogosql_alloc returned memory out of bounds".into()))?
        .copy_from_slice(bytes);
    Ok((ptr, len))
}

/// Calls an entry point, serving its suspensions: a query runs and a dialog is shown outside
/// the interpreter, and the plugin resumes with the answer. Fuel is handed over a slice at a
/// time; between slices, and before every resume, the run's token and deadline are checked.
fn drive<P: WasmParams>(
    store: &mut Store<HostState>,
    instance: &Instance,
    func: TypedFunc<P, i32>,
    params: P,
) -> Result<i32, PluginError> {
    let mut call = func
        .call_resumable(&mut *store, params)
        .map_err(|e| describe(&e))?;
    loop {
        let trap = match call {
            TypedResumableCall::Finished(status) => return Ok(status),
            TypedResumableCall::OutOfFuel(out) => {
                if let Some(why) = store.data().interrupted() {
                    return Err(why);
                }
                let left = store.data().fuel_left;
                let slice = left.min(FUEL_SLICE.max(out.required_fuel()));
                if slice == 0 || slice < out.required_fuel() {
                    return Err(PluginError::OutOfFuel);
                }
                store.data_mut().fuel_left = left - slice;
                store.set_fuel(slice).map_err(|e| describe(&e))?;
                call = out.resume(&mut *store).map_err(|e| describe(&e))?;
                continue;
            }
            TypedResumableCall::HostTrap(trap) => trap,
        };
        let Some(request) = trap.host_error().downcast_ref::<Yield>() else {
            return Err(describe(trap.host_error()));
        };
        let answer: Option<String> = match request {
            Yield::Query(sql) => {
                let sql = sql.clone();
                let state = store.data_mut();
                state.queries += 1;
                if state.queries > state.limits.queries {
                    return Err(PluginError::TooManyQueries(state.limits.queries));
                }
                let remaining = state.deadline.saturating_duration_since(Instant::now());
                let cancel = state.invocation.cancel.clone();
                let mut run = state.invocation.query.take();
                // The query's time is the plugin's: it is cancelled when the deadline passes.
                let answer = match run.as_mut() {
                    Some(Ok(run)) => match run_with_deadline(run, &sql, &cancel, remaining) {
                        Ok(json) => json,
                        Err(e) => serde_json::json!({ "error": e }).to_string(),
                    },
                    _ => serde_json::json!({ "error": "no connection" }).to_string(),
                };
                store.data_mut().invocation.query = run;
                if let Some(why) = store.data().interrupted() {
                    return Err(why);
                }
                Some(answer)
            }
            Yield::Ui(json) => match crate::ui::Dialog::parse(json) {
                Err(e) => Some(serde_json::json!({ "error": e.to_string() }).to_string()),
                Ok(dialog) => {
                    let started = Instant::now();
                    let mut show = store.data_mut().invocation.ui.take();
                    let answer = show.as_mut().and_then(|show| show(&dialog));
                    store.data_mut().invocation.ui = show;
                    // The plugin's clock stood still while the user answered.
                    store.data_mut().deadline += started.elapsed();
                    if store.data().invocation.cancel.is_cancelled() {
                        return Err(PluginError::Stopped);
                    }
                    answer.map(|a| serde_json::to_string(&a).unwrap_or_default())
                }
            },
        };
        let value = match answer {
            Some(text) => {
                let (ptr, len) = hand_over(store, instance, text.as_bytes())?;
                ((ptr as u32 as i64) << 32) | len as i64
            }
            None => UNAVAILABLE,
        };
        call = trap
            .resume(&mut *store, &[Val::I64(value)])
            .map_err(|e| describe(&e))?;
    }
}

/// Runs one query of a plugin with a token of its own, cancelled with the run's token or when
/// `remaining` passes, whichever comes first.
fn run_with_deadline(
    run: &mut QueryFn,
    sql: &str,
    cancel: &CancellationToken,
    remaining: Duration,
) -> Result<String, String> {
    if cancel.is_cancelled() {
        return Err(STOPPED.into());
    }
    if remaining.is_zero() {
        return Err("time limit exceeded".into());
    }
    let token = CancellationToken::child_of(cancel);
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let watchdog = {
        let token = token.clone();
        std::thread::Builder::new()
            .name("gogosql-plugin-query-deadline".into())
            .spawn(move || {
                if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(remaining)
                {
                    token.cancel();
                }
            })
            .ok()
    };
    let result = run(sql, &token);
    drop(done);
    if let Some(watchdog) = watchdog {
        let _ = watchdog.join();
    }
    result
}

fn failure(status: i32, effects: &Effects) -> PluginError {
    PluginError::Failed {
        status,
        log: effects.log.last().cloned().unwrap_or_default(),
    }
}

/// Runs one entry point of a plugin and returns what it produced. Traps, an exhausted fuel
/// budget, the deadline and the memory cap all end the call with an error.
pub fn run(
    wasm: &[u8],
    manifest: &Manifest,
    entry: &Entry,
    invocation: Invocation,
    limits: Limits,
) -> Result<Effects, PluginError> {
    let module = compile(wasm)?;
    // A module with only the streaming ABI exports a grid in one batch.
    if let Entry::Export(format) = entry
        && exports_all(&module, &STREAM_EXPORTS)
        && !exports_all(&module, &["gogosql_export"])
    {
        let grid: serde_json::Value = invocation
            .grid
            .as_deref()
            .and_then(|g| serde_json::from_str(g).ok())
            .ok_or(PluginError::NoGrid)?;
        let columns: Vec<String> = grid["columns"]
            .as_array()
            .map(|c| {
                c.iter()
                    .filter_map(|n| n.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let settings = invocation
            .export_settings
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let mut stream = ExportStream::start(
            &module,
            manifest,
            format,
            &columns,
            &settings,
            limits,
            invocation.cancel.clone(),
        )?;
        let mut output = stream.rows(&grid["rows"].to_string())?;
        let mut effects = stream.end()?;
        output.append(&mut effects.output);
        effects.output = output;
        return Ok(effects);
    }
    let (mut store, instance) = instantiate(&module, manifest, invocation, limits)?;
    let (export, id) = match entry {
        Entry::Command(id) => ("gogosql_command", id),
        Entry::Export(id) => ("gogosql_export", id),
    };
    let func = instance
        .get_typed_func::<(i32, i32), i32>(&store, export)
        .map_err(|_| PluginError::MissingExport(export.to_string()))?;
    // The id is handed over in memory the plugin allocates, like every other text.
    let (ptr, len) = hand_over(&mut store, &instance, id.as_bytes())?;
    let status = drive(&mut store, &instance, func, (ptr, len))?;
    let state = store.into_data();
    if let Some(why) = state.interrupted() {
        return Err(why);
    }
    if status != 0 {
        return Err(failure(status, &state.effects));
    }
    Ok(state.effects)
}

/// A streaming export: one instance receives the header, the rows in batches and the end.
/// Each call gets the full fuel and time budget again; what the plugin wrote is taken after
/// every call, so the output limit applies to one call, not to the whole file.
pub struct ExportStream {
    store: Store<HostState>,
    instance: Instance,
    /// Written by `begin`, handed back with the next call.
    pending: Vec<u8>,
}

impl ExportStream {
    /// Starts the export `format` with these columns and settings (a JSON object). The plugin
    /// must declare `grid.read` to receive rows.
    pub fn begin(
        wasm: &[u8],
        manifest: &Manifest,
        format: &str,
        columns: &[String],
        settings: &serde_json::Value,
        limits: Limits,
        cancel: CancellationToken,
    ) -> Result<Self, PluginError> {
        Self::start(
            &compile(wasm)?,
            manifest,
            format,
            columns,
            settings,
            limits,
            cancel,
        )
    }

    fn start(
        module: &Module,
        manifest: &Manifest,
        format: &str,
        columns: &[String],
        settings: &serde_json::Value,
        limits: Limits,
        cancel: CancellationToken,
    ) -> Result<Self, PluginError> {
        if !manifest.has(Permission::GridRead) {
            return Err(PluginError::GridReadMissing);
        }
        let invocation = Invocation {
            export_settings: Some(settings.to_string()),
            cancel,
            ..Default::default()
        };
        let (store, instance) = instantiate(module, manifest, invocation, limits)?;
        let mut stream = Self {
            store,
            instance,
            pending: Vec::new(),
        };
        let header = serde_json::json!({
            "format": format,
            "columns": columns,
            "settings": settings,
        })
        .to_string();
        stream.pending = stream.call("gogosql_export_begin", Some(header.as_bytes()))?;
        Ok(stream)
    }

    /// Hands one batch (a JSON array of row arrays); answers the bytes written meanwhile.
    pub fn rows(&mut self, rows_json: &str) -> Result<Vec<u8>, PluginError> {
        self.call("gogosql_export_rows", Some(rows_json.as_bytes()))
    }

    /// Ends the export; answers the last bytes and what else the plugin produced.
    pub fn end(mut self) -> Result<Effects, PluginError> {
        let output = self.call("gogosql_export_end", None)?;
        let mut effects = self.store.into_data().effects;
        effects.output = output;
        Ok(effects)
    }

    fn call(&mut self, export: &str, payload: Option<&[u8]>) -> Result<Vec<u8>, PluginError> {
        HostState::begin_call(&mut self.store)?;
        let status = match payload {
            Some(bytes) => {
                let func = self
                    .instance
                    .get_typed_func::<(i32, i32), i32>(&self.store, export)
                    .map_err(|_| PluginError::MissingExport(export.to_string()))?;
                let (ptr, len) = hand_over(&mut self.store, &self.instance, bytes)?;
                drive(&mut self.store, &self.instance, func, (ptr, len))?
            }
            None => {
                let func = self
                    .instance
                    .get_typed_func::<(), i32>(&self.store, export)
                    .map_err(|_| PluginError::MissingExport(export.to_string()))?;
                drive(&mut self.store, &self.instance, func, ())?
            }
        };
        if let Some(why) = self.store.data().interrupted() {
            return Err(why);
        }
        if status != 0 {
            return Err(failure(status, &self.store.data().effects));
        }
        let mut out = std::mem::take(&mut self.pending);
        let state = self.store.data_mut();
        // The output is taken, so the next call may write as much again.
        state.output_used = state.output_used.saturating_sub(state.effects.output.len());
        out.append(&mut state.effects.output);
        Ok(out)
    }
}

/// A writer refusing to grow past a total: one export's file size limit.
pub struct LimitedWriter<W> {
    inner: W,
    written: u64,
    limit: Option<u64>,
}

impl<W: std::io::Write> LimitedWriter<W> {
    pub fn new(inner: W, limit: Option<u64>) -> Self {
        Self {
            inner,
            written: 0,
            limit,
        }
    }

    pub fn written(&self) -> u64 {
        self.written
    }

    pub fn into_inner(self) -> W {
        self.inner
    }

    /// Writes all of `bytes`, or fails without writing when they would pass the limit.
    pub fn put(&mut self, bytes: &[u8]) -> Result<(), PluginError> {
        if let Some(limit) = self.limit
            && self.written + bytes.len() as u64 > limit
        {
            return Err(PluginError::ExportTooLarge(limit.div_ceil(1024 * 1024)));
        }
        self.inner.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }
}

/// Rows handed to a streaming export per call.
pub const EXPORT_BATCH: usize = 1000;

/// Exports a grid (its column names and JSON rows) to `out` as it is produced: through the
/// streaming ABI in batches when the module has it, else in one call (whose output is capped by
/// `limits.output`). Answers the effects other than the output (notifications, log).
#[allow(clippy::too_many_arguments)]
pub fn export_grid<W: std::io::Write>(
    wasm: &[u8],
    manifest: &Manifest,
    format: &str,
    columns: &[String],
    rows: &[serde_json::Value],
    settings: &serde_json::Value,
    limits: Limits,
    cancel: &CancellationToken,
    out: &mut LimitedWriter<W>,
) -> Result<Effects, PluginError> {
    let module = compile(wasm)?;
    if exports_all(&module, &STREAM_EXPORTS) {
        let mut stream = ExportStream::start(
            &module,
            manifest,
            format,
            columns,
            settings,
            limits,
            cancel.clone(),
        )?;
        for batch in rows.chunks(EXPORT_BATCH) {
            // Serialized straight from the borrowed rows: no copy of the batch.
            let json =
                serde_json::to_string(batch).map_err(|e| PluginError::Trap(e.to_string()))?;
            out.put(&stream.rows(&json)?)?;
        }
        if rows.is_empty() {
            out.put(&stream.rows("[]")?)?;
        }
        let mut effects = stream.end()?;
        out.put(&std::mem::take(&mut effects.output))?;
        return Ok(effects);
    }
    let invocation = Invocation {
        grid: Some(serde_json::json!({ "columns": columns, "rows": rows }).to_string()),
        export_settings: Some(settings.to_string()),
        cancel: cancel.clone(),
        ..Default::default()
    };
    let mut effects = run(
        wasm,
        manifest,
        &Entry::Export(format.to_string()),
        invocation,
        limits,
    )?;
    out.put(&std::mem::take(&mut effects.output))?;
    Ok(effects)
}

/// **Chain of Responsibility** (GoF) over an interpreter error: a reason the host gave (stopped,
/// a limit) is passed on as it is, then an exhausted fuel budget, then anything else is a trap.
fn describe(e: &Error) -> PluginError {
    if let Some(reason) = e.downcast_ref::<PluginError>() {
        return reason.clone();
    }
    let text = e.to_string();
    if text.to_ascii_lowercase().contains("fuel") {
        PluginError::OutOfFuel
    } else {
        PluginError::Trap(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(perms: &[Permission]) -> Manifest {
        Manifest {
            id: "t".into(),
            name: "t".into(),
            permissions: perms.to_vec(),
            ..Default::default()
        }
    }

    /// Echo: reads the editor's text, inserts it upper-cased (ASCII), and, for `loop`, spins.
    const ECHO: &str = r#"
    (module
      (import "gogosql" "editor_text" (func $text (result i64)))
      (import "gogosql" "editor_insert" (func $insert (param i32 i32) (result i32)))
      (import "gogosql" "grid_json" (func $grid (result i64)))
      (memory (export "memory") 2)
      (global $next (mut i32) (i32.const 1024))
      (func (export "gogosql_alloc") (param $n i32) (result i32)
        (local $p i32)
        (local.set $p (global.get $next))
        (global.set $next (i32.add (global.get $next) (local.get $n)))
        (local.get $p))
      (func (export "gogosql_command") (param $id i32) (param $len i32) (result i32)
        (local $r i64) (local $p i32) (local $n i32) (local $i i32) (local $c i32)
        ;; "loop" spins forever
        (if (i32.eq (i32.load8_u (local.get $id)) (i32.const 108))
          (then (loop $l (br $l))))
        ;; "grid" reads the grid it may not read
        (if (i32.eq (i32.load8_u (local.get $id)) (i32.const 103))
          (then (return (i32.wrap_i64 (i64.sub (i64.const 0) (call $grid))))))
        (local.set $r (call $text))
        (if (i64.lt_s (local.get $r) (i64.const 0)) (then (return (i32.const 7))))
        (local.set $p (i32.wrap_i64 (i64.shr_u (local.get $r) (i64.const 32))))
        (local.set $n (i32.wrap_i64 (local.get $r)))
        (block $done (loop $each
          (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
          (local.set $c (i32.load8_u (i32.add (local.get $p) (local.get $i))))
          (if (i32.and (i32.ge_u (local.get $c) (i32.const 97)) (i32.le_u (local.get $c) (i32.const 122)))
            (then (i32.store8 (i32.add (local.get $p) (local.get $i)) (i32.sub (local.get $c) (i32.const 32)))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $each)))
        (drop (call $insert (local.get $p) (local.get $n)))
        (i32.const 0)))
    "#;

    fn wasm() -> Vec<u8> {
        wat::parse_str(ECHO).unwrap()
    }

    fn editor(text: &str) -> Invocation {
        Invocation {
            editor_text: Some(text.into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_command_reads_and_writes_the_editor() {
        let m = manifest(&[Permission::EditorRead, Permission::EditorWrite]);
        let effects = run(
            &wasm(),
            &m,
            &Entry::Command("up".into()),
            editor("select 1"),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(effects.editor_inserts, ["SELECT 1"]);
    }

    #[test]
    fn an_oversized_table_is_refused_before_it_is_allocated() {
        let wasm = wat::parse_str(
            r#"(module
                (memory (export "memory") 1)
                (table 200000000 funcref)
                (func (export "gogosql_alloc") (param i32) (result i32) (i32.const 0))
                (func (export "gogosql_command") (param i32 i32) (result i32) (i32.const 0)))"#,
        )
        .unwrap();
        let m = manifest(&[]);
        let err = run(
            &wasm,
            &m,
            &Entry::Command("x".into()),
            Invocation::default(),
            Limits::default(),
        )
        .unwrap_err();
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn long_texts_are_cut_and_output_is_counted_before_the_copy() {
        let wasm = wat::parse_str(
            r#"(module
                (import "gogosql" "log" (func $log (param i32 i32)))
                (import "gogosql" "output_write" (func $out (param i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "gogosql_alloc") (param i32) (result i32) (i32.const 0))
                (func (export "gogosql_command") (param i32 i32) (result i32)
                    (call $log (i32.const 0) (i32.const 65536))
                    (drop (call $out (i32.const 0) (i32.const 65536)))
                    (i32.const 0)))"#,
        )
        .unwrap();
        let m = manifest(&[Permission::Export]);
        let effects = run(
            &wasm,
            &m,
            &Entry::Command("x".into()),
            Invocation::default(),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(effects.log[0].chars().count(), 4000);
        let err = run(
            &wasm,
            &m,
            &Entry::Command("x".into()),
            Invocation::default(),
            Limits {
                output: 10,
                ..Limits::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("output limit"), "{err}");
    }

    #[test]
    fn a_module_is_compiled_once_and_reused() {
        let first = compile(&wasm()).unwrap();
        let again = compile(&wasm()).unwrap();
        assert_eq!(
            first.exports().count(),
            again.exports().count(),
            "the cached module answers the same exports"
        );
        assert!(supports_streaming(&wasm()) == exports_all(&first, &STREAM_EXPORTS));
    }

    #[test]
    fn an_undeclared_permission_is_denied() {
        let m = manifest(&[Permission::EditorWrite]);
        let err = run(
            &wasm(),
            &m,
            &Entry::Command("up".into()),
            editor("x"),
            Limits::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("status 7"), "{err}");
        // grid_json answers DENIED (-1): the command returns 1.
        let err = run(
            &wasm(),
            &m,
            &Entry::Command("grid".into()),
            editor("x"),
            Limits::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("status 1"), "{err}");
    }

    #[test]
    fn a_query_uses_the_plugins_time_and_is_cancelled_when_it_runs_out() {
        let wasm = wat::parse_str(ASYNC).unwrap();
        let m = manifest(&[Permission::Query]);
        let (seen, saw) = std::sync::mpsc::channel();
        let invocation = Invocation {
            query: Some(Ok(Box::new(move |_: &str, cancel: &CancellationToken| {
                // A slow query: it ends when its token is cancelled.
                let started = Instant::now();
                while !cancel.is_cancelled() && started.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let _ = seen.send(cancel.is_cancelled());
                Err("cancelled".into())
            }))),
            ..Default::default()
        };
        let limits = Limits {
            time: Duration::from_millis(200),
            ..Limits::default()
        };
        let started = Instant::now();
        let err = run(&wasm, &m, &Entry::Command("c".into()), invocation, limits).unwrap_err();
        assert!(err.to_string().contains("time limit"), "{err}");
        assert!(saw.recv().unwrap(), "the query's token was not cancelled");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn a_stopped_run_ends_even_in_a_loop_that_never_calls_the_host() {
        let m = manifest(&[]);
        let cancel = CancellationToken::new();
        let stopper = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stopper.cancel();
        });
        let mut invocation = editor("x");
        invocation.cancel = cancel;
        let limits = Limits {
            fuel: u64::MAX / 2,
            time: Duration::from_secs(60),
            ..Limits::default()
        };
        let started = Instant::now();
        let err = run(
            &wasm(),
            &m,
            &Entry::Command("loop".into()),
            invocation,
            limits,
        )
        .unwrap_err();
        assert_eq!(err, PluginError::Stopped);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_run_makes_at_most_its_number_of_queries() {
        let wasm = wat::parse_str(ASYNC).unwrap();
        let m = manifest(&[Permission::Query]);
        let invocation = Invocation {
            query: Some(Ok(Box::new(|_: &str, _: &CancellationToken| {
                Ok("[]".into())
            }))),
            ..Default::default()
        };
        let limits = Limits {
            queries: 0,
            ..Limits::default()
        };
        let err = run(&wasm, &m, &Entry::Command("c".into()), invocation, limits).unwrap_err();
        assert!(err.to_string().contains("queries"), "{err}");
    }

    #[test]
    fn an_endless_loop_runs_out_of_fuel() {
        let m = manifest(&[]);
        let limits = Limits {
            fuel: 1_000_000,
            ..Limits::default()
        };
        let err = run(
            &wasm(),
            &m,
            &Entry::Command("loop".into()),
            editor("x"),
            limits,
        )
        .unwrap_err();
        assert!(err.to_string().contains("fuel"), "{err}");
    }

    #[test]
    fn modules_importing_anything_else_are_refused() {
        let wasi = wat::parse_str(
            r#"(module (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
                       (memory (export "memory") 1)
                       (func (export "gogosql_alloc") (param i32) (result i32) (i32.const 0)))"#,
        )
        .unwrap();
        assert!(
            validate(&wasi, &manifest(&[]))
                .unwrap_err()
                .to_string()
                .contains("wasi")
        );
        assert!(validate(&wasm(), &manifest(&[])).is_ok());
    }

    /// Streams: each call echoes its payload through `output_write`; `end` writes "E" and the
    /// settings it reads with `export_settings`.
    const STREAM: &str = r#"
    (module
      (import "gogosql" "output_write" (func $out (param i32 i32) (result i32)))
      (import "gogosql" "export_settings" (func $settings (result i64)))
      (memory (export "memory") 2)
      (data (i32.const 16) "E")
      (global $next (mut i32) (i32.const 1024))
      (func (export "gogosql_alloc") (param $n i32) (result i32)
        (local $p i32)
        (local.set $p (global.get $next))
        (global.set $next (i32.add (global.get $next) (local.get $n)))
        (local.get $p))
      (func (export "gogosql_export_begin") (param $p i32) (param $n i32) (result i32)
        (drop (call $out (local.get $p) (local.get $n)))
        (i32.const 0))
      (func (export "gogosql_export_rows") (param $p i32) (param $n i32) (result i32)
        (drop (call $out (local.get $p) (local.get $n)))
        (i32.const 0))
      (func (export "gogosql_export_end") (result i32)
        (local $r i64)
        (drop (call $out (i32.const 16) (i32.const 1)))
        (local.set $r (call $settings))
        (drop (call $out (i32.wrap_i64 (i64.shr_u (local.get $r) (i64.const 32)))
                         (i32.wrap_i64 (local.get $r))))
        (i32.const 0)))
    "#;

    #[test]
    fn a_streaming_export_receives_header_batches_and_end() {
        let wasm = wat::parse_str(STREAM).unwrap();
        assert!(supports_streaming(&wasm));
        assert!(!supports_streaming(&super::tests::wasm()));
        let mut m = manifest(&[Permission::Export, Permission::GridRead]);
        m.export_formats = vec![crate::ExportFormatSpec {
            id: "f".into(),
            ..Default::default()
        }];
        // No gogosql_export is needed when the streaming ABI is there.
        assert!(validate(&wasm, &m).is_ok());
        let settings = serde_json::json!({"k": true});
        let mut stream = ExportStream::begin(
            &wasm,
            &m,
            "f",
            &["a".into()],
            &settings,
            Limits::default(),
            CancellationToken::new(),
        )
        .unwrap();
        // The header was written during begin; it is handed back with the first batch.
        let first = String::from_utf8(stream.rows("[[\"1\"]]").unwrap()).unwrap();
        assert!(first.starts_with("{\"columns\":[\"a\"]"), "{first}");
        assert!(first.ends_with("[[\"1\"]]"), "{first}");
        assert_eq!(stream.rows("[[\"2\"]]").unwrap(), b"[[\"2\"]]");
        let end = stream.end().unwrap();
        assert_eq!(String::from_utf8(end.output).unwrap(), "E{\"k\":true}");
        // Run as a single call, a stream-only module gets the grid in one batch.
        let effects = run(
            &wasm,
            &m,
            &Entry::Export("f".into()),
            Invocation {
                grid: Some(r#"{"columns":["a"],"rows":[["1"]]}"#.into()),
                ..Default::default()
            },
            Limits::default(),
        )
        .unwrap();
        let text = String::from_utf8(effects.output).unwrap();
        assert!(text.contains("[[\"1\"]]E{}"), "{text}");
        // Without grid.read the stream does not start.
        let m = manifest(&[Permission::Export]);
        assert!(
            ExportStream::begin(
                &wasm,
                &m,
                "f",
                &[],
                &settings,
                Limits::default(),
                CancellationToken::new()
            )
            .is_err()
        );
    }

    /// Queries, then shows a dialog; notifies both answers.
    const ASYNC: &str = r#"
    (module
      (import "gogosql" "query" (func $query (param i32 i32) (result i64)))
      (import "gogosql" "ui_show" (func $ui (param i32 i32) (result i64)))
      (import "gogosql" "notify" (func $notify (param i32 i32)))
      (memory (export "memory") 2)
      (data (i32.const 16) "select 1")
      (data (i32.const 64) "{\"title\":\"t\",\"items\":[{\"type\":\"text\",\"id\":\"n\",\"value\":\"v\"}]}")
      (global $next (mut i32) (i32.const 1024))
      (func (export "gogosql_alloc") (param $n i32) (result i32)
        (local $p i32)
        (local.set $p (global.get $next))
        (global.set $next (i32.add (global.get $next) (local.get $n)))
        (local.get $p))
      (func $say (param $r i64)
        (if (i64.lt_s (local.get $r) (i64.const 0)) (then (return)))
        (call $notify (i32.wrap_i64 (i64.shr_u (local.get $r) (i64.const 32)))
                      (i32.wrap_i64 (local.get $r))))
      (func (export "gogosql_command") (param i32 i32) (result i32)
        (call $say (call $query (i32.const 16) (i32.const 8)))
        (call $say (call $ui (i32.const 64) (i32.const 60)))
        (i32.const 0)))
    "#;

    #[test]
    fn dialogs_suspend_the_plugin_without_using_its_time() {
        let wasm = wat::parse_str(ASYNC).unwrap();
        let m = manifest(&[Permission::Query, Permission::Ui]);
        let invocation = Invocation {
            query: Some(Ok(Box::new(|sql: &str, _: &CancellationToken| {
                Ok(format!("[{sql:?}]"))
            }))),
            ui: Some(Box::new(|d: &crate::ui::Dialog| {
                std::thread::sleep(Duration::from_millis(300));
                Some(d.answer("ok"))
            })),
            ..Default::default()
        };
        let limits = Limits {
            time: Duration::from_millis(200),
            ..Limits::default()
        };
        let effects = run(&wasm, &m, &Entry::Command("c".into()), invocation, limits).unwrap();
        assert_eq!(effects.notifications[0], "[\"select 1\"]");
        assert_eq!(
            effects.notifications[1],
            r#"{"button":"ok","values":{"n":"v"}}"#
        );
        // Without the ui permission the dialog is denied; without a UI it is unavailable.
        let m = manifest(&[Permission::Query]);
        let effects = run(
            &wasm,
            &m,
            &Entry::Command("c".into()),
            Invocation::default(),
            Limits::default(),
        )
        .unwrap();
        assert!(effects.notifications.is_empty());
    }

    #[test]
    fn an_export_streams_to_its_writer_up_to_the_total_limit() {
        let wasm = wat::parse_str(STREAM).unwrap();
        let mut m = manifest(&[Permission::Export, Permission::GridRead]);
        m.export_formats = vec![crate::ExportFormatSpec {
            id: "f".into(),
            ..Default::default()
        }];
        let rows: Vec<serde_json::Value> = (0..2500).map(|i| serde_json::json!([i])).collect();
        let settings = serde_json::json!({});
        let mut out = LimitedWriter::new(Vec::new(), None);
        export_grid(
            &wasm,
            &m,
            "f",
            &["a".into()],
            &rows,
            &settings,
            Limits::default(),
            &CancellationToken::new(),
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out.into_inner()).unwrap();
        // Three batches: 1000, 1000, 500 rows.
        assert!(text.contains("[998],[999]][[1000],"), "batches of 1000");
        assert!(text.ends_with("[2499]]E{}"), "{}", &text[text.len() - 40..]);
        // A per-call cap far below the file size does not stop it; the total does.
        let small = Limits {
            output: 16 * 1024,
            ..Limits::default()
        };
        let mut out = LimitedWriter::new(Vec::new(), None);
        export_grid(
            &wasm,
            &m,
            "f",
            &["a".into()],
            &rows,
            &settings,
            small,
            &CancellationToken::new(),
            &mut out,
        )
        .unwrap();
        let mut out = LimitedWriter::new(Vec::new(), Some(1024));
        let err = export_grid(
            &wasm,
            &m,
            "f",
            &["a".into()],
            &rows,
            &settings,
            small,
            &CancellationToken::new(),
            &mut out,
        )
        .unwrap_err();
        assert!(err.to_string().contains("size limit"), "{err}");
    }
}
