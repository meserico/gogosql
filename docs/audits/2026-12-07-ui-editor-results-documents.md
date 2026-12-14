# Audit: Interface: editor, results, documents

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r3: crates/gogosql-ui/src/{editor,results,documents}

## Findings

**Summary**: 1 alta, 7 media, 5 bassa

### [ALTA] Column filter SQL quotes every literal twice when a dialect is given
`crates/gogosql-ui/src/results/column_filter.rs:199-214`

`Condition::sql` calls `d.escape_literal(v)` and wraps the result in `'…'` again. But
`Dialect::escape_literal` (`crates/gogosql-sql/src/dialect.rs:235`) already returns a quoted
literal (`'abc'`, or with a prefix such as `N'…'`). `lit` and `like` assume it returns only the
escaped body. `dashboard.rs:93` and `sql_editor/studio.rs:743` use the same function correctly,
as a quoted literal.

Failure: in the data editor, set a grid filter `name = abc` and click "use grid filter"
(`documents/data_editor.rs:569`). The WHERE becomes `name = ''abc''`, which is a syntax error.
A value such as `x'' OR 1=1 --` turns into `''x'''' OR 1=1 --''`, and the user's text is run as
raw SQL instead of a literal. The preview in `grid_tools.rs:726` shows the same broken text and
copies it. No test covers it: the `writes_sql` test passes only `None` as the dialect.

Fix: use `escape_literal`'s result as is (`lit` → `d.escape_literal(v)`; `like` →
`format!("{column} LIKE {}", d.escape_literal(&pattern))`). Make the `None` branch return a
quoted literal too, so both branches share one contract. Add a test with a real dialect.

### [MEDIA] Contains / Starts with / Ends with do not escape `%` and `_` in the server SQL
`crates/gogosql-ui/src/results/column_filter.rs:233-235`

