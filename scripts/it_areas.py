"""Which integration tests a change needs: the areas of the code and the engines it touches.

Used by scripts/integration-tests.py (`--changed`, `--area`). Every integration test belongs to an
area by its name; every source file maps to the areas (and engines) whose behaviour it can change.
A file nobody maps is assumed to touch nothing that runs against a server (interface widgets,
translations, documents); a file shared by everything (the abstractions, the lock file) selects
every area of every engine.

Keep the tables below in step with the code: a new integration test needs a name its area's
pattern matches, and a new source file that changes server behaviour needs a rule.
"""
from __future__ import annotations

import fnmatch
import re
import subprocess
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

ROOT = Path(__file__).resolve().parent.parent
ENGINES = ["postgres", "mssql", "mysql", "oracle", "odbc"]

# Optional extra servers of a provider, beside the engines above (an older version, or a sibling
# engine the same provider serves): extra engine -> (its provider folder, the provider files whose
# server-specific code it checks). An extra engine runs only when one of those files (or its own
# test file) changes, or when it is named; then all of its tests run, since each of those files
# feeds several areas. Nothing shared (the lock file, the data layer) selects it, and it is not in
# the default run.
EXTRA_SERVER_ENGINES: Dict[str, Tuple[str, List[str]]] = {
    # PostgreSQL 9.6: no pg_sequence, no identity or generated columns (catalog.rs gates them).
    "postgres96": ("postgresql", ["catalog.rs", "ddl.rs", "scripter.rs", "driver.rs"]),
    # MariaDB: its own plan statements (plan.rs) and dialect (dialect.rs).
    "mariadb": ("mysql", ["plan.rs", "dialect.rs"]),
}
ALL_ENGINES = ENGINES + list(EXTRA_SERVER_ENGINES)

# Area -> the test names it owns (fnmatch patterns, matched against the test function's name).
AREAS: Dict[str, List[str]] = {
    "connect": ["connect_*", "tls_*", "*prerequisite*"],
    "cursor": ["cursor_*"],
    "metadata": ["metadata_*"],
    "data_edit": ["data_editor_*", "grid_edit_*", "concurrent_change_*"],
    "ddl": ["table_designer_*", "*view_editor_*", "*routine_editor_*"],
    "admin": ["admin_*", "trigger_*", "sequence_*", "job_*", "privilege_*", "lock_*"],
    "transfer": ["export_import_*", "transfer_*"],
    "debugger": ["*debugger*", "routine_keys_*"],
    "mcp": ["mcp_*"],
    "schema_compare": ["*_schema_compare_*"],
    "data_compare": ["*_data_compare_*"],
    "plan": ["explain_*"],
}
EVERY_AREA = sorted(AREAS)

# Live test files of crates/gogosql-it shared by several engines (beside the one file per engine):
# file stem -> engine -> the prefix of that engine's tests in it.
SHARED_TEST_FILES: Dict[str, Dict[str, str]] = {
    "prerequisites": {"postgres": "prerequisite_postgresql_", "oracle": "prerequisite_oracle_"},
}

# Live test files of crates/gogosql-it whose tests need several engines at once (a copy from one
# engine to another): each test is named `<area>_<source>_to_<target>_…`, and the engines with a
# server among <source> and <target> are started together for it (SQLite and DuckDB need none).
CROSS_ENGINE_TEST_FILES: List[str] = ["transfer_engines"]

# Engine words a cross-engine test name may use beside the server engines.
LOCAL_ENGINES = ["sqlite", "duckdb"]

# Live test files of crates/gogosql-ui/tests (the interface's own code run against a server): file
# stem -> the area of its tests. Each test's name starts with its engine (see UI_ENGINE_PREFIX);
# a test named after an engine without a server (SQLite, DuckDB) is a plain test instead.
UI_TEST_FILES: Dict[str, str] = {
    "it_schema_compare": "schema_compare",
    "it_data_compare": "data_compare",
    "it_object_editor": "ddl",
}

# The prefix of an engine's tests in the UI_TEST_FILES.
UI_ENGINE_PREFIX = {
    "postgres": "postgres_",
    "mssql": "sqlserver_",
    "mysql": "mysql_",
    "oracle": "oracle_",
    "odbc": "odbc_",
}

# Folder of each engine's provider and the engine it is.
PROVIDER_ENGINE = {
    "postgresql": "postgres",
    "sqlserver": "mssql",
    "mysql": "mysql",
    "oracle": "oracle",
    "odbc": "odbc",
}

