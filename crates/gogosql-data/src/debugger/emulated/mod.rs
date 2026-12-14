//! The emulated (client-side) debugger for engines without a server debugging interface
//! (MySQL/MariaDB, SQL Server): the routine's body is parsed, compiled to a list of steps, and
//! run statement by statement on one session. Local variables live in the session (MySQL user
//! variables `@ggs_<n>_<name>`) or in this client (T-SQL variables, re-declared around every
//! statement); cursors are read whole on `OPEN` and fetched here. Calls to other routines run
//! whole (step into is step over), and constructs outside the subset are refused with the
//! line that holds them.

pub mod parse;

use super::{
    DebugFrame, DebugLocation, DebugOutcome, DebugProtocol, DebugReadiness, DebugVariable,
    RoutineDebugger, VariableClass, first_row, row_sets, sql_literal,
};
use crate::driver::{CommandOptions, DriverConnection, DriverResult};
use crate::errors;
use crate::information_schema::text;
use crate::messages::MessageLog;
use gogosql_abstractions::{CancellationToken, GgsError, GgsResult, Value};
use parse::{Node, Parser, Routine, Text, TokKind, Unsupported};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    MySql,
    SqlServer,
}

pub struct EmulatedDebugger {
    pub flavor: Flavor,
}

/// A variable of the emulated routine.
#[derive(Debug, Clone, PartialEq)]
pub struct Var {
    /// As written (lower case).
    pub name: String,
    /// Its name in the session: `@ggs_<n>_<name>` (MySQL) or `@name` (T-SQL).
    pub sql_name: String,
    pub type_name: String,
    pub is_param: bool,
    pub mode: String,
}

/// A compiled step.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Exec {
        sql: String,
        line: i64,
    },
    Declare {
        var: usize,
        default: Option<String>,
        line: i64,
    },
    Assign {
        var: usize,
        expr: String,
        line: i64,
    },
    /// Goes on when the condition holds, jumps to `target` otherwise.
    Branch {
        cond: String,
        target: usize,
        line: i64,
    },
    Jump {
        target: usize,
    },
    Open {
        cursor: usize,
        line: i64,
    },
    Fetch {
        cursor: usize,
        into: Vec<usize>,
        handler: Option<usize>,
        line: i64,
    },
    Close {
        cursor: usize,
        line: i64,
    },
    Return {
        expr: Option<String>,
        line: i64,
    },
}

impl Op {
    /// The line the step stops at; `None` for jumps.
    pub fn line(&self) -> Option<i64> {
        match self {
            Op::Jump { .. } => None,
            Op::Exec { line, .. }
            | Op::Declare { line, .. }
            | Op::Assign { line, .. }
            | Op::Branch { line, .. }
            | Op::Open { line, .. }
            | Op::Fetch { line, .. }
            | Op::Close { line, .. }
            | Op::Return { line, .. } => Some(*line),
        }
    }
}

/// A NOT FOUND handler: its steps (run without stopping) and, for EXIT, where it leaves to.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Handler {
    pub ops: Vec<Op>,
    pub exit_to: Option<usize>,
}

/// A compiled routine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Program {
    pub ops: Vec<Op>,
    /// Ops that continue the statement of the op before them (no stop between).
    pub continued: HashSet<usize>,
    pub vars: Vec<Var>,
    /// Cursor queries.
    pub cursors: Vec<(String, String)>,
    pub handlers: Vec<Handler>,
    pub is_function: bool,
}

struct Scope {
    vars: Vec<(String, usize)>,
    cursors: Vec<(String, usize)>,
    handler: Option<usize>,
    /// The handlers declared in this block (their EXIT target is the block's end).
    own_handlers: Vec<usize>,
}

struct Label {
    name: Option<String>,
    is_loop: bool,
    start: usize,
    leaves: Vec<usize>,
}

struct Compiler<'a> {
    parser: &'a Parser<'a>,
    src: &'a str,
    flavor: Flavor,
    program: Program,
    scopes: Vec<Scope>,
    labels: Vec<Label>,
    counter: usize,
}

