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
