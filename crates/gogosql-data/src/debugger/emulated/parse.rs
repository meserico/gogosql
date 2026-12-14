//! Parsing a routine's definition (MySQL/MariaDB or T-SQL) into the procedural statements the
//! emulated debugger runs one by one. Anything outside the supported subset is refused with
//! the line that holds it.

use super::Flavor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokKind {
    Word,
    /// `@name` or `@@name`.
    Var,
    Str,
    /// `` `name` ``, `[name]`, or `"name"` in T-SQL.
    Quoted,
    Num,
    Punct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tok {
    pub kind: TokKind,
    pub start: usize,
    pub end: usize,
    pub line: i64,
}

/// Splits SQL into tokens (comments and blanks dropped), with their byte ranges and lines.
pub fn tokenize(src: &str, flavor: Flavor) -> Vec<Tok> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1i64);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    while i < b.len() {
        let c = b[i];
        let start = i;
        let start_line = line;
        let push = |kind, end: usize, out: &mut Vec<Tok>| {
            out.push(Tok {
                kind,
                start,
                end,
                line: start_line,
            })
        };
        if c == b'\n' {
            line += 1;
            i += 1;
        } else if c.is_ascii_whitespace() {
            i += 1;
        } else if starts_line_comment(b, i, flavor) {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if c == b'\''
            || (c == b'"' && flavor == Flavor::MySql)
            || ((c == b'N' || c == b'n') && b.get(i + 1) == Some(&b'\''))
        {
            if c != b'\'' && c != b'"' {
                i += 1;
            }
            let quote = b[i];
            i += 1;
            while i < b.len() {
                if b[i] == b'\n' {
                    line += 1;
                }
                if flavor == Flavor::MySql && b[i] == b'\\' {
                    // An escaped line break still starts a new line.
                    if b.get(i + 1) == Some(&b'\n') {
                        line += 1;
                    }
                    i += 2;
                    continue;
                }
                if b[i] == quote {
                    if b.get(i + 1) == Some(&quote) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            push(TokKind::Str, i, &mut out);
        } else if c == b'`' || c == b'[' || (c == b'"' && flavor == Flavor::SqlServer) {
            let close = match c {
                b'[' => b']',
                other => other,
            };
            i += 1;
            while i < b.len() {
                if b[i] == close {
                    if b.get(i + 1) == Some(&close) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            push(TokKind::Quoted, i, &mut out);
        } else if c == b'@' {
            i += 1;
            while i < b.len() && (b[i] == b'@' || word(b[i]) || b[i] == b'#') {
                i += 1;
            }
            push(TokKind::Var, i, &mut out);
        } else if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            push(TokKind::Num, i, &mut out);
        } else if word(c) || (flavor == Flavor::SqlServer && c == b'#') {
            while i < b.len() && (word(b[i]) || (flavor == Flavor::SqlServer && b[i] == b'#')) {
                i += 1;
            }
            push(TokKind::Word, i, &mut out);
        } else {
            let two = src.get(i..i + 2).unwrap_or("");
            i += if matches!(two, ":=" | "<=" | ">=" | "<>" | "!=") {
                2
            } else {
                // One (possibly multi-byte) character.
                src[i..].chars().next().map_or(1, char::len_utf8)
            };
            push(TokKind::Punct, i, &mut out);
        }
    }
    out
}

/// Whether a line comment starts at `i`. MySQL needs a blank or a control character (or the end
/// of the input) after `--`, so `y--1` is `y - -1`; T-SQL takes any `--`; `#` is MySQL only.
fn starts_line_comment(b: &[u8], i: usize, flavor: Flavor) -> bool {
    match (b[i], flavor) {
        (b'#', Flavor::MySql) => true,
        (b'-', _) if b.get(i + 1) == Some(&b'-') => {
            flavor == Flavor::SqlServer
                || b.get(i + 2)
                    .is_none_or(|c| c.is_ascii_whitespace() || c.is_ascii_control())
        }
        _ => false,
    }
}

/// A statement of a routine's body.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// A statement run as it is (MySQL: with local variables replaced).
    Simple {
        sql: Text,
        line: i64,
    },
    Declare {
        names: Vec<(String, i64)>,
        type_name: String,
        default: Option<Text>,
        line: i64,
    },
    Cursor {
        name: String,
        query: Text,
        line: i64,
    },
    /// MySQL `DECLARE CONTINUE|EXIT HANDLER FOR NOT FOUND`.
    Handler {
        exit: bool,
        body: Vec<Node>,
        line: i64,
    },
    /// MySQL `SET local = expr[, ...]`.
    Assign {
        assignments: Vec<(String, Text)>,
        line: i64,
    },
    If {
        arms: Vec<(Text, i64, Vec<Node>)>,
        otherwise: Option<Vec<Node>>,
    },
    While {
        label: Option<String>,
        cond: Text,
        body: Vec<Node>,
        line: i64,
    },
    Loop {
        label: Option<String>,
        body: Vec<Node>,
        line: i64,
    },
    Repeat {
        label: Option<String>,
        body: Vec<Node>,
        until: Text,
        line: i64,
    },
    Block {
        label: Option<String>,
        body: Vec<Node>,
    },
    Leave {
        label: String,
        line: i64,
    },
    Iterate {
        label: String,
        line: i64,
    },
    Break {
        line: i64,
    },
    Continue {
        line: i64,
    },
    Return {
        expr: Option<Text>,
        line: i64,
    },
    Open {
        cursor: String,
        line: i64,
    },
    Fetch {
        cursor: String,
        into: Vec<String>,
        line: i64,
    },
    Close {
        cursor: String,
        line: i64,
    },
}

/// A piece of the source: its token range (kept so MySQL variables can be replaced) and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

/// A parameter of the routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub type_name: String,
    /// `IN`, `OUT` or `INOUT` (T-SQL `OUTPUT` reads as `INOUT`).
    pub mode: String,
    pub default: Option<String>,
}

/// A parsed routine.
#[derive(Debug, Clone, PartialEq)]
pub struct Routine {
    pub is_function: bool,
    pub params: Vec<Param>,
    pub body: Vec<Node>,
}

/// Why a routine cannot be emulated, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    pub line: i64,
    pub what: String,
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

type PResult<T> = Result<T, Unsupported>;

const MS_STARTERS: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "SET",
    "DECLARE",
    "IF",
    "WHILE",
    "BEGIN",
    "RETURN",
    "PRINT",
    "EXEC",
    "EXECUTE",
    "OPEN",
    "FETCH",
    "CLOSE",
    "DEALLOCATE",
    "BREAK",
    "CONTINUE",
    "TRUNCATE",
    "RAISERROR",
    "THROW",
    "CREATE",
    "DROP",
    "ALTER",
    "WAITFOR",
    "GOTO",
    "COMMIT",
    "ROLLBACK",
    "SAVE",
    "USE",
    "GRANT",
    "REVOKE",
    "DENY",
];

