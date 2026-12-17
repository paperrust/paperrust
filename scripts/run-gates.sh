#!/usr/bin/env bash
# Release gates for paperless-rs (non-interactive).
#
#   scripts/run-gates.sh                 # all gates
#   scripts/run-gates.sh --only fmt,clippy
#   scripts/run-gates.sh --skip semgrep
#   GATES_OFFLINE=1 scripts/run-gates.sh # no advisory-db / registry fetches
#   GATES_PACKAGES="-p pl-core -p pl-authz" scripts/run-gates.sh --only clippy
#
# Gates (in order): gitleaks, fmt, clippy, audit, deny, machete, semgrep
# audit and deny check every dependency graph on its own: the workspace (Cargo.lock), the desktop
# shell (apps/desktop-shell/Cargo.lock, shipped: rows audit-desktop/deny-desktop, blocking) and the
# fuzz crate (fuzz/Cargo.lock, not shipped: rows audit-fuzz/deny-fuzz, result "advisory" = shown, not
# blocking). Exceptions are kept per component: <dir>/.cargo/audit.toml and <dir>/deny.toml.
#
# Exit codes: 0 all selected gates green
#             1 at least one gate red (takes precedence)
#             2 no gate red, but at least one tool missing (gate not verified); also: unknown gate
#               name or empty selection in --only/--skip (nothing is run or written then)
# Tools are never installed by this script; missing ones are listed (install hints in
# docs/contract/testing.md, "Release-Gates").
#
# Logs + summary: results/gates/<stamp>/<gate>.log, results/gates/<stamp>/summary.md,
# results/gates/latest.md, results/gates/history.jsonl
#
# Resource note (shared 15 GB laptop): clippy builds the workspace with -j ${GATES_JOBS:-2}
# in the shared CARGO_TARGET_DIR. Run it only when the coordinator schedules the gates.
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO" || exit 2
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO/target}"
JOBS="${GATES_JOBS:-2}"
PKGS="${GATES_PACKAGES:---workspace}"
OFFLINE="${GATES_OFFLINE:-}"
ALL_GATES="gitleaks fmt clippy audit deny machete semgrep"
ONLY=""
SKIP=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --only|--skip)
      [[ $# -ge 2 && -n "${2//[, ]/}" ]] || { echo "$1 needs a gate list ($ALL_GATES)" >&2; exit 2; }
      if [[ "$1" == --only ]]; then ONLY="${2//,/ }"; else SKIP="${2//,/ }"; fi
      shift 2 ;;
    -h|--help) sed -n '2,/^set -uo pipefail/p' "$0" | sed '$d'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
# A misspelt gate name must not turn into "nothing to check, all green": every name has to be a known
# gate, and at least one gate has to remain selected. Checked before anything is written.
for g in $ONLY $SKIP; do
  [[ " $ALL_GATES " == *" $g "* ]] || { echo "unknown gate: $g (known: $ALL_GATES)" >&2; exit 2; }
done
SELECTED=""; NOT_SELECTED=""
for g in $ALL_GATES; do
  if [[ -n "$ONLY" && " $ONLY " != *" $g "* ]] || [[ " $SKIP " == *" $g "* ]]; then NOT_SELECTED+=" $g"; else SELECTED+=" $g"; fi
done
[[ -n "$SELECTED" ]] || { echo "no gate selected (--only '$ONLY' --skip '$SKIP'): nothing would be checked" >&2; exit 2; }

STAMP="$(date +%Y-%m-%d_%H%M%S)"
OUT="$REPO/results/gates/$STAMP"
mkdir -p "$OUT"
declare -A RESULT DETAIL
ORDER=()

want() {
  local g="$1"
  if [[ -n "$ONLY" && " $ONLY " != *" $g "* ]]; then return 1; fi
  if [[ " $SKIP " == *" $g "* ]]; then return 1; fi
  return 0
}

have() { command -v "$1" >/dev/null 2>&1; }
have_cargo_sub() { cargo "$1" --version >/dev/null 2>&1; }

record() { # gate status detail
  ORDER+=("$1"); RESULT[$1]="$2"; DETAIL[$1]="$3"
  printf '%-9s %-8s %s\n' "$1" "$2" "$3"
}

run_gate() { # gate cmd...
  local g="$1"; shift
  local log="$OUT/$g.log"
  local t0=$SECONDS
  echo "\$ $*" >"$log"
  "$@" >>"$log" 2>&1
  local rc=$?
  local dt=$((SECONDS - t0))
  if [[ $rc -eq 0 ]]; then
    record "$g" green "${dt}s"
  else
    # GATE_ADVISORY=1: a graph that is not shipped (fuzz); its status is shown but does not fail the run
    record "$g" "$([[ -n "${GATE_ADVISORY:-}" ]] && echo advisory || echo red)" \
      "exit $rc, ${dt}s, see results/gates/$STAMP/$g.log: $(grep -m1 -iE 'error|leak|warning|fail' "$log" | cut -c1-140)"
  fi
}

missing() { record "$1" missing "$2"; }

# in_dir <dir> cmd...: run a command inside <dir> (cargo audit reads <dir>/.cargo/audit.toml, so
# exceptions are kept per component)
in_dir() { local d="$1"; shift; ( cd "$d" && "$@" ); }

# Dependency graphs with their own Cargo.lock next to the workspace (PR-051). "ship" graphs are part
# of a released package and block like the workspace; "advisory" graphs are only reported.
#   <suffix>:<dir>:<kind>
EXTRA_GRAPHS="desktop:apps/desktop-shell:ship fuzz:fuzz:advisory"

# --- gitleaks ---------------------------------------------------------------
if want gitleaks; then
  if have gitleaks; then
    CFG="$REPO/tests/security/gitleaks.toml"
    if gitleaks dir --help >/dev/null 2>&1; then
      run_gate gitleaks gitleaks dir "$REPO" --config "$CFG" --redact --no-banner --exit-code 1
    else
      run_gate gitleaks gitleaks detect --source "$REPO" --no-git --config "$CFG" --redact --no-banner --exit-code 1
    fi
  else
    missing gitleaks "gitleaks not on PATH"
  fi
fi

# --- rustfmt ----------------------------------------------------------------
if want fmt; then
  if have_cargo_sub fmt; then run_gate fmt cargo fmt --all -- --check
  else missing fmt "cargo fmt (rustfmt component) missing"; fi
fi

# --- clippy -----------------------------------------------------------------
if want clippy; then
  if have_cargo_sub clippy; then
    # shellcheck disable=SC2086
    run_gate clippy cargo clippy $PKGS --all-targets -j "$JOBS" -- -D warnings
  else missing clippy "cargo clippy component missing"; fi
fi

# --- cargo audit --------------------------------------------------------------
if want audit; then
  if have_cargo_sub audit; then
    AUDIT_ARGS=(--deny warnings); [[ -n "$OFFLINE" ]] && AUDIT_ARGS=(--no-fetch --deny warnings)
    run_gate audit cargo audit "${AUDIT_ARGS[@]}"
    for spec in $EXTRA_GRAPHS; do
      IFS=: read -r sfx dir kind <<<"$spec"
      if [[ ! -f "$REPO/$dir/Cargo.lock" ]]; then missing "audit-$sfx" "$dir/Cargo.lock not found"; continue; fi
      GATE_ADVISORY="$([[ $kind == advisory ]] && echo 1)" run_gate "audit-$sfx" in_dir "$REPO/$dir" cargo audit "${AUDIT_ARGS[@]}"
    done
  else
    missing audit "cargo-audit not installed"
    for spec in $EXTRA_GRAPHS; do missing "audit-${spec%%:*}" "cargo-audit not installed"; done
  fi
fi

# --- cargo deny ---------------------------------------------------------------
if want deny; then
  if have_cargo_sub deny; then
    DENY_ARGS=(); [[ -n "$OFFLINE" ]] && DENY_ARGS=(--offline)
    run_gate deny cargo deny "${DENY_ARGS[@]}" check
    for spec in $EXTRA_GRAPHS; do
      IFS=: read -r sfx dir kind <<<"$spec"
      if [[ ! -f "$REPO/$dir/Cargo.toml" ]]; then missing "deny-$sfx" "$dir/Cargo.toml not found"; continue; fi
      # the component's own deny.toml if it has one (its exceptions), otherwise the workspace policy
      DENY_CFG="$REPO/deny.toml"; [[ -f "$REPO/$dir/deny.toml" ]] && DENY_CFG="$REPO/$dir/deny.toml"
      GATE_ADVISORY="$([[ $kind == advisory ]] && echo 1)" run_gate "deny-$sfx" \
        cargo deny --manifest-path "$REPO/$dir/Cargo.toml" "${DENY_ARGS[@]}" check --config "$DENY_CFG"
    done
  else
    missing deny "cargo-deny not installed"
    for spec in $EXTRA_GRAPHS; do missing "deny-${spec%%:*}" "cargo-deny not installed"; done
  fi
fi

# --- cargo machete --------------------------------------------------------------
if want machete; then
  if have_cargo_sub machete || have cargo-machete; then run_gate machete cargo machete "$REPO/crates"
  else missing machete "cargo-machete not installed"; fi
fi

# --- semgrep ------------------------------------------------------------------
if want semgrep; then
  if have semgrep; then
    run_gate semgrep semgrep scan --config p/rust --config p/secrets --config p/owasp-top-ten \
      --error --metrics=off --exclude upstream --exclude target --exclude reference --exclude tests/.venv \
      --exclude results "$REPO/crates" "$REPO/tests" "$REPO/scripts"
  else
    missing semgrep "semgrep not on PATH"
  fi
fi

# --- summary ------------------------------------------------------------------
red=0; miss=0; green=0; adv=0
{
  if [[ -n "$NOT_SELECTED" ]]; then
    echo "# Release-Gates $STAMP (TEILPRÜFUNG)"
    echo
    echo "Nur ausgewählte Gates:$SELECTED. **Nicht geprüft:$NOT_SELECTED** – kein vollständiger Freigabelauf."
  else
    echo "# Release-Gates $STAMP"
  fi
  echo
  echo "audit/deny prüfen jeden Abhängigkeitsgraphen einzeln: Workspace, \`-desktop\` (apps/desktop-shell,"
  echo "ausgeliefert, blockiert) und \`-fuzz\` (fuzz, nicht ausgeliefert: Ergebnis \`advisory\` blockiert nicht)."
  echo
  echo "| Gate | Ergebnis | Detail |"
  echo "|---|---|---|"
  for g in "${ORDER[@]}"; do
    echo "| $g | ${RESULT[$g]} | ${DETAIL[$g]//|/\\|} |"
  done
} >"$OUT/summary.md"
for g in "${ORDER[@]}"; do
  case "${RESULT[$g]}" in red) red=$((red+1));; missing) miss=$((miss+1));; green) green=$((green+1));; advisory) adv=$((adv+1));; esac
done
cp "$OUT/summary.md" "$REPO/results/gates/latest.md"
printf '{"stamp":"%s","green":%d,"red":%d,"missing":%d,"advisory":%d,"gates":"%s","not_selected":"%s"}\n' \
  "$STAMP" "$green" "$red" "$miss" "$adv" "${ORDER[*]}" "${NOT_SELECTED# }" >>"$REPO/results/gates/history.jsonl"
echo "summary: results/gates/$STAMP/summary.md (green=$green red=$red missing=$miss advisory=$adv${NOT_SELECTED:+, not selected:$NOT_SELECTED})"
# Defence in depth: a run that executed no check at all is never green.
if [[ ${#ORDER[@]} -eq 0 ]]; then echo "no gate was executed" >&2; exit 2; fi
if [[ $red -gt 0 ]]; then exit 1; fi
if [[ $miss -gt 0 ]]; then exit 2; fi
exit 0
