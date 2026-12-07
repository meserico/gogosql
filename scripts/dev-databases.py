#!/usr/bin/env python3
"""Starts one database server per engine in containers and fills each with the sample "shop"
database, for trying GoGoSql by hand. The integration tests do not use these: they start their own.

    scripts/dev-databases.py up      start the servers (if needed) and reseed them
    scripts/dev-databases.py seed    reseed the running servers from scratch
    scripts/dev-databases.py info    print the connection parameters
    scripts/dev-databases.py down    stop and remove the servers and their data

The container engine is podman, or docker when podman is missing; CONTAINER_ENGINE picks one.
Runs on Windows, Linux and macOS.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPOSE_FILE = ROOT / "dev" / "compose.yaml"
SEED_SCRIPT = ROOT / "dev" / "seed" / "generate.py"
OUT = ROOT / "dev" / "seed" / "out"
PASSWORD = "GoGoSql2026"

INFO = f"""
Connection parameters (host 127.0.0.1, password {PASSWORD} everywhere):

  PostgreSQL   port 5432   database shop       user gogosql
  MySQL        port 3306   database shop       user gogosql   (root: {PASSWORD})
  MariaDB      port 3307   database shop       user gogosql   (root: {PASSWORD})
  SQL Server   port 1433   database shop       user sa        trust the server certificate
  Oracle       port 1521   service  FREEPDB1   user gogosql   (system: {PASSWORD})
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


def seed(engine: str) -> None:
    subprocess.run([sys.executable, str(SEED_SCRIPT), str(OUT)], check=True)
    exec_ = [engine, "exec", "-i"]

    print("==> PostgreSQL")
    run([*exec_, "-e", f"PGPASSWORD={PASSWORD}", "gogosql-dev-postgres",
         "psql", "-q", "-X", "-U", "gogosql", "-d", "shop"], OUT / "postgres.sql")

    print("==> MySQL")
    run([*exec_, "-e", f"MYSQL_PWD={PASSWORD}", "gogosql-dev-mysql",
         "mysql", "--default-character-set=utf8mb4", "-ugogosql", "shop"], OUT / "mysql.sql")

    print("==> MariaDB")
    run([*exec_, "-e", f"MYSQL_PWD={PASSWORD}", "gogosql-dev-mariadb",
         "mariadb", "--default-character-set=utf8mb4", "-ugogosql", "shop"], OUT / "mariadb.sql")

    print("==> SQL Server")
    subprocess.run([engine, "cp", str(OUT / "sqlserver.sql"), "gogosql-dev-sqlserver:/tmp/seed.sql"],
                   check=True, stdout=subprocess.DEVNULL)
    run([engine, "exec", "gogosql-dev-sqlserver", "sh", "-c", SQLSERVER_SEED])

    print("==> Oracle")
    run([*exec_, "-e", "NLS_LANG=AMERICAN_AMERICA.AL32UTF8", "gogosql-dev-oracle",
         "sqlplus", "-S", "-L", f"gogosql/{PASSWORD}@//localhost:1521/FREEPDB1"], OUT / "oracle.sql")


def main(arguments: list[str]) -> None:
    action = arguments[0] if arguments else "up"
    if action == "info":
        print(INFO)
        return
    if action not in ("up", "seed", "down"):
        sys.exit(f"usage: {Path(__file__).name} [up|seed|info|down]")
    engine = container_engine()
    compose = [engine, "compose", "-f", str(COMPOSE_FILE)]
    if action == "up":
        run([*compose, "up", "-d", "--wait"])
        seed(engine)
        print(INFO)
    elif action == "seed":
        seed(engine)
    else:
        run([*compose, "down", "-v"])


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except subprocess.CalledProcessError as error:
        sys.exit(f"dev-databases: {' '.join(map(str, error.cmd))} failed ({error.returncode})")