impl Compiler<'_> {
    fn emit(&mut self, op: Op) -> usize {
        self.program.ops.push(op);
        self.program.ops.len() - 1
    }

    fn here(&self) -> usize {
        self.program.ops.len()
    }

    fn lookup_var(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rev().find_map(|s| {
            s.vars
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, i)| *i)
        })
    }

    fn lookup_cursor(&self, name: &str, line: i64) -> Result<usize, Unsupported> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.cursors.iter().find(|(n, _)| n == name).map(|(_, i)| *i))
            .ok_or(Unsupported {
                line,
                what: format!("unknown cursor {name}"),
            })
    }

    fn var_named(&self, name: &str, line: i64) -> Result<usize, Unsupported> {
        self.lookup_var(name).ok_or(Unsupported {
            line,
            what: format!("unknown variable {name}"),
        })
    }

    /// The SQL of a piece of source: MySQL local variables replaced by their session names.
    /// A word is replaced only where MySQL reads a variable: not where it reads a column or an
    /// alias ([`column_positions`]), so `UPDATE t SET qty = qty` keeps its column on the left.
    fn sql(&self, t: &Text) -> String {
        if self.flavor == Flavor::SqlServer || t.from >= t.to {
            return t.text.clone();
        }
        let toks = self.parser.tokens();
        let columns = column_positions(toks, self.src, t.from, t.to);
        let mut out = String::new();
        let mut pos = toks[t.from].start;
        for i in t.from..t.to {
            let tok = &toks[i];
            if tok.kind != TokKind::Word || columns.contains(&i) {
                continue;
            }
            let word = self.src[tok.start..tok.end].to_ascii_lowercase();
            let punct = |j: usize, p: &str| {
                toks.get(j)
                    .is_some_and(|x| x.kind == TokKind::Punct && &self.src[x.start..x.end] == p)
            };
            if (i > 0 && punct(i - 1, ".")) || punct(i + 1, ".") || punct(i + 1, "(") {
                continue;
            }
            if let Some(v) = self.lookup_var(&word) {
                out.push_str(&self.src[pos..tok.start]);
                out.push_str(&self.program.vars[v].sql_name);
                pos = tok.end;
            }
        }
        out.push_str(&self.src[pos..toks[t.to - 1].end]);
        out
    }

    fn declare_var(&mut self, name: &str, type_name: &str, is_param: bool, mode: &str) -> usize {
        self.counter += 1;
        let sql_name = match self.flavor {
            Flavor::MySql => format!("@ggs_{}_{}", self.counter, sanitize(name)),
            Flavor::SqlServer => name.to_string(),
        };
        self.program.vars.push(Var {
            name: name.to_string(),
            sql_name,
            type_name: type_name.trim().to_string(),
            is_param,
            mode: mode.to_string(),
        });
        let index = self.program.vars.len() - 1;
        if let Some(scope) = self.scopes.last_mut() {
            scope.vars.push((name.to_string(), index));
        }
        index
    }

    fn block(&mut self, label: Option<String>, body: &[Node]) -> Result<(), Unsupported> {
        let flat = self.flavor == Flavor::SqlServer || label.as_deref() == Some("");
        if !flat {
            self.scopes.push(Scope {
                vars: Vec::new(),
                cursors: Vec::new(),
                handler: self.scopes.last().and_then(|s| s.handler),
                own_handlers: Vec::new(),
            });
        }
        self.labels.push(Label {
            name: label,
            is_loop: false,
            start: self.here(),
            leaves: Vec::new(),
        });
        for node in body {
            self.node(node)?;
        }
        let end = self.here();
        let label = self.labels.pop().expect("label");
        for at in label.leaves {
            self.patch(at, end);
        }
        if !flat {
            let scope = self.scopes.pop().expect("scope");
            for h in scope.own_handlers {
                if self.program.handlers[h].exit_to == Some(usize::MAX) {
                    self.program.handlers[h].exit_to = Some(end);
                }
            }
        }
        Ok(())
    }

    fn patch(&mut self, at: usize, to: usize) {
        match &mut self.program.ops[at] {
            Op::Jump { target } | Op::Branch { target, .. } => *target = to,
            _ => {}
        }
    }

    fn find_label(
        &self,
        name: Option<&str>,
        line: i64,
        need_loop: bool,
    ) -> Result<usize, Unsupported> {
        self.labels
            .iter()
            .rposition(|l| match name {
                Some(n) => l.name.as_deref() == Some(n),
                None => l.is_loop,
            })
            .filter(|&i| !need_loop || self.labels[i].is_loop)
            .ok_or(Unsupported {
                line,
                what: format!("no enclosing {}", name.unwrap_or("loop")),
            })
    }

    fn a_loop(
        &mut self,
        label: &Option<String>,
        start: usize,
        compile: impl FnOnce(&mut Self) -> Result<(), Unsupported>,
    ) -> Result<Vec<usize>, Unsupported> {
        self.labels.push(Label {
            name: label.clone(),
            is_loop: true,
            start,
            leaves: Vec::new(),
        });
        compile(self)?;
        Ok(self.labels.pop().expect("label").leaves)
    }

    fn node(&mut self, node: &Node) -> Result<(), Unsupported> {
        match node {
            Node::Simple { sql, line } => {
                let sql = self.sql(sql);
                self.emit(Op::Exec { sql, line: *line });
            }
            Node::Declare {
                names,
                type_name,
                default,
                line,
            } => {
                let default = default.as_ref().map(|d| self.sql(d));
                // `DECLARE @a int, @b int` arrives as one node per variable, on one line.
                let same_statement = matches!(
                    self.program.ops.last(),
                    Some(Op::Declare { line: l, .. }) if l == line
                );
                for (k, (name, _)) in names.iter().enumerate() {
                    let var = self.declare_var(name, type_name, false, "");
                    let at = self.emit(Op::Declare {
                        var,
                        default: default.clone(),
                        line: *line,
                    });
                    if k > 0 || same_statement {
                        self.program.continued.insert(at);
                    }
                }
            }
            Node::Cursor { name, query, .. } => {
                let query = self.sql(query);
                self.program.cursors.push((name.clone(), query));
                let index = self.program.cursors.len() - 1;
                if let Some(s) = self.scopes.last_mut() {
                    s.cursors.push((name.clone(), index));
                }
            }
            Node::Handler { exit, body, line } => {
                let mut handler_ops = Vec::new();
                let saved = std::mem::take(&mut self.program.ops);
                let saved_continued = self.program.continued.clone();
                for n in body {
                    match n {
                        Node::Simple { .. } | Node::Assign { .. } => self.node(n)?,
                        Node::Block { body, .. }
                            if body.iter().all(|b| {
                                matches!(b, Node::Simple { .. } | Node::Assign { .. })
                            }) =>
                        {
                            for b in body {
                                self.node(b)?;
                            }
                        }
                        _ => {
                            self.program.ops = saved;
                            return Err(Unsupported {
                                line: *line,
                                what: "a handler body other than simple statements".into(),
                            });
                        }
                    }
                }
                handler_ops.append(&mut self.program.ops);
                self.program.ops = saved;
                self.program.continued = saved_continued;
                self.program.handlers.push(Handler {
                    ops: handler_ops,
                    exit_to: exit.then_some(usize::MAX),
                });
                let h = self.program.handlers.len() - 1;
                if let Some(s) = self.scopes.last_mut() {
                    s.handler = Some(h);
                    s.own_handlers.push(h);
                }
            }
            Node::Assign { assignments, line } => {
                for (k, (name, expr)) in assignments.iter().enumerate() {
                    let var = self.var_named(name, *line)?;
                    let expr = self.sql(expr);
                    let at = self.emit(Op::Assign {
                        var,
                        expr,
                        line: *line,
                    });
                    if k > 0 {
                        self.program.continued.insert(at);
                    }
                }
            }
            Node::If { arms, otherwise } => {
                let mut ends = Vec::new();
                for (cond, line, body) in arms {
                    let cond = self.sql(cond);
                    let branch = self.emit(Op::Branch {
                        cond,
                        target: 0,
                        line: *line,
                    });
                    self.block(None, body)?;
                    ends.push(self.emit(Op::Jump { target: 0 }));
                    let next = self.here();
                    self.patch(branch, next);
                }
                if let Some(body) = otherwise {
                    self.block(None, body)?;
                }
                let end = self.here();
                for e in ends {
                    self.patch(e, end);
                }
            }
            Node::While {
                label,
                cond,
                body,
                line,
            } => {
                let start = self.here();
                let cond = self.sql(cond);
                let branch = self.emit(Op::Branch {
                    cond,
                    target: 0,
                    line: *line,
                });
                let leaves = self.a_loop(label, start, |c| {
                    c.block(None, body)?;
                    c.emit(Op::Jump { target: start });
                    Ok(())
                })?;
                let end = self.here();
                self.patch(branch, end);
                for l in leaves {
                    self.patch(l, end);
                }
            }
            Node::Loop { label, body, .. } => {
                let start = self.here();
                let leaves = self.a_loop(label, start, |c| {
                    c.block(None, body)?;
                    c.emit(Op::Jump { target: start });
                    Ok(())
                })?;
                let end = self.here();
                for l in leaves {
                    self.patch(l, end);
                }
            }
            Node::Repeat {
                label,
                body,
                until,
                line,
            } => {
                let start = self.here();
                let until = self.sql(until);
                let leaves = self.a_loop(label, start, |c| {
                    c.block(None, body)?;
                    // Loop again while the condition does not hold.
                    c.emit(Op::Branch {
                        cond: format!("NOT ({until})"),
                        target: usize::MAX,
                        line: *line,
                    });
                    c.emit(Op::Jump { target: start });
                    Ok(())
                })?;
                let end = self.here();
                // The branch leaves when NOT(until) is false, i.e. until holds.
                if let Some(Op::Branch { target, .. }) = self.program.ops.get_mut(end - 2) {
                    *target = end;
                }
                for l in leaves {
                    self.patch(l, end);
                }
            }
            Node::Block { label, body } => self.block(label.clone(), body)?,
            Node::Leave { label, line } => {
                let l = self.find_label(Some(label), *line, false)?;
                let at = self.emit(Op::Jump { target: 0 });
                self.labels[l].leaves.push(at);
                let _ = line;
            }
            Node::Iterate { label, line } => {
                let l = self.find_label(Some(label), *line, true)?;
                let start = self.labels[l].start;
                self.emit(Op::Jump { target: start });
            }
            Node::Break { line } => {
                let l = self.find_label(None, *line, true)?;
                let at = self.emit(Op::Jump { target: 0 });
                self.labels[l].leaves.push(at);
            }
            Node::Continue { line } => {
                let l = self.find_label(None, *line, true)?;
                let start = self.labels[l].start;
                self.emit(Op::Jump { target: start });
            }
            Node::Return { expr, line } => {
                let expr = expr
                    .as_ref()
                    .map(|e| self.sql(e))
                    .filter(|e| !e.trim().is_empty());
                self.emit(Op::Return { expr, line: *line });
            }
            Node::Open { cursor, line } => {
                let cursor = self.lookup_cursor(cursor, *line)?;
                self.emit(Op::Open {
                    cursor,
                    line: *line,
                });
            }
            Node::Close { cursor, line } => {
                let cursor = self.lookup_cursor(cursor, *line)?;
                self.emit(Op::Close {
                    cursor,
                    line: *line,
                });
            }
            Node::Fetch { cursor, into, line } => {
                let cursor = self.lookup_cursor(cursor, *line)?;
                let into = into
                    .iter()
                    .map(|n| self.var_named(n, *line))
                    .collect::<Result<Vec<_>, _>>()?;
                let handler = self.scopes.last().and_then(|s| s.handler);
                self.emit(Op::Fetch {
                    cursor,
                    into,
                    handler,
                    line: *line,
                });
            }
        }
        Ok(())
    }
}