`Contains` with value `50%` becomes `LIKE '%50%%'`, and `a_b` matches `axb`. The in-memory
`matches` uses `str::contains`, so the server-side WHERE returns different rows from the grid
filter that produced it. Fix: escape `%`, `_` and the escape character, and add `ESCAPE '\'` (or
the dialect's equivalent).

### [MEDIA] In-memory LIKE has exponential backtracking and allocates per cell
`crates/gogosql-ui/src/results/column_filter.rs:119-132`, caller `results/grid.rs:608`, `grid_tools.rs:2398`

`go` retries every suffix for each `%` with no memoisation. A pattern such as `%a%a%a%a%a%b`
against long text values takes exponential time. It runs in `rebuild_view` on the UI thread for
every row, so the window freezes. Each call also lowercases and collects both the pattern and
the value into a new `Vec<char>`. `ColumnFilter::matches` builds a `Vec` of active conditions
for each row, and `passes_filter` clones every `Value` it tests (`self.value(row, c).clone()`).

Fix: use an iterative greedy wildcard matcher (O(n·m)) and lowercase the pattern once when the
filter is applied. Pass `&Value` instead of cloning, and iterate the enabled conditions without
collecting them.

### [MEDIA] Chart view clones the whole result and lays the chart out again on every frame
`crates/gogosql-ui/src/results/grid_tools.rs:2402-2411`, `results/chart.rs:741-750`

`show_chart_view` builds `Vec<Vec<Value>>` from every visible row, cloning each value, on every
frame. `chart::show` then calls `layout()`, which formats labels and creates shapes. With 100k
rows that is a multi-MB clone and allocation churn about 60 times a second while the pointer
moves or the chart repaints. This breaks the "no heavy work or allocation per frame" rule.

Fix: cache the projected rows (or borrow them through `&[&Value]`) and the `Scene` in
`ChartState`. Invalidate the cache only when the view, the zoom, the kind, the axes or the rect
size change.

### [MEDIA] Moving a chart to the script slices the editor text at a stale byte offset
`crates/gogosql-ui/src/documents/sql_editor/studio.rs:935-944`, callers `sql_editor.rs:575,639`

`statement_offset` was recorded when the query ran. If the user edits the text above it before
clicking "Save to script", the offset can fall inside a multi-byte character. Example: the
offset was 40, and the user then types `è` at byte 39. `text[..offset]` then panics, and the
whole app crashes. Even without a panic, the comment lands on the wrong line.

Fix: floor the offset to a char boundary (`text.floor_char_boundary`). Better, track the
statement through edits as the editor's decorations do, or find the statement again by its
text.

### [MEDIA] Map tile cache is unbounded and never retries failures
`crates/gogosql-ui/src/results/map_tiles.rs:26-151`

The global `HashMap<String, Slot>` keeps one GPU texture (256×256 RGBA, about 256 KiB) for
every tile URL ever seen, for the whole life of the process. Panning and zooming the map viewer
grows it without limit. `Slot::Failed` is permanent: a tile that failed once because of a
transient network error stays blank until restart. Each fetch also spawns its own thread and
builds a new `ureq::Agent`, with no connection reuse.

Fix: use a bounded LRU (for example a few hundred tiles) that drops `TextureHandle`s. Expire
`Failed` entries after a delay. Share one agent.

### [MEDIA] Printing the ER diagram blocks the UI thread on external processes
`crates/gogosql-ui/src/documents/er_print.rs:1036-1044` → `print_file_inner` (`:750-800`)

`to_pdf` and `print_file` run inside the dialog's `show`. On Windows this runs `powershell
Start-Process … .status()` once per copy, with roughly one second of PowerShell startup each
time, so 10 copies freeze the window for about 10 s. On Linux and macOS it runs `lp`/`lpr` with
`.output()`. The export path (`:871`) also builds the PDF and writes it on the UI thread. This
breaks "the interface never blocks".

Fix: run the PDF build, the write and the spooler in a background task polled each frame, as
other exports do.

### [MEDIA] Debugger keys bypass `gestures.rs` and collide with the global execute shortcuts
`crates/gogosql-ui/src/documents/routine_debugger.rs:612-623` (tooltips hard-coded at `:581,588`)

The debugger reads F5, Shift+F5, F10 and F11 straight from `ui.input` while its tab is shown. It
does not go through an `AppCommand`, and it does not check focus. F5 and Shift+F5 are also
`gestures::EXECUTE` and `CANCEL_EXECUTION`. When a debugger tab and a SQL editor are both
visible in a split, pressing F5 in the editor runs the script and also resumes the debugger.
Two debugger tabs would both react too. The "F5" / "Shift+F5" tooltips are literal strings and
do not follow a rebinding.

Fix: add debugger `AppCommand`s with shortcuts in `gestures.rs`, routed to the focused debugger
document only, and build the tooltip text from the gesture.

### [BASSA] `in_list` deduplicates in O(n²)
`crates/gogosql-ui/src/results/text_formats.rs:164-181`

`seen: Vec<String>` with `contains` makes copying 50k selected cells "as IN list" take about
1.25·10⁹ string comparisons on the UI thread. Fix: track seen values in a `HashSet<&str>` (or an
index set) and keep the insertion order.

### [BASSA] Cell load/save and other file I/O run synchronously on the UI thread
`results/grid_tools.rs:1783-1803`, `results/chart.rs:790`, `results/plan.rs:256`,
`documents/er_diagram.rs:1143-1226`, `documents/dashboard.rs:189,218`,
`documents/routine_debugger.rs:222-235`

"Load from file" reads a file of any size into memory on the UI thread, so a multi-GB file
freezes the window and can exhaust memory. "Save to file" clones the blob before writing it
(`b.clone()`), where a borrow would do. The breakpoints file is written without a temp-and-rename
step. Error messages are raw `e.to_string()`, with no `GGS-` code or localization key, and the
blob save reuses the key `Chart_Saved`.

Fix: move these into background tasks, cap the size or confirm large loads, write from a borrow,
and map errors to coded, localized messages.

### [BASSA] Image decode in the value viewer has no size limit and runs on the UI thread
`crates/gogosql-ui/src/results/value_viewer.rs:57-59,412-416`

`ValueViewer::new` decodes every `Bytes` value as an image at once on the UI thread, using only
the image crate's default 512 MB allocation limit. A small highly compressed PNG can produce a
huge RGBA buffer and texture. `map_tiles::fetch` duplicates the same decode code.

Fix: decode with explicit `image::Limits` (dimensions and allocation) off the UI thread, and
share one helper.

### [BASSA] Filter WHERE preview rebuilt every frame
`crates/gogosql-ui/src/results/grid_tools.rs:726`, `documents/data_editor.rs:565-571`

`where_sql` formats every condition again on every frame while the filter panel or the data
editor toolbar is open. Fix: cache the string and refresh it when the filter changes.

### [BASSA] In-memory LIKE ignores case, but the server SQL generated from it does not
`crates/gogosql-ui/src/results/column_filter.rs:119-131` vs `:207-214`

The grid's LIKE lowercases both sides. The WHERE produced from the same filter uses plain
`LIKE`, which is case-sensitive on PostgreSQL and on Oracle, among others. The data editor
therefore returns different rows from the ones the grid showed. Fix: generate
`LOWER(col) LIKE LOWER(…)` (or the dialect's ILIKE), or make both sides behave the same way.
Document the behaviour in `docs/features`.

## Resolution

All 13 fixed: column filter quotes once and escapes LIKE wildcards with `ESCAPE '!'`; linear in-memory LIKE matcher with compiled filters; chart scene cached; stale offset in Save in script; bounded LRU map tile cache; ER print, file I/O and image decoding off the UI thread with coded errors. The debugger keys finding was completed in a follow-up (commands, shortcuts, effective-shortcut tooltips, background breakpoint loading).
