#!/usr/bin/env python3
"""Starts one database server per engine in containers and fills each with the sample "shop"
database, for trying GoGoSql by hand. The integration tests do not use these: they start their own.

    scripts/dev-databases.py up      start the servers (if needed) and reseed them
    scripts/dev-databases.py up postgres sqlserver   only those engines (saves memory)
    scripts/dev-databases.py seed    reseed the running servers from scratch
    scripts/dev-databases.py info    print the connection parameters
    scripts/dev-databases.py down    stop and remove the servers and their data

The container engine is podman, or docker when podman is missing; CONTAINER_ENGINE picks one.
Runs on Windows, Linux and macOS.
"""
from __future__ import annotations

import os
import shutil
import socket
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPOSE_FILE = ROOT / "dev" / "compose.yaml"
SEED_SCRIPT = ROOT / "dev" / "seed" / "generate.py"
OUT = ROOT / "dev" / "seed" / "out"
PASSWORD = "GoGoSql2026"

# Each engine's port on 127.0.0.1, as dev/compose.yaml publishes it by default.
PORTS = {"postgres": 5432, "mysql": 3306, "mariadb": 3307, "sqlserver": 1433, "oracle": 1521}


def port_free(port: int) -> bool:
    """Whether nothing listens on 127.0.0.1:`port` (a local server of the same engine often does)."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        return probe.connect_ex(("127.0.0.1", port)) != 0


def published_port(engine: str, name: str) -> int | None:
    """The host port the running dev container of `name` already publishes, if it runs."""
    answer = subprocess.run([engine, "port", f"gogosql-dev-{name}"], capture_output=True, text=True)
    for line in answer.stdout.splitlines():
        if "127.0.0.1:" in line:
            return int(line.rsplit(":", 1)[1])
    return None


def publish_ports(engine: str, chosen: tuple[str, ...]) -> dict[str, int]:
    """The port each engine is published on: the one its running container already uses, else its
    default, or the first free one from its default plus 10000 when something on this machine
    already listens there (a local SQL Server on 1433). Passed to compose through
    GOGOSQL_DEV_<ENGINE>_PORT; a value already set is kept."""
    ports = {}
    for name in chosen:
        variable = f"GOGOSQL_DEV_{name.upper()}_PORT"
        running = published_port(engine, name)
        port = int(os.environ.get(variable, 0)) or running or PORTS[name]
        if variable not in os.environ and running is None and not port_free(port):
            port += 10000
            while not port_free(port):
                port += 1
            print(f"dev-databases: port {PORTS[name]} is in use here, {name} is published on {port}")
        os.environ[variable] = str(port)
        ports[name] = port
    return ports


def info(ports: dict[str, int]) -> str:
    port = lambda name: ports.get(name, PORTS[name])
    return f"""
Connection parameters (host 127.0.0.1, password {PASSWORD} everywhere):

  PostgreSQL   port {port("postgres")}   database shop       user gogosql
  MySQL        port {port("mysql")}   database shop       user gogosql   (root: {PASSWORD})
  MariaDB      port {port("mariadb")}   database shop       user gogosql   (root: {PASSWORD})
  SQL Server   port {port("sqlserver")}   database shop       user sa        trust the server certificate
  Oracle       port {port("oracle")}   service  FREEPDB1   user gogosql   (system: {PASSWORD})
"""

# Inside the SQL Server container: the tools folder moved between image versions.
SQLSERVER_SEED = (
    "if [ -x /opt/mssql-tools18/bin/sqlcmd ]; then set -- /opt/mssql-tools18/bin/sqlcmd -C; "
    "else set -- /opt/mssql-tools/bin/sqlcmd; fi; "
    '"$@" -S localhost -U sa -P "$MSSQL_SA_PASSWORD" -b -x -I -f 65001 -i /tmp/seed.sql'
)


def container_engine() -> str:
    chosen = os.environ.get("CONTAINER_ENGINE")
    if chosen:
        return chosen
    for candidate in ("podman", "docker"):
        if shutil.which(candidate):
            return candidate
    sys.exit("dev-databases: neither podman nor docker is installed")


def run(command: list[str], stdin: Path | None = None) -> None:
    """Runs a command, its input from a file when given; stops the script when it fails."""
    if stdin is None:
        subprocess.run(command, check=True)
        return
    with stdin.open("rb") as source:
        subprocess.run(command, stdin=source, check=True, stdout=subprocess.DEVNULL)


# The engines, by their service name in dev/compose.yaml.
ENGINES = ("postgres", "mysql", "mariadb", "sqlserver", "oracle")


def seed(engine: str, chosen: tuple[str, ...]) -> None:
    subprocess.run([sys.executable, str(SEED_SCRIPT), str(OUT)], check=True)
    exec_ = [engine, "exec", "-i"]

    if "postgres" in chosen:
        print("==> PostgreSQL")
        run([*exec_, "-e", f"PGPASSWORD={PASSWORD}", "gogosql-dev-postgres",
             "psql", "-q", "-X", "-U", "gogosql", "-d", "shop"], OUT / "postgres.sql")

    if "mysql" in chosen:
        print("==> MySQL")
        run([*exec_, "-e", f"MYSQL_PWD={PASSWORD}", "gogosql-dev-mysql",
             "mysql", "--default-character-set=utf8mb4", "-ugogosql", "shop"], OUT / "mysql.sql")

    if "mariadb" in chosen:
        print("==> MariaDB")
        run([*exec_, "-e", f"MYSQL_PWD={PASSWORD}", "gogosql-dev-mariadb",
             "mariadb", "--default-character-set=utf8mb4", "-ugogosql", "shop"], OUT / "mariadb.sql")

    if "sqlserver" in chosen:
        print("==> SQL Server")
        subprocess.run([engine, "cp", str(OUT / "sqlserver.sql"), "gogosql-dev-sqlserver:/tmp/seed.sql"],
                       check=True, stdout=subprocess.DEVNULL)
        run([engine, "exec", "gogosql-dev-sqlserver", "sh", "-c", SQLSERVER_SEED])

    if "oracle" in chosen:
        print("==> Oracle")
        run([*exec_, "-e", "NLS_LANG=AMERICAN_AMERICA.AL32UTF8", "gogosql-dev-oracle",
             "sqlplus", "-S", "-L", f"gogosql/{PASSWORD}@//localhost:1521/FREEPDB1"], OUT / "oracle.sql")


def main(arguments: list[str]) -> None:
    action = arguments[0] if arguments else "up"
    if action == "info":
        print(info({}))
        return
    if action not in ("up", "seed", "down"):
        sys.exit(f"usage: {Path(__file__).name} [up|seed|info|down] [engine ...]")
    chosen = tuple(arguments[1:]) or ENGINES
    unknown = [name for name in chosen if name not in ENGINES]
    if unknown:
        sys.exit(f"dev-databases: unknown engine {', '.join(unknown)}; choose from {', '.join(ENGINES)}")
    engine = container_engine()
    compose = [engine, "compose", "-f", str(COMPOSE_FILE)]
    if action == "up":
        ports = publish_ports(engine, chosen)
        run([*compose, "up", "-d", "--wait", *chosen])
        seed(engine, chosen)
        print(info(ports))
    elif action == "seed":
        seed(engine, chosen)
    else:
        run([*compose, "down", "-v"])


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except subprocess.CalledProcessError as error:
        sys.exit(f"dev-databases: {' '.join(map(str, error.cmd))} failed ({error.returncode})")
