# The runner of the ODBC live tests: unixODBC and the PostgreSQL ODBC driver, nothing else. The
# test binary is built on the host and mounted read-only; it runs here, in the network namespace
# of the PostgreSQL server container, so no ODBC driver is ever installed on the host. Debian
# trixie's glibc (2.41) is new enough for binaries built on current distributions.
FROM docker.io/library/debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends unixodbc odbc-postgresql \
 && rm -rf /var/lib/apt/lists/*
