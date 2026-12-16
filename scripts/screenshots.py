#!/usr/bin/env python3
"""Regenerates the documentation screenshots in docs/screenshots.

    python scripts/screenshots.py                     every screenshot
    python scripts/screenshots.py 02-sql-editor er    only some: by file name or by scenario
    python scripts/screenshots.py --list              the screenshots and their scenarios

Options:
    --out DIR      where the PNGs go (default: docs/screenshots)
    --lang CODE    the interface language: en, it, es, fr, de (default: en)
    --no-build     use the executable already built
    --release      build and run the release profile instead of debug

The script builds GoGoSql with the `demo` feature, creates a small sample SQLite database, then
starts the app once per screenshot. Each run plays a scripted scenario (crates/gogosql-ui/src/
app/demo.rs), writes the PNG of its own window and closes. Every run gets a fresh, throwaway
profile, so the user's settings are never read or changed.

It needs a desktop session (on Linux an X11 or XWayland display; a virtual one such as Xvfb
works) and runs on Windows, Linux and macOS.
"""
from __future__ import annotations

import argparse
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_OUT = ROOT / "docs" / "screenshots"
RUN_TIMEOUT = 60  # seconds: a scenario takes a few, the first start of a debug build longer

# (file name without .png, scenario, theme)
SHOTS: list[tuple[str, str, str]] = [
    ("01-main-window", "main", "light"),
    ("02-sql-editor", "editor", "light"),
    ("03-preferences", "preferences", "light"),
    ("04-connection-editor", "connection", "light"),
    ("05-find", "find", "light"),
    ("07-results", "editor", "dark"),
    ("08-explorer-properties", "properties", "light"),
    ("09-explorer-menu", "menu", "light"),
    ("10-data-editor", "data", "light"),
    ("11-export-wizard", "export", "light"),
    ("12-import-wizard", "import", "light"),
    ("13-table-designer", "designer", "light"),
    ("14-query-builder", "builder", "light"),
    ("15-er-diagram", "er", "light"),
    ("16-view-editor", "view", "light"),
    ("17-server-properties", "server", "light"),
    ("18-generate-scripts", "generate", "light"),
    ("19-export-history", "history", "light"),
    ("20-new-view", "newview", "light"),
    ("21-activity-unsupported", "activity", "light"),
    ("22-er-diagram-dark", "er", "dark"),
    ("23-query-builder-dark", "builder", "dark"),
    ("24-table-designer-dark", "designer", "dark"),
    ("25-sessions", "sessions", "light"),
    ("26-results-stacked", "stacked", "light"),
    ("27-panel-layouts", "layouts", "light"),
]

# The sample database the scenarios open: they click the `customers` table and query it with
# `orders`, so those names must stay.
SAMPLE_DATABASE = """
CREATE TABLE customers(id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT, city TEXT,
    created_at TEXT);
CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT NOT NULL, price NUMERIC NOT NULL,
    category TEXT);
CREATE TABLE orders(id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id),
    ordered_at TEXT NOT NULL, status TEXT, total NUMERIC);
CREATE TABLE order_lines(id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL REFERENCES orders(id),
    product_id INTEGER NOT NULL REFERENCES products(id), quantity INTEGER NOT NULL,
    unit_price NUMERIC);
CREATE INDEX ix_orders_customer ON orders(customer_id);
CREATE VIEW v_customer_totals AS
    SELECT c.id, c.name, SUM(o.total) AS total
    FROM customers c JOIN orders o ON o.customer_id = c.id GROUP BY c.id, c.name;
INSERT INTO customers VALUES
    (1, 'Alice Rossi', 'alice@example.com', 'Milano', '2025-01-10'),
    (2, 'Bruno Bianchi', 'bruno@example.com', 'Torino', '2025-02-03'),
    (3, 'Carla Verdi', 'carla@example.com', 'Roma', '2025-03-15'),
    (4, 'Davide Neri', NULL, 'Milano', '2025-04-01'),
    (5, 'Elena Galli', 'elena@example.com', 'Napoli', '2025-05-20'),
    (6, 'Franco Costa', 'franco@example.com', 'Bologna', '2025-06-11');
INSERT INTO products VALUES
    (1, 'Keyboard', 49.90, 'Peripherals'), (2, 'Mouse', 19.90, 'Peripherals'),
    (3, 'Monitor 27"', 229.00, 'Displays'), (4, 'USB-C hub', 39.50, 'Accessories'),
    (5, 'Laptop stand', 34.00, 'Accessories');
INSERT INTO orders VALUES
    (1, 1, '2025-07-01', 'shipped', 99.70), (2, 1, '2025-07-15', 'delivered', 229.00),
    (3, 2, '2025-07-20', 'pending', 59.40), (4, 3, '2025-08-02', 'shipped', 73.50),
    (5, 5, '2025-08-09', 'delivered', 268.50), (6, 1, '2025-08-30', 'pending', 19.90),
    (7, 6, '2025-09-04', 'shipped', 34.00), (8, 3, '2025-09-12', 'delivered', 49.90);
INSERT INTO order_lines VALUES
    (1, 1, 1, 1, 49.90), (2, 1, 2, 1, 19.90), (3, 1, 4, 1, 30.00), (4, 2, 3, 1, 229.00),
    (5, 3, 2, 3, 19.80), (6, 4, 4, 1, 39.50), (7, 4, 5, 1, 34.00), (8, 5, 3, 1, 229.00),
    (9, 5, 4, 1, 39.50), (10, 6, 2, 1, 19.90), (11, 7, 5, 1, 34.00), (12, 8, 1, 1, 49.90);
"""

