#!/usr/bin/env python3
"""Integration tests against real servers in podman (or docker) containers.

    scripts/integration-tests.py [postgres] [mssql] [mysql] [oracle] [odbc]   (default: all)
    scripts/integration-tests.py --changed [BASE]    only what the changed files can affect
    scripts/integration-tests.py --area cursor --area admin [engines]   only those areas
    scripts/integration-tests.py --changed --plan    show what would run, start nothing

Areas: the tests are grouped by what they exercise (connect, cursor, metadata, data_edit, ddl,
admin, transfer, debugger, mcp, schema_compare; see scripts/it_areas.py). With --changed the
files changed since BASE (default: the last commit), uncommitted and new files included, select
the engines and areas to test: a provider file selects its engine only, a data-layer file the
areas it serves, a file shared by everything every area; a change no live test can notice (the
interface, translations, documents) starts no server at all. Only the engines with something to
run are started.

Engines run two at a time (to spare memory): each pair is started, waited for, tested and
stopped before the next. The tests are the `#[ignore]`d ones of crates/gogosql-it and those of
crates/gogosql-ui/tests/it_schema_compare.rs named after the engine, run with `--ignored`;
they read GOGOSQL_IT_* variables, which this script sets.

The `odbc` engine is a PostgreSQL server reached through the PostgreSQL ODBC driver. No driver is
installed on the host: the test binary is built on the host, then run inside a small runner
container (scripts/it/odbc.Containerfile: unixODBC and the driver) that shares the server
container's network. Linux only, since the binary must run in a Linux container.

Environment:
  GOGOSQL_IT_CARGO   the cargo command (default "cargo"), e.g. "flock /tmp/c.lock cargo"
  GOGOSQL_IT_KEEP=1  leave the containers running at the end
  CONTAINER_ENGINE   the container command (default: podman if installed, else docker)
  ORACLE_CLIENT_DIR  an Oracle Instant Client folder; without it the "basic lite" client is
                     downloaded once into ~/.cache/gogosql/instantclient
                     (%LOCALAPPDATA%\\gogosql\\instantclient on Windows; on macOS it is required,
                     Oracle ships no zip there). The Oracle driver needs it at run time.
"""
from __future__ import annotations

import json
import os
import platform
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile
from pathlib import Path
from typing import Dict, List, Optional, Set

sys.path.insert(0, str(Path(__file__).resolve().parent))
import it_areas  # noqa: E402  (next to this script)

ROOT = Path(__file__).resolve().parent.parent
ALL_ENGINES = ["postgres", "mssql", "mysql", "oracle", "odbc"]
PASSWORD = "GoGoSql2026"
MSSQL_PASSWORD = "GoGoSql_2026!"
PREFIX = "gogosql-it"
MSSQL_IMAGE = "mcr.microsoft.com/mssql/server:2022-latest"
ODBC_RUNNER_IMAGE = "localhost/gogosql-it-odbc-runner:1"
ODBC_CONNECTION = ("Driver={PostgreSQL Unicode};Server=127.0.0.1;Port=5432;Database=postgres;"
                   f"Uid=postgres;Pwd={PASSWORD};")
IS_WINDOWS = os.name == "nt"
IS_MAC = sys.platform == "darwin"
IS_LINUX = sys.platform.startswith("linux")
KEEP = os.environ.get("GOGOSQL_IT_KEEP") == "1"
CARGO = shlex.split(os.environ.get("GOGOSQL_IT_CARGO", "cargo"), posix=not IS_WINDOWS)
ENGINE = os.environ.get("CONTAINER_ENGINE") or ("podman" if shutil.which("podman") else "docker")
DEVNULL = subprocess.DEVNULL
# Engines run when none is named: odbc needs a Linux host (see above).
DEFAULT_ENGINES = [e for e in ALL_ENGINES if e != "odbc" or IS_LINUX]

tls_dir: Optional[Path] = None


def log(message: str) -> None:
    """Writes a `[it]` line to stderr, bold when stderr is a terminal."""
    tag = "\033[1m[it]\033[0m" if sys.stderr.isatty() and not IS_WINDOWS else "[it]"
    print(f"{tag} {message}", file=sys.stderr, flush=True)


