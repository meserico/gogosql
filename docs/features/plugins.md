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
    starts **disabled**. Each module is read from disk once, in the background, and kept in
    memory until it is updated or removed.
  - Each plugin shows its id, version, author, description and the **permissions it asks for**.
  - **Enabled** turns it on: its commands appear in the **Plugins** menu of the title bar and in
    the command palette.
  - **Remove** deletes it.
  - A module that cannot be loaded (no manifest, or an id another loaded module already has) is
    left out and listed with the reason. The enabled state and the consents are saved
    atomically, so a crash while saving never loses them.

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
  means no limit. An export that goes past it stops with an error.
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

- **Work:** about two billion instructions; an endless loop stops with an error.
- **Time:** 10 seconds of running time. Waiting for a query or for you to answer a dialog does
  not count.
- **Memory:** 64 MiB, one linear memory, tables of at most 100 000 entries.
- **Output:** 32 MiB of inserted text or export output per call.
- **Notifications:** at most 10 per run.
- **Dialogs:** tables show at most 1 000 rows; only the rows in view are drawn.
- **Exports:** one table per file. Query results come back with every value as text.
