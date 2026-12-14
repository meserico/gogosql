#!/usr/bin/env python3
"""Integration tests against real servers in podman (or docker) containers.

    scripts/integration-tests.py [postgres] [mssql] [mysql] [oracle] [odbc] [postgres96] [mariadb]
                                          (default: all but the extra postgres96 and mariadb)
    scripts/integration-tests.py --changed [BASE]    only what the changed files can affect
    scripts/integration-tests.py --area cursor --area admin [engines]   only those areas
    scripts/integration-tests.py --changed --plan    show what would run, start nothing

Areas: the tests are grouped by what they exercise (connect, cursor, metadata, data_edit, ddl,
admin, transfer, debugger, mcp, schema_compare, data_compare, plan; see scripts/it_areas.py). With --changed the
files changed since BASE (default: the last commit), uncommitted and new files included, select
the engines and areas to test: a provider file selects its engine only, a data-layer file the
areas it serves, a file shared by everything every area; a change no live test can notice (the
interface, translations, documents) starts no server at all. Only the engines with something to
run are started.

Engines run two at a time (to spare memory): each pair is started, waited for, tested and
stopped before the next. The tests are the `#[ignore]`d ones of crates/gogosql-it (the engine's
own file, plus its tests in the shared files such as prerequisites.rs, see
it_areas.SHARED_TEST_FILES) and those of the live files of crates/gogosql-ui/tests
(it_schema_compare.rs, it_data_compare.rs, it_object_editor.rs, see it_areas.UI_TEST_FILES) named after the engine, run
with `--ignored`; they read GOGOSQL_IT_* variables, which this script sets.

Tests that need two engines at once (a copy between engines, crates/gogosql-it/tests/
transfer_engines.rs, see it_areas.CROSS_ENGINE_TEST_FILES) run after the engines' own tests:
the engines each test names are started together, its tests run, and they are stopped again.

The `odbc` engine is a PostgreSQL server reached through the PostgreSQL ODBC driver. No driver is
installed on the host: the test binary is built on the host, then run inside a small runner
container (scripts/it/odbc.Containerfile: unixODBC and the driver) that shares the server
container's network. Linux only, since the binary must run in a Linux container.

The `postgres96` and `mariadb` engines are optional extra servers (PostgreSQL 9.6, port 55496;
MariaDB 11, port 53307) for their provider's server-specific code (see
it_areas.EXTRA_SERVER_ENGINES): they are not in the default run; --changed selects one only when
those provider files change.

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
import socket
import stat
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
from term import style  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
ALL_ENGINES = it_areas.ALL_ENGINES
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
# Engines run when none is named: odbc needs a Linux host (see above); extra-server engines only
# when named or selected by --changed.
DEFAULT_ENGINES = [e for e in it_areas.ENGINES if e != "odbc" or IS_LINUX]
# Engines --changed may select.
CHANGED_ENGINES = DEFAULT_ENGINES + list(it_areas.EXTRA_SERVER_ENGINES)

tls_dir: Optional[Path] = None


def log(message: str) -> None:
    """Writes a `[it]` line to stderr, bold when stderr is a terminal."""
    print(f"{style('[it]', '1', sys.stderr)} {message}", file=sys.stderr, flush=True)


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
    with them, in a temporary folder (removed at exit). Exports GOGOSQL_IT_MSSQL_TLS_CERT."""
    global tls_dir
    # One folder per run, made once (SQL Server may start twice: per engine, then for a
    # cross-engine test) and removed by `cleanup`. mkdtemp creates it owner-only; it is opened up
    # to the server's user below only for as long as the run lasts.
    if tls_dir is not None and (tls_dir / "mssql.conf").is_file():
        return True
    if tls_dir is None:
        tls_dir = Path(tempfile.mkdtemp(prefix="gogosql-it-tls-"))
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
    return True