def run(args: List[str], quiet: bool = True, env: Optional[Dict[str, str]] = None) -> bool:
    """Runs a command; true when it exits 0 (false also when it cannot be started)."""
    out = DEVNULL if quiet else None
    try:
        return subprocess.run(args, stdout=out, stderr=out if quiet else None, env=env).returncode == 0
    except OSError:
        return False


def volume(host: Path, target: str, options: str) -> str:
    """A `-v` value; the SELinux `:Z` relabel only on Linux."""
    opts = ("Z," + options if options else "Z") if IS_LINUX else options
    return f"{host}:{target}" + (f":{opts}" if opts else "")


def mssql_tls() -> bool:
    """A self-signed certificate and key for `localhost`, and the mssql.conf forcing encryption
    with them, in a temporary folder (removed at exit). Exports GOGOSQL_IT_MSSQL_TLS_CERT/_PORT."""
    global tls_dir
    tls_dir = Path(tempfile.mkdtemp())
    # openssl from the host, or else from the server image (it ships one).
    if shutil.which("openssl"):
        ssl, at = ["openssl"], str(tls_dir)
    else:
        ssl = [ENGINE, "run", "--rm", "--user", "0", "-v", volume(tls_dir, "/t", ""),
               "--entrypoint", "openssl", MSSQL_IMAGE]
        at = "/t"
    ok = run(ssl + ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost",
                    "-addext", "extendedKeyUsage=serverAuth",
                    "-addext", "basicConstraints=critical,CA:FALSE",
                    "-keyout", f"{at}/server.key", "-out", f"{at}/server.pem"])
    if not ok:
        return False
    (tls_dir / "mssql.conf").write_text(
        "[network]\n"
        "tlscert = /var/opt/mssql/tls/server.pem\n"
        "tlskey = /var/opt/mssql/tls/server.key\n"
        "tlsprotocols = 1.2\n"
        "forceencryption = 1\n"
        "[sqlagent]\n"
        "enabled = true\n",
        newline="\n",
    )
    # The server runs as its own user: it must read the key.
    try:
        tls_dir.chmod(0o755)
        for f in tls_dir.iterdir():
            f.chmod(0o644)
    except OSError:
        return False
    os.environ["GOGOSQL_IT_MSSQL_TLS_CERT"] = str(tls_dir / "server.pem")
    os.environ["GOGOSQL_IT_MSSQL_TLS_PORT"] = "51434"
    return True


def start(engine: str) -> bool:
    """Starts the engine's container (detached, removed when stopped)."""
    name = f"{PREFIX}-{engine}"
    if engine == "postgres":
        image = "localhost/gogosql-it-postgres:16"
        if not run([ENGINE, "build", "-q", "-t", image,
                    "-f", "scripts/it/postgres-pldebugger.Containerfile", "scripts/it"]):
            return False
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", "55432:5432",
                    "-e", f"POSTGRES_PASSWORD={PASSWORD}", image])
    if engine == "odbc":
        if not IS_LINUX:
            log("the odbc tests run their binary in a Linux container: Linux hosts only")
            return False
        if not run([ENGINE, "build", "-q", "-t", ODBC_RUNNER_IMAGE,
                    "-f", "scripts/it/odbc.Containerfile", "scripts/it"]):
            return False
        return run([ENGINE, "run", "-d", "--rm", "--name", name,
                    "-e", f"POSTGRES_PASSWORD={PASSWORD}", "docker.io/library/postgres:16"])
    if engine == "mssql":
        # One server for every test: forced encryption with a self-signed certificate for
        # `localhost`, also published on 51434 for the TLS test (the others trust any
        # certificate, so they are unaffected).
        if not mssql_tls():
            return False
        assert tls_dir is not None
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", "51433:1433",
                    "-p", "51434:1433",
                    "-v", volume(tls_dir / "mssql.conf", "/var/opt/mssql/mssql.conf", "ro"),
                    "-v", volume(tls_dir, "/var/opt/mssql/tls", "ro"), "-e", "ACCEPT_EULA=Y",
                    "-e", f"MSSQL_SA_PASSWORD={MSSQL_PASSWORD}",
                    "-e", "MSSQL_AGENT_ENABLED=true",
                    "-e", "MSSQL_MEMORY_LIMIT_MB=2048", MSSQL_IMAGE])
    if engine == "mysql":
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", "53306:3306",
                    "-e", f"MYSQL_ROOT_PASSWORD={PASSWORD}", "-e", "MYSQL_DATABASE=it",
                    "docker.io/library/mysql:8"])
    if engine == "oracle":
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", "51521:1521",
                    "-e", f"ORACLE_PASSWORD={PASSWORD}", "-e", "APP_USER=it",
                    "-e", f"APP_USER_PASSWORD={PASSWORD}", "docker.io/gvenzl/oracle-free:slim"])
    log(f"unknown engine {engine}")
    return False


