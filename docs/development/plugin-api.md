# Plugin API

How to write a GoGoSql plugin: what the user sees is described in
[Plugins](../features/plugins.md).

A plugin is a plain WebAssembly module (no WASI) run by the
[`wasmi`](https://github.com/wasmi-labs/wasmi) interpreter. It can call only the host functions
below, and only those its manifest has a permission for. The host lives in
`crates/gogosql-plugins`; the manager, menu and panels in
`crates/gogosql-ui/src/workspace/plugins.rs`. A complete example is
`examples/plugins/markdown-tools`.

## How GoGoSql checks a plugin

Installing reads the manifest, checks that the module compiles, imports nothing but `gogosql::*`
functions and exports the entry points its manifest needs, then copies it to
`<user data>/plugins/<id>.wasm`. Enabled state and query consents are kept in
`<user data>/plugins/plugins.json`, written atomically (a temporary file moved into place),
together with the SHA-256 fingerprint of the module and manifest they were given to: a module
whose fingerprint differs (an update, a file replaced by hand, a hand-edited sidecar manifest)
loads disabled with no consents. An update is staged as `<id>.wasm.staged` and
`<id>.json.staged`, the plugin is disabled and the state saved, then each staged file is renamed
over the installed one. Ids that are Windows device names (`con`, `aux.tools`, `com1`…) are
refused, and so are two commands or two export formats with the same id. A
second module whose manifest declares an id already loaded is not loaded: it is listed among the
broken plugins with the reason. The id `plugins` (in any case) is reserved for that state file.
Installing a plugin again replaces any earlier copy of it, even one dropped into the folder under
another file name.

## Manifest

JSON, carried either in a WebAssembly custom section named `gogosql.manifest` (preferred, one file)
or in a `.json` file with the same name beside the `.wasm` when installing.

```json
{
  "id": "example.markdown-tools",
  "name": "Markdown tools",
  "version": "1.0.0",
  "description": "What it does",
  "author": "Someone",
  "permissions": ["grid.read", "editor.read", "editor.write", "commands", "export"],
  "commands": [{ "id": "upper", "title": "Upper-case selection" }],
  "exportFormats": [{
    "id": "markdown", "title": "Markdown table", "extension": "md",
    "settings": [
      { "id": "null", "title": "NULL as", "type": "text", "default": "NULL" },
      { "id": "align", "title": "Alignment", "type": "choice", "choices": ["left", "center", "right"] },
      { "id": "count", "title": "Notify the row count", "type": "bool", "default": "true" }
    ]
  }]
}
```

An export format may declare `settings`, shown in the export wizard's format step. `type` is
`text`, `bool` (`default` `"true"`/`"false"`) or `choice` (`choices` required; `default` must be
one of them, the first is used otherwise). Setting ids follow the id alphabet and are unique per
format. The plugin receives them as a JSON object keyed by id, booleans as JSON booleans and the
others as strings: in the streaming header, or from `export_settings()`.

`id`, command ids and format ids use `A-Z a-z 0-9 . - _` (max 64). Commands require the `commands`
permission, export formats the `export` permission. Unknown permissions are rejected. Every command and
export format needs a non-blank `title`, and every export format a non-empty `extension` of
letters and digits (without the dot): it names the exported file.

| Permission     | Grants                                                                     |
|----------------|----------------------------------------------------------------------------|
| `grid.read`    | `grid_json`: the result grid in front of the active SQL editor             |
| `editor.read`  | `editor_text`, `editor_selection` of the active SQL editor                 |
| `editor.write` | `editor_insert`: text inserted at the caret / over the selection           |
| `query`        | `query`: run SQL on the active connection, **after the user consents for that connection** |
| `commands`     | entries in the Plugins menu and the command palette                        |
| `export`       | export formats (`gogosql_export` + `output_write`)                         |
| `ui`           | `ui_show`: dialogs described in JSON and drawn by GoGoSql                  |

## Guest ABI

All pointers and lengths are 32-bit offsets into the module's exported `memory`.

Exports the module must provide:

| Export                                         | Purpose                                           |
|------------------------------------------------|---------------------------------------------------|
| `memory`                                       | linear memory                                     |
| `gogosql_alloc(len: i32) -> i32`               | allocate `len` bytes the host will fill; ownership passes to the guest |
| `gogosql_command(id_ptr: i32, id_len: i32) -> i32` | run the command `id`; return `0` on success   |
| `gogosql_export(id_ptr: i32, id_len: i32) -> i32`  | produce the export format `id` with `output_write`; `0` on success |
| `gogosql_export_begin(ptr: i32, len: i32) -> i32`  | streaming export: `{"format":"id","columns":[…],"settings":{…}}` |
| `gogosql_export_rows(ptr: i32, len: i32) -> i32`   | one batch of rows: `[["1",null,…],…]` |
| `gogosql_export_end() -> i32`                      | the last call of a streaming export |

The command / format id itself is passed in a block obtained from `gogosql_alloc`.

**Exports.** A module exporting all three `gogosql_export_*` functions streams: one instance
receives the header, then each batch of rows as the source produces them, then the end; it keeps
its own state between those calls (it must have `grid.read`). There is no row cap; what it writes
with `output_write` is appended to the file after every call. A module without them uses the
single-call ABI: `gogosql_export(id)` reads the whole grid (at most 100 000 rows) with
`grid_json`. Exporting both is fine; the streaming one is preferred, and then `gogosql_export` is
not required.

Imports, module `gogosql`:

| Import                                 | Returns                                                     |
|----------------------------------------|-------------------------------------------------------------|
| `log(ptr, len)`                        | adds a line to the plugin log (the last line is shown when the plugin fails) |
| `notify(ptr, len)`                     | shows a notification (at most 10 per run)                   |
| `grid_json() -> i64`                   | `{"columns":["a",…],"rows":[["1",null,…],…]}` (values as text, max 100 000 rows) |
| `editor_text() -> i64`                 | the editor's whole text                                     |
| `editor_selection() -> i64`            | the selected text                                           |
| `editor_insert(ptr, len) -> i32`       | `0`, or `-1` without the permission                         |
| `query(sql_ptr, sql_len) -> i64`       | same JSON as `grid_json`, or `{"error":"…"}`                 |
| `output_write(ptr, len) -> i32`        | appends bytes to the export file                            |
| `export_settings() -> i64`             | the export format's settings as a JSON object (`export` permission) |
| `ui_show(ptr, len) -> i64`             | shows a dialog (JSON below) and answers `{"button":"id","values":{…}}`; `-2` when closed |

A function returning `i64` answers either `(ptr << 32) | len` of a block it allocated through
`gogosql_alloc` and filled (the guest owns it afterwards), or a negative code:

- `-1` the permission is not declared in the manifest,
- `-2` nothing available (no editor, no grid, no connection),
- `-3` the user refused the plugin access to this connection.

## Dialogs (`ui`)

A plugin cannot draw: it describes a dialog and GoGoSql draws it with its own widgets.

```json
{"title": "Query browser",
 "items": [
   {"type": "label", "text": "Type a query"},
   {"type": "text", "id": "sql", "label": "SQL", "value": "select 1", "multiline": true},
   {"type": "checkbox", "id": "limit", "label": "First 100 rows", "value": true},
   {"type": "choice", "id": "fmt", "label": "Format", "choices": ["table", "json"], "value": "table"},
   {"type": "table", "columns": ["id", "name"], "rows": [["1", "Ann"], ["2", null]]},
   {"type": "separator"}],
 "buttons": [{"id": "run", "label": "Run"}, {"id": "close", "label": "Close"}]}
```

`ui_show` returns when the user presses a button, with the button's id and the value of every input
(`text` and `choice` as strings, `checkbox` as booleans). Buttons call back into the plugin this way:
it acts on the answer (queries, computes) and calls `ui_show` again with new content, a table of
results for instance, until a button means "done". Closing the window answers `-2`. A dialog without
buttons gets an OK button (id `ok`, with an empty label the application shows as its own
localized "OK"; any button with an empty label shows its id); tables show at most 1 000 rows; a description is at most 1 MiB.

### Placement: modal window or docked panel

`"placement"` says where the dialog appears:

- `"modal"` (the default): a floating window that closes once a button answers.
- `"panel"`: a **document tab** of the workspace, which the user can dock anywhere (beside the
  editor, below the results, in its own window) like any other tab. It stays open after a button
  answers and after the plugin finishes; while no `ui_show` is waiting its buttons are disabled.
  The plugin's next `ui_show` with `"placement": "panel"` redraws the same tab in place (one panel
  per plugin), so a plugin can keep a tool view up to date: show results, wait for the next
  button, query, show again. Closing the tab answers a waiting `ui_show` with `-2`.