# The DuckDB shared library, as each system names it.
DUCKDB_LIBRARY = {"win32": "duckdb.dll", "darwin": "libduckdb.dylib"}.get(sys.platform, "libduckdb.so")
# The variable the system's loader searches for shared libraries.
LIBRARY_PATH_VARIABLE = {"win32": "PATH", "darwin": "DYLD_LIBRARY_PATH"}.get(
    sys.platform, "LD_LIBRARY_PATH"
)


def log(message: str) -> None:
    print(f"[screenshots] {message}", file=sys.stderr, flush=True)


def selected_shots(names: list[str]) -> list[tuple[str, str, str]]:
    if not names:
        return SHOTS
    wanted = set(names)
    shots = [s for s in SHOTS if s[0] in wanted or s[1] in wanted]
    known = {s[0] for s in SHOTS} | {s[1] for s in SHOTS}
    unknown = sorted(wanted - known)
    if unknown:
        sys.exit(f"unknown screenshot or scenario: {', '.join(unknown)} (see --list)")
    return shots


def build(release: bool) -> None:
    command = ["cargo", "build", "-p", "gogosql-app", "--features", "demo"]
    if release:
        command.append("--release")
    # The DuckDB C++ code is heavy: keep the build's memory in check.
    env = {**os.environ, "CARGO_BUILD_JOBS": os.environ.get("CARGO_BUILD_JOBS", "4")}
    log("building GoGoSql with the demo feature")
    subprocess.run(command, cwd=ROOT, env=env, check=True)


def executable(release: bool) -> Path:
    name = "gogosql.exe" if sys.platform == "win32" else "gogosql"
    path = ROOT / "target" / ("release" if release else "debug") / name
    if not path.is_file():
        sys.exit(f"{path} not found: build it, or drop --no-build")
    return path


def duckdb_directory(release: bool) -> Path | None:
    """The folder of the prebuilt DuckDB library the build downloaded, newest first."""
    build_dir = ROOT / "target" / ("release" if release else "debug") / "build"
    candidates = list(build_dir.glob(f"libduckdb-sys*/**/{DUCKDB_LIBRARY}"))
    candidates += list((ROOT / "target").glob(f"duckdb*/**/{DUCKDB_LIBRARY}"))
    if not candidates:
        return None
    return max(candidates, key=lambda p: p.stat().st_mtime).parent


def run_environment(library: Path | None) -> dict[str, str]:
    env = dict(os.environ)
    if library is not None:
        current = env.get(LIBRARY_PATH_VARIABLE)
        env[LIBRARY_PATH_VARIABLE] = (
            f"{library}{os.pathsep}{current}" if current else str(library)
        )
    if sys.platform.startswith("linux") and env.get("DISPLAY"):
        # Under Wayland a window that is not in front may get no frames, and the scenario would
        # wait for ever: run through XWayland, where frames always come.
        env.pop("WAYLAND_DISPLAY", None)
    return env


def shoot(
    app: Path, env: dict[str, str], database: Path, work: Path, out: Path,
    shot: tuple[str, str, str], lang: str,
) -> bool:
    name, scenario, theme = shot
    profile = work / f"profile-{name}"
    shutil.rmtree(profile, ignore_errors=True)
    target = out / f"{name}.png"
    written = work / f"{name}.png"
    written.unlink(missing_ok=True)
    run_env = {
        **env,
        "GOGOSQL_DATA_DIR": str(profile),
        "GOGOSQL_DEMO": scenario,
        "GOGOSQL_DEMO_DB": str(database),
        "GOGOSQL_DEMO_OUT": str(written),
        "GOGOSQL_DEMO_THEME": theme,
        "GOGOSQL_DEMO_LANG": lang,
    }
    try:
        subprocess.run([str(app)], env=run_env, timeout=RUN_TIMEOUT, check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        log(f"{name}: no picture after {RUN_TIMEOUT} s")
        return False
    if not written.is_file() or written.stat().st_size == 0:
        log(f"{name}: the app closed without writing the picture")
        return False
    # Replace the old picture only once the new one is complete.
    shutil.move(str(written), str(target))
    log(f"{name}: done")
    return True


def main() -> None:
    parser = argparse.ArgumentParser(
        description=__doc__.split("\n\n")[0],
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("names", nargs="*", help="screenshots (file names) or scenarios")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--lang", default="en", choices=["en", "it", "es", "fr", "de"])
    parser.add_argument("--no-build", action="store_true")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()

    if args.list:
        for name, scenario, theme in SHOTS:
            print(f"{name:<26} {scenario:<12} {theme}")
        return
    shots = selected_shots(args.names)
    if not args.no_build:
        build(args.release)
    app = executable(args.release)
    library = duckdb_directory(args.release)
    if library is None and sys.platform != "win32":
        log("prebuilt DuckDB library not found under target/: the app may not start")
    env = run_environment(library)
    args.out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="gogosql-screenshots-") as temporary:
        work = Path(temporary)
        database = work / "shop.db"
        with sqlite3.connect(database) as connection:
            connection.executescript(SAMPLE_DATABASE)
        connection.close()
        failed = [s[0] for s in shots if not shoot(app, env, database, work, args.out, s, args.lang)]

    log(f"{len(shots) - len(failed)} of {len(shots)} written to {args.out}")
    if failed:
        log(f"failed: {', '.join(failed)}")
        sys.exit(1)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(f"screenshots: {' '.join(map(str, error.cmd))} failed ({error.returncode})")
