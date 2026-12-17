#!/usr/bin/env bash
# Fuzz run with low priority, at most 2 cores (2 lanes of targets running one after the other).
#   fuzz/run.sh <seconds-per-target> [target ...]     (default: all targets, 1800 s per target)
# Build beforehand: CARGO_TARGET_DIR=…/target CARGO_BUILD_JOBS=2 cargo +nightly-2026-10-25 fuzz build -s none -a
# Result: results/release/security/fuzz/<target>.log, crashes/hangs under fuzz/artifacts/<target>/.
# Exit code: 0 only if every target started and ended with exit 0; 1 if at least one target crashed,
# failed or could not be started (missing binary). The status of every target is printed at the end
# and written to results/release/security/fuzz/run.status ("<target> <exit code>").
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
SECS="${1:-1800}"; shift || true
TARGETS=("$@")
[[ ${#TARGETS[@]} -eq 0 ]] && TARGETS=(pdf_text office mail image zip_import docfilter templating)
BIN="${FUZZ_BIN:-$REPO/target/x86_64-pc-windows-msvc/release}"
OUT="$REPO/results/release/security/fuzz"
mkdir -p "$OUT"
STATUS="$OUT/run.status"
: >"$STATUS"

lane() {
  for t in "$@"; do
    mkdir -p "$HERE/corpus/$t" "$HERE/artifacts/$t"
    echo "[fuzz] $t start $(date +%H:%M:%S) ${SECS}s" >>"$OUT/run.log"
    # Windows priority "Low" (BelowNormal/Idle via PowerShell); one process = one core
    local exe args rc
    if [[ ! -f "$BIN/$t.exe" ]]; then
      echo "[fuzz] $t NICHT gestartet: $BIN/$t.exe fehlt" >>"$OUT/run.log"
      echo "$t 127" >>"$STATUS"
      continue
    fi
    exe=$(cygpath -w "$BIN/$t.exe")
    args="-max_total_time=$SECS -rss_limit_mb=2048 -malloc_limit_mb=2048 -timeout=30 -print_final_stats=1 -artifact_prefix=$(cygpath -w "$HERE/artifacts/$t")\ $(cygpath -w "$HERE/corpus/$t")"
    powershell.exe -NoProfile -NonInteractive -Command       "\$p = Start-Process -FilePath '$exe' -ArgumentList '$args' -NoNewWindow -PassThru -RedirectStandardError '$(cygpath -w "$OUT/$t.log")' -RedirectStandardOutput '$(cygpath -w "$OUT/$t.out.log")'; \$p.PriorityClass = 'Idle'; \$p.WaitForExit(); exit \$p.ExitCode" </dev/null
    rc=$?
    echo "[fuzz] $t ende $(date +%H:%M:%S) exit $rc" >>"$OUT/run.log"
    echo "$t $rc" >>"$STATUS"
  done
}

half=$(( (${#TARGETS[@]} + 1) / 2 ))
lane "${TARGETS[@]:0:$half}" &
lane "${TARGETS[@]:$half}" &
wait
# Overall status: every requested target must have reported exit 0 (a lane that died counts as failed).
bad=0
for t in "${TARGETS[@]}"; do
  rc="$(awk -v t="$t" '$1 == t { rc = $2 } END { print rc }' "$STATUS")"
  if [[ -z "$rc" ]]; then rc="kein Status (Lauf abgebrochen)"; bad=1
  elif [[ "$rc" != 0 ]]; then bad=1; fi
  echo "[fuzz] $t: exit $rc"
done
echo "[fuzz] fertig $(date +%H:%M:%S) $([[ $bad == 0 ]] && echo 'alle Ziele ok' || echo 'FEHLER in mindestens einem Ziel')" | tee -a "$OUT/run.log"
exit $bad