```json
{"title": "Row counter", "placement": "panel",
 "items": [{"type": "table", "columns": ["table", "rows"], "rows": [["orders", "1200"]]}],
 "buttons": [{"id": "refresh", "label": "Refresh"}, {"id": "close", "label": "Close"}]}
```

## Queries and dialogs suspend the plugin

`query` and `ui_show` do not block inside the interpreter: the plugin's call is **suspended**, the
host runs the query on the plugin's worker thread (or hands the dialog to the UI thread and waits for
the user), then **resumes** the plugin with the answer. A query's time counts against the plugin's
time budget: the query gets a cancellation token that fires when the budget runs out or the user
stops the run, and the plugin then ends. Only the time the user takes to answer a dialog does not
count. The UI never waits for either.

## Run limits

Every run gets a fresh instance (no state survives between runs) on a background thread. The
compiled module is kept (the last 8 modules, recognised by their bytes), so a run or an export
compiles it once:

- **fuel**: 2 000 000 000 units (about one per instruction); an endless loop stops with an error,
- **time**: 10 s of wall-clock time, queries included, checked at every host call, between
  slices of fuel (20 000 000 units each, so a loop that never calls the host is also checked)
  and at the end,
- **queries**: at most 1 000 per call,
- **stop**: every run carries a cancellation token (the **Plugins** menu's Stop); it is checked
  at the same points and passed to the running query,
- **memory**: 64 MiB of linear memory, one memory, at most 4 tables of at most 100 000
  entries each (a table is allocated whole when the module starts),
- **output**: 32 MiB of inserted text and export output **per call**.

In a streaming export each call (begin, every batch, end) gets the full fuel, time and output
budget again; the memory cap holds for the whole export. What each call writes goes to the file
at once, so the file can be any size, up to the plugin's *Largest export file* setting.

The UI never waits for a plugin: inserts and notifications are applied when the run finishes.

## Writing a plugin in Rust

See `examples/plugins/markdown-tools`:

```sh
rustup target add wasm32-unknown-unknown
cd examples/plugins/markdown-tools
cargo build --release --target wasm32-unknown-unknown
# install target/wasm32-unknown-unknown/release/markdown_tools.wasm
```

`cargo test -p gogosql-plugins` builds this example and runs its commands (the query browser
included, with a scripted user) and its export through the host (skipped when the wasm target is not
installed).

Any language that compiles to a plain WebAssembly module (no WASI imports) works: AssemblyScript,
Zig, C with `--target=wasm32 -nostdlib`, hand-written WAT.

## Errors

Every plugin failure the user sees carries a code and a localized message, from one type,
`PluginError` (`crates/gogosql-plugins/src/errors.rs`):

| Codes | What failed |
|---|---|
| `GGS-PLG-0001`–`0011` | the manifest: JSON, missing manifest, ids, reserved id, name, permissions, titles, repeated ids, extension, settings, an id another module already uses |
| `GGS-PLG-0020`–`0022` | the module: not valid WebAssembly, a forbidden import, a missing export |
| `GGS-PLG-0030`–`0041` | a run: stopped, time limit, fuel, output limit, too many queries, a failure status (with the last log line), a trap, no grid, no `grid.read`, export size limit, an invalid or too large dialog |
| `GGS-PLG-0050` | a plugin file that could not be read or written |
| `GGS-PLG-0051` | the plugin settings (enabled plugins, consents) could not be saved |

A dialog the plugin describes badly is not a run failure: `ui_show` answers `{"error": "..."}` and
the plugin goes on.