const DROPPABLE: &[&str] = &[
    "TABLE",
    "VIEW",
    "PROCEDURE",
    "PROC",
    "FUNCTION",
    "INDEX",
    "TRIGGER",
    "SCHEMA",
    "TYPE",
    "SEQUENCE",
    "DATABASE",
    "USER",
    "ROLE",
    "SYNONYM",
];

pub struct Parser<'a> {
    src: &'a str,
    toks: Vec<Tok>,
    at: usize,
    flavor: Flavor,
}

impl<'a> Parser<'a> {
    pub fn new(src: &'a str, flavor: Flavor) -> Self {
        Self {
            src,
            toks: tokenize(src, flavor),
            at: 0,
            flavor,
        }
    }

    pub fn tokens(&self) -> &[Tok] {
        &self.toks
    }

    fn text_of(&self, i: usize) -> &'a str {
        self.toks.get(i).map_or("", |t| &self.src[t.start..t.end])
    }

    fn is(&self, i: usize, word: &str) -> bool {
        self.toks
            .get(i)
            .is_some_and(|t| t.kind == TokKind::Word && self.text_of(i).eq_ignore_ascii_case(word))
    }

    fn punct(&self, i: usize, p: &str) -> bool {
        self.toks
            .get(i)
            .is_some_and(|t| t.kind == TokKind::Punct && self.text_of(i) == p)
    }

    fn line(&self, i: usize) -> i64 {
        self.toks
            .get(i)
            .or_else(|| self.toks.last())
            .map_or(1, |t| t.line)
    }

    fn eof(&self) -> bool {
        self.at >= self.toks.len()
    }

    fn unsupported<T>(&self, i: usize, what: impl Into<String>) -> PResult<T> {
        Err(Unsupported {
            line: self.line(i),
            what: what.into(),
        })
    }

    fn expect_word(&mut self, word: &str) -> PResult<()> {
        if self.is(self.at, word) {
            self.at += 1;
            Ok(())
        } else {
            self.unsupported(self.at, format!("expected {word}"))
        }
    }

    fn skip_semicolons(&mut self) {
        while self.punct(self.at, ";") {
            self.at += 1;
        }
    }

    /// The source text of tokens `from..to`.
    fn text(&self, from: usize, to: usize) -> Text {
        let text = if from < to && to <= self.toks.len() {
            self.src[self.toks[from].start..self.toks[to - 1].end].to_string()
        } else {
            String::new()
        };
        Text { from, to, text }
    }

    /// An identifier's name without its quotes, a doubled closing quote read as one. An
    /// unterminated name (the input ends inside it) keeps everything after its opening quote.
    pub fn name(&self, i: usize) -> String {
        let t = self.text_of(i);
        if self.toks.get(i).map(|t| t.kind) != Some(TokKind::Quoted) {
            return t.to_string();
        }
        let mut chars = t.chars();
        let close = match chars.next() {
            Some('[') => ']',
            Some(open) => open,
            None => return String::new(),
        };
        let body = chars.as_str();
        let body = body.strip_suffix(close).unwrap_or(body);
        let doubled: String = [close, close].iter().collect();
        body.replace(&doubled, &close.to_string())
    }

    /// The end of a statement starting at `from`: MySQL ends at `;`; T-SQL at `;`, `END`, `ELSE`
    /// or the keyword starting the next statement.
    fn statement_end(&self, from: usize, first: &str) -> usize {
        let (mut depth, mut cases) = (0i32, 0i32);
        let mut first = first.to_ascii_uppercase();
        let mut consumed = false;
        let mut i = from;
        while i < self.toks.len() {
            let t = &self.toks[i];
            let word = (t.kind == TokKind::Word).then(|| self.text_of(i).to_ascii_uppercase());
            match (t.kind, self.text_of(i)) {
                (TokKind::Punct, "(") => depth += 1,
                (TokKind::Punct, ")") => depth -= 1,
                (TokKind::Punct, ";") if depth <= 0 && cases == 0 => return i,
                _ => {}
            }
            if let Some(w) = word.as_deref() {
                if w == "CASE" {
                    cases += 1;
                } else if w == "END" && cases > 0 {
                    cases -= 1;
                    i += 1;
                    continue;
                }
            }
            if self.flavor == Flavor::SqlServer
                && i > from
                && depth <= 0
                && cases == 0
                && first != "MERGE"
                && let Some(w) = word.as_deref()
            {
                if w == "END" || w == "ELSE" {
                    return i;
                }
                if MS_STARTERS.contains(&w) {
                    let prev = self.text_of(i - 1).to_ascii_uppercase();
                    let continues = (w == "SELECT"
                        && matches!(prev.as_str(), "UNION" | "ALL" | "EXCEPT" | "INTERSECT"))
                        || (!consumed
                            && match first.as_str() {
                                "INSERT" => matches!(w, "SELECT" | "EXEC" | "EXECUTE"),
                                "UPDATE" => w == "SET",
                                "WITH" => {
                                    matches!(w, "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE")
                                }
                                _ => false,
                            })
                        || (w == "IF"
                            && self.is(i + 1, "EXISTS")
                            && DROPPABLE.contains(&prev.as_str()));
                    if !continues {
                        return i;
                    }
                    if first == "WITH" {
                        first = w.to_string();
                    } else if w != "SELECT"
                        || !matches!(prev.as_str(), "UNION" | "ALL" | "EXCEPT" | "INTERSECT")
                    {
                        consumed = true;
                    }
                }
            }
            i += 1;
        }
        i
    }

    /// Reads a simple statement from the current token.
    fn simple(&mut self) -> Node {
        let from = self.at;
        let first = self.text_of(from).to_string();
        let end = self.statement_end(from + 1, &first);
        self.at = end;
        let node = Node::Simple {
            sql: self.text(from, end),
            line: self.line(from),
        };
        self.skip_semicolons();
        node
    }

    /// Statements until one of `stops` (a keyword at statement start) or the end.
    fn list(&mut self, stops: &[&str]) -> PResult<Vec<Node>> {
        let mut out = Vec::new();
        loop {
            self.skip_semicolons();
            if self.eof() || stops.iter().any(|s| self.is(self.at, s)) {
                return Ok(out);
            }
            out.push(self.statement()?);
        }
    }

    pub fn statement(&mut self) -> PResult<Node> {
        match self.flavor {
            Flavor::MySql => self.my_statement(),
            Flavor::SqlServer => self.ms_statement(),
        }
    }

    // ---- MySQL --------------------------------------------------------------------------

    /// The tokens up to `word` at depth 0 (outside CASE … END), as text; the cursor after it.
    fn until_word(&mut self, word: &str) -> PResult<Text> {
        let from = self.at;
        let (mut depth, mut cases) = (0i32, 0i32);
        while !self.eof() {
            if self.punct(self.at, "(") {
                depth += 1;
            } else if self.punct(self.at, ")") {
                depth -= 1;
            } else if self.is(self.at, "CASE") {
                cases += 1;
            } else if self.is(self.at, "END") && cases > 0 {
                cases -= 1;
            } else if depth <= 0 && cases == 0 && self.is(self.at, word) {
                let text = self.text(from, self.at);
                self.at += 1;
                return Ok(text);
            } else if self.punct(self.at, ";") && depth <= 0 {
                break;
            }
            self.at += 1;
        }
        self.unsupported(from, format!("expected {word}"))
    }

    fn until_semicolon(&mut self) -> Text {
        let from = self.at;
        let end = self.statement_end(from, "");
        self.at = end;
        let t = self.text(from, end);
        self.skip_semicolons();
        t
    }

    fn end_with(&mut self, word: &str, label: &Option<String>) -> PResult<()> {
        self.expect_word("END")?;
        if !word.is_empty() {
            self.expect_word(word)?;
        }
        if label.is_some()
            && matches!(
                self.toks.get(self.at).map(|t| t.kind),
                Some(TokKind::Word | TokKind::Quoted)
            )
            && !self.punct(self.at, ";")
        {
            self.at += 1;
        }
        self.skip_semicolons();
        Ok(())
    }

    fn my_statement(&mut self) -> PResult<Node> {
        let start = self.at;
        let line = self.line(start);
        // `label: BEGIN|LOOP|WHILE|REPEAT`
        let mut label = None;
        if matches!(
            self.toks.get(start).map(|t| t.kind),
            Some(TokKind::Word | TokKind::Quoted)
        ) && self.punct(start + 1, ":")
        {
            label = Some(self.name(start).to_ascii_lowercase());
            self.at += 2;
        }
        let at = self.at;
        let kw = self.text_of(at).to_ascii_uppercase();
        if self.toks.get(at).map(|t| t.kind) != Some(TokKind::Word) {
            if label.is_some() {
                return self.unsupported(at, "a label must precede BEGIN, LOOP, WHILE or REPEAT");
            }
            return Ok(self.simple());
        }
        match kw.as_str() {
            "BEGIN" if !self.is(at + 1, "WORK") => {
                self.at += 1;
                let body = self.list(&["END"])?;
                self.end_with("", &label)?;
                Ok(Node::Block { label, body })
            }
            "LOOP" => {
                self.at += 1;
                let body = self.list(&["END"])?;
                self.end_with("LOOP", &label)?;
                Ok(Node::Loop { label, body, line })
            }
            "WHILE" => {
                self.at += 1;
                let cond = self.until_word("DO")?;
                let body = self.list(&["END"])?;
                self.end_with("WHILE", &label)?;
                Ok(Node::While {
                    label,
                    cond,
                    body,
                    line,
                })
            }
            "REPEAT" => {
                self.at += 1;
                let body = self.list(&["UNTIL"])?;
                self.expect_word("UNTIL")?;
                let until = self.until_word("END")?;
                self.at -= 1;
                self.end_with("REPEAT", &label)?;
                Ok(Node::Repeat {
                    label,
                    body,
                    until,
                    line,
                })
            }
            _ if label.is_some() => {
                self.unsupported(at, "a label must precede BEGIN, LOOP, WHILE or REPEAT")
            }
            "IF" => {
                self.at += 1;
                let mut arms = Vec::new();
                let mut arm_line = line;
                let otherwise = loop {
                    let cond = self.until_word("THEN")?;
                    let body = self.list(&["ELSEIF", "ELSE", "END"])?;
                    arms.push((cond, arm_line, body));
                    if self.is(self.at, "ELSEIF") {
                        arm_line = self.line(self.at);
                        self.at += 1;
                        continue;
                    }
                    if self.is(self.at, "ELSE") {
                        self.at += 1;
                        break Some(self.list(&["END"])?);
                    }
                    break None;
                };
                self.end_with("IF", &None)?;
                Ok(Node::If { arms, otherwise })
            }
            "CASE" => self.unsupported(at, "the CASE statement (use IF … ELSEIF)"),
            "LEAVE" | "ITERATE" => {
                let name = self.name(at + 1).to_ascii_lowercase();
                self.at += 2;
                self.skip_semicolons();
                Ok(if kw == "LEAVE" {
                    Node::Leave { label: name, line }
                } else {
                    Node::Iterate { label: name, line }
                })
            }
            "RETURN" => {
                self.at += 1;
                let expr = self.until_semicolon();
                Ok(Node::Return {
                    expr: Some(expr),
                    line,
                })
            }
            "DECLARE" => self.my_declare(),
            "SET" => {
                self.at += 1;
                let from = self.at;
                let all = self.until_semicolon();
                // Every assignment, split at top-level commas.
                let mut assignments = Vec::new();
                for (a, b) in self.split_commas(from, all.to) {
                    let target = self.toks.get(a).map(|t| t.kind);
                    if !matches!(target, Some(TokKind::Word | TokKind::Quoted))
                        || !(self.punct(a + 1, "=") || self.punct(a + 1, ":="))
                        || self.is(a, "GLOBAL")
                        || self.is(a, "SESSION")
                        || self.is(a, "NAMES")
                        || self.is(a, "CHARACTER")
                        || self.is(a, "TRANSACTION")
                        || self.is(a, "LOCAL")
                    {
                        // `SET @user = …`, `SET NAMES …`: run as it is.
                        return Ok(Node::Simple {
                            sql: self.text(start, all.to),
                            line,
                        });
                    }
                    assignments.push((self.name(a).to_ascii_lowercase(), self.text(a + 2, b)));
                }
                Ok(Node::Assign { assignments, line })
            }
            "OPEN" | "CLOSE" => {
                let cursor = self.name(at + 1).to_ascii_lowercase();
                self.at += 2;
                self.skip_semicolons();
                Ok(if kw == "OPEN" {
                    Node::Open { cursor, line }
                } else {
                    Node::Close { cursor, line }
                })
            }
            "FETCH" => {
                self.at += 1;
                if self.is(self.at, "NEXT") {
                    self.at += 1;
                }
                if self.is(self.at, "FROM") {
                    self.at += 1;
                }
                let cursor = self.name(self.at).to_ascii_lowercase();
                self.at += 1;
                self.expect_word("INTO")?;
                let from = self.at;
                let rest = self.until_semicolon();
                let into = self
                    .split_commas(from, rest.to)
                    .into_iter()
                    .map(|(a, _)| self.name(a).to_ascii_lowercase())
                    .collect();
                Ok(Node::Fetch { cursor, into, line })
            }
            _ => Ok(self.simple()),
        }
    }

    /// Top-level comma-separated token ranges of `from..to`.
    fn split_commas(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (mut out, mut depth, mut start) = (Vec::new(), 0i32, from);
        for i in from..to {
            if self.punct(i, "(") {
                depth += 1;
            } else if self.punct(i, ")") {
                depth -= 1;
            } else if depth == 0 && self.punct(i, ",") {
                out.push((start, i));
                start = i + 1;
            }
        }
        if start < to {
            out.push((start, to));
        }
        out
    }

    fn my_declare(&mut self) -> PResult<Node> {
        let start = self.at;
        let line = self.line(start);
        self.at += 1;
        if self.is(self.at, "CONTINUE") || self.is(self.at, "EXIT") || self.is(self.at, "UNDO") {
            let exit = !self.is(self.at, "CONTINUE");
            if self.is(self.at, "UNDO") {
                return self.unsupported(self.at, "UNDO handlers");
            }
            self.at += 1;
            self.expect_word("HANDLER")?;
            self.expect_word("FOR")?;
            let not_found = if self.is(self.at, "NOT") && self.is(self.at + 1, "FOUND") {
                self.at += 2;
                true
            } else if self.is(self.at, "SQLSTATE") {
                let mut i = self.at + 1;
                if self.is(i, "VALUE") {
                    i += 1;
                }
                let state = self.text_of(i).trim_matches(['\'', '"']).to_string();
                self.at = i + 1;
                state == "02000"
            } else {
                false
            };
            if !not_found || self.punct(self.at, ",") {
                return self.unsupported(
                    start,
                    "handlers other than one for NOT FOUND (e.g. SQLEXCEPTION)",
                );
            }
            let body = vec![self.statement()?];
            return Ok(Node::Handler { exit, body, line });
        }
        if self.is(self.at + 1, "CURSOR") {
            let name = self.name(self.at).to_ascii_lowercase();
            self.at += 2;
            self.expect_word("FOR")?;
            let query = self.until_semicolon();
            return Ok(Node::Cursor { name, query, line });
        }
        if self.is(self.at + 1, "CONDITION") {
            return self.unsupported(start, "DECLARE … CONDITION");
        }
        let mut names = Vec::new();
        loop {
            names.push((self.name(self.at).to_ascii_lowercase(), self.line(self.at)));
            self.at += 1;
            if self.punct(self.at, ",") {
                self.at += 1;
                continue;
            }
            break;
        }
        let type_from = self.at;
        let (mut depth, mut i) = (0, self.at);
        while i < self.toks.len() {
            if self.punct(i, "(") {
                depth += 1;
            } else if self.punct(i, ")") {
                depth -= 1;
            } else if depth == 0 && (self.punct(i, ";") || self.is(i, "DEFAULT")) {
                break;
            }
            i += 1;
        }
        let type_name = self.text(type_from, i).text;
        self.at = i;
        let default = if self.is(self.at, "DEFAULT") {
            self.at += 1;
            Some(self.until_semicolon())
        } else {
            self.skip_semicolons();
            None
        };
        Ok(Node::Declare {
            names,
            type_name,
            default,
            line,
        })
    }

    // ---- T-SQL --------------------------------------------------------------------------

    /// The text from here to the next statement start.
    fn ms_until_statement(&mut self) -> Text {
        let from = self.at;
        let end = self.statement_end(from, "");
        // `statement_end` skips its first token; a condition may start with a keyword-less
        // token, so check the first one too.
        let end = if from < self.toks.len()
            && self.toks[from].kind == TokKind::Word
            && MS_STARTERS.contains(&self.text_of(from).to_ascii_uppercase().as_str())
            && !self.is(from, "EXISTS")
        {
            from
        } else {
            end
        };
        self.at = end;
        self.text(from, end)
    }

    fn ms_statement(&mut self) -> PResult<Node> {
        let at = self.at;
        let line = self.line(at);
        if self.punct(at + 1, ":") && self.toks.get(at).map(|t| t.kind) == Some(TokKind::Word) {
            return self.unsupported(at, "labels and GOTO");
        }
        let kw = self.text_of(at).to_ascii_uppercase();
        if self.toks.get(at).map(|t| t.kind) != Some(TokKind::Word) {
            return Ok(self.simple());
        }
        match kw.as_str() {
            "BEGIN" => {
                if self.is(at + 1, "TRY") || self.is(at + 1, "CATCH") {
                    return self.unsupported(at, "TRY … CATCH");
                }
                if self.is(at + 1, "TRAN")
                    || self.is(at + 1, "TRANSACTION")
                    || self.is(at + 1, "DISTRIBUTED")
                {
                    return Ok(self.simple());
                }
                self.at += 1;
                let body = self.list(&["END"])?;
                self.expect_word("END")?;
                self.skip_semicolons();
                Ok(Node::Block { label: None, body })
            }
            "IF" => {
                self.at += 1;
                let cond = self.ms_until_statement();
                let then = self.ms_branch()?;
                self.skip_semicolons();
                let otherwise = if self.is(self.at, "ELSE") {
                    self.at += 1;
                    Some(self.ms_branch()?)
                } else {
                    None
                };
                Ok(Node::If {
                    arms: vec![(cond, line, then)],
                    otherwise,
                })
            }
            "WHILE" => {
                self.at += 1;
                let cond = self.ms_until_statement();
                let body = self.ms_branch()?;
                Ok(Node::While {
                    label: None,
                    cond,
                    body,
                    line,
                })
            }
            "BREAK" | "CONTINUE" => {
                self.at += 1;
                self.skip_semicolons();
                Ok(if kw == "BREAK" {
                    Node::Break { line }
                } else {
                    Node::Continue { line }
                })
            }
            "RETURN" => {
                self.at += 1;
                let next = self.text_of(self.at).to_ascii_uppercase();
                let bare = self.eof()
                    || self.punct(self.at, ";")
                    || (self.toks[self.at].kind == TokKind::Word
                        && (MS_STARTERS.contains(&next.as_str())
                            || next == "END"
                            || next == "ELSE"));
                let expr = if bare {
                    None
                } else {
                    let from = self.at;
                    let end = self.statement_end(from, "RETURN");
                    self.at = end;
                    Some(self.text(from, end))
                };
                self.skip_semicolons();
                Ok(Node::Return { expr, line })
            }
            "DECLARE" => self.ms_declare(),
            "OPEN" | "CLOSE" | "DEALLOCATE" => {
                let mut i = at + 1;
                if self.is(i, "GLOBAL") {
                    i += 1;
                }
                let cursor = self.name(i).to_ascii_lowercase();
                self.at = i + 1;
                self.skip_semicolons();
                Ok(match kw.as_str() {
                    "OPEN" => Node::Open { cursor, line },
                    _ => Node::Close { cursor, line },
                })
            }
            "FETCH" => {
                let mut i = at + 1;
                if self.is(i, "NEXT") {
                    i += 1;
                } else if ["PRIOR", "FIRST", "LAST", "ABSOLUTE", "RELATIVE"]
                    .iter()
                    .any(|w| self.is(i, w))
                {
                    return self.unsupported(i, "FETCH directions other than NEXT");
                }
                if self.is(i, "FROM") {
                    i += 1;
                }
                if self.is(i, "GLOBAL") {
                    i += 1;
                }
                let cursor = self.name(i).to_ascii_lowercase();
                self.at = i + 1;
                let mut into = Vec::new();
                if self.is(self.at, "INTO") {
                    self.at += 1;
                    while self.toks.get(self.at).map(|t| t.kind) == Some(TokKind::Var) {
                        into.push(self.text_of(self.at).to_ascii_lowercase());
                        self.at += 1;
                        if !self.punct(self.at, ",") {
                            break;
                        }
                        self.at += 1;
                    }
                }
                self.skip_semicolons();
                Ok(Node::Fetch { cursor, into, line })
            }
            "GOTO" => self.unsupported(at, "labels and GOTO"),
            _ => Ok(self.simple()),
        }
    }

    /// The statement of an IF/ELSE/WHILE branch (a block or one statement).
    fn ms_branch(&mut self) -> PResult<Vec<Node>> {
        self.skip_semicolons();
        if self.eof() {
            return self.unsupported(self.at, "a statement");
        }
        Ok(vec![self.statement()?])
    }

    fn ms_declare(&mut self) -> PResult<Node> {
        let start = self.at;
        let line = self.line(start);
        self.at += 1;
        if self.toks.get(self.at).map(|t| t.kind) != Some(TokKind::Var) {
            // `DECLARE name CURSOR [options] FOR select`
            let name = self.name(self.at).to_ascii_lowercase();
            let mut i = self.at + 1;
            if !self.is(i, "CURSOR") && !self.is(i, "INSENSITIVE") && !self.is(i, "SCROLL") {
                return self.unsupported(start, "this DECLARE");
            }
            while i < self.toks.len() && !self.is(i, "FOR") {
                i += 1;
            }
            self.at = i;
            self.expect_word("FOR")?;
            let from = self.at;
            let end = self.statement_end(from + 1, "SELECT");
            // `FOR UPDATE [OF …]` closes a cursor declaration; the query ends before it.
            let mut q_end = end;
            for j in from..end {
                if self.is(j, "FOR") && (self.is(j + 1, "UPDATE") || self.is(j + 1, "READ")) {
                    q_end = j;
                    break;
                }
            }
            self.at = end;
            self.skip_semicolons();
            return Ok(Node::Cursor {
                name,
                query: self.text(from, q_end),
                line,
            });
        }
        let end = self.statement_end(start + 1, "DECLARE");
        let mut decls = Vec::new();
        for (a, b) in self.split_commas(self.at, end) {
            let name = self.text_of(a).to_ascii_lowercase();
            let mut t = a + 1;
            if self.is(t, "AS") {
                t += 1;
            }
            if self.is(t, "TABLE") {
                return self.unsupported(a, "table variables");
            }
            if self.is(t, "CURSOR") {
                return self.unsupported(a, "cursor variables");
            }
            let mut eq = t;
            while eq < b && !self.punct(eq, "=") {
                eq += 1;
            }
            let type_name = self.text(t, eq).text;
            let default = (eq < b).then(|| self.text(eq + 1, b));
            decls.push((name, self.line(a), type_name, default));
        }
        self.at = end;
        self.skip_semicolons();
        // One node per variable: each may have its own type.
        let mut nodes: Vec<Node> = decls
            .into_iter()
            .map(|(name, l, type_name, default)| Node::Declare {
                names: vec![(name, l)],
                type_name,
                default,
                line,
            })
            .collect();
        Ok(if nodes.len() == 1 {
            nodes.remove(0)
        } else {
            Node::Block {
                label: Some(String::new()),
                body: nodes,
            }
        })
    }
}