def ready(engine: str) -> bool:
    """Whether the engine's server answers."""
    name = f"{PREFIX}-{engine}"
    if engine in ("postgres", "odbc"):
        return run([ENGINE, "exec", name, "pg_isready", "-U", "postgres", "-h", "127.0.0.1"])
    if engine == "mssql":
        return run([ENGINE, "exec", name, "/opt/mssql-tools18/bin/sqlcmd", "-C", "-S",
                    "localhost", "-U", "sa", "-P", MSSQL_PASSWORD, "-Q", "SELECT 1"])
    if engine == "mysql":
        return run([ENGINE, "exec", name, "mysql", "-uroot", f"-p{PASSWORD}", "-h127.0.0.1",
                    "-e", "SELECT 1", "it"])
    if engine == "oracle":
        try:
            logs = subprocess.run([ENGINE, "logs", name], stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT)
        except OSError:
            return False
        return b"DATABASE IS READY TO USE" in logs.stdout
    return False


def limit_for(engine: str) -> int:
    """Seconds to wait for the engine to be ready."""
    return {"oracle": 600, "mssql": 180}.get(engine, 120)


def wait_ready(engine: str, limit: int) -> bool:
    """Polls every 3 s until the engine is ready or `limit` seconds pass."""
    waited = 0
    while not ready(engine):
        time.sleep(3)
        waited += 3
        if waited >= limit:
            log(f"{engine} not ready after {limit}s")
            return False
    # The server answers a moment before it accepts every connection.
    time.sleep(3)
    return True


def stop(engine: str) -> None:
    """Stops the engine's container, if any."""
    if engine == "odbc":
        run([ENGINE, "stop", "-t", "5", f"{PREFIX}-odbc-runner"])
    run([ENGINE, "stop", "-t", "5", f"{PREFIX}-{engine}"])


def cache_dir() -> Path:
    """Where the downloaded Instant Client is kept."""
    if IS_WINDOWS and os.environ.get("LOCALAPPDATA"):
        return Path(os.environ["LOCALAPPDATA"]) / "gogosql" / "instantclient"
    return Path.home() / ".cache" / "gogosql" / "instantclient"


def instant_client_url() -> Optional[str]:
    """The basic-lite zip for this OS and architecture, None where Oracle ships none."""
    machine = platform.machine().lower()
    base = "https://download.oracle.com/otn_software"
    if IS_LINUX and machine in ("x86_64", "amd64"):
        return f"{base}/linux/instantclient/instantclient-basiclite-linuxx64.zip"
    if IS_LINUX and machine in ("aarch64", "arm64"):
        return f"{base}/linux/instantclient/instantclient-basiclite-linux-arm64.zip"
    if IS_WINDOWS and machine in ("amd64", "x86_64"):
        return f"{base}/nt/instantclient/instantclient-basiclite-windows.zip"
    return None


def extract(archive: Path, dest: Path) -> None:
    """Unzips keeping the Unix permissions stored in the archive."""
    with zipfile.ZipFile(archive) as zf:
        for info in zf.infolist():
            path = Path(zf.extract(info, dest))
            mode = info.external_attr >> 16
            if mode and not IS_WINDOWS:
                path.chmod(mode & 0o7777)


def find_client(cache: Path) -> Optional[Path]:
    """The first instantclient_* folder in the cache."""
    found = sorted(p for p in cache.glob("instantclient_*") if p.is_dir()) if cache.is_dir() else []
    return found[0] if found else None


