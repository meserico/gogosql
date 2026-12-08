# Audit: Debugger parser, JDWP and Oracle, coverage pass (cycle 21)

Date: 2026-12-08. Severity: ALTA (high), MEDIA (medium), BASSA (low).

## Summary: 1 alta, 1 media, 5 bassa

Area: crates/gogosql-data/src: debugger/emulated/parse.rs (1-1345, all of it), debugger/jdwp.rs (1-728,
everything except tests), debugger/oracle.rs (1-953, everything except tests), errors.rs (1-359), lib.rs (1-41),
registry.rs (1-25), and the non-test helpers in testing.rs (40-249; the file is `#[cfg(test)]` only). All files
were read in full. None of the findings below repeats an earlier audit (I checked c3-debugger-jobs-completion,
data-jdwp and c10-data-admin-debugger-cancel). Every localization key and remediation key used in errors.rs is
present in all five resource files.

### [ALTA] T-SQL `DECLARE @v type` followed by a SELECT on the next line swallows the SELECT
`crates/gogosql-data/src/debugger/emulated/parse.rs:461` (used from `ms_declare`, line 1042)

**What is wrong:** `statement_end` treats `SELECT` as a continuation of a statement whose first word is `DECLARE`
(`"DECLARE" => w == "SELECT"`). `ms_declare` calls `statement_end(start + 1, "DECLARE")` for variable
declarations, so the SELECT that comes next becomes part of the DECLARE. The cursor path does not depend on
this rule: it calls `statement_end(.., "SELECT")`. So the rule only ever fires on variable declarations, and
there it is always wrong.

**Failure scenario:** a very common T-SQL body without semicolons:
```
DECLARE @a INT
SELECT @a = COUNT(*) FROM t WHERE x = 1
```
This parses as a single `Declare` with `type_name = "INT SELECT @a"` and default `COUNT(*) FROM t WHERE x = 1`.
The SELECT statement disappears, and the emulated run emits `DECLARE @a INT SELECT @a ...` (mod.rs:810).
That either fails, or runs a statement other than the one the user is stepping through. If there is no `=`, the
whole SELECT becomes the type name. No test covers this: MS_PROC in tests.rs has a `WHILE` after its
DECLARE.

**Fix:** remove the `"DECLARE" => w == "SELECT"` arm. If the arm was meant for `DECLARE c CURSOR FOR SELECT`,
that case already goes through the `"SELECT"` first word. Add a parse test with `DECLARE @a INT\nSELECT @a = 1`
that expects two nodes.

### [MEDIA] The Oracle debugger's JDWP socket has no read or write timeout: Drop can block forever
`crates/gogosql-data/src/debugger/oracle.rs:768-773, 945-951` (and `jdwp.rs:441-470`)

**What is wrong:** the accepted stream is switched back to blocking mode and never gets
`set_read_timeout`/`set_write_timeout`. `Client::command` loops on `read_packet` until the reply arrives.
`Drop for OracleProtocol` sends `VM_DISPOSE` and `abort` sends `VM_EXIT`. Both wait for a reply with no limit.

**Failure scenario:** the database host disappears without sending a FIN (network drop, VPN or NAT timeout, a
killed VM). The debugger session is then closed or dropped without going through the interrupt handle, and
the thread that drops `OracleProtocol` hangs indefinitely in `read_exact`.

**Fix:** set a read timeout on the stream (for example 30 s) for the dispose/exit commands in `abort` and
`Drop`. Alternatively, keep a timeout on every command except the wait inside `run_until_stop`, which already
has the interrupt handle.

### [BASSA] A cancel that arrives between accept and storing the socket is lost
`crates/gogosql-data/src/debugger/oracle.rs:747-783`

**What is wrong:** `cancelled` is checked only inside the accept loop. If the interrupt fires after `accept`
returns but before `*self.socket.lock() = ...` (line 772), the flag is set but no socket gets shut down.
`Client::open` and `run_until_stop` then block on the stream without looking at the flag again.

**Scenario:** the user presses Stop just as the session attaches. The debugger keeps waiting until the routine
reaches a breakpoint or ends.

**Fix:** right after storing the socket, check `cancelled` again: if it is set, shut the stream down and return
`ended()`.

### [BASSA] The ACL hint grants JDWP to every host (`host => '*'`)
`crates/gogosql-data/src/debugger/oracle.rs:298-304`

**What is wrong:** the remediation statement shown for ORA-24247 appends an ACE with `host => '*'`. A user who
copies it lets the account open JDWP connections to any host, which is broader than the debugger needs.

**Fix:** put the callback host (`self.host`, or the address the listener will use) into the hint, and keep `'*'`
only as a commented alternative. `OracleProbe` needs the host passed in for this, or the hint must be built
where the host is known.

### [BASSA] `parse_call` trims `OUTPUT` as a text suffix
`crates/gogosql-data/src/debugger/emulated/parse.rs:1334-1342`

**What is wrong:** `trim_end_matches("OUTPUT")` / `("output")` works on characters, not tokens. It misses
mixed case (`Output`) and the `OUT` spelling that T-SQL also accepts. It also cuts variable names ending in
those letters: `EXEC p @v = @lastoutput` passes `@last`.

**Fix:** drop the last token of the argument range when it is the word `OUTPUT` or `OUT` (`p.is(b - 1, "OUTPUT")`)
before taking the text.

### [BASSA] Unterminated quoted identifier at end of input: `name()` slices inside a multi-byte character
`crates/gogosql-data/src/debugger/emulated/parse.rs:410-416`

**What is wrong:** `name()` strips the last byte of any `Quoted` token of 2 bytes or more. At end of input the
tokenizer leaves an unterminated quoted token without its closing quote (lines 102-113). If such a token ends
in a non-ASCII character (`` `nomè ``, `[città`), `t[1..t.len()-1]` cuts inside a UTF-8 sequence and panics.
Doubled closing quotes (`[a]]b]`) are not unescaped either.

**Scenario:** routine text cut short, or hand-typed text, parsed for emulation. The panic kills the debugger
worker.

**Fix:** strip the closing quote only when it is really there (`t.ends_with(close)`), and replace the doubled
close quote with a single one.

### [BASSA] MySQL `--` comments are recognised without the required following blank
`crates/gogosql-data/src/debugger/emulated/parse.rs:50`

**What is wrong:** MySQL starts a `--` comment only when a space or control character follows it. The
tokenizer treats every `--` as a comment, so `SET x = y--1;` drops `1;` and the rest of the line. The `;` goes
with it, so this statement merges with the next one.

**Fix:** in the MySQL flavor, require `b.get(i + 2)` to be whitespace, a control character or end of input.

(Minor performance note, not counted: `run_until_stop` (line 638) and `stack` (line 830) send a
`class_signature` round trip on every stop or frame even though `routine_of` already caches each class. Caching
the display name next to the routine id would remove one JDWP round trip per frame.)

## Resolution

All 7 fixed: a T-SQL DECLARE keeps the next SELECT as its own statement; the Oracle debugger socket has read and write timeouts; Stop during attach is honoured; the ACL hint grants only the client's own host; OUTPUT/OUT are dropped as words; quoted names are parsed on characters and unescaped; a MySQL -- comment needs a blank after it.