// ---- the routine header ---------------------------------------------------------------------

/// Parses a whole `CREATE PROCEDURE|FUNCTION` text.
pub fn parse_routine(src: &str, flavor: Flavor) -> PResult<Routine> {
    let mut p = Parser::new(src, flavor);
    let n = p.toks.len();
    let kind_at = (0..n)
        .find(|&i| p.is(i, "PROCEDURE") || p.is(i, "PROC") || p.is(i, "FUNCTION"))
        .ok_or(Unsupported {
            line: 1,
            what: "not a CREATE PROCEDURE or FUNCTION".into(),
        })?;
    let is_function = p.is(kind_at, "FUNCTION");
    // The name: identifiers joined by dots.
    let mut i = kind_at + 1;
    while i < n
        && matches!(p.toks[i].kind, TokKind::Word | TokKind::Quoted)
        && (p.punct(i + 1, ".") || !p.punct(i, "."))
    {
        i += 1;
        if p.punct(i, ".") {
            i += 1;
        } else {
            break;
        }
    }
    let mut params = Vec::new();
    match flavor {
        Flavor::MySql => {
            if !p.punct(i, "(") {
                return p.unsupported(i, "a parameter list");
            }
            let close = matching(&p, i);
            for (a, b) in p.split_commas(i + 1, close) {
                let mut t = a;
                let mut mode = "IN".to_string();
                if ["IN", "OUT", "INOUT"].iter().any(|m| p.is(t, m)) {
                    mode = p.text_of(t).to_ascii_uppercase();
                    t += 1;
                }
                if is_function {
                    mode = "IN".into();
                }
                params.push(Param {
                    name: p.name(t).to_ascii_lowercase(),
                    type_name: p.text(t + 1, b).text,
                    mode,
                    default: None,
                });
            }
            i = close + 1;
            // The body: the first statement after the characteristics.
            let starters = [
                "BEGIN", "RETURN", "SET", "SELECT", "INSERT", "UPDATE", "DELETE", "CALL", "IF",
                "WHILE", "LOOP", "REPEAT", "DECLARE",
            ];
            let mut returns_done = !is_function;
            while i < n {
                if p.is(i, "RETURNS") {
                    returns_done = false;
                    i += 1;
                    continue;
                }
                let label = matches!(p.toks[i].kind, TokKind::Word | TokKind::Quoted)
                    && p.punct(i + 1, ":");
                if (returns_done || p.is(i, "BEGIN") || p.is(i, "RETURN"))
                    && (label || starters.iter().any(|s| p.is(i, s)))
                {
                    break;
                }
                // The RETURNS type ends at its last token before a characteristic or the body.
                if !returns_done
                    && (p.is(i, "DETERMINISTIC")
                        || p.is(i, "NOT")
                        || p.is(i, "LANGUAGE")
                        || p.is(i, "CONTAINS")
                        || p.is(i, "NO")
                        || p.is(i, "READS")
                        || p.is(i, "MODIFIES")
                        || p.is(i, "SQL")
                        || p.is(i, "COMMENT"))
                {
                    returns_done = true;
                }
                i += 1;
            }
            p.at = i;
            if p.eof() {
                return p.unsupported(i, "a routine body");
            }
            let body = vec![p.statement()?];
            Ok(Routine {
                is_function,
                params,
                body,
            })
        }
        Flavor::SqlServer => {
            // Parameters until RETURNS (functions) or the AS opening the body.
            let mut j = i;
            let paren = p.punct(j, "(");
            if paren {
                j += 1;
            }
            let mut as_at = None;
            let mut list_end = None;
            let mut k = j;
            let mut depth = 0;
            while k < n {
                if p.punct(k, "(") {
                    depth += 1;
                } else if p.punct(k, ")") {
                    if depth == 0 && paren && list_end.is_none() {
                        list_end = Some(k);
                    }
                    depth -= 1;
                } else if depth <= 0
                    && list_end.is_none()
                    && (p.is(k, "RETURNS") || (p.is(k, "WITH") && !p.punct(k + 1, "(")))
                {
                    list_end = Some(k);
                } else if depth <= 0
                    && p.is(k, "AS")
                    && k > 0
                    && p.toks[k - 1].kind != TokKind::Var
                    && !p.is(k - 1, "EXECUTE")
                    && !p.is(k - 1, "EXEC")
                {
                    as_at = Some(k);
                    break;
                }
                k += 1;
            }
            let as_at = as_at.ok_or(Unsupported {
                line: p.line(i),
                what: "the AS before the body".into(),
            })?;
            let list_end = list_end.unwrap_or(as_at);
            if is_function {
                let r = (j..as_at).find(|&x| p.is(x, "RETURNS"));
                if let Some(r) = r
                    && (p.is(r + 1, "TABLE")
                        || p.toks.get(r + 1).map(|t| t.kind) == Some(TokKind::Var))
                {
                    return p.unsupported(r, "table-valued functions");
                }
            }
            for (a, b) in p.split_commas(j, list_end) {
                if p.toks.get(a).map(|t| t.kind) != Some(TokKind::Var) {
                    continue;
                }
                let mut t = a + 1;
                if p.is(t, "AS") {
                    t += 1;
                }
                let mut e = t;
                while e < b
                    && !p.punct(e, "=")
                    && !p.is(e, "OUTPUT")
                    && !p.is(e, "OUT")
                    && !p.is(e, "READONLY")
                {
                    e += 1;
                }
                let type_name = p.text(t, e).text;
                let mut default = None;
                if p.punct(e, "=") {
                    let mut d = e + 1;
                    while d < b && !p.is(d, "OUTPUT") && !p.is(d, "OUT") && !p.is(d, "READONLY") {
                        d += 1;
                    }
                    default = Some(p.text(e + 1, d).text);
                    e = d;
                }
                let output = (e..b).any(|x| p.is(x, "OUTPUT") || p.is(x, "OUT"));
                if (e..b).any(|x| p.is(x, "READONLY")) {
                    return p.unsupported(a, "table-valued parameters");
                }
                params.push(Param {
                    name: p.text_of(a).to_ascii_lowercase(),
                    type_name,
                    mode: if output { "INOUT" } else { "IN" }.into(),
                    default,
                });
            }
            p.at = as_at + 1;
            let body = p.list(&[])?;
            Ok(Routine {
                is_function,
                params,
                body,
            })
        }
    }
}

