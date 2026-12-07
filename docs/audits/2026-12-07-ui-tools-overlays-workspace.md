# Audit: Interface: tools, overlays, admin, workbench, workspace, widgets

Date: 2026-12-07. Severity: ALTA (high), MEDIA (medium), BASSA (low).

# Audit r3: gogosql-ui tools/, overlays/, admin/, workbench/, workspace/, widgets.rs, accordion.rs, icons.rs

## Findings

**Summary**: 2 alta, 7 media, 5 bassa

Note: this area is about 35k lines. The checks were done by pattern (SQL building, quoting, slicing,
unwrap/expect, colours, unlocalized literals, text fields without a name, per-frame work), and the
hot paths each check led to were read in full. Files not reached by a pattern were not read line by
line.

### [ALTA] Data search builds its LIKE literal by hand: wrong results and quote break-out on MySQL
`crates/gogosql-ui/src/overlays/search.rs:166-173` (used at 186-202)
The pattern is built as `'%' + text.replace('\'', "''") + '%'` instead of going through the dialect.
1. On MySQL/MariaDB, where backslash escapes are on by default, a search text such as `\' OR 1=1 -- `
   becomes `'%\'' OR 1=1 -- %'`. The `\'` closes nothing, so the text ends the literal and runs as
   SQL inside `SELECT COUNT(*) ... WHERE ...`. A plain trailing `\` also breaks the statement.
2. `%` and `_` are not escaped, so searching for `50%` or `a_b` matches far more rows than asked.
   The hit counts it reports are wrong.

Fix: build the literal with `dialect.escape_literal` / `format_literal`, escape `%`, `_` and the
escape character, and add `ESCAPE '\'`. Better still, bind it as a parameter. Add a unit test that
uses a backslash and a `%`.

### [ALTA] Fake data picks each column of a composite foreign key on its own
`crates/gogosql-ui/src/admin/fake_data.rs:313-330` and `225-228`
For a foreign key on `(a, b)`, each column gets its own `SELECT DISTINCT` and its value is picked at
random from its own list (`rng.pick(vals)` per column). The pair produced usually does not exist in
the parent table, so the generated INSERT script fails on every row with a foreign-key violation.
Fix: per foreign key, run one query `SELECT DISTINCT a, b FROM parent` and pick one tuple per row
for all of its columns. Add a test with a composite key.

### [MEDIA] Fake data reads the whole referenced column into memory and only then keeps 5000 values
`crates/gogosql-ui/src/admin/fake_data.rs:319-329`
`conn.query` buffers every distinct value of the parent column (millions on a large table), and
only then calls `.take(5000)`. Fix: put the limit in the SQL (dialect row limit), or use the
streaming/batched reader.

### [MEDIA] Data compare holds both whole tables and every generated statement in memory
`crates/gogosql-ui/src/admin/data_compare.rs:101-182`
- `source_rows`, `target_rows` and a `HashMap<String, &Vec<Value>>` keyed by joined strings are all
  fully materialised.
- `seen` holds every source key a second time.
- Every INSERT/UPDATE/DELETE is a `String` kept in `Outcome`.

