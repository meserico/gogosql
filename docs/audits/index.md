# Code audits

Each audit covers one area of the code; findings are graded ALTA (high), MEDIA (medium) or BASSA (low), and every finding is fixed. Each file holds the findings and how they were resolved.

## Cycle 1 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [gogosql-data (light pass: debugger wire protocol)](2026-12-07-data-jdwp.md) | 1 | 1 | 0 | Fixed |
| [Providers: PostgreSQL, MySQL, SQL Server (light pass)](2026-12-07-providers-postgresql-mysql-sqlserver.md) | 0 | 1 | 1 | Fixed |
| [Providers: Oracle, ODBC, DuckDB, SQLite](2026-12-07-providers-oracle-odbc-duckdb-sqlite.md) | 0 | 3 | 2 | Fixed |
| [gogosql-transfer, gogosql-tunnel, gogosql-plugins](2026-12-07-transfer-tunnel-plugins.md) | 1 | 9 | 16 | Fixed |
| [gogosql-sql, gogosql-abstractions, gogosql-core, gogosql-persistence, gogosql-localization](2026-12-07-sql-abstractions-core-persistence.md) | 3 | 3 | 3 | Fixed |
| [Interface: app, state, commands, shell, docking](2026-12-07-ui-shell.md) | 1 | 9 | 8 | Fixed |
| [Interface: editor, results, documents](2026-12-07-ui-editor-results-documents.md) | 1 | 7 | 5 | Fixed |
| [Interface: tools, overlays, admin, workbench, workspace, widgets](2026-12-07-ui-tools-overlays-workspace.md) | 2 | 7 | 5 | Fixed |
| [gogosql-data (full read)](2026-12-07-data-deep.md) | 3 | 6 | 4 | Fixed |
| [Providers: all seven (full read)](2026-12-07-providers-deep.md) | 1 | 4 | 3 | Fixed |
| [Scripts, CI, installers, docs](2026-12-07-scripts-ci-docs.md) | 0 | 6 | 9 | Fixed |

## Cycle 2 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: tools, overlays, admin (cycle 2)](2026-12-07-c2-ui-tools-overlays-admin.md) | 0 | 4 | 3 | Fixed |
| [gogosql-sql formatter, splitter, SQLite rebuild (cycle 2)](2026-12-07-c2-formatter-splitter-rebuild.md) | 1 | 1 | 1 | Fixed |
| [MCP guard, SQL readers, core, abstractions (cycle 2)](2026-12-07-c2-mcp-guard-readers-core.md) | 6 | 7 | 5 | Fixed |
| [Interface: workspace, MCP server, workbench, widgets (cycle 2)](2026-12-07-c2-ui-workspace-workbench.md) | 1 | 15 | 8 | Fixed |
| [Interface: documents and editor (cycle 2)](2026-12-07-c2-ui-documents-editor.md) | 1 | 1 | 3 | Fixed |
| [Interface: query builder, debugger, object editor, reports, printing (cycle 2)](2026-12-07-c2-ui-documents-large.md) | 3 | 7 | 8 | Fixed |
| [Interface: results grid, charts, plans (cycle 2)](2026-12-07-c2-ui-results.md) | 4 | 8 | 14 | Fixed |
| [Providers: Oracle and MySQL full read (cycle 2)](2026-12-07-c2-oracle-mysql.md) | 0 | 8 | 4 | Fixed |

## Cycle 3 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Providers: PostgreSQL and SQL Server (cycle 3)](2026-12-07-c3-postgresql-sqlserver.md) | 0 | 6 | 6 | Fixed |
| [gogosql-transfer and the import/export wizards (cycle 3)](2026-12-07-c3-transfer-wizards.md) | 1 | 9 | 13 | Fixed |
| [Interface: shell, state and main tools (cycle 3)](2026-12-07-c3-ui-shell-tools.md) | 1 | 11 | 10 | Fixed |
| [gogosql-data and gogosql-persistence (cycle 3)](2026-12-07-c3-data-persistence.md) | 2 | 6 | 6 | Fixed |
| [Debugger, jobs, completion, admin (cycle 3)](2026-12-07-c3-debugger-jobs-completion.md) | 1 | 8 | 13 | Fixed |
| [SQLite, DuckDB, ODBC, SSH tunnel, plugins (cycle 3)](2026-12-07-c3-sqlite-duckdb-odbc-tunnel-plugins.md) | 2 | 5 | 8 | Fixed |