def oracle_client() -> Optional[Path]:
    """ORACLE_CLIENT_DIR, or the cached (downloaded once) basic-lite Instant Client."""
    if os.environ.get("ORACLE_CLIENT_DIR"):
        return Path(os.environ["ORACLE_CLIENT_DIR"])
    cache = cache_dir()
    found = find_client(cache)
    if found:
        return found
    url = instant_client_url()
    if url is None:
        log("Oracle ships no Instant Client zip for this platform (on macOS only a .dmg): "
            "install it and set ORACLE_CLIENT_DIR")
        return None
    cache.mkdir(parents=True, exist_ok=True)
    log("downloading Oracle Instant Client (basic lite)")
    archive = cache / "ic.zip"
    try:
        urllib.request.urlretrieve(url, archive)
        extract(archive, cache)
    except (OSError, zipfile.BadZipFile) as err:
        log(f"Oracle Instant Client download failed: {err}")
        return None
    finally:
        archive.unlink(missing_ok=True)
    return find_client(cache)


def library_env(client: Path) -> Dict[str, str]:
    """The environment with the client folder first on the library search path."""
    var = "PATH" if IS_WINDOWS else "DYLD_LIBRARY_PATH" if IS_MAC else "LD_LIBRARY_PATH"
    env = dict(os.environ)
    env[var] = os.pathsep.join(p for p in (str(client), env.get(var, "")) if p)
    return env


def ui_filter(engine: str) -> str:
    """The prefix of the engine's tests in it_schema_compare.rs."""
    return "sqlserver_" if engine == "mssql" else f"{engine}_"


def it_test_file(engine: str) -> Path:
    return ROOT / "crates" / "gogosql-it" / "tests" / f"{engine}.rs"


def planned_tests(engine: str, areas: Optional[Set[str]]) -> List[str]:
    """The live tests of gogosql-it to run for `engine`; all of them when `areas` is None."""
    names = it_areas.test_names(it_test_file(engine))
    return names if areas is None else it_areas.tests_for(names, areas)


def test_binary(test: str) -> Optional[str]:
    """Builds gogosql-it's `test` target and returns the path of its executable."""
    try:
        out = subprocess.run(CARGO + ["test", "-p", "gogosql-it", "--test", test, "--no-run",
                                      "--message-format=json"],
                             stdout=subprocess.PIPE, stderr=DEVNULL, text=True)
    except OSError:
        return None
    for line in out.stdout.splitlines():
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("reason") == "compiler-artifact" and msg.get("executable") \
                and msg["target"]["name"] == test:
            return msg["executable"]
    return None


def odbc_tests(args: List[str]) -> bool:
    """Runs the odbc test binary in the runner container, inside the server's network (the
    driver reaches it on 127.0.0.1). The binary is mounted read-only at its own path."""
    binary = test_binary("odbc")
    if binary is None:
        log("could not build the odbc tests")
        return False
    folder = str(Path(binary).parent)
    return run([ENGINE, "run", "--rm", "--name", f"{PREFIX}-odbc-runner",
                "--network", f"container:{PREFIX}-odbc", "--security-opt", "label=disable",
                "-v", f"{folder}:{folder}:ro", "-e", f"GOGOSQL_IT_ODBC={ODBC_CONNECTION}",
                ODBC_RUNNER_IMAGE, binary, *args], quiet=False)


def runs_schema_compare(engine: str, areas: Optional[Set[str]]) -> bool:
    return engine in ("postgres", "mssql") and (areas is None or "schema_compare" in areas)


def test_engine(engine: str, areas: Optional[Set[str]] = None) -> bool:
    """Runs the engine's ignored tests of gogosql-it and it_schema_compare, limited to `areas`."""
    env = None
    if engine == "oracle":
        client = oracle_client()
        if client is None:
            log("no Oracle client")
            return False
        env = library_env(client)
    ok = True
    names = planned_tests(engine, areas)
    if names:
        # Exact names: a filter is a substring, and one test name can contain another.
        filters = [] if areas is None else ["--exact", *names]
        args = ["--ignored", "--test-threads=1", *filters]
        ok = odbc_tests(args) if engine == "odbc" else \
            run(CARGO + ["test", "-p", "gogosql-it", "--test", engine, "--", *args],
                quiet=False, env=env)
    if runs_schema_compare(engine, areas):
        ok = run(CARGO + ["test", "-p", "gogosql-ui", "--test", "it_schema_compare", "--",
                          "--ignored", "--test-threads=1", ui_filter(engine)],
                 quiet=False, env=env) and ok
    return ok


def cleanup(engines: List[str]) -> None:
    """Stops the containers (unless GOGOSQL_IT_KEEP=1) and removes the TLS folder."""
    if not KEEP:
        for engine in engines:
            stop(engine)
    if tls_dir is not None:
        shutil.rmtree(tls_dir, ignore_errors=True)


