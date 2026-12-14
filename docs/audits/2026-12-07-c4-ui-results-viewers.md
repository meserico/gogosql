# Audit: Interface: result viewers, compare, plans, charts (cycle 4)

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit cycle 4: gogosql-ui results/ (all but grid.rs, grid_tools.rs)

Files read completely with the Read tool (line ranges):
mod.rs 1-400, 401-649; chart.rs 1-400, 400-799, 800-1052; value_viewer.rs 1-420, 420-825;
geometry.rs 1-400, 400-708; map_tiles.rs 1-285; plan_graph.rs 1-400, 400-646; plan.rs 1-300,
300-572; column_filter.rs 1-400, 400-641; compare.rs 1-532; copy.rs 1-318; text_formats.rs 1-355;
referenced.rs 1-342; cards.rs 1-301; file_io.rs 1-263; statistics.rs 1-215; record_view.rs 1-179;
aggregates.rs 1-136.

Earlier fixes checked and still holding: column_filter literal double quoting, LIKE wildcard
escaping, linear `like_match`, one case rule grid/SQL, `inf`/`NaN` quoted; chart projection cached
per data version and finite-only axis with bounded ticks; map tile LRU cache (256) and host-only
logging; IN-list dedup by HashSet; XML forbidden characters hex-encoded; value viewer prepared on a
background thread with 1 MiB caps and bounded image decode; exact integer/decimal compare;
`file_io::error_text` keeps arguments; record view Escape cancels; plan layout cached once per
plan; SVG/PNG/plan exports written off the UI thread. Incomplete: see the per-frame items below
(`mod.rs` grid list, plan table) that cycle 2 listed.

## Summary: 2 alta, 7 media, 13 bassa

### [ALTA] Value viewer XML formatter allocates quadratic memory: an HTML/XML cell can exhaust RAM
`crates/gogosql-ui/src/results/value_viewer.rs:598-635` (`pretty_xml`), called at `:109`

`pretty_xml` writes `"  ".repeat(depth)` before every tag and never caps its output; the
`MAX_SHOWN_CHARS` cap is applied only after the whole string is built (`.map(&mut capped)`).
Every tag that is not `</…>`, `/>`, `<?` or `<!` increases `depth`, so unclosed or void tags
(`<br>`, `<p>`, `<li>`, `<img …>` in HTML) or deep nesting make the indentation grow with each
line. Output size is about 2·Σdepth: a 100 KB HTML cell with 30 000 `<br>` produces ~900 MB;
1 MB of `<a>` gives ~10^11 bytes. Scenario: a CMS table with an HTML `body` column, user opens
View value; the background thread allocates until the process aborts (allocation failure kills
the whole app, unsaved scripts lost).
Fix: stop as soon as `out.len()` exceeds the shown cap (return the cut text and set `text_cut`),
and cap the indentation depth (e.g. 64 levels). Add a test with 50 000 `<br>`.

### [ALTA] Result compare reports different blobs (and long binary keys) as equal
`crates/gogosql-ui/src/results/compare.rs:89` (`equal` fallback), `:169-174` (`key_of`); uses
`copy::display` (`copy.rs:52-62`), which keeps only the first 64 bytes of a blob plus "…"

`equal` falls back to `a == b || display(a) == display(b)`. For two `Bytes` values that share
their first 64 bytes, `a == b` is false but both displays are `0x<128 hex>…`, so the cell counts
as Same. Rows keyed on a binary column (hashes, `varbinary` ids longer than 64 bytes) are matched
through the same truncated text, so different rows pair up. Scenario: compare two results of
`SELECT id, document FROM files` after an update that changed bytes past offset 64: every row
shows "=", the diff hides the change (wrong result).
Fix: compare `Bytes` by value only (no text fallback), and build keys from `full_text` (or hash
the values) instead of `display`. Add a test with two 100-byte blobs differing at the end.