## Cycle 4 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: overlays and dialogs (cycle 4)](2026-12-07-c4-ui-overlays.md) | 0 | 9 | 7 | Fixed |
| [Interface: SQL editor and documents (cycle 4)](2026-12-07-c4-ui-sql-editor-documents.md) | 1 | 12 | 11 | Fixed |
| [Interface: results grid (cycle 4)](2026-12-07-c4-ui-results-grid.md) | 0 | 4 | 9 | Fixed |
| [Interface: result viewers, compare, plans, charts (cycle 4)](2026-12-07-c4-ui-results-viewers.md) | 2 | 7 | 13 | Fixed |
| [Interface: workbench and administration tools (cycle 4)](2026-12-07-c4-ui-workbench-admin.md) | 2 | 8 | 12 | Fixed |

## Cycle 5 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [gogosql-sql (cycle 5)](2026-12-07-c5-sql.md) | 2 | 5 | 5 | Fixed |
| [Providers: MySQL and Oracle (cycle 5)](2026-12-07-c5-mysql-oracle.md) | 0 | 4 | 4 | Fixed |
| [Interface: code editor and workspace/MCP (cycle 5)](2026-12-07-c5-editor-workspace.md) | 0 | 7 | 14 | Fixed |

## Cycle 6 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Providers: PostgreSQL and SQL Server (cycle 6)](2026-12-07-c6-postgresql-sqlserver.md) | 0 | 3 | 7 | Fixed |
| [gogosql-data and gogosql-persistence (cycle 6)](2026-12-07-c6-data-persistence.md) | 1 | 3 | 7 | Fixed |
| [Core, abstractions, localization, app (cycle 6)](2026-12-07-c6-core-localization.md) | 0 | 3 | 10 | Fixed |

## Cycle 7 (2026-12-07)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [gogosql-transfer and the import/export wizards (cycle 7)](2026-12-07-c7-transfer-wizards.md) | 2 | 6 | 15 | Fixed |
| [Interface: shell, app and tools (cycle 7)](2026-12-07-c7-ui-shell-tools.md) | 1 | 4 | 8 | Fixed |
| [SQLite, DuckDB, ODBC, SSH tunnel, plugins (cycle 7)](2026-12-07-c7-sqlite-duckdb-odbc-tunnel-plugins.md) | 0 | 3 | 6 | Fixed |

## Cycle 8 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: overlays and dialogs (cycle 8)](2026-12-08-c8-ui-overlays.md) | 0 | 4 | 6 | Fixed |
| [Interface: administration tools and workbench (cycle 8)](2026-12-08-c8-ui-admin-workbench.md) | 3 | 6 | 7 | Fixed |
| [Interface: SQL editor, ER diagram, table designer (cycle 8)](2026-12-08-c8-ui-editor-er-designer.md) | 0 | 3 | 10 | Fixed |
| [Interface: query builder, dashboards, monitors and other documents (cycle 8)](2026-12-08-c8-ui-other-documents.md) | 1 | 5 | 12 | Fixed |

## Cycle 9 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: results grid, compare, charts and viewers (cycle 9)](2026-12-08-c9-ui-results.md) | 1 | 2 | 10 | Fixed |
| [Interface: editor, workspace and MCP server (cycle 9)](2026-12-08-c9-ui-editor-workspace-mcp.md) | 1 | 5 | 10 | Fixed |
| [SQL: lexer, MCP guard and read-only classifier (cycle 9)](2026-12-08-c9-sql-guard.md) | 11 | 9 | 5 | Fixed |
| [Interface: code view, keymap, preferences and connection form (cycle 9)](2026-12-08-c9-ui-code-view-prefs.md) | 1 | 4 | 5 | Fixed |

## Cycle 10 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Providers: PostgreSQL, SQL Server, DuckDB (cycle 10)](2026-12-08-c10-providers-pg-mssql-duckdb.md) | 0 | 3 | 4 | Fixed |
| [Providers: MySQL, Oracle, SQLite, ODBC drivers (cycle 10)](2026-12-08-c10-providers-mysql-oracle-sqlite-odbc-drivers.md) | 0 | 2 | 3 | Fixed |
| [Providers: MySQL, Oracle, SQLite, ODBC catalogue and DDL (cycle 10)](2026-12-08-c10-providers-mysql-oracle-sqlite-odbc-catalogue.md) | 1 | 2 | 2 | Fixed |
| [Data: session, MCP execution and persistence (cycle 10)](2026-12-08-c10-data-session-persistence.md) | 2 | 4 | 4 | Fixed |
| [Data: administration, jobs, debugger, cancellation (cycle 10)](2026-12-08-c10-data-admin-debugger-cancel.md) | 0 | 5 | 5 | Fixed |

