#!/usr/bin/env bash
# Own throwaway PostgreSQL instance for the outage tests (tests/chaos).
# The shared reference instance (127.0.0.1:54329) is NEVER touched: own data directory under
# %TEMP%/paperrust-chaos/pg, own port (default 54400), own log file.
# Invocation: tests/chaos/pg.sh [init|start|stop|kill|restart|status|createdb <name> [--snapshot]|dropdb <name>|psql …|destroy]
#   init      = initdb (if not present) + start + role paperless
#   stop      = pg_ctl stop -m fast (clean),  kill = pg_ctl stop -m immediate (like crash/power failure)
#   createdb  = create empty DB; with --snapshot from reference/snapshot/paperless.dump (reference test data)
#   destroy   = stop and delete data directory
# Environment: CH_PGPORT (54400), CH_WORK (%TEMP%/paperrust-chaos). Local test values only.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
TMPW="$(cygpath -u "${TEMP:-/tmp}")"
CH_WORK="${CH_WORK:-$TMPW/paperrust-chaos}"
PGP="${CH_PGPORT:-54400}"
[[ "$PGP" == "54329" ]] && { echo "[pg] Port 54329 ist die geteilte Referenz-Instanz - tabu"; exit 2; }
B="$REPO/reference/pg/pgsql/bin"
D="$CH_WORK/pg/data"
LOG="$CH_WORK/pg/postgres.log"
export PGHOST=127.0.0.1 PGPORT="$PGP" PGUSER=postgres
unset PGPASSWORD PGDATABASE PGDATA

ctl() { "$B/pg_ctl.exe" -D "$(cygpath -w "$D")" "$@"; }
psql_su() { "$B/psql.exe" -h 127.0.0.1 -p "$PGP" -U postgres -d postgres -v ON_ERROR_STOP=1 -q "$@"; }
running() { "$B/pg_isready.exe" -h 127.0.0.1 -p "$PGP" -q; }
MARK=".paperrust-chaos-pg"