# (path pattern, areas). The first rule that matches a file wins. "*" means every area.
# Engine-specific paths are handled before these rules (see `classify`).
RULES: List[Tuple[str, List[str]]] = [
    # Shared by everything: any change may matter anywhere.
    ("Cargo.lock", ["*"]),
    ("Cargo.toml", ["*"]),
    ("crates/gogosql-abstractions/*", ["*"]),
    ("crates/gogosql-it/tests/common/*", ["*"]),
    ("crates/gogosql-it/src/*", ["*"]),
    ("crates/gogosql-it/tests/transfer_engines.rs", ["transfer"]),
    ("crates/gogosql-it/Cargo.toml", ["*"]),
    ("scripts/integration-tests.py", ["*"]),
    ("scripts/it_areas.py", ["*"]),
    ("scripts/it/*", ["*"]),
    # The data layer, file by file.
    ("crates/gogosql-data/src/session.rs", ["connect", "cursor", "data_edit", "mcp"]),
    ("crates/gogosql-data/src/session/*", ["connect", "cursor", "data_edit", "mcp"]),
    ("crates/gogosql-data/src/driver.rs", ["*"]),
    ("crates/gogosql-data/src/cancel.rs", ["connect", "cursor"]),
    ("crates/gogosql-data/src/provider.rs", ["*"]),
    ("crates/gogosql-data/src/registry.rs", ["*"]),
    ("crates/gogosql-data/src/lib.rs", ["*"]),
    ("crates/gogosql-data/src/manager.rs", ["connect"]),
    ("crates/gogosql-data/src/connection_setup.rs", ["connect"]),
    ("crates/gogosql-data/src/identity.rs", ["data_edit"]),
    ("crates/gogosql-data/src/writer.rs", ["data_edit"]),
    ("crates/gogosql-data/src/information_schema.rs", ["metadata", "ddl", "schema_compare"]),
    ("crates/gogosql-data/src/scripting.rs", ["admin", "schema_compare"]),
    ("crates/gogosql-data/src/admin.rs", ["admin"]),
    ("crates/gogosql-data/src/jobs.rs", ["admin"]),
    ("crates/gogosql-data/src/monitor.rs", ["admin"]),
    ("crates/gogosql-data/src/prerequisites.rs", ["connect", "debugger"]),
    ("crates/gogosql-data/src/debugger.rs", ["debugger"]),
    ("crates/gogosql-data/src/debugger/*", ["debugger"]),
    ("crates/gogosql-data/src/mcp_exec.rs", ["mcp"]),
    ("crates/gogosql-data/src/text_search.rs", ["mcp"]),
    ("crates/gogosql-data/src/diagnostics.rs", ["connect"]),
    ("crates/gogosql-data/src/errors.rs", ["connect", "data_edit", "mcp", "plan"]),
    ("crates/gogosql-data/src/plan.rs", ["plan"]),
    ("crates/gogosql-data/Cargo.toml", ["*"]),
    # SQL without a server.
    ("crates/gogosql-sql/src/dialect.rs", ["*"]),
    ("crates/gogosql-sql/src/splitter.rs", ["*"]),
    ("crates/gogosql-sql/src/tokenizer.rs", ["*"]),
    ("crates/gogosql-sql/src/lex.rs", ["*"]),
    ("crates/gogosql-sql/src/lexer.rs", ["*"]),
    ("crates/gogosql-sql/src/pragma.rs", ["mcp"]),
    ("crates/gogosql-sql/src/classifier.rs", ["*"]),
    ("crates/gogosql-sql/src/ddl.rs", ["ddl", "schema_compare", "transfer"]),
    # How each engine matches names: renames in the object editors and the trigger scripts.
    ("crates/gogosql-sql/src/identifiers.rs", ["ddl", "admin"]),
    ("crates/gogosql-sql/src/ddl_reader.rs", ["ddl", "schema_compare"]),
    ("crates/gogosql-sql/src/name_resolver.rs", ["schema_compare"]),
    ("crates/gogosql-sql/src/routine_header.rs", ["debugger", "admin", "ddl"]),
    # The statement-opening reader behind the view, routine and trigger header readers.
    ("crates/gogosql-sql/src/header.rs", ["ddl", "admin", "debugger"]),
    # The view statement the view editor saves.
    ("crates/gogosql-sql/src/view_statement.rs", ["ddl"]),
    ("crates/gogosql-sql/src/package_sync.rs", ["admin"]),
    ("crates/gogosql-sql/src/mcp_guard.rs", ["mcp"]),
    ("crates/gogosql-sql/src/settings.rs", ["mcp", "connect"]),
    ("crates/gogosql-sql/src/functions.rs", ["mcp", "connect"]),
    ("crates/gogosql-sql/src/mcp_guard/*", ["mcp"]),
    # The routine-name reader the MCP guard uses to refuse dangerous calls.
    ("crates/gogosql-sql/src/callee.rs", ["mcp"]),
    ("crates/gogosql-sql/src/params.rs", ["connect"]),
    ("crates/gogosql-sql/Cargo.toml", ["*"]),
    # Other crates.
    ("crates/gogosql-tunnel/*", ["connect"]),
    ("crates/gogosql-transfer/*", ["transfer"]),
    ("crates/gogosql-persistence/src/secrets.rs", ["connect"]),
    # The engine registry every connection goes through.
    ("crates/gogosql-providers/*", ["*"]),
    # Interface code that runs against a server.
    ("crates/gogosql-ui/src/admin/schema_compare.rs", ["schema_compare"]),
    ("crates/gogosql-ui/src/admin/data_compare.rs", ["data_compare"]),
    ("crates/gogosql-ui/src/admin/data_compare/*", ["data_compare"]),
    ("crates/gogosql-ui/src/admin/*", ["admin"]),
    ("crates/gogosql-ui/src/workspace/mcp_tools.rs", ["mcp"]),
    ("crates/gogosql-ui/src/workspace/mcp_tools/*", ["mcp"]),
    ("crates/gogosql-ui/tests/it_schema_compare.rs", ["schema_compare"]),
    ("crates/gogosql-ui/tests/it_data_compare.rs", ["data_compare"]),
    ("crates/gogosql-ui/src/documents/object_editor.rs", ["ddl"]),
    ("crates/gogosql-ui/tests/it_object_editor.rs", ["ddl"]),
]