/// The tokens of `from..to` that MySQL reads as a column or an alias name, never as a local
/// variable: the word after `AS`, the column list of `INSERT`/`REPLACE … tbl (…)`, and the
/// targets of an `UPDATE … SET` or `ON DUPLICATE KEY UPDATE` list. One rule for every statement
/// the emulator rewrites.
pub fn column_positions(toks: &[parse::Tok], src: &str, from: usize, to: usize) -> HashSet<usize> {
    let text = |i: usize| toks.get(i).map_or("", |t| &src[t.start..t.end]);
    let kind = |i: usize| toks.get(i).map(|t| t.kind);
    let word =
        |i: usize, w: &str| kind(i) == Some(TokKind::Word) && text(i).eq_ignore_ascii_case(w);
    let punct = |i: usize, p: &str| kind(i) == Some(TokKind::Punct) && text(i) == p;
    let is_update = word(from, "UPDATE");
    let mut out = HashSet::new();
    let (mut depth, mut list_depth, mut in_set) = (0i32, None::<i32>, false);
    for i in from..to {
        if punct(i, "(") {
            // `INTO tbl (` / `INSERT tbl (` / `REPLACE tbl (`: a column list opens.
            let mut k = i;
            while k > from && matches!(kind(k - 1), Some(TokKind::Word | TokKind::Quoted)) {
                k -= 1;
                if k > from && punct(k - 1, ".") {
                    k -= 1;
                } else {
                    break;
                }
            }
            if k < i && k > from && ["INTO", "INSERT", "REPLACE"].iter().any(|w| word(k - 1, w)) {
                list_depth = Some(depth + 1);
            }
            depth += 1;
            continue;
        }
        if punct(i, ")") {
            if list_depth == Some(depth) {
                list_depth = None;
            }
            depth -= 1;
            continue;
        }
        if depth == 0 {
            if (is_update && word(i, "SET"))
                || (word(i, "UPDATE") && word(i.wrapping_sub(1), "KEY"))
            {
                in_set = true;
            } else if ["WHERE", "ORDER", "LIMIT"].iter().any(|w| word(i, w)) {
                in_set = false;
            }
        }
        if kind(i) != Some(TokKind::Word) {
            continue;
        }
        let after_as = i > from && word(i - 1, "AS");
        let in_list = list_depth == Some(depth);
        let set_target = in_set
            && depth == 0
            && (punct(i + 1, "=") || punct(i + 1, ":="))
            && i > from
            && (punct(i - 1, ",") || word(i - 1, "SET") || word(i - 1, "UPDATE"));
        if after_as || in_list || set_target {
            out.insert(i);
        }
    }
    out
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Parses and compiles a routine's definition.
pub fn compile(source: &str, flavor: Flavor) -> Result<Program, Unsupported> {
    let routine: Routine = parse::parse_routine(source, flavor)?;
    let parser = Parser::new(source, flavor);
    let mut c = Compiler {
        parser: &parser,
        src: source,
        flavor,
        program: Program {
            is_function: routine.is_function,
            ..Program::default()
        },
        scopes: vec![Scope {
            vars: Vec::new(),
            cursors: Vec::new(),
            handler: None,
            own_handlers: Vec::new(),
        }],
        labels: Vec::new(),
        counter: 0,
    };
    for p in &routine.params {
        c.declare_var(&p.name, &p.type_name, true, &p.mode);
    }
    // Defaults of T-SQL parameters are kept on the variable's type line for binding.
    c.block(Some(String::new()), &routine.body)?;
    let mut program = c.program;
    program
        .vars
        .iter_mut()
        .zip(routine.params.iter())
        .for_each(|(v, p)| {
            if let Some(d) = &p.default {
                v.mode = format!("{}={d}", v.mode);
            }
        });
    Ok(program)
}

// ---- values ------------------------------------------------------------------------------

/// A value as a literal of the engine, cast to the variable's type where one is known.
pub fn literal(flavor: Flavor, value: &Value, type_name: &str) -> String {
    let raw = match value {
        Value::Null => return "NULL".into(),
        Value::Bool(b) => return if *b { "1" } else { "0" }.into(),
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => {
            return value.to_invariant_string().unwrap_or_default();
        }
        Value::Bytes(b) => {
            let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
            return format!("0x{hex}");
        }
        other => other.to_invariant_string().unwrap_or_default(),
    };
    let quoted = match flavor {
        Flavor::MySql => crate::admin::mysql_text_literal(&raw),
        Flavor::SqlServer => format!("N{}", sql_literal(&raw)),
    };
    match cast_type(flavor, type_name) {
        Some(t) => format!("CAST({quoted} AS {t})"),
        None => quoted,
    }
}

/// The CAST target of a declared type (MySQL only knows a few).
pub fn cast_type(flavor: Flavor, type_name: &str) -> Option<String> {
    let t = type_name.trim();
    if t.is_empty() {
        return None;
    }
    match flavor {
        Flavor::SqlServer => Some(t.to_string()),
        Flavor::MySql => {
            let upper = t.to_ascii_uppercase();
            let base: String = upper
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let args = upper
                .find('(')
                .and_then(|a| upper[a..].find(')').map(|b| upper[a..=a + b].to_string()))
                .unwrap_or_default();
            let unsigned = upper.contains("UNSIGNED");
            Some(match base.as_str() {
                "INT" | "INTEGER" | "TINYINT" | "SMALLINT" | "MEDIUMINT" | "BIGINT" | "BOOL"
                | "BOOLEAN" | "BIT" | "YEAR" => {
                    if unsigned { "UNSIGNED" } else { "SIGNED" }.to_string()
                }
                "DECIMAL" | "NUMERIC" | "DEC" | "FIXED" => format!("DECIMAL{args}"),
                "FLOAT" | "DOUBLE" | "REAL" => "DOUBLE".into(),
                "DATE" => "DATE".into(),
                "DATETIME" | "TIMESTAMP" => format!("DATETIME{args}"),
                "TIME" => format!("TIME{args}"),
                "CHAR" | "VARCHAR" | "NCHAR" | "NVARCHAR" => format!("CHAR{args}"),
                "TEXT" | "TINYTEXT" | "MEDIUMTEXT" | "LONGTEXT" | "ENUM" | "SET" => "CHAR".into(),
                "BINARY" | "VARBINARY" | "BLOB" => format!("BINARY{args}"),
                "JSON" => "JSON".into(),
                _ => return None,
            })
        }
    }
}

fn cell_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        v => v.to_invariant_string(),
    }
}