fn matching(p: &Parser, open: usize) -> usize {
    let mut depth = 0;
    for i in open..p.toks.len() {
        if p.punct(i, "(") {
            depth += 1;
        } else if p.punct(i, ")") {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    p.toks.len()
}

/// The arguments of a call statement: `CALL x(a, b)`, `SELECT x(a)`, `EXEC x @p = a, b`.
/// Each is `(name, expression)`; the name only for T-SQL named arguments.
pub fn parse_call(call: &str, flavor: Flavor) -> Vec<(Option<String>, String)> {
    let p = Parser::new(call.trim().trim_end_matches(';'), flavor);
    let n = p.toks.len();
    let exec = p.is(0, "EXEC") || p.is(0, "EXECUTE");
    let ranges: Vec<(usize, usize)> = if exec {
        // After the (possibly dotted) name.
        let mut i = 1;
        while i < n && matches!(p.toks[i].kind, TokKind::Word | TokKind::Quoted) {
            i += 1;
            if p.punct(i, ".") {
                i += 1;
            } else {
                break;
            }
        }
        p.split_commas(i, n)
    } else {
        match (0..n).find(|&i| p.punct(i, "(")) {
            Some(open) => p.split_commas(open + 1, matching(&p, open)),
            None => Vec::new(),
        }
    };
    ranges
        .into_iter()
        .map(|(a, b)| {
            // `@x OUTPUT` (or `OUT`) passes a variable: the value is the variable.
            let b = if exec && b > a + 1 && (p.is(b - 1, "OUTPUT") || p.is(b - 1, "OUT")) {
                b - 1
            } else {
                b
            };
            if exec && p.toks[a].kind == TokKind::Var && p.punct(a + 1, "=") {
                (
                    Some(p.text_of(a).to_ascii_lowercase()),
                    p.text(a + 2, b).text,
                )
            } else {
                (None, p.text(a, b).text)
            }
        })
        .collect()
}