### [MEDIA] Contains / starts / ends with / LIKE write `LOWER(column)` on non-text columns
`crates/gogosql-ui/src/results/column_filter.rs:352-361` (`like`, `like_text`)

The module rule (and its test at `:585`, "no LOWER: it does not exist for dates on every
engine") keeps `LOWER` off non-text columns, but `like` and `like_text` always use
`LOWER({plain_column})`, whatever `kind`. On PostgreSQL `lower(integer)` / `lower(date)` do not
exist and DuckDB no longer casts implicitly to VARCHAR. Scenario: in the data editor, a Contains
"2024" filter on a `date` or `int` column, then "Use the column filter as WHERE": the reload fails
with "function lower(date) does not exist", although the grid filtered fine.
Fix: for non-text kinds write the column cast to text through the dialect (add a
`cast_to_text` hook if none exists) and compare without `LOWER`, or disable these operators on
non-text columns with the reason; add SQL tests per kind.

### [MEDIA] "Show the linked record" closes the grid's "Load more" cursor
`crates/gogosql-ui/src/results/referenced.rs:165-167`; `gogosql-data/src/session.rs:852-853`

The lookup runs through `session.execute`, and `execute_once` starts with
`close_all_cursors` ("Running anything closes the cursors kept open by earlier runs"). The
session is the one that produced the grid, so following a foreign key from a truncated result
silently drops the server cursor: the grid's "Load more" no longer works. The lookup is a
read-only SELECT; the session already has `with_read_connection`, which leaves cursors open.
Fix: run the lookup through `with_read_connection` (driver query) instead of `execute`, and add a
test that a cursor survives a lookup.

### [MEDIA] Compare re-runs the whole diff on the UI thread on every frame of a tolerance drag
`crates/gogosql-ui/src/results/compare.rs:327-338`, `:350-352`, `refresh` at `:257-289`

`DragValue` reports `changed()` on each frame of a drag, `dirty` is set, and `refresh()` runs
`diff` over both full results (hash of every key, `equal` per cell, `display` allocations) on the
UI thread, frame after frame. Key/ignore checkboxes do it once each, also synchronously. With two
100k-row results the window freezes while the user drags the tolerance. Breaks "the interface
never blocks".
Fix: recompute only on `drag_stopped()`/`lost_focus()` for the tolerance and run `diff` as a
background task (results are `Arc`-backed), showing a spinner until it returns.

### [MEDIA] JSON tree search walks the whole document on every frame, with allocations
`crates/gogosql-ui/src/results/value_viewer.rs:457-468`, `:532-540`, `:550`

The parsed `tree` is not capped. With a search text, every frame calls `json_node` from the root,
which calls `json_mentions` on each visible node's subtree; `json_mentions` lowercases every key
(`to_lowercase`) and serialises+lowercases every leaf (`to_string().to_lowercase()`). The root
alone scans the entire document each frame, and nested open nodes scan their subtrees again
(O(n·depth) per frame). A 20 MB JSON cell makes the viewer freeze while a search is typed or
shown. Fix: compute the set of matching paths once per needle change (on a thread or once), and
draw from it; cache lowercased leaves.

### [MEDIA] Geometry view rebuilds and paints every vertex every frame
`crates/gogosql-ui/src/results/value_viewer.rs:640-723` (`geometry_ui`)

Each frame collects a new Mercator vector (`merc`) or `all` for the whole geometry, refits the
view, allocates one `Vec<Pos2>` per part, and paints a circle for every vertex (`circle_filled`
per point). Decoded geometries are not capped: a country or coastline polygon with 500k vertices
means 500k circles tessellated each frame and stutter while the viewer is open. Rule 4.
Fix: compute the screen points once per rect size and cache them in `ValueViewer`; draw vertex
dots only below a threshold (e.g. 2 000 points), and simplify parts to the pixel grid.

### [MEDIA] Record view formats every editable cell in full on every frame
`crates/gogosql-ui/src/results/record_view.rs:120-124`

`d.get_temp(id).unwrap_or_else(|| full_text(value))` runs every frame for every writable field
the user has not typed into: the full text (or the full hex of a blob: 2 bytes per byte plus
`0x`) is allocated and laid out in a single-line `TextEdit` per frame. A row with a 10 MB blob
allocates ~20 MB per frame in the record view. Fix: show a capped/display text until the field
gets focus, and only then seed the editor with `full_text` (as the grid editor does).

### [MEDIA] Messages and text-result tabs lay out unbounded content every frame; hint formats run on the UI thread
`crates/gogosql-ui/src/results/cards.rs:121-127` (`messages`), `:155-167` (`text_result`);
`crates/gogosql-ui/src/results/text_formats.rs:266-308` (`by_hint`), called from
`documents/sql_editor/studio.rs:1003-1011` when a result arrives

`messages` adds one wrapped label per message inside a plain `ScrollArea` (no `show_rows`), so a
batch printing 50 000 messages is laid out in full each frame (the Messages panel caps at 2 000,
this tab does not). `text_result` puts the whole `/*csv*/` text (megabytes for a large result)
into a `TextEdit`, re-hashed and laid out every frame, while the value viewer caps at 1 MiB for
that reason. `by_hint` formats the whole result set (plus a `Vec<Vec<&Value>>` copy of the row
refs) synchronously when the result is polled. Fix: show messages with `show_rows`, cap the
shown text like the value viewer (Copy keeps the whole text), and build the hint text in the
background task that produced the result.

### [BASSA] `IN` / `NOT IN` with an empty list writes `col IN ()`
`crates/gogosql-ui/src/results/column_filter.rs:370-378`

An enabled IN condition with an empty value (or only commas/spaces) yields `col IN ()`, a syntax
error on every engine, when used as WHERE in the data editor; the grid shows no rows. Fix: write
`1 = 0` / `1 = 1` for an empty IN / NOT IN (and match it in `matches_prepared`), or skip the
condition; test it.

### [BASSA] WHERE preview without a dialect does not double embedded quotes in column names
`crates/gogosql-ui/src/results/column_filter.rs:443`

`format!("\"{}\"", column.name)` leaves a `"` inside a name unescaped; `copy.rs:185` already
doubles it. The preview is copyable SQL. Fix: share one ANSI identifier quoting helper.

### [BASSA] Chart and plan exports bypass the file_io facade
`crates/gogosql-ui/src/results/chart.rs:892-948`, `crates/gogosql-ui/src/results/plan.rs:260-280`

`file_io` claims to own the rule "work runs as a background task, shows in the Task Center",
yet SVG/PNG chart export and plan SVG export spawn raw threads with their own channels/mutexes.
They do not show in the Task Center and duplicate the status plumbing (rule 5). Fix: use
`file_io::spawn_write_with` and `tasks::take_finished` as the value viewer does.

### [BASSA] Per-frame work still left from cycle 2
`crates/gogosql-ui/src/results/mod.rs:441` (`self.grids()` formats every grid tab title each
frame, although only read when a context menu opens), `crates/gogosql-ui/src/results/plan.rs:330-356`
(Table mode flattens the plan, sums shares and builds headers each frame), `plan.rs:472-473`
(`totals` flattens both plans each frame in Compare), `plan_graph.rs:416-489` (the diagram paints
and `ui.interact`s every node and walks `node_at` per node each frame with no visibility culling,
unlike the flame graph). Fix: build the grid list inside the menu closure, cache the flattened
lines/totals in `PlanView`, cull diagram nodes with `ui.is_rect_visible`.

### [BASSA] Dead public function `plan_graph::weight`
`crates/gogosql-ui/src/results/plan_graph.rs:10-14`

No caller outside itself (its rule is duplicated inside `PlanLayout::new`'s `walk`). Remove it.

### [BASSA] Selection "distinct" count merges blobs that share their first 64 bytes
`crates/gogosql-ui/src/results/aggregates.rs:48`

`distinct.insert(display(v))` uses the truncated blob display, so distinct blobs count as one;
it also stores a full copy of every text value. Fix: hash `full_text` (or a hash of the value)
instead.

### [BASSA] JSON copy fallback loses columns with duplicate names
`crates/gogosql-ui/src/results/copy.rs:143-146`

`object.insert(c.name.clone(), …)` overwrites: `SELECT a.id, b.id` keeps one `id`. Fix: suffix
duplicates (`id`, `id_2`) as the transfer formats do, or write an array per row.

### [BASSA] `read_limited` checks the size, then reads without a bound
`crates/gogosql-ui/src/results/file_io.rs:50-61`

`metadata().len()` is 0 for pipes and devices (`/dev/zero`, a FIFO) and a file can grow between
the check and `fs::read`. Fix: `File::open(..)?.take(limit + 1).read_to_end` and refuse when more
than `limit` bytes arrive.

### [BASSA] `decode_image` holds three full copies of a large image
`crates/gogosql-ui/src/results/file_io.rs:196-201`

`decode()` (bounded by `MAX_IMAGE_ALLOC`), then `to_rgba8()` copies, then
`ColorImage::from_rgba_unmultiplied` copies again: an 8192² image peaks at ~768 MB. Fix:
`into_rgba8()` and build the `ColorImage` from the owned buffer.

### [BASSA] Non-finite coordinates collapse the geometry drawing
`crates/gogosql-ui/src/results/geometry.rs:495-501` (WKT parse accepts `inf`/`NaN`), `:219-224`,
`:345-350`, `:420-425` (binary decoders); drawn at `value_viewer.rs:697-713`

`"POINT(inf 0)"` or a NaN coordinate (other than POINT EMPTY) makes `span` infinite or NaN, so
every point maps to NaN/0 and the shape disappears. Fix: drop non-finite points in the decoders
(or treat the geometry as not decodable) and test it.

### [BASSA] Compare ignores columns that exist only in the right result
`crates/gogosql-ui/src/results/compare.rs:103-127`, `:369-431`

Columns are driven by the left result; a column added on the right is neither shown nor counted,
so rows can be "Same" while the right side has extra data. Fix: append right-only columns,
marked as changed for matched rows.

### [BASSA] Tolerance compare treats NaN differently from exact compare
`crates/gogosql-ui/src/results/compare.rs:79-83` vs `:88`

Without tolerance NaN equals NaN; with any tolerance `(NaN - NaN).abs() <= tol` is false, so the
same rows flip to Changed. Fix: apply the NaN rule in the tolerance branch too.

### [BASSA] SVG exports keep control characters
`crates/gogosql-ui/src/results/chart.rs:647-651`, `plan_graph.rs:288-293`

Chart labels (cell values) and plan details can carry C0 control characters that XML 1.0
forbids; the SVG then fails to open. `text_formats::xml_forbidden` already exists. Fix: share
one XML escape that drops/replaces forbidden characters.

### [BASSA] Small silent limits and edge cases in the viewers and text formats
`value_viewer.rs:573` (JSON tree arrays stop at 5 000 items with no "…N more" row),
`text_formats.rs:53` (an empty separator makes `contains("")` true, so every field is quoted),
`text_formats.rs:295` (`/*json*/` falls back to an empty text on a transfer error, no message).
Fix: show the cut, treat an empty separator as none, and surface the error text.

## Resolution

All 22 fixed: linear, bounded XML/HTML formatting; result compare uses full values and full-value keys; text filters cast non-text columns per engine; linked-record lookups keep Load more cursors; compare, JSON search, geometry, record view, messages and text results no longer redo work per frame; plan views cached and culled; one XML escape; chart and plan exports written as Task Center tasks.