## Cycle 11 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Transfer, SSH tunnel and plugins (cycle 11)](2026-12-08-c11-transfer-tunnel-plugins.md) | 0 | 10 | 7 | Fixed |
| [DDL: foreign-key MATCH and SQLite stored options (cycle 11)](2026-12-08-c11-ddl-foreign-key-options.md) | 0 | 1 | 2 | Fixed |
| [Core, abstractions and localization, full read (cycle 11)](2026-12-08-c11-core-abstractions-localization.md) | 0 | 2 | 8 | Fixed |
| [Interface: app, shell, tools and Oracle jobs (cycle 11)](2026-12-08-c11-ui-app-shell-tools.md) | 0 | 2 | 4 | Fixed |

## Cycle 12 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: documents (cycle 12)](2026-12-08-c12-ui-documents.md) | 1 | 2 | 4 | Fixed |
| [Interface: overlays, administration and workbench (cycle 12)](2026-12-08-c12-ui-overlays-admin-workbench.md) | 0 | 6 | 14 | Fixed |
| [Support scripts, packaging and CI (cycle 12)](2026-12-08-c12-scripts-packaging-ci.md) | 0 | 3 | 6 | Fixed |

## Cycle 13 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [SQL: MCP guard and read-only classifier, second pass (cycle 13)](2026-12-08-c13-sql-guard.md) | 5 | 4 | 5 | Fixed |
| [Interface: results and code editor (cycle 13)](2026-12-08-c13-ui-results-editor.md) | 0 | 6 | 7 | Fixed |
| [Interface: workspace and MCP server, second pass (cycle 13)](2026-12-08-c13-ui-workspace-mcp.md) | 1 | 5 | 6 | Fixed |

## Cycle 14 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [SQL: DDL generation, query reader and writer, dialects (cycle 14)](2026-12-08-c14-sql-ddl-query.md) | 0 | 7 | 4 | Fixed |
| [Data: sessions, database copy and jobs (cycle 14)](2026-12-08-c14-data-session-copy-jobs.md) | 1 | 4 | 5 | Fixed |
| [Providers: drivers and dialects (cycle 14)](2026-12-08-c14-providers-drivers.md) | 0 | 4 | 3 | Fixed |

## Cycle 15 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: documents (cycle 15)](2026-12-08-c15-ui-documents.md) | 0 | 3 | 9 | Fixed |
| [Interface: app, shell, tools, admin dialogs (cycle 15)](2026-12-08-c15-ui-app-tools.md) | 0 | 4 | 12 | Fixed |
| [Transfer, tunnels and plugins (cycle 15)](2026-12-08-c15-transfer-tunnel-plugins.md) | 1 | 9 | 9 | Fixed |
| [Interface: overlays, coverage pass (cycle 15)](2026-12-08-c15-overlays-coverage.md) | 0 | 2 | 8 | Fixed |
| [Interface: admin dialogs and demo, coverage pass (cycle 15)](2026-12-08-c15-admin-coverage.md) | 2 | 8 | 11 | Fixed |

## Cycle 16 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Data: sessions, jobs and MCP execution (cycle 16)](2026-12-08-c16-data-session-jobs.md) | 1 | 3 | 4 | Fixed |
| [Providers and vendored drivers, follow-up (cycle 16)](2026-12-08-c16-providers-followup.md) | 0 | 1 | 4 | Fixed |

## Cycle 17 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: workspace, safety and plugins (cycle 17)](2026-12-08-c17-ui-workspace.md) | 0 | 1 | 3 | Fixed |
| [SQL views, secret store and atomic writes (cycle 17)](2026-12-08-c17-sql-persistence.md) | 0 | 2 | 2 | Fixed |
| [SQL: guard, classifier, readers, formatter, coverage pass (cycle 17)](2026-12-08-c17-sql-coverage.md) | 1 | 4 | 3 | Fixed |
| [Interface: MCP server and grid, coverage pass (cycle 17)](2026-12-08-c17-mcp-grid-coverage.md) | 0 | 3 | 1 | Fixed |
| [Interface: results, workbench, widgets, coverage pass (cycle 17)](2026-12-08-c17-results-workbench-coverage.md) | 1 | 6 | 13 | Fixed |
| [DDL generation, core and persistence, coverage pass (cycle 17)](2026-12-08-c17-ddl-core-persistence.md) | 0 | 1 | 4 | Fixed |

