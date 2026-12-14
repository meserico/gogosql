# Testing

How the tests are organised and run. The short version is in the [README](../../README.md#tests).

## Integration tests

The integration tests are grouped by area: connect, cursor, metadata, data_edit, ddl, admin,
transfer, debugger, mcp, schema_compare, data_compare, plan. The live interface tests of
`crates/gogosql-ui/tests/` (`it_schema_compare.rs`, `it_data_compare.rs`, `it_object_editor.rs`) run per engine too; their
SQLite and DuckDB cases need no server and run with `cargo test`. `--changed [BASE]` (what
`gogosql-cmd.py it` uses) reads the files changed since BASE (default: the last commit; uncommitted and new files
included) and starts only the engines and runs only the tests those changes can affect: a
provider file selects its engine, a data-layer file the areas it serves, a shared file
everything, and a change no live test can notice (interface, translations, documents) starts no
server. The map from files and test names to areas is in `scripts/it_areas.py`, and
`scripts/test_it_areas.py` tests it (`python -m unittest discover scripts`, also run by
`gogosql-cmd.py check`): every live test must belong to an area and to an engine, and every
source file of the crates that talk to a server (`gogosql-data`, `gogosql-sql`,
`gogosql-providers`, `gogosql-tunnel`, `gogosql-transfer`, the vendored `mysql`, `oracle`, `postgres`, `tokio-postgres` and
`tiberius` drivers) must select some area or be listed in `SERVER_NEUTRAL`. A change to a vendored driver
runs every area of its engines (`mysql` also runs `mariadb`; `postgres` and `tokio-postgres` also run `postgres96`). The downloaded Oracle Instant Client
is unpacked keeping its library symlinks, and the SQL Server TLS key lives in an owner-only
temporary folder removed when the run ends. The scripts colour their output only on a terminal
and never when `NO_COLOR` is set.

Each engine is published on its usual host port (PostgreSQL 55432, SQL Server 51433 and 51434
for TLS, MySQL 53306, MariaDB 53307, Oracle 51521, PostgreSQL 9.6 55496). When that port cannot be
used on this machine (something listens there, or Windows reserves it in an excluded port range),
the script takes the first usable one after it, says so, and passes it to the tests through their
`GOGOSQL_IT_*_PORT` variable; a value already set in that variable is kept.

Each engine runs its own test file of `crates/gogosql-it/tests/` plus its tests in the shared
files: `prerequisites.rs` (the setup checks and one-click fixes of the administration views,
area `connect`) runs `prerequisite_postgresql_*` on the PostgreSQL container and
`prerequisite_oracle_*` on the Oracle one.

Copies between engines (`crates/gogosql-it/tests/transfer_engines.rs`, area `transfer`) need two
servers at once: each test is named `transfer_<source>_to_<target>_…`, and after the engines' own
tests the script starts every server a test names (SQLite and DuckDB need none) together, runs
it, and stops them (`CROSS_ENGINE_TEST_FILES` in `scripts/it_areas.py`). They copy a table with a
wide set of column types (Oracle to PostgreSQL, SQL Server to PostgreSQL and DuckDB, PostgreSQL to
MySQL and SQLite, MySQL to SQL Server) and check the target's column types and values.

`postgres96` is an optional older server (image `postgres:9.6`, container
`gogosql-it-postgres96`, port 55496) for the PostgreSQL provider's version-gated catalogue code:
no `pg_sequence`, no identity or generated columns. Its tests (`crates/gogosql-it/tests/postgres96.rs`)
connect, read the object tree, read a `serial` column in the table designer and script a table and
a sequence with Script as CREATE, running the scripts back. It is not in the default run: it runs
when named, or with `--changed` when the provider's `catalog.rs`, `ddl.rs`, `scripter.rs` or `driver.rs` (or its
own test file) changes (`EXTRA_SERVER_ENGINES` in `scripts/it_areas.py`).

`mariadb` is an optional extra server of the MySQL provider (image `mariadb:11`, container
`gogosql-it-mariadb`, port 53307) for its MariaDB-only code. Its tests
(`crates/gogosql-it/tests/mariadb.rs`) connect, check the server is read as MariaDB, and run
Explain and Explain analyze (MariaDB's `ANALYZE FORMAT=JSON`). It is not in the default run: it
runs when named, or with `--changed` when the provider's `plan.rs` or `dialect.rs` (or its own
test file) changes.

The integration tests use podman, or docker when podman is missing (`CONTAINER_ENGINE` picks
one). The Oracle tests need Instant Client: it is downloaded once on Linux and Windows; on macOS
point `ORACLE_CLIENT_DIR` at an installed copy. `GOGOSQL_IT_KEEP=1` leaves the containers running.
The PostgreSQL image is built from `scripts/it/postgres-pldebugger.Containerfile` (pldebugger,
pg_cron and pgAgent, whose daemon the image's entrypoint starts next to the server) and SQL
Server runs with its Agent enabled, so the scheduled-job tests (`--area admin`) create, run and
drop real jobs on every engine.

The `odbc` engine (Linux hosts only) needs no ODBC driver on the host: a PostgreSQL server
container is started, the `odbc` test binary is built on the host, and it runs inside a runner
container built from `scripts/it/odbc.Containerfile` (Debian with unixODBC and the PostgreSQL
ODBC driver) that shares the server's network and mounts the binary read-only.

## Interface tests

The UI tests drive the real widgets headlessly (egui_kittest) and also check that every widget
has an accessible name. A guard test keeps project documents and code comments free of the names
of other SQL tools.
