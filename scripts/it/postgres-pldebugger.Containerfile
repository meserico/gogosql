# PostgreSQL 16 with pldebugger, pg_cron and pgAgent, for the routine debugger and the
# scheduled jobs integration tests. pg_cron runs its jobs in the `postgres` database; the
# entrypoint also runs the pgAgent daemon against it, so pgAgent jobs really run.
FROM docker.io/library/postgres:16
RUN apt-get update \
 && apt-get install -y --no-install-recommends postgresql-16-pldebugger postgresql-16-cron pgagent \
 && rm -rf /var/lib/apt/lists/*
# Once the server accepts TCP connections, pgagent runs in the foreground against `postgres`
# and is started again when it exits (it exits until the tests create the pgagent extension);
# the standard entrypoint then starts the server with the CMD arguments.
ENTRYPOINT ["sh", "-c", "(while :; do if pg_isready -q -h 127.0.0.1 -U postgres; then pgagent -f -l 1 \"hostaddr=127.0.0.1 dbname=postgres user=postgres password=$POSTGRES_PASSWORD\" || true; fi; sleep 2; done) & exec docker-entrypoint.sh \"$@\"", "postgres-entrypoint"]
CMD ["postgres", "-c", "shared_preload_libraries=plugin_debugger,pg_cron", "-c", "cron.database_name=postgres"]