// ---- the session ---------------------------------------------------------------------------

/// A cursor read whole on OPEN.
struct OpenCursor {
    rows: Vec<Vec<Value>>,
    next: usize,
}

/// The most result rows the outcome of one run keeps over all its row sets, and the most row
/// sets: the routine's SELECTs run in its loops, and each would otherwise be kept.
pub const MAX_KEPT_ROWS: usize = 10_000;
pub const MAX_KEPT_SETS: usize = 100;

/// How much of the run's results the outcome holds, and how many rows it left out.
#[derive(Debug, Default)]
struct Kept {
    rows: usize,
    sets: usize,
    dropped_rows: u64,
}

/// The values of the T-SQL functions bound to one batch or scope (`@@ROWCOUNT`,
/// `ROWCOUNT_BIG()`, `@@ERROR`, `SCOPE_IDENTITY()`, `@@FETCH_STATUS`). Each step runs as a batch
/// of its own, where they would answer for the variable prologue, or nothing; they are read right
/// after every statement of the routine instead (or set by the emulator for the statements it
/// runs itself, OPEN and FETCH), and written into the later steps as literals: a **Memento**
/// (GoF) of the routine's scope, carried from batch to batch.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeState {
    pub rowcount: i64,
    pub error: i64,
    /// The last identity inserted in the routine's scope, as text.
    pub identity: Option<String>,
    /// The outcome of the last FETCH: 0 fetched, -1 past the end (also before any FETCH).
    pub fetch_status: i64,
}

impl Default for ScopeState {
    fn default() -> Self {
        Self {
            rowcount: 0,
            error: 0,
            identity: None,
            fetch_status: -1,
        }
    }
}

impl ScopeState {
    /// Takes what the functions answered right after a statement of the routine.
    pub fn record(&mut self, rowcount: Value, error: Value, identity: Value) {
        let int = |v: Value| crate::information_schema::int(&[v], 0).unwrap_or(0);
        self.rowcount = int(rowcount);
        self.error = int(error);
        // SCOPE_IDENTITY() is the scope's last identity, not only the previous statement's.
        if let Some(id) = cell_text(&identity) {
            self.identity = Some(id);
        }
    }

    /// A FETCH the emulator answered from the open cursor: as on the server, it sets
    /// `@@FETCH_STATUS`, and `@@ROWCOUNT` to 1 for a row fetched, 0 past the end.
    pub fn fetched(&mut self, row: bool) {
        self.fetch_status = if row { 0 } else { -1 };
        self.rowcount = i64::from(row);
        self.error = 0;
    }

    /// `sql` with the scope-bound functions replaced by the values carried here. The tokens
    /// are matched, so text inside string literals, quoted names and comments is left alone, and
    /// `ROWCOUNT_BIG ( )` is found with any blanks before or inside its parentheses.
    pub fn substitute(&self, sql: &str) -> String {
        let toks = parse::tokenize(sql, Flavor::SqlServer);
        let text = |t: &parse::Tok| &sql[t.start..t.end];
        let is_punct = |i: usize, p: &str| {
            toks.get(i)
                .is_some_and(|t| t.kind == TokKind::Punct && text(t) == p)
        };
        let mut out = String::with_capacity(sql.len() + 16);
        let mut copied = 0;
        let mut i = 0;
        while i < toks.len() {
            let t = &toks[i];
            let word = text(t);
            let (with, last) = match t.kind {
                TokKind::Var if word.eq_ignore_ascii_case("@@ROWCOUNT") => {
                    (format!("({})", self.rowcount), i)
                }
                TokKind::Var if word.eq_ignore_ascii_case("@@ERROR") => {
                    (format!("({})", self.error), i)
                }
                TokKind::Var if word.eq_ignore_ascii_case("@@FETCH_STATUS") => {
                    (format!("({})", self.fetch_status), i)
                }
                TokKind::Word if is_punct(i + 1, "(") && is_punct(i + 2, ")") => {
                    if word.eq_ignore_ascii_case("ROWCOUNT_BIG") {
                        (format!("CAST({} AS bigint)", self.rowcount), i + 2)
                    } else if word.eq_ignore_ascii_case("SCOPE_IDENTITY") {
                        let v = self.identity.as_deref().unwrap_or("NULL");
                        (format!("CAST({v} AS numeric(38,0))"), i + 2)
                    } else {
                        i += 1;
                        continue;
                    }
                }
                _ => {
                    i += 1;
                    continue;
                }
            };
            out.push_str(&sql[copied..t.start]);
            out.push_str(&with);
            copied = toks[last].end;
            i = last + 1;
        }
        out.push_str(&sql[copied..]);
        out
    }
}

/// Where one emulated run is.
struct Run {
    program: Program,
    pc: usize,
    declared: Vec<bool>,
    /// T-SQL: the values held here.
    values: Vec<Value>,
    cursors: HashMap<usize, OpenCursor>,
    /// T-SQL: what the batch- and scope-bound functions answered after the last statement.
    scope: ScopeState,
    /// Result rows (as row sets in `outcome`) and messages of the whole run, bounded.
    outcome: DebugOutcome,
    messages: MessageLog,
    kept: Kept,
    returned: Option<Value>,
    finished: bool,
}