## Cycle 18 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Regressions from cycles 15 to 17 in data, SQL and persistence (cycle 18)](2026-12-08-c18-core-regressions.md) | 0 | 2 | 5 | Fixed |
| [Providers: PostgreSQL and SQL Server (cycle 18)](2026-12-08-c18-postgresql-sqlserver.md) | 1 | 6 | 6 | Fixed |
| [Providers: MySQL, Oracle and ODBC (cycle 18)](2026-12-08-c18-mysql-oracle-odbc.md) | 1 | 4 | 3 | Fixed |
| [Providers: DuckDB and SQLite (cycle 18)](2026-12-08-c18-duckdb-sqlite.md) | 1 | 2 | 2 | Fixed |

## Cycle 19 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Providers: Oracle and MySQL dialects, DDL and plans, coverage pass (cycle 19)](2026-12-08-c19-oracle-mysql-coverage.md) | 0 | 1 | 1 | Fixed |
| [Providers: ODBC catalogue, FFI and dialect, coverage pass (cycle 19)](2026-12-08-c19-odbc-coverage.md) | 0 | 2 | 3 | Fixed |
| [Transfer: regressions from cycles 15 to 18 (cycle 19)](2026-12-08-c19-transfer-regressions.md) | 0 | 1 | 5 | Fixed |

## Cycle 20 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: regressions from cycles 16 to 19 (cycle 20)](2026-12-08-c20-ui-regressions.md) | 0 | 2 | 2 | Fixed |
| [Transfer formats, tunnels and plugins, coverage pass (cycle 20)](2026-12-08-c20-transfer-plugins-coverage.md) | 1 | 2 | 9 | Fixed |
| [Transfer service, coverage pass (cycle 20)](2026-12-08-c20-transfer-service-coverage.md) | 0 | 2 | 4 | Fixed |

## Cycle 21 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Data: drivers, completion, debugger, monitor and scripting (cycle 21)](2026-12-08-c21-data.md) | 0 | 4 | 7 | Fixed |
| [Interface documents: designer, SQL editor, ER diagram, data editor (cycle 21)](2026-12-08-c21-ui-documents.md) | 0 | 2 | 5 | Fixed |
| [Interface documents: query builder, object editors, debugger tab, coverage pass (cycle 21)](2026-12-08-c21-ui-object-editors.md) | 0 | 0 | 7 | Fixed |
| [Interface documents: monitor, dashboards, reports, printing, coverage pass (cycle 21)](2026-12-08-c21-ui-monitor-dashboards.md) | 0 | 2 | 6 | Fixed |
| [Debugger parser, JDWP and Oracle, coverage pass (cycle 21)](2026-12-08-c21-debugger-coverage.md) | 1 | 1 | 5 | Fixed |

## Cycle 22 (2026-12-08)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: regressions from cycles 20 and 21 (cycle 22)](2026-12-08-c22-ui-regressions.md) | 0 | 2 | 3 | Fixed |
| [Data, transfer and plugins: regressions from cycles 20 and 21 (cycle 22)](2026-12-08-c22-backend-regressions.md) | 1 | 1 | 2 | Fixed |
| [Transfer, plugins and localization: regressions, coverage pass (cycle 22)](2026-12-08-c22-backend-regressions-coverage.md) | 0 | 0 | 2 | Fixed |

## Cycle 23 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: regressions from cycle 22 (cycle 23)](2026-12-09-c23-cycle22-regressions.md) | 0 | 1 | 2 | Fixed |
| [Interface: workspace, MCP and administration (cycle 23)](2026-12-09-c23-workspace-admin.md) | 0 | 1 | 10 | Fixed |

## Cycle 24 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: dialogs and wizards, coverage pass (cycle 24)](2026-12-09-c24-overlays-coverage.md) | 0 | 5 | 3 | Fixed |
| [Administration: users, schema compare, scheduler, coverage pass (cycle 24)](2026-12-09-c24-admin-coverage.md) | 0 | 2 | 6 | Fixed |

## Cycle 25 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Administration: data compare, apply SQL, fake data, transfer, coverage pass (cycle 25)](2026-12-09-c25-admin-coverage.md) | 1 | 3 | 2 | Fixed |
| [Interface tools: cart, assistant, connections, history, coverage pass (cycle 25)](2026-12-09-c25-tools-coverage.md) | 0 | 3 | 12 | Fixed |
| [Interface shell and explorer menu, coverage pass (cycle 25)](2026-12-09-c25-shell-coverage.md) | 0 | 1 | 3 | Fixed |