def run_pair(pair: List[str], result: Dict[str, str],
             plan: Optional[Dict[str, Set[str]]] = None) -> None:
    """Starts, waits for, tests and stops up to two engines."""
    for engine in pair:
        log(f"starting {engine}")
        if not start(engine):
            result[engine] = "could not start (image pull?)"
    for engine in pair:
        if engine in result:
            continue
        log(f"waiting for {engine}")
        if not wait_ready(engine, limit_for(engine)):
            result[engine] = "not ready"
            continue
        log(f"testing {engine}")
        areas = None if plan is None else plan[engine]
        result[engine] = "passed" if test_engine(engine, areas) else "FAILED"
    if not KEEP:
        for engine in pair:
            stop(engine)


def parse(argv: List[str]):
    """(engines, plan, dry run): plan maps each engine to its areas, None for everything."""
    engines: List[str] = []
    areas: Set[str] = set()
    changed: Optional[str] = None
    use_changed = dry = False
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--changed":
            use_changed = True
            if i + 1 < len(argv) and not argv[i + 1].startswith("-") \
                    and argv[i + 1] not in ALL_ENGINES:
                changed = argv[i + 1]
                i += 1
        elif arg == "--area":
            i += 1
            if i >= len(argv) or argv[i] not in it_areas.AREAS:
                sys.exit(f"--area needs one of: {', '.join(it_areas.EVERY_AREA)}")
            areas.add(argv[i])
        elif arg == "--plan":
            dry = True
        elif arg in ALL_ENGINES:
            engines.append(arg)
        else:
            sys.exit(f"unknown argument {arg!r} (see --help)")
        i += 1
    plan: Optional[Dict[str, Set[str]]] = None
    if use_changed:
        files = it_areas.changed_files(changed)
        selection = it_areas.select(files)
        if areas:
            selection = {e: a & areas for e, a in selection.items() if a & areas}
        plan = {e: a for e, a in selection.items() if e in DEFAULT_ENGINES}
        if engines:
            plan = {e: a for e, a in plan.items() if e in engines}
    elif areas:
        plan = {e: set(areas) for e in (engines or DEFAULT_ENGINES)}
    if plan is not None:
        engines = [e for e in ALL_ENGINES if e in plan
                   and (planned_tests(e, plan[e]) or runs_schema_compare(e, plan[e]))]
    return engines or ([] if plan is not None else list(DEFAULT_ENGINES)), plan, dry


def warn_unmapped() -> None:
    """A live test whose name no area matches always runs: say so, so it gets an area."""
    for engine in ALL_ENGINES:
        for name in it_areas.test_names(it_test_file(engine)):
            if it_areas.area_of(name) is None:
                log(f"{engine}: test {name} belongs to no area (see scripts/it_areas.py)")


def main(argv: List[str]) -> int:
    if any(a in ("-h", "--help") for a in argv):
        print(__doc__)
        return 0
    os.chdir(ROOT)
    engines, plan, dry = parse(argv)
    warn_unmapped()
    if plan is not None:
        for engine in engines:
            tests = planned_tests(engine, plan[engine])
            if runs_schema_compare(engine, plan[engine]):
                tests = tests + [f"it_schema_compare::{ui_filter(engine)}*"]
            log(f"{engine} [{', '.join(sorted(plan[engine]))}]: {', '.join(tests)}")
        if not engines:
            log("nothing to run: the changes touch no area a live test covers")
            return 0
    if dry:
        return 0
    os.environ["GOGOSQL_IT_MSSQL_PASSWORD"] = MSSQL_PASSWORD
    result: Dict[str, str] = {}
    try:
        # Build the tests first, while no container uses memory.
        if not run(CARGO + ["test", "-p", "gogosql-it", "--no-run"], quiet=False):
            return 1
        if not run(CARGO + ["test", "-p", "gogosql-ui", "--test", "it_schema_compare",
                            "--no-run"], quiet=False):
            return 1
        for i in range(0, len(engines), 2):
            run_pair(engines[i:i + 2], result, plan)
    finally:
        cleanup(engines)
    status = 0
    for engine in engines:
        outcome = result.get(engine, "")
        log(f"{engine}: {outcome}")
        if outcome != "passed":
            status = 1
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
