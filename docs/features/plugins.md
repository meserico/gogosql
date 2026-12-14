# Plugins

Plugins add commands, export formats and tool panels to GoGoSql. Each plugin is a WebAssembly
module that runs in a sandbox: it has no access to files, network, clock, environment or other
programs, and it can use only the abilities its manifest declares and you accept. To write one,
see [the plugin API](../development/plugin-api.md).

## Installing and managing plugins

- **Where:** Preferences ▸ Plugins
- **How:**
  - **Install from file…** picks a `.wasm` file. GoGoSql checks the plugin before copying it into
    your profile; reading, checking and copying run in the background. A new or updated plugin
    starts **disabled**. An update is copied beside the installed plugin first, then the plugin
    is disabled and its state saved, and only then are the new files moved into place, so a
    crash at any point never runs the new module with the old consents. Each module is read from disk once, in the background, and kept in
    memory until it is updated or removed.
  - Each plugin shows its id, version, author, description and the **permissions it asks for**.
  - **Enabled** turns it on: its commands appear in the **Plugins** menu of the title bar and in
    the command palette.
  - **Remove** deletes it.
  - A different build of a plugin (another module, or a hand-edited manifest beside it, told
    apart by a SHA-256 fingerprint of both) is a new plugin: it loads disabled and asks for every
    consent again, even when it was dropped into the folder by hand. Before a run the module's
    bytes are checked against the fingerprint of the build that was enabled: a module replaced on
    disk afterwards is not run (`GGS-PLG-0012`). Plugin ids are compared ignoring case, since
    `Foo` and `foo` would share one module file on Windows and macOS: installing one replaces
    the other, as a new build.
  - A module that cannot be loaded (no manifest, an id another loaded module already has, an id
    that is a Windows device name such as `con`, or two commands or export formats with one id)
    is left out and listed with the reason. The enabled state and the consents are saved
    atomically, so a crash while saving never loses them.
  - The plugin folder is opened in the background the first time a menu or the manager needs it
    (the manager shows a spinner until then); an install's swap of files and a removal run in
    the background too. Choices (enabled, consents, refusals, the export limit) are saved on the
    background writer; a save that fails is reported as "The plugin choices could not be saved."
    (`GGS-PLG-0051`) with the system's message, so a refusal is never silently forgotten. An
    answer given while an install holds the store is reported with "The plugin store is busy
    (loading or installing); try again in a moment."

| Permission | The plugin may |
|---|---|
| `grid.read` | read the results grid in front of the active SQL editor |
| `editor.read` | read the text and the selection of the active SQL editor |
| `editor.write` | insert text at the caret or over the selection |
| `query` | run SQL on the active connection, once you allow it for that connection |
| `commands` | add entries to the Plugins menu and the command palette |
| `export` | add export formats |
| `ui` | show dialogs and panels, drawn by GoGoSql |

## Export formats from plugins

A plugin with the `export` permission adds formats to the **export wizard**, listed as
"Format (Plugin name)", with the settings the format declares. The same formats can be run from
the **Plugins** menu: the settings dialog comes first, then the file to write, then the export
runs in the background.

- **Largest export file** (in the plugin's entry): the most one export may write, in MiB; `0`
  means no limit. An export that goes past it stops with an error that names the plugin
  (`Plugin "{name}": …`, with the plugin error's own code).
- A plugin built for streaming receives every row in batches, with no row limit; an older-style
  plugin receives at most 100 000 rows.

## Dialogs and panels

A plugin with the `ui` permission shows forms drawn with GoGoSql's own widgets: labels, text
fields, check boxes, choices, tables and buttons. A dialog is a window that closes when you press
a button. A **panel** is a document tab, which you can dock anywhere like any other tab; it stays
open and the plugin updates it in place, so it works as a small tool view.

## Letting a plugin query a connection

The first time a plugin with the `query` permission runs on a connection, GoGoSql asks
**Allow** or **Refuse**. On a connection in the **Production** environment you must also tick an
explicit acknowledgement. The answer is remembered for that plugin and connection;
**Connections it may query** in the plugin's entry lists them, and **Revoke** asks again next time.

A plugin can only read. Its SQL is classified the way the MCP server classifies it, and anything
that is not a read (an INSERT, a DROP, a procedure call) is refused, on every connection; reads
run in a read-only transaction that is rolled back, so a function cannot write either. On a
connection whose safety rules **Block scripts**, a text with several statements is refused. At
most 100 000 rows are fetched, and the result grids you have open on the connection stay open.

## Limits

Every run starts fresh, on a background thread, so the interface never waits for a plugin.

- **Stop:** while a plugin runs, the **Plugins** menu lists it under **Running**; its entry
  stops it. A stopped plugin ends at once, even in a loop, the query it is running is cancelled
  on the server, a dialog it waits on closes, and a notification says it was stopped.
- **Work:** about two billion instructions; an endless loop stops with an error.
- **Time:** 10 seconds, its queries included (a query still running when the time is up is
  cancelled). Waiting for you to answer a dialog does not count.
- **Queries:** at most 1 000 per run.
- **Memory:** 64 MiB, one linear memory, tables of at most 100 000 entries.
- **Output:** 32 MiB of inserted text or export output per call.
- **Notifications:** at most 10 per run.
- **Dialogs:** tables show at most 1 000 rows; only the rows in view are drawn.
- **Exports:** one table per file. Query results come back with every value as text.
