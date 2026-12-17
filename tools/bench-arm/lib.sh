#!/usr/bin/env bash
# Shared helpers: lock, memory check (the test machine is shared)
LOCK=~/jobs/paperrust_bench.lock
# take_lock <label>: mutual exclusion between all PaperRust benchmark entry points (build.sh,
# run_all.sh). The exclusion itself is a kernel lock (flock) on "$LOCK.flock", held on fd 9 for the
# lifetime of this process: a second start fails at once, and a crashed holder frees it automatically.
# "$LOCK" is the reservation other users of the machine look at (~/jobs/REGELN.md); only the holder
# writes it, and only the holder removes it again (release_lock compares the PID).
take_lock() {
  mkdir -p "$(dirname "$LOCK")" || exit 1
  command -v flock >/dev/null 2>&1 || { echo "flock fehlt (util-linux) – ohne Sperre kein Start" >&2; exit 1; }
  exec 9>"$LOCK.flock" || exit 1
  if ! flock -n 9; then
    echo "Sperre $LOCK ist vergeben ($(head -1 "$LOCK" 2>/dev/null)) – Abbruch" >&2
    exit 1
  fi
  echo "$$ $(date -Is) PAPERRUST BENCHMARK $1" > "$LOCK"
  export PRBENCH_LOCK_HELD=$$   # tools/bench.py started below leaves the reservation to this process
  trap release_lock EXIT
}
# refresh_lock <label>: new timestamp in the reservation; only for the holder
refresh_lock() {
  [ "$(awk 'NR==1{print $1}' "$LOCK" 2>/dev/null)" = "$$" ] || return 1
  echo "$$ $(date -Is) PAPERRUST BENCHMARK $1" > "$LOCK"
}
release_lock() {
  if [ "$(awk 'NR==1{print $1}' "$LOCK" 2>/dev/null)" = "$$" ]; then rm -f "$LOCK"; fi
}
mem_avail() { awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo; }
wait_mem() { # waits until >= $1 MB free
  local need=${1:-2000}
  while [ "$(mem_avail)" -lt "$need" ]; do echo "warte auf RAM ($(mem_avail) MB)"; sleep 30; done
}
foreign_mpc() { ls ~/jobs/mpc_*.lock 2>/dev/null | grep -v mpc_luecke_ | head -1; }