struct EmulatedProtocol {
    conn: Box<dyn DriverConnection>,
    flavor: Flavor,
    routine_id: String,
    routine_name: String,
    /// The routine's schema (MySQL: its database, made current for the run).
    schema: String,
    source: String,
    run: Run,
    breakpoints: Vec<i64>,
    /// `(parameter, the call's argument)` for copying OUT values back.
    out_targets: Vec<(usize, String)>,
    outcome: Option<DebugOutcome>,
    /// Stop: cancels the statement running now and ends a run that goes from statement to
    /// statement (a loop with no breakpoint), which a cancel between two statements alone
    /// would not stop.
    stop: CancellationToken,
}

/// The most rows a cursor of the emulated run holds: the run reads each cursor whole when it is
/// opened, and refuses a larger one rather than end its FETCH loop early.
pub const MAX_CURSOR_ROWS: usize = 100_000;

fn options() -> CommandOptions {
    CommandOptions {
        max_rows: MAX_CURSOR_ROWS,
        ..CommandOptions::default()
    }
}

impl EmulatedProtocol {
    fn exec_raw(&mut self, sql: &str) -> GgsResult<(Vec<DriverResult>, Vec<String>)> {
        self.conn.run(sql, &[], &options(), &self.stop)
    }

    /// The T-SQL prologue declaring and setting the variables declared so far.
    fn ms_prologue(&self) -> (String, Vec<usize>) {
        let live: Vec<usize> = (0..self.run.program.vars.len())
            .filter(|&i| self.run.declared[i])
            .collect();
        if live.is_empty() {
            return (String::new(), live);
        }
        let vars = &self.run.program.vars;
        let mut sql = String::from("DECLARE ");
        sql.push_str(
            &live
                .iter()
                .map(|&i| format!("{} {}", vars[i].sql_name, vars[i].type_name))
                .collect::<Vec<_>>()
                .join(", "),
        );
        sql.push_str(";\n");
        for &i in &live {
            if self.run.values[i] != Value::Null {
                sql.push_str(&format!(
                    "SET {} = {};\n",
                    vars[i].sql_name,
                    literal(Flavor::SqlServer, &self.run.values[i], &vars[i].type_name)
                ));
            }
        }
        (sql, live)
    }

    fn substitute(&self, sql: &str) -> String {
        match self.flavor {
            Flavor::MySql => sql.to_string(),
            Flavor::SqlServer => self.run.scope.substitute(sql),
        }
    }

    /// Runs a statement of the routine in its context; answers the row sets it returned. Its
    /// effect on the scope-bound T-SQL functions is kept for the later steps.
    fn exec(&mut self, sql: &str) -> GgsResult<Vec<DriverResult>> {
        self.exec_in_scope(sql, true)
    }

    /// [`Self::exec`]; `track` is false for a condition or value the emulator evaluates, which
    /// leaves `@@ROWCOUNT` and the others as the routine's last statement set them.
    fn exec_in_scope(&mut self, sql: &str, track: bool) -> GgsResult<Vec<DriverResult>> {
        let sql = self.substitute(sql);
        match self.flavor {
            Flavor::MySql => {
                let (results, messages) = self.exec_raw(&sql)?;
                self.keep_messages(messages);
                Ok(results)
            }
            Flavor::SqlServer => {
                let (prologue, live) = self.ms_prologue();
                // Read in the statement right after the routine's, where the functions still
                // answer for it, together with the variables.
                let mut dump = String::from(";\nSELECT @@ROWCOUNT, @@ERROR, SCOPE_IDENTITY()");
                for &i in &live {
                    dump.push_str(", ");
                    dump.push_str(&self.run.program.vars[i].sql_name);
                }
                let (mut results, messages) = self.exec_raw(&format!("{prologue}{sql}{dump};"))?;
                self.keep_messages(messages);
                let at = results
                    .iter()
                    .rposition(|r| matches!(r, DriverResult::Rows { .. }));
                if let Some(at) = at
                    && let DriverResult::Rows { rows, .. } = results.remove(at)
                    && let Some(row) = rows.into_iter().next()
                {
                    let mut cells = row.into_iter();
                    let mut next = || cells.next().unwrap_or(Value::Null);
                    let (rowcount, error, identity) = (next(), next(), next());
                    if track {
                        self.run.scope.record(rowcount, error, identity);
                    }
                    for &i in &live {
                        self.run.values[i] = next();
                    }
                }
                Ok(results)
            }
        }
    }

    /// The first cell of a `SELECT expr`.
    fn eval(&mut self, expr: &str) -> GgsResult<Value> {
        let results = self.exec_in_scope(&format!("SELECT {expr}"), false)?;
        Ok(results
            .into_iter()
            .find_map(|r| match r {
                DriverResult::Rows { rows, .. } => rows.into_iter().next(),
                _ => None,
            })
            .and_then(|r| r.into_iter().next())
            .unwrap_or(Value::Null))
    }

    fn eval_bool(&mut self, cond: &str) -> GgsResult<bool> {
        let v = self.eval(&format!("CASE WHEN {cond} THEN 1 ELSE 0 END"))?;
        Ok(crate::information_schema::int(&[v], 0) == Some(1))
    }

    fn assign_expr(&mut self, var: usize, expr: &str) -> GgsResult<()> {
        let v = self.run.program.vars[var].clone();
        match self.flavor {
            Flavor::MySql => {
                let rhs = match cast_type(Flavor::MySql, &v.type_name) {
                    Some(t) => format!("CAST(({expr}) AS {t})"),
                    None => format!("({expr})"),
                };
                self.exec(&format!("SET {} = {rhs}", v.sql_name))
                    .map(|_| ())
            }
            Flavor::SqlServer => self
                .exec(&format!("SET {} = {expr}", v.sql_name))
                .map(|_| ()),
        }
    }

    fn assign_value(&mut self, var: usize, value: Value) -> GgsResult<()> {
        let v = self.run.program.vars[var].clone();
        match self.flavor {
            Flavor::MySql => {
                let lit = literal(Flavor::MySql, &value, &v.type_name);
                self.exec(&format!("SET {} = {lit}", v.sql_name))
                    .map(|_| ())
            }
            Flavor::SqlServer => {
                self.run.values[var] = value;
                Ok(())
            }
        }
    }

    /// Keeps a statement's row sets for the outcome, within [`MAX_KEPT_ROWS`] and
    /// [`MAX_KEPT_SETS`] for the whole run (a SELECT in a loop must not grow it for ever); what
    /// is left out is counted and noted. Rows are cut before they are turned into text.
    fn keep_rows(&mut self, results: Vec<DriverResult>) {
        let kept = &mut self.run.kept;
        let sets: Vec<DriverResult> = results
            .into_iter()
            .filter_map(|mut r| {
                let DriverResult::Rows { rows, .. } = &mut r else {
                    return None;
                };
                if kept.sets >= MAX_KEPT_SETS {
                    kept.dropped_rows += rows.len() as u64;
                    return None;
                }
                let room = MAX_KEPT_ROWS - kept.rows;
                if rows.len() > room {
                    kept.dropped_rows += (rows.len() - room) as u64;
                    rows.truncate(room);
                }
                kept.rows += rows.len();
                kept.sets += 1;
                Some(r)
            })
            .collect();
        self.run.outcome.row_sets.extend(row_sets(sets));
    }