# Each engine's host port: the variable the tests read it from, and its usual value.
HOST_PORTS = {
    "postgres": ("GOGOSQL_IT_PG_PORT", 55432),
    "postgres96": ("GOGOSQL_IT_PG96_PORT", 55496),
    "mssql": ("GOGOSQL_IT_MSSQL_PORT", 51433),
    "mssql-tls": ("GOGOSQL_IT_MSSQL_TLS_PORT", 51434),
    "mysql": ("GOGOSQL_IT_MYSQL_PORT", 53306),
    "mariadb": ("GOGOSQL_IT_MARIADB_PORT", 53307),
    "oracle": ("GOGOSQL_IT_ORACLE_PORT", 51521),
}


def bindable(port: int) -> bool:
    """Whether a server could listen on 127.0.0.1:`port`: nothing holds it, and the system does
    not reserve it (Windows keeps whole ranges for Hyper-V, where a published port silently
    never answers)."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        try:
            probe.bind(("127.0.0.1", port))
        except OSError:
            return False
    return True


def host_port(key: str) -> int:
    """The host port of `key` (see HOST_PORTS): the value already in its variable, else its usual
    port, or the first bindable one after it, which is then exported for the tests."""
    variable, port = HOST_PORTS[key]
    if os.environ.get(variable):
        return int(os.environ[variable])
    if not bindable(port):
        moved = next(p for p in range(port + 1, port + 1000) if bindable(p))
        log(f"port {port} cannot be used here: {key} is published on {moved}")
        port = moved
    os.environ[variable] = str(port)
    return port


def start(engine: str) -> bool:
    """Starts the engine's container (detached, removed when stopped)."""
    name = f"{PREFIX}-{engine}"
    if engine == "postgres":
        image = "localhost/gogosql-it-postgres:16"
        if not run([ENGINE, "build", "-q", "-t", image,
                    "-f", "scripts/it/postgres-pldebugger.Containerfile", "scripts/it"]):
            return False
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", f"{host_port('postgres')}:5432",
                    "-e", f"POSTGRES_PASSWORD={PASSWORD}", image])
    if engine == "postgres96":
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", f"{host_port('postgres96')}:5432",
                    "-e", f"POSTGRES_PASSWORD={PASSWORD}", "docker.io/library/postgres:9.6"])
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
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", f"{host_port('mssql')}:1433",
                    "-p", f"{host_port('mssql-tls')}:1433",
                    "-v", volume(tls_dir / "mssql.conf", "/var/opt/mssql/mssql.conf", "ro"),
                    "-v", volume(tls_dir, "/var/opt/mssql/tls", "ro"), "-e", "ACCEPT_EULA=Y",
                    "-e", f"MSSQL_SA_PASSWORD={MSSQL_PASSWORD}",
                    "-e", "MSSQL_AGENT_ENABLED=true",
                    "-e", "MSSQL_MEMORY_LIMIT_MB=2048", MSSQL_IMAGE])
    if engine == "mysql":
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", f"{host_port('mysql')}:3306",
                    "-e", f"MYSQL_ROOT_PASSWORD={PASSWORD}", "-e", "MYSQL_DATABASE=it",
                    "docker.io/library/mysql:8"])
    if engine == "mariadb":
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", f"{host_port('mariadb')}:3306",
                    "-e", f"MARIADB_ROOT_PASSWORD={PASSWORD}", "-e", "MARIADB_DATABASE=it",
                    "docker.io/library/mariadb:11"])
    if engine == "oracle":
        return run([ENGINE, "run", "-d", "--rm", "--name", name, "-p", f"{host_port('oracle')}:1521",
                    "-e", f"ORACLE_PASSWORD={PASSWORD}", "-e", "APP_USER=it",
                    "-e", f"APP_USER_PASSWORD={PASSWORD}", "docker.io/gvenzl/oracle-free:slim"])
    log(f"unknown engine {engine}")
    return False