# Vendored (patched) drivers: folder under crates/vendor -> the engines that talk through it. Any
# change to one runs every area of those engines, sibling servers included.
VENDOR_ENGINES: Dict[str, List[str]] = {
    "tiberius": ["mssql"],
    "mysql": ["mysql", "mariadb"],
    "oracle": ["oracle"],
    "postgres": ["postgres", "postgres96"],
    "tokio-postgres": ["postgres", "postgres96"],
    # A local engine and the interface's docking: no server is involved, their own unit and
    # interface tests cover them.
    "duckdb": [],
    "egui_dock": [],
}

# Files of server-affecting code that no rule maps on purpose, since nothing in them reaches a
# server (editor helpers, formatting, test support). `scripts/test_it_areas.py` fails on any other
# unmapped file of those crates, so a new source file cannot silently fall out of the selection.
SERVER_NEUTRAL: List[str] = [
    "crates/gogosql-data/src/connection_import.rs",
    "crates/gogosql-data/src/completion.rs",
    "crates/gogosql-data/src/testing.rs",
    "crates/gogosql-data/src/messages.rs",
    "crates/gogosql-sql/src/completion.rs",
    "crates/gogosql-sql/src/directives.rs",
    "crates/gogosql-sql/src/formatter.rs",
    "crates/gogosql-sql/src/lib.rs",
    "crates/gogosql-sql/src/query_reader.rs",
    "crates/gogosql-sql/src/query_writer.rs",
    "crates/gogosql-sql/src/references.rs",
    "crates/gogosql-sql/src/sqlcmd.rs",
    "crates/gogosql-sql/src/test_support.rs",
]

# Inside a provider folder: file name -> areas ("*": everything of that engine).
PROVIDER_FILES: Dict[str, List[str]] = {
    "catalog.rs": ["metadata", "schema_compare", "admin"],
    "ddl.rs": ["ddl", "schema_compare", "transfer"],
    "scripter.rs": ["admin", "schema_compare"],
    "plan.rs": ["plan"],
    "listener.rs": ["connect"],
    "errors.rs": ["connect"],
    "params.rs": ["connect"],
}

# The engine a dialect source names, for files such as gogosql-sql/src/dialects/oracle.rs.
ENGINE_WORDS = {
    "postgres": "postgres", "postgresql": "postgres", "pg": "postgres",
    "sqlserver": "mssql", "mssql": "mssql", "tsql": "mssql",
    "mysql": "mysql", "mariadb": "mysql",
    "oracle": "oracle", "plsql": "oracle",
    "odbc": "odbc",
}

Selection = Dict[str, Set[str]]  # engine -> areas


def _add(selection: Selection, engines: Iterable[str], areas: Iterable[str]) -> None:
    areas = EVERY_AREA if "*" in areas else list(areas)
    for engine in engines:
        selection.setdefault(engine, set()).update(areas)