    fn keep_messages(&mut self, messages: Vec<String>) {
        for m in messages {
            self.run.messages.push(m);
        }
    }

    /// The run's outcome so far, with notes of what was not kept.
    fn take_run_outcome(&mut self) -> DebugOutcome {
        let mut outcome: DebugOutcome = std::mem::take(&mut self.run.outcome);
        outcome.messages = self
            .run
            .messages
            .take(|n| gogosql_localization::trf("Messages_MoreNotKept", &[n.to_string()]));
        let dropped = std::mem::take(&mut self.run.kept.dropped_rows);
        if dropped > 0 {
            outcome.messages.push(gogosql_localization::trf(
                "Debugger_RowsNotKept",
                &[dropped.to_string()],
            ));
        }
        outcome
    }

    /// Runs one step; `pc` moves on.
    fn step_op(&mut self, op: Op) -> GgsResult<()> {
        self.run.pc += 1;
        match op {
            Op::Exec { sql, .. } => {
                let results = self.exec(&sql)?;
                self.keep_rows(results);
            }
            Op::Declare { var, default, .. } => {
                self.run.declared[var] = true;
                self.run.values[var] = Value::Null;
                match default {
                    Some(d) => self.assign_expr(var, &d)?,
                    None if self.flavor == Flavor::MySql => self.assign_value(var, Value::Null)?,
                    None => {}
                }
            }
            Op::Assign { var, expr, .. } => self.assign_expr(var, &expr)?,
            Op::Branch { cond, target, .. } => {
                if !self.eval_bool(&cond)? {
                    self.run.pc = target;
                }
            }
            Op::Jump { target } => self.run.pc = target,
            Op::Open { cursor, line } => {
                let query = self.run.program.cursors[cursor].1.clone();
                // The cursor's rows are read for the emulator; the scope's functions stay as
                // the routine's last statement left them.
                let (rows, truncated) = self
                    .exec_in_scope(&query, false)?
                    .into_iter()
                    .find_map(|r| match r {
                        DriverResult::Rows {
                            rows, truncated, ..
                        } => Some((rows, truncated)),
                        _ => None,
                    })
                    .unwrap_or_default();
                // A cut cursor would end its FETCH loop early, as if the data ended there:
                // the run would do different work than the routine. Stop instead.
                if truncated {
                    return Err(errors::debugger_cursor_too_large(line, MAX_CURSOR_ROWS));
                }
                self.run
                    .cursors
                    .insert(cursor, OpenCursor { rows, next: 0 });
            }
            Op::Fetch {
                cursor,
                into,
                handler,
                line,
            } => {
                let row = {
                    let c = self
                        .run
                        .cursors
                        .get_mut(&cursor)
                        .ok_or_else(|| errors::debugger_cursor_not_open(line))?;
                    let row = c.rows.get(c.next).cloned();
                    if row.is_some() {
                        c.next += 1;
                    }
                    row
                };
                match row {
                    Some(row) => {
                        self.run.scope.fetched(true);
                        if row.len() < into.len() {
                            // The server's own error for it (MySQL 1328).
                            return Err(GgsError::Database {
                                message: "Incorrect number of FETCH variables".into(),
                                sql_state: Some("HY000".into()),
                                engine_code: Some("1328".into()),
                                position: None,
                            });
                        }
                        for (var, value) in into.into_iter().zip(row) {
                            self.assign_value(var, value)?;
                        }
                    }
                    None => {
                        self.run.scope.fetched(false);
                        if self.flavor == Flavor::MySql {
                            let Some(h) = handler else {
                                // The server's own error for it (MySQL 1329).
                                return Err(GgsError::Database {
                                    message: "No data - zero rows fetched, selected, or processed"
                                        .into(),
                                    sql_state: Some("02000".into()),
                                    engine_code: Some("1329".into()),
                                    position: None,
                                });
                            };
                            let handler = self.run.program.handlers[h].clone();
                            for op in handler.ops {
                                let pc = self.run.pc;
                                self.step_op(op)?;
                                self.run.pc = pc;
                            }
                            if let Some(to) = handler.exit_to {
                                self.run.pc = to;
                            }
                        }
                    }
                }
            }
            Op::Close { cursor, .. } => {
                self.run.cursors.remove(&cursor);
            }
            Op::Return { expr, .. } => {
                if let Some(e) = expr {
                    self.run.returned = Some(self.eval(&e)?);
                }
                self.run.pc = self.run.program.ops.len();
            }
        }
        Ok(())
    }

    /// Ends the run: OUT values copied back, the result rows built.
    fn finish(&mut self) {
        self.run.finished = true;
        let mut outcome = self.take_run_outcome();
        let vars = self.run.program.vars.clone();
        let outs: Vec<usize> = (0..vars.len())
            .filter(|&i| {
                vars[i].is_param
                    && (vars[i].mode.starts_with("OUT") || vars[i].mode.starts_with("INOUT"))
            })
            .collect();
        if !outs.is_empty() {
            let values = self.current_values().unwrap_or_default();
            outcome.row_sets.push((
                outs.iter().map(|&i| vars[i].name.clone()).collect(),
                vec![
                    outs.iter()
                        .map(|&i| {
                            values
                                .get(i)
                                .cloned()
                                .flatten()
                                .unwrap_or_else(|| "NULL".into())
                        })
                        .collect(),
                ],
            ));
            if self.flavor == Flavor::MySql {
                for (var, target) in self.out_targets.clone() {
                    let _ = self.exec_raw(&format!("SET {target} = {}", vars[var].sql_name));
                }
            }
        }
        if self.run.program.is_function {
            let v = self.run.returned.take().unwrap_or(Value::Null);
            outcome.row_sets.push((
                vec![self.routine_name.clone()],
                vec![vec![cell_text(&v).unwrap_or_else(|| "NULL".into())]],
            ));
        }
        self.cleanup();
        self.outcome = Some(outcome);
    }

    fn cleanup(&mut self) {
        if self.flavor == Flavor::MySql {
            let names: Vec<String> = self
                .run
                .program
                .vars
                .iter()
                .map(|v| format!("{} = NULL", v.sql_name))
                .collect();
            if !names.is_empty() {
                // Also after Stop, whose token would refuse the statement.
                let sql = format!("SET {}", names.join(", "));
                let _ = self
                    .conn
                    .run(&sql, &[], &options(), &CancellationToken::none());
            }
        }
    }

    fn fail(&mut self, line: Option<i64>, error: GgsError) -> GgsError {
        self.run.finished = true;
        let mut outcome = self.take_run_outcome();
        // A coded error already says where; a server's error gets its line.
        let error = match (line, &error) {
            (Some(l), e) if !matches!(e, GgsError::Detailed(_)) => errors::debugger_failed_at(l, e),
            _ => error,
        };
        outcome.error = Some(errors::debugger_detail(&error));
        self.cleanup();
        self.outcome = Some(outcome);
        error
    }