## Cycle 26 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: regressions from cycles 23 to 25 (cycle 26)](2026-12-09-c26-ui-regressions.md) | 0 | 1 | 4 | Fixed |
| [Data and transfer: regressions from cycles 23 to 25 (cycle 26)](2026-12-09-c26-backend-regressions.md) | 1 | 2 | 2 | Fixed |

## Cycle 27 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: remaining regressions from cycles 23 to 25 (cycle 27)](2026-12-09-c27-ui-regressions-coverage.md) | 0 | 0 | 3 | Fixed |
| [Data and transfer: regressions from cycle 26 (cycle 27)](2026-12-09-c27-cycle26-regressions.md) | 1 | 2 | 3 | Fixed |

## Cycle 28 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Regressions from cycle 27 (cycle 28)](2026-12-09-c28-cycle27-regressions.md) | 0 | 2 | 2 | Fixed |

## Cycle 29 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Regressions from cycle 28 and the release tooling (cycle 29)](2026-12-09-c29-cycle28-regressions.md) | 0 | 0 | 1 | Fixed |

## Cycle 30 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Core: SQLite URI query keys (cycle 30)](2026-12-09-c30-core-sqlite-uri.md) | 0 | 1 | 1 | Fixed |
| [SQL: MCP guard, server-run bodies (cycle 30)](2026-12-09-c30-sql-guard-server-run-bodies.md) | 1 | 0 | 1 | Fixed |


## Cycle 31 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Core, persistence and localization, continued (cycle 31)](2026-12-09-c31-core-persistence.md) | 0 | 1 | 3 | Fixed |
| [SQL: MCP guard, trigger headers and compound bodies (cycle 31)](2026-12-09-c31-sql-guard-trigger-bodies.md) | 0 | 2 | 0 | Fixed |

## Cycle 32 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [SQL: lexing, DDL, readers, formatter and completion (cycle 32)](2026-12-09-c32-sql-files.md) | 0 | 7 | 14 | Fixed |

## Cycle 33 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Data: administration, debugger, jobs, plans (cycle 33)](2026-12-09-c33-data-admin-debugger.md) | 0 | 3 | 2 | Fixed |
| [Data: sessions, drivers, catalogue and MCP execution (cycle 33)](2026-12-09-c33-data-session.md) | 0 | 1 | 2 | Fixed |

## Cycle 34 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Transfer: service and database copy (cycle 34)](2026-12-09-c34-transfer-service-copy.md) | 0 | 3 | 2 | Fixed |
| [Transfer formats, tunnel and plugins (cycle 34)](2026-12-09-c34-formats-tunnel-plugins.md) | 0 | 4 | 9 | Fixed |

## Cycle 35 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Providers: SQL Server TLS fallback (cycle 35)](2026-12-09-c35-sqlserver-tls-fallback.md) | 0 | 1 | 1 | Fixed |
| [Providers: MySQL and Oracle (cycle 35)](2026-12-09-c35-mysql-oracle.md) | 0 | 2 | 5 | Fixed |
| [Providers: PostgreSQL (cycle 35)](2026-12-09-c35-postgresql.md) | 1 | 3 | 2 | Fixed |

## Cycle 36 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Providers: SQL Server (cycle 36)](2026-12-09-c36-sqlserver.md) | 0 | 3 | 3 | Fixed |
| [Providers: SQLite, DuckDB and ODBC (cycle 36)](2026-12-09-c36-sqlite-duckdb-odbc.md) | 0 | 1 | 4 | Fixed |

## Cycle 37 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface documents: sweep (cycle 37)](2026-12-09-c37-ui-documents-sweep.md) | 0 | 0 | 3 | Fixed |
| [Interface: results grid and editor, hot paths (cycle 37)](2026-12-09-c37-ui-results-grid.md) | 0 | 1 | 1 | Fixed |


## Cycle 38 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: table designer, object, trigger and data editors (cycle 38)](2026-12-09-c38-designer-editors.md) | 0 | 2 | 12 | Fixed |
| [Interface: SQL editor (cycle 38)](2026-12-09-c38-sql-editor.md) | 0 | 1 | 4 | Fixed |


## Cycle 39 (2026-12-09)

| Audit | High | Medium | Low | Status |
|---|---|---|---|---|
| [Interface: ER diagram, print and canvas (cycle 39)](2026-12-09-c39-er-diagram.md) | 0 | 5 | 10 | Fixed |