On tables of a few million rows this takes gigabytes, against rule 4 ("stream instead of
buffering"). Fix: read both sides ordered by the key and merge them in one streaming pass, writing
statements to a spool file, or at least hash only the target side and stream the source.

### [MEDIA] Data compare: NULL keys produce `col = NULL` and colliding keys
`crates/gogosql-ui/src/admin/data_compare.rs:117-127, 132-137`
- `key_of` maps NULL to `""` (`unwrap_or_default`), so a NULL key and an empty-string key are the
  same row.
- `where_of` writes `col = NULL`, which matches nothing, so the UPDATE or DELETE silently does
  nothing.

Fix: give NULL its own marker in the key, and write `col IS NULL` in `where_of`.

### [MEDIA] MCP allowed-connections field cannot be typed into
`crates/gogosql-ui/src/workspace/mcp_settings.rs:93-100`
The text is rebuilt every frame from the vector (`join(", ")`), and every change is split, trimmed
and filtered back into it.
- Typing `a,` becomes `["a"]`, and the next frame shows `a` again, so the comma disappears and a
  second connection can only be pasted.
- A connection whose name contains a comma can never be listed.
- The field also allocates a string every frame, and it has no accessible name (see below).

Fix: keep an edit buffer in the view state, and parse it on change or when focus is lost. Better, use
a multi-select of the saved connections.

### [MEDIA] Text fields without an accessible name
Fields with no `labelled_by` or accesskit label:
- `workbench/templates.rs:175,178` (template name and trigger)
- `tools/connections.rs:244` (rename folder) and `:435` (move to folder)
- `tools/explorer_layouts.rs:523` (rename folder)
- `workspace/mcp_settings.rs:94` (allowed connections) and `:89` (DragValue, max rows)
- `admin/data_compare.rs:319` (target table)

The label is drawn next to each field but is not attached to it, which breaks the "every widget has
an accessible name" convention. `combo_accessible_names.rs` only covers combos. Fix: add
`.labelled_by(label.id)`, or a `widgets::named_text_edit` helper, and extend the test to
TextEdit/DragValue.

### [MEDIA] Explorer does heavy per-frame, per-node allocation in the tree walk
`crates/gogosql-ui/src/tools/explorer.rs:718, 740-753, 133-150, 1050-1054`
Every frame:
- the filter is lowercased again;
- the favourites `Vec` is cloned into a new `HashSet`;
- the hidden pattern list is cloned.

Then, per visible node:
- `ViewOptions::keeps` lowercases the node name and every hidden pattern;
- `wildcard` collects both into `Vec<char>`;
- with favourites-only on, it runs two `format!("{id}/")` per favourite;
- `node_caption(node).to_lowercase()` allocates again.

On schemas with thousands of objects this is many allocations each frame, against rule 4. Fix:
build `ViewOptions` (with lowercased, pre-compiled patterns) only when prefs or the connection
change, and cache the per-node lowercased names or the keep/visible decision by `tree.version`,
the same way `visible_set` already is.

### [MEDIA] Wildcard matcher is exponential and duplicated
`crates/gogosql-ui/src/tools/explorer.rs:211-226` and `admin/schema_compare.rs:108-118`
Both are naive recursive backtracking matchers. A hidden-object pattern such as `*a*a*a*a*a*b` on a
long name with many `a`s takes exponential time. In the explorer this runs per node per frame (see
above), so a pattern like that can freeze the UI. The two copies also differ: one does substring
matching when there is no wildcard, the other is case-insensitive. That breaks rule 5. Fix: one
shared linear-time glob matcher (the iterative two-pointer algorithm with star backtracking) in a
shared helper, with tests, used by both.

### [MEDIA] Query History searches the store on the UI thread
`crates/gogosql-ui/src/tools/history.rs:45-48, 183-186`, `stores.rs:292-298`
- `search_history` runs on the UI thread. On first use it reads and parses the whole history file,
  then lowercases and clones every matching entry before `.take(500)`. It also shares a mutex with
  the background writer.
- `delete_history` writes the file synchronously on the UI thread.

Both break "the interface never blocks". The list also draws all 500 rows every frame without
`show_rows`, formatting a meta string per row and cloning up to 1200 chars of SQL into
`on_hover_text` for every row on every frame.

Fix:
- run the search as a background task, and put the limit inside `search` before cloning;
- send deletes through the store writer;
- use `ScrollArea::show_rows`, with the first line and meta text cached per item, and
  `on_hover_ui` so the tooltip is built only on hover.

### [BASSA] Connection URL round-trip is lossy
`crates/gogosql-ui/src/workspace/url.rs:203-265`
- `format` never writes `sslmode`/`sslrootcert`/`sslcert`/`sslkey`, although `parse` reads them, so
  "Copy URL" then "paste URL" drops the TLS settings.
- IPv6 hosts are written without brackets: `::1` with no port parses back as host `::`, port `1`.
- SQLite/DuckDB `DataSource` is written unencoded, while `parse` percent-decodes it and cuts at
  `?`, so paths containing `%` or `?` change.

Fix: write the query parameters, bracket hosts that contain `:`, and encode the path. Add
round-trip tests.

### [BASSA] `split_qualified` drops doubled quote characters
`crates/gogosql-ui/src/admin/users.rs:98-111`
`"a""b"` (an identifier containing a quote) becomes `ab`, because `""` inside quotes is not treated
as an escaped quote. The same happens with ``` `` ``` and `]]`. Grants on such objects then target
the wrong name. Fix: when the next character is the same closing quote, push it and skip.

### [BASSA] Three copies of the HTML/XML escaper
`admin/er_export.rs:75-80`, `admin/docs.rs:15-20`, `workspace/mcp_tools/ops.rs:~1203-1208`
These are identical `&<>"` escapers (none of them escapes `'`). Fix: one shared helper (rule 5).

### [BASSA] Data-search hit detail shows raw SQL
`crates/gogosql-ui/src/overlays/search.rs:208-212`
`detail: filter_sql` stores the whole OR-chain of `LOWER(CAST(...)) LIKE '...'` for each hit. On wide
tables this is a large string per hit, and it is SQL text rather than the list of matching columns
the user needs. Fix: store the matching column names, or the count per column.

### [BASSA] Hard-coded unlocalized label
`crates/gogosql-ui/src/overlays/about.rs:52`
`ui.label("Rust · egui 0.38")` is a literal. It is arguably a technical name, but the egui version
is hard-coded and goes stale on the next upgrade. Fix: take the version from a build-time constant
(`env!` or `built`), or drop it.

## Resolution

13 fixed, 1 rejected as incorrect (search hit detail). Data search LIKE is escaped; fake data respects composite foreign keys and row limits; data compare handles NULL keys; MCP allowed connections picked from a list; ~80 text fields named (with a test); explorer per-frame work cached; one iterative `NamePattern` glob; URL round trip; one HTML escaper. Follow-ups: dashboards open in the background; Query History searches in the background with the limit in the store; data compare rebuilt as a streaming sorted merge with a spooled script, plus live `data_compare` tests on six engines.