# own_instance: the server answering on the port is the one running from OUR data directory. A port
# that merely answers is not enough (another PostgreSQL could listen there): the server must return
# exactly the postmaster.pid that lies in our data directory.
own_instance() {
  [[ -f "$D/postmaster.pid" ]] || return 1
  local theirs ours
  theirs="$(psql_su -At -c "SELECT pg_read_file('postmaster.pid')" 2>/dev/null | tr -d '\r')" || return 1
  ours="$(tr -d '\r' <"$D/postmaster.pid")"
  [[ -n "$theirs" && "$theirs" == "$ours" ]]
}
require_own() {
  running || { echo "[pg] Instanz läuft nicht (:$PGP)"; return 1; }
  own_instance || { echo "[pg] auf :$PGP antwortet eine FREMDE PostgreSQL-Instanz (nicht aus $D) - Abbruch, nichts geändert"; return 3; }
}
# Only throwaway databases of the outage tests may be created or dropped here.
check_dbname() {
  [[ "${1:-}" =~ ^pl_chaos_[a-z0-9_]{1,40}$ ]] || { echo "[pg] DB-Name '${1:-}' abgelehnt (erlaubt: pl_chaos_<name>)"; return 2; }
}
# claim_dir: $CH_WORK/pg is deleted by `destroy`, so it must be ours: marked, new/empty, or an instance
# of an earlier version of this script (nothing but its own files).
claim_dir() {
  local dir="$CH_WORK/pg" e
  if [[ -e "$dir" && ! -d "$dir" ]]; then echo "[pg] $dir ist kein Ordner"; return 2; fi
  if [[ -d "$dir" && ! -f "$dir/$MARK" && -n "$(ls -A "$dir")" ]]; then
    [[ -f "$D/PG_VERSION" ]] || { echo "[pg] $dir ist nicht leer und gehört nicht zu pg.sh ($MARK fehlt) - Abbruch"; return 2; }
    for e in "$dir"/* "$dir"/.[!.]*; do
      [[ -e "$e" ]] || continue
      case "${e##*/}" in data|initdb.log|postgres.log|restore-*.log) ;; *) echo "[pg] $dir enthält fremde Dateien (${e##*/}) - Abbruch"; return 2 ;; esac
    done
  fi
  mkdir -p "$dir" && echo "managed by tests/chaos/pg.sh - removed by 'destroy'" >"$dir/$MARK"
}

init() {
  claim_dir || return 2
  if [[ ! -f "$D/PG_VERSION" ]]; then
    "$B/initdb.exe" -D "$(cygpath -w "$D")" -U postgres --auth=trust -E UTF8 --locale=C >"$CH_WORK/pg/initdb.log" 2>&1 \
      || { echo "[pg] initdb fehlgeschlagen"; tail -5 "$CH_WORK/pg/initdb.log"; return 1; }
    {
      echo "port = $PGP"
      echo "listen_addresses = '127.0.0.1'"
      echo "max_connections = 120"
      echo "shared_buffers = 64MB"
      echo "fsync = on"
      echo "log_min_messages = warning"
    } >>"$D/postgresql.conf"
  fi
  start || return 1
  psql_su -c "DO \$\$BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='paperless') THEN CREATE ROLE paperless LOGIN SUPERUSER PASSWORD 'paperless'; END IF; END\$\$" \
    && echo "[pg] Instanz bereit auf 127.0.0.1:$PGP ($D)"
}

start() {
  if running; then
    own_instance && return 0
    echo "[pg] Port $PGP ist von einer FREMDEN PostgreSQL-Instanz belegt (nicht aus $D) - Abbruch"; return 3
  fi
  [[ -f "$D/PG_VERSION" ]] || { echo "[pg] keine Instanz unter $D (erst: pg.sh init)"; return 1; }
  ctl -l "$(cygpath -w "$LOG")" -w -t 60 start </dev/null >/dev/null 2>&1 || { echo "[pg] Start fehlgeschlagen"; tail -5 "$LOG"; return 1; }
  echo "[pg] gestartet :$PGP"
}

createdb() {
  local db="$1"; shift
  check_dbname "$db" || return 2
  require_own || return $?
  psql_su -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db OWNER paperless" || return 1
  if [[ "${1:-}" == "--snapshot" ]]; then
    "$B/pg_restore.exe" -h 127.0.0.1 -p "$PGP" -U postgres -d "$db" --no-owner --role=paperless \
      "$(cygpath -w "$REPO/reference/snapshot/paperless.dump")" >"$CH_WORK/pg/restore-$db.log" 2>&1 \
      || {
        # An incomplete restore must not pass as a prepared database: remove it, so that no later
        # scenario can run on partial data, and fail.
        echo "[pg] pg_restore fehlgeschlagen (siehe $CH_WORK/pg/restore-$db.log) - DB $db wird wieder entfernt"
        tail -3 "$CH_WORK/pg/restore-$db.log"
        psql_su -c "DROP DATABASE IF EXISTS $db WITH (FORCE)" || echo "[pg] DB $db konnte nicht entfernt werden - nicht verwenden"
        return 1
      }
    psql_su -d "$db" -c "REASSIGN OWNED BY postgres TO paperless" >/dev/null \
      || { echo "[pg] REASSIGN OWNED in $db fehlgeschlagen"; return 1; }
    # verify: the restored database must contain the reference tables
    [[ "$(psql_su -d "$db" -At -c "SELECT count(*) FROM information_schema.tables WHERE table_name = 'documents_document'" | tr -d '\r')" == 1 ]] \
      || { echo "[pg] Restore von $db unvollständig (documents_document fehlt)"; psql_su -c "DROP DATABASE IF EXISTS $db WITH (FORCE)"; return 1; }
  fi
  echo "[pg] DB $db angelegt${1:+ ($1)}"
}

case "${1:-status}" in
  init) init ;;
  start) start ;;
  stop) running && ctl -m fast -w stop >/dev/null && echo "[pg] gestoppt (fast)"; true ;;
  kill) running && ctl -m immediate -w stop >/dev/null && echo "[pg] hart beendet (immediate)"; true ;;
  restart) ctl -m fast -w stop >/dev/null 2>&1; start ;;
  status) running && echo "[pg] läuft :$PGP" || { echo "[pg] läuft nicht"; exit 1; } ;;
  createdb) shift; createdb "$@" ;;
  dropdb) check_dbname "${2:-}" && require_own && psql_su -c "DROP DATABASE IF EXISTS $2 WITH (FORCE)" ;;
  psql) shift; require_own && "$B/psql.exe" -h 127.0.0.1 -p "$PGP" -U postgres "$@" ;;
  destroy)
    if [[ ! -e "$CH_WORK/pg" ]]; then echo "[pg] keine Instanz vorhanden"; exit 0; fi
    [[ -f "$CH_WORK/pg/$MARK" ]] || { echo "[pg] $CH_WORK/pg wurde nicht von pg.sh angelegt ($MARK fehlt) - nichts gelöscht"; exit 2; }
    # stop only our own data directory (pg_ctl -D), never whatever answers on the port
    if [[ -f "$D/postmaster.pid" ]]; then ctl -m fast -w stop >/dev/null 2>&1 || { echo "[pg] Stoppen fehlgeschlagen - nichts gelöscht"; exit 1; }; fi
    rm -rf "$CH_WORK/pg"; echo "[pg] Instanz gelöscht" ;;
  *) echo "usage: pg.sh [init|start|stop|kill|restart|status|createdb <db> [--snapshot]|dropdb <db>|psql …|destroy]"; exit 2 ;;
esac
