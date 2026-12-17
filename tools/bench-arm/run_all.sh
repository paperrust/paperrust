#!/usr/bin/env bash
# All measurement rounds one after the other (never two setups at the same time), order changes.
# Start: setsid nohup bash ~/prbench/tools/run_all.sh > ~/prbench/run_all.log 2>&1 < /dev/null &
# Optionally own step list: STEPS="1:rs 1:ngxb" bash run_all.sh
# Steps that already ran completely (bench.py exit 0, json with "conditions_end" and without "error")
# are skipped; everything else is measured again.
# Result: run_all.done only if EVERY step is complete; otherwise run_all.failed (list of the failed
# steps) and exit code 1 - a later start repeats exactly those steps.
cd ~/prbench || exit 1
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh" || exit 1
take_lock queue
rm -f run_all.done run_all.failed
# Form round:setup[:short]; short = S1 only 1 min, without S2/S3 (for ngxc = ngxb without cleaning/straightening)
STEPS=${STEPS:-"1:rs 1:ngxb 2:ngxb 2:rs 3:rs 3:ngxb 1:ngxa 1:ngxc:short"}
foreign() { ls ~/jobs/mpc_*.lock 2>/dev/null | grep -v mpc_luecke_; }
# complete <json>: the run reached its end (bench.py writes "conditions_end" last) and recorded no error
complete() { [ -s "$1" ] && grep -q '"conditions_end"' "$1" && ! grep -q '"error"' "$1"; }
failed=""
for step in $STEPS; do
  IFS=: read -r rnd sys opt <<< "$step"
  flag=""; [ "$opt" = short ] && flag="--short"
  out=results/run_${rnd}_${sys}.json
  if complete "$out"; then continue; fi
  refresh_lock queue
  # foreign compute jobs: wait up to 2 h so that all rounds run on 4 cores (otherwise bench.py: 2 cores)
  for i in $(seq 1 24); do [ -z "$(foreign)" ] && break; echo "$(date +%T) warte: $(foreign)"; sleep 300; done
  echo "$(date +%T) Runde $rnd $sys"; free -m | sed -n 2p; uptime
  # an old partial result must not pass for this run
  rm -f "$out"
  taskset -c 4,5 python3 tools/bench.py run "$rnd" "$sys" $flag > "results/log_${rnd}_${sys}.txt" 2>&1
  rc=$?
  tail -2 "results/log_${rnd}_${sys}.txt"
  if [ $rc -ne 0 ] || ! complete "$out"; then
    echo "$(date +%T) FEHLER Runde $rnd $sys (exit $rc, Ergebnis unvollständig oder mit Fehler)"
    failed="$failed $step(exit=$rc)"
  fi
  refresh_lock queue
  sleep 60
done
if [ -n "$failed" ]; then
  echo "unvollständig:$failed" > run_all.failed
  echo "$(date +%T) NICHT fertig:$failed"
  exit 1
fi
echo fertig > run_all.done
