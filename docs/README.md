# GoGoSql documentation

## Features

What GoGoSql does today, area by area.

| Document | Covers |
|---|---|
| [Connections](features/connections.md) | Connection editor, SSH, SSL, proxies, folders, environments and safety rules |
| [Work sessions](features/workspaces.md) | Switchable sets of connections, tabs and layout, restored at start-up |
| [SQL editor](features/sql-editor.md) | Running statements, transactions, parameters, completion, snippets, history |
| [Results and data editing](features/results-and-data-editing.md) | The grid, filters, value viewer, editing, foreign keys, data editor |
| [Charts, reports and dashboards](features/charts-and-reports.md) | Charts from results, reports, dashboards |
| [Execution plans](features/execution-plans.md) | Explain, plan views, plan comparison, statistics |
| [Object explorer](features/object-explorer.md) | The tree, properties, designers and editors, scripting, maintenance, debugger |
| [ER diagram and query builder](features/er-diagram-and-query-builder.md) | Diagrams, editing, export, the visual query builder |
| [Import, export and compare](features/import-export-and-compare.md) | File formats, transfers between databases, schema and data compare |
| [Server administration](features/administration.md) | Activity, backup and restore, users and roles, server views |
| [Search and navigation](features/search-and-navigation.md) | Open anything, search in data and definitions, bookmarks |
| [Preferences and accessibility](features/preferences.md) | Appearance, keyboard shortcuts, screen readers, lock |
| [MCP server](features/mcp-server.md) | Letting AI agents use GoGoSql, within the powers you grant |
| [Plugins](features/plugins.md) | Installing and using sandboxed plugins |
| [Updates](features/updates.md) | Checking for, downloading, verifying and installing new versions |

[Roadmap](roadmap.md): what is not done yet, or only in part.

[Code audits](audits/index.md): every audit run on the code, its findings by severity and how each was fixed.

## Development

| Document | Covers |
|---|---|
| [Architecture](development/architecture.md) | Crates, design patterns, rules the code keeps |
| [Plugin API](development/plugin-api.md) | Manifest, ABI, dialogs and limits for plugin authors |
| [Testing](development/testing.md) | Live-test areas, engines, containers and the change map |
| [Packaging and releases](development/releasing.md) | Packages, signing, versions, release workflow, screenshots |
| [Interface crate](../crates/gogosql-ui/ARCHITECTURE.md) | Modules of `gogosql-ui` |

Building, testing and releasing are in the [README](../README.md) at the root.

`screenshots/` holds the images used by the feature documents; `python gogosql-cmd.py
screenshots` regenerates them.