    fn is_stop(&self, pc: usize) -> bool {
        self.run
            .program
            .ops
            .get(pc)
            .is_some_and(|op| op.line().is_some() && !self.run.program.continued.contains(&pc))
    }

    /// Runs until the next stop (`any`) or the next breakpoint; `Err` once the routine ended.
    fn advance(&mut self, any: bool) -> GgsResult<DebugLocation> {
        if self.run.finished {
            return Err(errors::debugger_routine_ended());
        }
        let mut first = true;
        loop {
            if self.stop.is_cancelled() {
                return Err(self.fail(None, errors::debugger_stopped()));
            }
            if self.run.pc >= self.run.program.ops.len() {
                self.finish();
                return Err(errors::debugger_routine_ended());
            }
            let pc = self.run.pc;
            if !first && self.is_stop(pc) {
                let line = self.run.program.ops[pc].line().unwrap_or(0);
                if any || self.breakpoints.contains(&line) {
                    return Ok(self.location(line));
                }
            }
            first = false;
            let op = self.run.program.ops[pc].clone();
            let line = op.line();
            if let Err(e) = self.step_op(op) {
                return Err(self.fail(line, e));
            }
        }
    }

    fn location(&self, line: i64) -> DebugLocation {
        DebugLocation {
            routine_id: self.routine_id.clone(),
            line,
            routine_name: self.routine_name.clone(),
        }
    }

    fn current_values(&mut self) -> GgsResult<Vec<Option<String>>> {
        match self.flavor {
            Flavor::SqlServer => Ok(self.run.values.iter().map(cell_text).collect()),
            Flavor::MySql => {
                let vars = &self.run.program.vars;
                if vars.is_empty() {
                    return Ok(Vec::new());
                }
                let sql = format!(
                    "SELECT {}",
                    vars.iter()
                        .map(|v| v.sql_name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let row = first_row(self.conn.as_mut(), &sql)?;
                Ok((0..vars.len())
                    .map(|i| row.get(i).and_then(cell_text))
                    .collect())
            }
        }
    }

    /// Binds the call's arguments to the parameters (T-SQL defaults for missing ones).
    fn bind(&mut self, call_sql: &str) -> GgsResult<()> {
        if self.flavor == Flavor::MySql && !self.schema.is_empty() {
            let sql = format!("USE `{}`", self.schema.replace('`', "``"));
            self.exec_raw(&sql)?;
        }
        let args = parse::parse_call(call_sql, self.flavor);
        let params: Vec<(usize, Var)> = self
            .run
            .program
            .vars
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_param)
            .map(|(i, v)| (i, v.clone()))
            .collect();
        for (k, (i, p)) in params.iter().enumerate() {
            let arg = args
                .iter()
                .find(|(n, _)| n.as_deref() == Some(p.name.as_str()))
                .or_else(|| args.get(k).filter(|(n, _)| n.is_none()))
                .map(|(_, v)| v.clone());
            let (mode, default) = match p.mode.split_once('=') {
                Some((m, d)) => (m.to_string(), Some(d.to_string())),
                None => (p.mode.clone(), None),
            };
            self.run.declared[*i] = true;
            if let Some(a) = &arg
                && a.trim_start().starts_with('@')
                && mode != "IN"
            {
                self.out_targets.push((*i, a.trim().to_string()));
            }
            let expr = match (&arg, mode.as_str()) {
                (_, "OUT") => None,
                (Some(a), _) if !a.trim().eq_ignore_ascii_case("DEFAULT") => Some(a.clone()),
                _ => default,
            };
            match expr {
                Some(e) => self.assign_expr(*i, &e)?,
                None => self.assign_value(*i, Value::Null)?,
            }
        }
        Ok(())
    }
}

impl DebugProtocol for EmulatedProtocol {
    fn interrupt_handle(&self) -> Option<crate::driver::CancelHandle> {
        let stop = self.stop.clone();
        Some(Box::new(move || stop.cancel()))
    }

    fn wait_for_target(&mut self) -> GgsResult<DebugLocation> {
        let first = self
            .run
            .program
            .ops
            .iter()
            .enumerate()
            .find(|(i, _)| self.is_stop(*i))
            .map(|(i, op)| (i, op.line().unwrap_or(0)));
        match first {
            Some((pc, line)) => {
                // The jumps before the first statement (none in practice) are skipped.
                self.run.pc = pc;
                Ok(self.location(line))
            }
            None => {
                self.finish();
                Err(errors::debugger_routine_ended())
            }
        }
    }

    fn step_into(&mut self) -> GgsResult<DebugLocation> {
        self.advance(true)
    }

    fn step_over(&mut self) -> GgsResult<DebugLocation> {
        self.advance(true)
    }

    fn resume(&mut self) -> GgsResult<DebugLocation> {
        self.advance(false)
    }

    fn abort(&mut self) -> GgsResult<()> {
        if !self.run.finished {
            let _ = self.fail(None, errors::debugger_stopped());
        }
        Ok(())
    }

    fn source(&mut self, _routine_id: &str) -> GgsResult<String> {
        Ok(self.source.clone())
    }

    fn stack(&mut self) -> GgsResult<Vec<DebugFrame>> {
        let line = self
            .run
            .program
            .ops
            .get(self.run.pc)
            .and_then(Op::line)
            .unwrap_or(0);
        Ok(vec![DebugFrame {
            level: 0,
            routine_name: self.routine_name.clone(),
            routine_id: self.routine_id.clone(),
            line,
            arguments: String::new(),
        }])
    }

    fn variables(&mut self) -> GgsResult<Vec<DebugVariable>> {
        let values = self.current_values()?;
        Ok(self
            .run
            .program
            .vars
            .iter()
            .enumerate()
            .filter(|(i, _)| self.run.declared[*i])
            .map(|(i, v)| DebugVariable {
                name: v.name.clone(),
                class: if v.is_param {
                    VariableClass::Argument
                } else {
                    VariableClass::Local
                },
                line: i as i64,
                is_const: false,
                type_name: v.type_name.clone(),
                value: values.get(i).cloned().flatten(),
            })
            .collect())
    }

    fn deposit(&mut self, variable: &DebugVariable, value: &str) -> GgsResult<bool> {
        let Ok(var) = usize::try_from(variable.line) else {
            return Ok(false);
        };
        if var >= self.run.program.vars.len() {
            return Ok(false);
        }
        let value = if value.trim().eq_ignore_ascii_case("null") {
            Value::Null
        } else {
            Value::Text(value.to_string())
        };
        if self.flavor == Flavor::SqlServer {
            // Checked by the server: the value must convert to the variable's type.
            let v = &self.run.program.vars[var];
            let lit = literal(Flavor::SqlServer, &value, &v.type_name);
            if self.exec_raw(&format!("SELECT {lit}")).is_err() {
                return Ok(false);
            }
        }
        Ok(self.assign_value(var, value).is_ok())
    }