def classify(path: str, selection: Selection) -> None:
    """Adds to `selection` the engines and areas a changed file can affect."""
    path = path.replace("\\", "/")
    parts = path.split("/")
    # A provider: only its engine. SQLite and DuckDB have no server to test against.
    if len(parts) >= 3 and parts[0] == "crates" and parts[1] == "providers":
        engine = PROVIDER_ENGINE.get(parts[2])
        name = parts[-1]
        if engine is not None:
            _add(selection, [engine], PROVIDER_FILES.get(name, ["*"]))
        for extra, (folder, files) in EXTRA_SERVER_ENGINES.items():
            if parts[2] == folder and name in files:
                _add(selection, [extra], ["*"])
        return
    # A vendored driver: every area of the engines it serves.
    if len(parts) >= 3 and parts[0] == "crates" and parts[1] == "vendor":
        _add(selection, VENDOR_ENGINES.get(parts[2], []), ["*"])
        return
    # An engine's own integration test file: all of that engine.
    match = re.fullmatch(r"crates/gogosql-it/tests/(\w+)\.rs", path)
    if match and match.group(1) in ALL_ENGINES:
        _add(selection, [match.group(1)], ["*"])
        return
    # A shared test file: the areas of its tests, for the engines it has tests for.
    if match and match.group(1) in SHARED_TEST_FILES:
        source = ROOT / path
        names = test_names(source) if source.is_file() else []
        areas = {area_of(n) for n in names} - {None} or set(EVERY_AREA)
        _add(selection, SHARED_TEST_FILES[match.group(1)], areas)
        return
    for pattern, areas in RULES:
        if fnmatch.fnmatch(path, pattern):
            # A rule on a file named after one engine touches only that engine.
            stem = Path(path).stem.lower()
            engines = [ENGINE_WORDS[stem]] if stem in ENGINE_WORDS else ENGINES
            _add(selection, engines, areas)
            return


def changed_files(base: Optional[str]) -> List[str]:
    """Files changed since `base` (a commit, branch or tag), plus uncommitted and new files."""
    def git(*args: str) -> List[str]:
        out = subprocess.run(["git", *args], capture_output=True, text=True, check=True).stdout
        return [line for line in out.splitlines() if line]

    files = set(git("diff", "--name-only", "HEAD"))
    files.update(git("ls-files", "--others", "--exclude-standard"))
    if base:
        files.update(git("diff", "--name-only", f"{base}...HEAD"))
    return sorted(files)


def select(paths: Iterable[str]) -> Selection:
    selection: Selection = {}
    for path in paths:
        classify(path, selection)
    return {engine: areas for engine, areas in selection.items() if areas}


def test_names(test_file: Path) -> List[str]:
    """The `#[ignore]`d (live) tests of a test file, in order."""
    text = test_file.read_text(encoding="utf-8")
    return re.findall(r"#\[ignore[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn\s+(\w+)", text)


def ui_test_file(stem: str) -> Path:
    return ROOT / "crates" / "gogosql-ui" / "tests" / f"{stem}.rs"


def ui_tests(engine: str, areas: Optional[Set[str]]) -> Dict[str, List[str]]:
    """The live tests of crates/gogosql-ui to run for `engine`, by test target (the file stem):
    those named after the engine, in the files of `areas` (every file when None). An extra-server
    engine has none."""
    prefix = UI_ENGINE_PREFIX.get(engine)
    if prefix is None:
        return {}
    found: Dict[str, List[str]] = {}
    for stem, area in UI_TEST_FILES.items():
        if areas is not None and area not in areas:
            continue
        names = [n for n in test_names(ui_test_file(stem)) if n.startswith(prefix)]
        if names:
            found[stem] = names
    return found


def area_of(test: str) -> Optional[str]:
    for area, patterns in AREAS.items():
        if any(fnmatch.fnmatch(test, p) for p in patterns):
            return area
    return None


def tests_for(names: Iterable[str], areas: Set[str]) -> List[str]:
    """The tests among `names` that belong to `areas`; a test of no known area always runs."""
    return [n for n in names if area_of(n) in areas or area_of(n) is None]


def cross_engines(test: str) -> Optional[List[str]]:
    """The server engines a cross-engine test needs, read from its name
    (`<area>_<source>_to_<target>_…`); None when the name does not say."""
    words = ALL_ENGINES + LOCAL_ENGINES
    match = re.fullmatch(r"[a-z]+_(%s)_to_(%s)(_\w*)?" % ("|".join(words), "|".join(words)), test)
    if match is None:
        return None
    return sorted({e for e in (match.group(1), match.group(2)) if e in ALL_ENGINES})


def cross_engine_tests(file_stem: str, engines: Iterable[str],
                       plan: Optional[Selection]) -> Dict[Tuple[str, ...], List[str]]:
    """The live tests of a cross-engine file to run, grouped by the servers they need: those whose
    servers are all among `engines` and, with a plan, whose area it selects for one of them."""
    allowed = set(engines)
    groups: Dict[Tuple[str, ...], List[str]] = {}
    path = ROOT / "crates" / "gogosql-it" / "tests" / f"{file_stem}.rs"
    for name in test_names(path):
        needed = cross_engines(name)
        if not needed or not set(needed) <= allowed:
            continue
        area = area_of(name)
        if plan is not None and not any(area in plan.get(e, set()) for e in needed):
            continue
        groups.setdefault(tuple(needed), []).append(name)
    return groups
