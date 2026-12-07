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

ENGINES = ["postgres", "mssql", "mysql", "oracle", "odbc"]

# Area -> the test names it owns (fnmatch patterns, matched against the test function's name).
AREAS: Dict[str, List[str]] = {
    "connect": ["connect_*", "tls_*", "*prerequisite*"],
    "cursor": ["cursor_*"],
    "metadata": ["metadata_*"],
    "data_edit": ["data_editor_*", "grid_edit_*", "concurrent_change_*"],
    "ddl": ["table_designer_*"],
    "admin": ["admin_*", "trigger_*", "sequence_*", "job_*", "privilege_*", "lock_*"],
    "transfer": ["export_import_*", "transfer_*"],
    "debugger": ["*debugger*", "routine_keys_*"],
    "mcp": ["mcp_*"],
    "schema_compare": ["*_compare_*"],
}
EVERY_AREA = sorted(AREAS)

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
    ("crates/gogosql-it/Cargo.toml", ["*"]),
    ("scripts/integration-tests.py", ["*"]),
    ("scripts/it_areas.py", ["*"]),
    ("scripts/it/*", ["*"]),
    # The data layer, file by file.
    ("crates/gogosql-data/src/session.rs", ["connect", "cursor", "data_edit", "mcp"]),
    ("crates/gogosql-data/src/session/*", ["connect", "cursor", "data_edit", "mcp"]),
    ("crates/gogosql-data/src/driver.rs", ["*"]),
    ("crates/gogosql-data/src/provider.rs", ["*"]),
    ("crates/gogosql-data/src/registry.rs", ["*"]),
    ("crates/gogosql-data/src/lib.rs", ["*"]),
    ("crates/gogosql-data/src/manager.rs", ["connect"]),
    ("crates/gogosql-data/src/connection_setup.rs", ["connect"]),
    ("crates/gogosql-data/src/identity.rs", ["data_edit"]),
    ("crates/gogosql-data/src/writer.rs", ["data_edit"]),
    ("crates/gogosql-data/src/information_schema.rs", ["metadata", "schema_compare"]),
    ("crates/gogosql-data/src/scripting.rs", ["admin", "schema_compare"]),
    ("crates/gogosql-data/src/admin.rs", ["admin"]),
    ("crates/gogosql-data/src/jobs.rs", ["admin"]),
    ("crates/gogosql-data/src/monitor.rs", ["admin"]),
    ("crates/gogosql-data/src/prerequisites.rs", ["connect", "debugger"]),
    ("crates/gogosql-data/src/debugger.rs", ["debugger"]),
    ("crates/gogosql-data/src/debugger/*", ["debugger"]),
    ("crates/gogosql-data/src/mcp_exec.rs", ["mcp"]),
    ("crates/gogosql-data/src/diagnostics.rs", ["connect"]),
    ("crates/gogosql-data/Cargo.toml", ["*"]),
    # SQL without a server.
    ("crates/gogosql-sql/src/dialect.rs", ["*"]),
    ("crates/gogosql-sql/src/splitter.rs", ["*"]),
    ("crates/gogosql-sql/src/tokenizer.rs", ["*"]),
    ("crates/gogosql-sql/src/lex.rs", ["*"]),
    ("crates/gogosql-sql/src/classifier.rs", ["*"]),
    ("crates/gogosql-sql/src/ddl.rs", ["ddl", "schema_compare", "transfer"]),
    ("crates/gogosql-sql/src/ddl_reader.rs", ["ddl", "schema_compare"]),
    ("crates/gogosql-sql/src/name_resolver.rs", ["schema_compare"]),
    ("crates/gogosql-sql/src/routine_header.rs", ["debugger", "admin"]),
    ("crates/gogosql-sql/src/package_sync.rs", ["admin"]),
    ("crates/gogosql-sql/src/mcp_guard.rs", ["mcp"]),
    ("crates/gogosql-sql/src/mcp_guard/*", ["mcp"]),
    ("crates/gogosql-sql/src/params.rs", ["connect"]),
    ("crates/gogosql-sql/Cargo.toml", ["*"]),
    # Other crates.
    ("crates/gogosql-tunnel/*", ["connect"]),
    ("crates/gogosql-transfer/*", ["transfer"]),
    ("crates/gogosql-persistence/src/secrets.rs", ["connect"]),
    ("crates/vendor/tiberius/*", ["*"]),
    # Interface code that runs against a server.
    ("crates/gogosql-ui/src/admin/schema_compare.rs", ["schema_compare"]),
    ("crates/gogosql-ui/src/admin/*", ["admin"]),
    ("crates/gogosql-ui/src/workspace/mcp_tools.rs", ["mcp"]),
    ("crates/gogosql-ui/src/workspace/mcp_tools/*", ["mcp"]),
    ("crates/gogosql-ui/tests/it_schema_compare.rs", ["schema_compare"]),
]

# Inside a provider folder: file name -> areas ("*": everything of that engine).
PROVIDER_FILES: Dict[str, List[str]] = {
    "catalog.rs": ["metadata", "schema_compare", "admin"],
    "ddl.rs": ["ddl", "schema_compare", "transfer"],
    "scripter.rs": ["admin", "schema_compare"],
    "plan.rs": [],
    "listener.rs": [],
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
        if engine is not None:
            name = parts[-1]
            _add(selection, [engine], PROVIDER_FILES.get(name, ["*"]))
        return
    # An engine's own integration test file: all of that engine.
    match = re.fullmatch(r"crates/gogosql-it/tests/(\w+)\.rs", path)
    if match and match.group(1) in ENGINES:
        _add(selection, [match.group(1)], ["*"])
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


def area_of(test: str) -> Optional[str]:
    for area, patterns in AREAS.items():
        if any(fnmatch.fnmatch(test, p) for p in patterns):
            return area
    return None


def tests_for(names: Iterable[str], areas: Set[str]) -> List[str]:
    """The tests among `names` that belong to `areas`; a test of no known area always runs."""
    return [n for n in names if area_of(n) in areas or area_of(n) is None]