def ready(engine: str) -> bool:
    """Whether the engine's server answers."""
    name = f"{PREFIX}-{engine}"
    if engine in ("postgres", "odbc", "postgres96"):
        return run([ENGINE, "exec", name, "pg_isready", "-U", "postgres", "-h", "127.0.0.1"])
    if engine == "mssql":
        return run([ENGINE, "exec", name, "/opt/mssql-tools18/bin/sqlcmd", "-C", "-S",
                    "localhost", "-U", "sa", "-P", MSSQL_PASSWORD, "-Q", "SELECT 1"])
    if engine == "mysql":
        return run([ENGINE, "exec", name, "mysql", "-uroot", f"-p{PASSWORD}", "-h127.0.0.1",
                    "-e", "SELECT 1", "it"])
    if engine == "mariadb":
        return run([ENGINE, "exec", name, "mariadb", "-uroot", f"-p{PASSWORD}", "-h127.0.0.1",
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


def running(engine: str) -> bool:
    """Whether the engine's container is up."""
    return run([ENGINE, "container", "inspect", f"{PREFIX}-{engine}"])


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
    """Unzips keeping the Unix permissions and symbolic links stored in the archive (the Instant
    Client names its libraries through links such as libclntsh.so -> libclntsh.so.23.1, which
    `ZipFile.extract` would write as text files). A link pointing outside `dest` is refused."""
    root = dest.resolve()
    with zipfile.ZipFile(archive) as zf:
        for info in zf.infolist():
            mode = info.external_attr >> 16
            if stat.S_ISLNK(mode) and not IS_WINDOWS:
                path = dest / info.filename
                target = zf.read(info).decode("utf-8")
                resolved = (path.parent / target).resolve()
                if os.path.isabs(target) or not resolved.is_relative_to(root):
                    raise OSError(f"{info.filename}: link to {target} leaves the archive")
                path.parent.mkdir(parents=True, exist_ok=True)
                if path.is_symlink() or path.exists():
                    path.unlink()
                os.symlink(target, path)
                continue
            path = Path(zf.extract(info, dest))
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
    # Unpacked into a temporary folder and moved into the cache only when complete, so an
    # interrupted download never leaves a half-extracted client behind.
    try:
        with tempfile.TemporaryDirectory(dir=cache) as temporary:
            archive = Path(temporary) / "ic.zip"
            staging = Path(temporary) / "files"
            urllib.request.urlretrieve(url, archive)
            extract(archive, staging)
            unpacked = find_client(staging)
            if unpacked is None:
                log("the Oracle Instant Client archive holds no instantclient_* folder")
                return None
            unpacked.rename(cache / unpacked.name)
    except (OSError, zipfile.BadZipFile) as err:
        log(f"Oracle Instant Client download failed: {err}")
        return None
    return find_client(cache)


def library_env(client: Path) -> Dict[str, str]:
    """The environment with the client folder first on the library search path."""
    var = "PATH" if IS_WINDOWS else "DYLD_LIBRARY_PATH" if IS_MAC else "LD_LIBRARY_PATH"
    env = dict(os.environ)
    env[var] = os.pathsep.join(p for p in (str(client), env.get(var, "")) if p)
    return env


def it_test_file(engine: str) -> Path:
    return ROOT / "crates" / "gogosql-it" / "tests" / f"{engine}.rs"


def engine_tests(engine: str) -> Dict[str, List[str]]:
    """Every live test of gogosql-it for `engine`, by test target: its own file, then its tests
    in the shared files (the odbc tests run in a container from one binary: their file only)."""
    found = {engine: it_areas.test_names(it_test_file(engine))}
    if engine != "odbc":
        for stem, engines in it_areas.SHARED_TEST_FILES.items():
            prefix = engines.get(engine)
            if prefix:
                found[stem] = [n for n in it_areas.test_names(it_test_file(stem)) if n.startswith(prefix)]
    return {target: names for target, names in found.items() if names}


def planned_tests(engine: str, areas: Optional[Set[str]]) -> Dict[str, List[str]]:
    """The live tests of gogosql-it to run for `engine`, by test target; all of them when
    `areas` is None."""
    tests = engine_tests(engine)
    if areas is not None:
        tests = {target: it_areas.tests_for(names, areas) for target, names in tests.items()}
    return {target: names for target, names in tests.items() if names}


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


def ui_tests(engine: str, areas: Optional[Set[str]]) -> Dict[str, List[str]]:
    """The live interface tests to run for `engine` (none through the ODBC runner container)."""
    return {} if engine == "odbc" else it_areas.ui_tests(engine, areas)


def test_engine(engine: str, areas: Optional[Set[str]] = None) -> bool:
    """Runs the engine's ignored tests of gogosql-it and of the interface, limited to `areas`."""
    env = oracle_env([engine])
    if engine == "oracle" and env is None:
        log("no Oracle client")
        return False
    ok = True
    for target, names in planned_tests(engine, areas).items():
        # Exact names: a filter is a substring, and one test name can contain another (and a
        # shared file also holds other engines' tests).
        filters = [] if areas is None and target == engine else ["--exact", *names]
        args = ["--ignored", "--test-threads=1", *filters]
        ok = (odbc_tests(args) if engine == "odbc" else
              run(CARGO + ["test", "-p", "gogosql-it", "--test", target, "--", *args],
                  quiet=False, env=env)) and ok
    for target, names in ui_tests(engine, areas).items():
        ok = run(CARGO + ["test", "-p", "gogosql-ui", "--test", target, "--",
                          "--ignored", "--test-threads=1", "--exact", *names],
                 quiet=False, env=env) and ok
    return ok


def oracle_env(engines) -> Optional[Dict[str, str]]:
    """The environment the tests need when Oracle is among `engines` (its client library);
    None (inherit) otherwise, and when no client is found (the caller reports it)."""
    if "oracle" not in engines:
        return None
    client = oracle_client()
    return library_env(client) if client is not None else None


def cross_plan(engines: List[str], plan: Optional[Dict[str, Set[str]]]) \
        -> Dict[str, Dict[tuple, List[str]]]:
    """The cross-engine tests to run: file stem -> servers needed -> test names."""
    allowed = list(plan) if plan is not None else engines
    found = {stem: it_areas.cross_engine_tests(stem, allowed, plan)
             for stem in it_areas.CROSS_ENGINE_TEST_FILES}
    return {stem: groups for stem, groups in found.items() if groups}


def run_cross(cross: Dict[str, Dict[tuple, List[str]]], result: Dict[str, str]) -> None:
    """Starts the servers of each group of cross-engine tests together, runs them, stops them."""
    groups: Dict[tuple, List[tuple]] = {}
    for stem, by_engines in cross.items():
        for needed, names in by_engines.items():
            groups.setdefault(needed, []).append((stem, names))
    for needed, targets in groups.items():
        label = "+".join(needed)
        log(f"cross-engine: starting {label}")
        # A server still up (GOGOSQL_IT_KEEP=1) is reused, and left running.
        started = [e for e in needed if not running(e)]
        ok = all(start(e) for e in started) and all(wait_ready(e, limit_for(e)) for e in needed)
        if ok:
            env = oracle_env(needed)
            if "oracle" in needed and env is None:
                log("no Oracle client")
                ok = False
            for stem, names in targets if ok else []:
                ok = run(CARGO + ["test", "-p", "gogosql-it", "--test", stem, "--",
                                  "--ignored", "--test-threads=1", "--exact", *names],
                         quiet=False, env=env) and ok
        result[f"cross-engine {label}"] = "passed" if ok else "FAILED"
        if not KEEP:
            for e in started:
                stop(e)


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
        plan = {e: a for e, a in selection.items() if e in CHANGED_ENGINES}
        if engines:
            plan = {e: a for e, a in plan.items() if e in engines}
    elif areas:
        plan = {e: set(areas) for e in (engines or DEFAULT_ENGINES)}
    if plan is not None:
        engines = [e for e in ALL_ENGINES if e in plan
                   and (planned_tests(e, plan[e]) or ui_tests(e, plan[e]))]
    return engines or ([] if plan is not None else list(DEFAULT_ENGINES)), plan, dry


def warn_unmapped() -> None:
    """A live test whose name no area matches always runs, and one in no engine's plan never
    runs: say so, so it gets an area or an engine."""
    known = set(ALL_ENGINES) | set(it_areas.SHARED_TEST_FILES)
    for stem in it_areas.CROSS_ENGINE_TEST_FILES:
        known.add(stem)
        for name in it_areas.test_names(it_test_file(stem)):
            if it_areas.area_of(name) is None:
                log(f"{stem}.rs: test {name} belongs to no area (see scripts/it_areas.py)")
            if not it_areas.cross_engines(name):
                log(f"{stem}.rs: test {name} names no server engine, so it never runs")
    for path in sorted(it_test_file("x").parent.glob("*.rs")):
        names = it_areas.test_names(path)
        if path.stem not in known:
            if names:
                log(f"{path.name}: live tests no engine runs (see SHARED_TEST_FILES in scripts/it_areas.py)")
            continue
        prefixes = tuple(it_areas.SHARED_TEST_FILES.get(path.stem, {}).values())
        for name in names:
            if it_areas.area_of(name) is None:
                log(f"{path.name}: test {name} belongs to no area (see scripts/it_areas.py)")
            if prefixes and not name.startswith(prefixes):
                log(f"{path.name}: test {name} names no engine, so it never runs")
    engine_prefixes = tuple(it_areas.UI_ENGINE_PREFIX.values())
    for stem, area in it_areas.UI_TEST_FILES.items():
        for name in it_areas.test_names(it_areas.ui_test_file(stem)):
            if it_areas.area_of(name) != area:
                log(f"{stem}.rs: test {name} is not of area {area} (see scripts/it_areas.py)")
            if not name.startswith(engine_prefixes):
                log(f"{stem}.rs: test {name} names no engine, so it never runs")


def main(argv: List[str]) -> int:
    if any(a in ("-h", "--help") for a in argv):
        print(__doc__)
        return 0
    os.chdir(ROOT)
    engines, plan, dry = parse(argv)
    warn_unmapped()
    cross = cross_plan(engines, plan)
    for stem, groups in cross.items():
        for needed, names in groups.items():
            log(f"cross-engine {'+'.join(needed)}: {', '.join(f'{stem}::{n}' for n in names)}")
    if plan is not None:
        for engine in engines:
            tests = [f"{target}::{n}" if target != engine else n
                     for target, names in planned_tests(engine, plan[engine]).items() for n in names]
            tests += [f"{target}::{n}" for target, names in ui_tests(engine, plan[engine]).items()
                      for n in names]
            log(f"{engine} [{', '.join(sorted(plan[engine]))}]: {', '.join(tests)}")
        if not engines and not cross:
            log("nothing to run: the changes touch no area a live test covers")
            return 0
    if dry:
        return 0
    os.environ["GOGOSQL_IT_MSSQL_PASSWORD"] = MSSQL_PASSWORD
    # The prerequisite tests reuse the engine containers, on the same host ports.
    os.environ["GOGOSQL_IT_PREREQ_PG_PORT"] = str(host_port("postgres"))
    os.environ["GOGOSQL_IT_PREREQ_ORACLE_PORT"] = str(host_port("oracle"))
    result: Dict[str, str] = {}
    try:
        # Build the tests first, while no container uses memory.
        if not run(CARGO + ["test", "-p", "gogosql-it", "--no-run"], quiet=False):
            return 1
        # The interface crate is the heaviest to build: only when one of its live tests runs.
        targets = sorted({t for e in engines
                          for t in ui_tests(e, None if plan is None else plan[e])})
        if targets and not run(CARGO + ["test", "-p", "gogosql-ui", "--no-run",
                                        *[a for t in targets for a in ("--test", t)]],
                               quiet=False):
            return 1
        for i in range(0, len(engines), 2):
            run_pair(engines[i:i + 2], result, plan)
        run_cross(cross, result)
    finally:
        cleanup(sorted(set(engines) | {e for g in cross.values() for n in g for e in n}))
    status = 0
    for engine in engines + [k for k in result if k.startswith("cross-engine ")]:
        outcome = result.get(engine, "")
        log(f"{engine}: {outcome}")
        if outcome != "passed":
            status = 1
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