    fn set_breakpoint(&mut self, _routine_id: &str, line: i64) -> GgsResult<()> {
        let has_statement = self
            .run
            .program
            .ops
            .iter()
            .enumerate()
            .any(|(i, op)| op.line() == Some(line) && self.is_stop(i));
        if !has_statement {
            return Err(errors::debugger_no_statement_at(line));
        }
        if !self.breakpoints.contains(&line) {
            self.breakpoints.push(line);
        }
        Ok(())
    }

    fn drop_breakpoint(&mut self, _routine_id: &str, line: i64) -> GgsResult<()> {
        self.breakpoints.retain(|l| *l != line);
        Ok(())
    }

    fn take_outcome(&mut self) -> Option<DebugOutcome> {
        self.outcome.take()
    }
}

/// What follows "the first unsupported construct is at": the line number and the routine's own
/// text on that line, which needs no translation (the parser's English description of the
/// construct stays in the logs).
pub fn unsupported_hint(source: &str, e: &Unsupported) -> String {
    tracing::debug!("emulated debugger refused line {}: {}", e.line, e.what);
    let text = usize::try_from(e.line - 1)
        .ok()
        .and_then(|i| source.lines().nth(i))
        .map(str::trim)
        .unwrap_or_default();
    format!("{}: {text}", e.line)
}

/// Every way `schema.name` can be read as a schema and a name, the first dot first. A schema or
/// routine name may itself hold a dot, so the routine id alone does not say where one ends;
/// [`EmulatedDebugger::locate`] keeps the reading under which the routine exists.
pub fn routine_readings(routine_id: &str) -> Vec<(String, String)> {
    routine_id
        .match_indices('.')
        .map(|(i, _)| (&routine_id[..i], &routine_id[i + 1..]))
        .filter(|(s, n)| !s.is_empty() && !n.is_empty())
        .map(|(s, n)| (s.to_string(), n.to_string()))
        .collect()
}

/// A routine found on the server: its schema, its name and its `CREATE` text.
struct Located {
    schema: String,
    name: String,
    source: String,
}

impl EmulatedDebugger {
    /// The routine's `CREATE` text.
    fn definition(
        &self,
        conn: &mut dyn DriverConnection,
        schema: &str,
        name: &str,
    ) -> GgsResult<Option<String>> {
        match self.flavor {
            Flavor::MySql => {
                let (_, rows) = conn.query(
                    &format!(
                        "SELECT ROUTINE_TYPE FROM information_schema.ROUTINES \
                         WHERE ROUTINE_SCHEMA = {} AND ROUTINE_NAME = {}",
                        crate::admin::mysql_text_literal(schema),
                        crate::admin::mysql_text_literal(name)
                    ),
                    &[],
                )?;
                let Some(kind) = rows.first().and_then(|r| text(r, 0)) else {
                    return Ok(None);
                };
                let q = |s: &str| format!("`{}`", s.replace('`', "``"));
                let row = first_row(
                    conn,
                    &format!("SHOW CREATE {kind} {}.{}", q(schema), q(name)),
                )?;
                Ok(text(&row, 2).filter(|s| !s.is_empty()))
            }
            Flavor::SqlServer => {
                let q = |s: &str| format!("[{}]", s.replace(']', "]]"));
                let row = first_row(
                    conn,
                    &format!(
                        "SELECT OBJECT_DEFINITION(OBJECT_ID(N{}))",
                        sql_literal(&format!("{}.{}", q(schema), q(name)))
                    ),
                )?;
                Ok(text(&row, 0).filter(|s| !s.is_empty()))
            }
        }
    }

    /// The routine `routine_id` names, under the first reading of it as `schema.name` that the
    /// server has (see [`routine_readings`]); `None` when no reading has a readable source.
    fn locate(
        &self,
        conn: &mut dyn DriverConnection,
        routine_id: &str,
    ) -> GgsResult<Option<Located>> {
        let readings = routine_readings(routine_id);
        if readings.is_empty() {
            return Err(errors::debugger_bad_routine_id(routine_id));
        }
        for (schema, name) in readings {
            if let Some(source) = self.definition(conn, &schema, &name)? {
                return Ok(Some(Located {
                    schema,
                    name,
                    source,
                }));
            }
        }
        Ok(None)
    }

    fn no_source(&self, routine_id: &str) -> DebugReadiness {
        let hint = match self.flavor {
            Flavor::MySql => "GRANT SHOW_ROUTINE ON *.* TO CURRENT_USER;  -- MySQL 8.0.20+".into(),
            Flavor::SqlServer => {
                let (s, n) = routine_readings(routine_id)
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                format!(
                    "GRANT VIEW DEFINITION ON OBJECT::[{s}].[{n}] TO <user>;  -- encrypted routines cannot be read"
                )
            }
        };
        DebugReadiness::Missing {
            reason_key: "Debugger_EmulatedNoSource",
            hint: Some(hint),
        }
    }
}

impl RoutineDebugger for EmulatedDebugger {
    fn readiness(
        &self,
        conn: &mut dyn DriverConnection,
        routine_id: &str,
    ) -> GgsResult<DebugReadiness> {
        let Some(Located { source, .. }) = self.locate(conn, routine_id)? else {
            return Ok(self.no_source(routine_id));
        };
        Ok(match compile(&source, self.flavor) {
            Ok(_) => DebugReadiness::Ready,
            Err(e) => DebugReadiness::Missing {
                reason_key: "Debugger_EmulatedUnsupported",
                hint: Some(unsupported_hint(&source, &e)),
            },
        })
    }

    fn target_identity(&self, _target: &mut dyn DriverConnection) -> GgsResult<String> {
        Ok(String::new())
    }

    fn self_hosted(&self) -> bool {
        true
    }

    fn is_emulated(&self) -> bool {
        true
    }

    fn prepare(
        &self,
        mut conn: Box<dyn DriverConnection>,
        _target_identity: &str,
        routine_id: &str,
        call_sql: &str,
        _server_host: Option<&str>,
    ) -> GgsResult<Box<dyn DebugProtocol>> {
        let Located {
            schema,
            name,
            source,
        } = self
            .locate(conn.as_mut(), routine_id)?
            .ok_or_else(errors::debugger_source_unreadable)?;
        let program = compile(&source, self.flavor)
            .map_err(|e| errors::debugger_failed_at(e.line, &GgsError::other(e.what)))?;
        let n = program.vars.len();
        let mut protocol = EmulatedProtocol {
            conn,
            flavor: self.flavor,
            routine_id: routine_id.to_string(),
            routine_name: name,
            schema,
            source,
            run: Run {
                program,
                pc: 0,
                declared: vec![false; n],
                values: vec![Value::Null; n],
                cursors: HashMap::new(),
                scope: ScopeState::default(),
                messages: MessageLog::default(),
                kept: Kept::default(),
                outcome: DebugOutcome::default(),
                returned: None,
                finished: false,
            },
            breakpoints: Vec::new(),
            out_targets: Vec::new(),
            outcome: None,
            stop: CancellationToken::new(),
        };
        protocol.bind(call_sql)?;
        Ok(Box::new(protocol))
    }
}

#[cfg(test)]
mod tests;
